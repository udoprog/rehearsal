//! The runner's side of one browser: starting it, pointing it at each test's
//! fixture in turn, running the test against `--timeout`, and telling a test
//! that failed from a browser that went away.

use std::fmt::Write;
use std::net::SocketAddr;
use std::panic::AssertUnwindSafe;
use std::path::Path;
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow, bail};
use futures_util::FutureExt;
use reqwest::Url;
use thirtyfour::error::WebDriverErrorInner;
use thirtyfour::prelude::*;
use tokio::time::{self, Duration};

use crate::actions::actions;
use crate::direct::{self, Direct};
use crate::driver::{self, Driver, QUIT_TIMEOUT, STARTUP_TIMEOUT, with_cleanup};
use crate::finding::{LOAD_TIMEOUT, WAIT_TIMEOUT};
use crate::page_log::{Entry, PageLog};
use crate::stage::{Forward, Shown, Stuck, history_limit};
use crate::test_driver::viewport::{self, Viewport};
use crate::timings::{Phase, phase};
use crate::waking;
use crate::{Engine, Fixture, TestDriver};

/// **What a test last asked to wait for**, in the words the test used.
///
/// A test that is given up on has to say what it was doing, and how long it
/// took says nothing: the run is left reading a name and a number of seconds
/// against a suite of tests that all wait on something. One browser carries one
/// test at a time, so this hangs off the browser's driver and is that test's
/// own; it is cleared as each test begins so that a test which never waited on
/// anything does not inherit the last one's words.
#[derive(Clone, Default)]
pub(crate) struct Waiting(Arc<Mutex<Option<String>>>);

impl Waiting {
    /// Note what is being waited for now.
    pub(crate) fn on(&self, what: impl std::fmt::Display) {
        *self.held() = Some(what.to_string());
    }

    /// Forget it, which is what the start of a test does.
    pub(crate) fn clear(&self) {
        *self.held() = None;
    }

    /// **The clause a report hangs off a timeout**, and nothing at all where
    /// the test never named a wait.
    pub(crate) fn clause(&self) -> String {
        match &*self.held() {
            Some(what) => format!(", last waiting for {what}"),
            None => String::new(),
        }
    }

    /// A panic while a test held this says nothing about the words in it, which
    /// are only ever replaced whole.
    fn held(&self) -> std::sync::MutexGuard<'_, Option<String>> {
        self.0.lock().unwrap_or_else(|held| held.into_inner())
    }
}

/// **Whether a drag begun here still has the main button down**, shared by a
/// driver and every element found through it, so that
/// [`TestDriver::release_all_input`] knows whether there is a button to let go
/// of where the pointer is. Chromedriver dispatches a `pointerup` for a button
/// nobody pressed, so releasing one blindly is not the no-op the WebDriver
/// specification makes it.
#[derive(Clone, Default)]
pub(crate) struct Holding(Arc<AtomicBool>);

impl Holding {
    pub(crate) fn set(&self, held: bool) {
        self.0.store(held, Ordering::Relaxed);
    }

    /// Whether the button was down, putting it up.
    pub(crate) fn take(&self) -> bool {
        self.0.swap(false, Ordering::Relaxed)
    }
}

/// One browser, kept for as long as there are tests to run in it.
pub(crate) struct Browser {
    pub(crate) webdriver: Driver,
    pub(crate) driver: TestDriver,
    /// The tab the last [`Browser::reset`] opened.
    tab: Option<WindowHandle>,
    /// Whether the application is reset in place where it can be; see
    /// [`crate::Config::staged`].
    pub(crate) staged: bool,
    /// Whether the page the last test left is ready to show the application
    /// again, for the next [`Browser::reset`].
    cleared: bool,
    /// Whether the last page holds up every command, so that only another
    /// browser takes the next test; see [`Stuck`].
    stuck: bool,
    /// What went wrong between tests without failing one, for [`run_one`] to
    /// hand on.
    warnings: Vec<anyhow::Error>,
    /// [`driver::oom_kills`] when the browser opened.
    pub(crate) oom_kills: Option<u64>,
    /// Its slot in the machine-wide budget, given back once everything above
    /// has dropped: fields drop in order, so this stays last.
    pub(crate) slot: Option<crate::budget::Slot>,
}

impl Browser {
    /// Start a WebDriver server and the one browser it drives.
    ///
    /// It first takes a slot in the machine-wide budget, if the run has one,
    /// and the startup deadline only starts once it has.
    pub(crate) async fn open() -> Result<Self> {
        Self::open_as(crate::harness::staged()).await
    }

    /// [`Browser::open`], for a suite that is `staged` or is not.
    async fn open_as(staged: bool) -> Result<Self> {
        let slot = match crate::harness::budget() {
            Some(budget) => Some(phase(Phase::BrowserSlot, budget.acquire()).await?),
            None => None,
        };
        let mut browser = Self::launch(staged).await?;
        browser.slot = slot;
        Ok(browser)
    }

    /// [`Browser::open_as`], in a slot the caller has.
    async fn launch(staged: bool) -> Result<Self> {
        let engine = crate::harness::engine();
        let binary = crate::harness::driver(engine)?;
        let deadline = time::Instant::now() + STARTUP_TIMEOUT;
        let mut caps = engine.capabilities(crate::harness::headed())?;

        // Only these suites have a use for it, and it makes Chrome take some
        // 50 ms longer to open.
        if staged {
            ask_for_bidi(&mut caps)?;
        }

        let webdriver = phase(
            Phase::DriverSpawn,
            Driver::new(engine, &binary, staged, deadline),
        )
        .await?;
        let mut browser = phase(
            Phase::SessionCreate,
            Self::connect(webdriver, caps, deadline),
        )
        .await?;
        browser.staged = staged;
        Ok(browser)
    }

    pub(crate) async fn connect(
        mut webdriver: Driver,
        mut caps: Capabilities,
        deadline: time::Instant,
    ) -> Result<Self> {
        let downloads = tempfile::tempdir().context("creating browser download directory")?;
        let directory = downloads.path().to_string_lossy().into_owned();
        let key = match webdriver.engine() {
            Engine::Firefox => "moz:firefoxOptions",
            Engine::Chrome => "goog:chromeOptions",
        };
        if !caps.contains_key(key) {
            caps.set(key, serde_json::json!({}))?;
        }
        match webdriver.engine() {
            Engine::Firefox => {
                let options = caps
                    .get_mut("moz:firefoxOptions")
                    .context("Firefox capabilities have no options")?;
                let prefs = options
                    .as_object_mut()
                    .context("Firefox options")?
                    .entry("prefs")
                    .or_insert_with(|| serde_json::json!({}));
                let prefs = prefs.as_object_mut().context("Firefox preferences")?;
                prefs.insert("browser.download.folderList".into(), 2.into());
                prefs.insert("browser.download.dir".into(), directory.into());
                prefs.insert("browser.download.useDownloadDir".into(), true.into());
                prefs.insert(
                    "browser.helperApps.neverAsk.saveToDisk".into(),
                    "audio/wav,application/zip,application/json".into(),
                );
            }
            Engine::Chrome => {
                let options = caps
                    .get_mut("goog:chromeOptions")
                    .context("Chrome capabilities have no options")?;
                options.as_object_mut().context("Chrome options")?.insert(
                    "prefs".into(),
                    serde_json::json!({
                        "download.default_directory": directory,
                        "download.prompt_for_download": false,
                    }),
                );
            }
        }
        tracing::info!(
            "{} address: {:?}",
            webdriver.engine().driver(),
            webdriver.address
        );

        let url = format!("http://{}", webdriver.address);
        let engine = webdriver.engine();
        let loads = Arc::<AtomicUsize>::default();
        let connected = webdriver
            .during(deadline, "startup", async {
                let session = Arc::<direct::Session>::default();
                let client = waking::Client::new(session.clone(), loads.clone())?;
                let open = |caps| WebDriver::builder(&url, caps).client(client.clone());

                if !caps.contains_key(BIDI) {
                    return Ok((open(caps).await?, None, None, None));
                }

                match open(caps.clone()).await {
                    Ok(driver) => {
                        let viewport = Viewport::connect(&driver).await;
                        let direct = match engine {
                            Engine::Chrome if viewport.is_some() => {
                                Direct::connect(&driver, session).await
                            }
                            _ => None,
                        };
                        let log = match viewport {
                            Some(_) => PageLog::connect(&driver).await,
                            None => None,
                        };
                        Ok((driver, viewport, direct, log))
                    }
                    Err(error) if refused(&error) => {
                        caps.remove(BIDI);
                        caps.remove(DIALOGS);
                        let driver = open(caps).await?;
                        viewport::unavailable(error);
                        Ok((driver, None, None, None))
                    }
                    Err(error) => Err(error.into()),
                }
            })
            .await;
        let (driver, viewport, direct, log) = match connected {
            Ok(connected) => connected,
            Err(error) => return Err(with_cleanup(error, webdriver.terminate().await)),
        };

        Ok(Self {
            webdriver,
            oom_kills: driver::oom_kills(),
            slot: None,
            tab: None,
            staged: false,
            cleared: false,
            stuck: false,
            warnings: Vec::new(),
            driver: TestDriver {
                inner: driver,
                wait_timeout: WAIT_TIMEOUT,
                load_timeout: LOAD_TIMEOUT,
                waiting: Waiting::default(),
                watching: AtomicBool::new(false),
                threw_before: Mutex::default(),
                holding: Holding::default(),
                direct,
                loads,
                forward: None,
                viewport,
                log,
                downloads,
            },
        })
    }

    /// Clear per-test runner state held on the driver.
    fn clear_state(&self) {
        self.driver.waiting.clear();
        self.driver.watching.store(false, Ordering::Relaxed);
        self.driver.threw_before().clear();
    }

    /// Have what pages wrote until now be of no concern to the next test.
    fn forget_log(&self) {
        if let Some(log) = &self.driver.log {
            log.begin();
        }
    }

    /// Let go of the input the last test left held, and close every window but
    /// the tab it was given, or another where it closed that one. The driver is
    /// left in the window kept, which is returned.
    async fn clear_session(&self) -> Result<WindowHandle> {
        let driver = &self.driver.inner;
        let windows = driver.windows().await?;
        let current = unless_closed(driver.window().await)?;
        self.dismiss_every_dialog(&windows, current.as_ref())
            .await?;

        let kept = self
            .tab
            .as_ref()
            .filter(|tab| windows.contains(tab))
            .or(windows.first())
            .context("the browser has no window open")?
            .clone();

        // Firefox keeps what is held apart for every window, so it is let go of
        // in the one the test ended in as well as in the one kept.
        if let Some(current) = current
            && current != kept
        {
            // A popup may close itself on hearing it.
            unless_closed(self.let_go().await)?;
        }

        for window in windows {
            if window == kept {
                continue;
            }

            if unless_closed(driver.switch_to_window(window).await)?.is_some() {
                unless_closed(driver.close_window().await)?;
            }
        }

        driver.switch_to_window(kept.clone()).await?;
        self.let_go().await?;
        Ok(kept)
    }

    /// Let go of every key and button held in the current window, from outside
    /// any frame of it, since the one the test was in may be gone.
    async fn let_go(&self) -> WebDriverResult<()> {
        let driver = &self.driver.inner;
        driver.enter_default_frame().await?;

        if self.driver.holding.take() {
            actions(driver).release().perform().await?;
            self.dismiss_dialogs().await?;
        }

        actions(driver).reset_actions().await?;
        self.dismiss_dialogs().await
    }

    /// Dismiss what the last test left open in any of `windows`, ahead of
    /// anything else done to one: a dialog fails most commands for as long as
    /// it is open. The driver is left in the `current` window, if there is one.
    async fn dismiss_every_dialog(
        &self,
        windows: &[WindowHandle],
        current: Option<&WindowHandle>,
    ) -> WebDriverResult<()> {
        let driver = &self.driver.inner;

        if current.is_some() {
            unless_closed(self.dismiss_dialogs().await)?;
        }

        let mut moved = false;

        for window in windows {
            if Some(window) == current {
                continue;
            }

            moved = true;

            if unless_closed(driver.switch_to_window(window.clone()).await)?.is_some() {
                unless_closed(self.dismiss_dialogs().await)?;
            }
        }

        if moved && let Some(current) = current {
            unless_closed(driver.switch_to_window(current.clone()).await)?;
        }

        Ok(())
    }

    /// Dismiss the dialog the current window has open, if any, and those its
    /// page opens in turn on being answered.
    async fn dismiss_dialogs(&self) -> WebDriverResult<()> {
        let driver = &self.driver.inner;
        let mut dismissed = 0;

        loop {
            match driver.dismiss_alert().await {
                Err(error) if matches!(error.as_inner(), WebDriverErrorInner::NoSuchAlert(..)) => {
                    return Ok(());
                }
                answer => answer?,
            }

            dismissed += 1;

            // Answered only once the page is done with what it was doing, which
            // may have been to open another.
            let answer = match driver.enter_default_frame().await {
                Ok(()) => driver.execute("return null;", Vec::new()).await.map(drop),
                Err(error) => Err(error),
            };

            // Whatever it failed with, as Firefox says something else of a command
            // that a dialog opens in the middle of. Dismissing the next fails
            // where the window or the browser is at fault.
            match answer {
                Err(_) if dismissed < DIALOG_LIMIT => {}
                answer => answer?,
            }
        }
    }

    /// `error`, naming the dialog it came of, or as `Err` where it came of none.
    ///
    /// Firefox says something else of a command that a dialog opens in the
    /// middle of, so the page's next one is looked for as well.
    async fn blame_dialog(&self, error: anyhow::Error) -> Result<anyhow::Error> {
        let named = error
            .chain()
            .filter_map(|error| error.downcast_ref::<WebDriverError>())
            .any(|error| {
                matches!(
                    error.as_inner(),
                    WebDriverErrorInner::UnexpectedAlertOpen(..)
                )
            });

        if named {
            return Ok(error);
        }

        let until = time::Instant::now() + NEXT_DIALOG;

        loop {
            match self.driver.inner.get_alert_text().await {
                Ok(text) => return Ok(error.context(format!("a dialog says {text:?}"))),
                Err(answer)
                    if matches!(answer.as_inner(), WebDriverErrorInner::NoSuchAlert(..))
                        && time::Instant::now() < until => {}
                Err(_) => return Err(error),
            }

            time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Leave every window for a fresh tab, where `error` came of a page that
    /// opens dialogs without end, as from a repeating timer. Any other `error`
    /// is returned, as is one from a browser without WebDriver BiDi, where a
    /// dialog keeps its window from being closed.
    async fn abandon_windows(&mut self, error: anyhow::Error) -> Result<()> {
        let Some(viewport) = &self.driver.viewport else {
            return Err(error);
        };

        let error = self.blame_dialog(error).await?.context(
            "the page the last test left goes on opening dialogs, so its window was closed",
        );

        let driver = &self.driver.inner;

        // A page that never pauses may keep the fresh tab from answering too.
        let left = time::timeout(ABANDON_TIMEOUT, async {
            let windows = driver.windows().await?;
            let fresh = viewport.open_tab().await?;
            driver.switch_to_window(fresh.clone()).await?;

            for window in &windows {
                viewport.close_tab(window).await?;
            }

            // Chrome keeps what is held for the whole session.
            self.driver.holding.take();
            actions(driver).reset_actions().await?;
            anyhow::Ok(fresh)
        })
        .await;

        let Ok(left) = left else {
            return Err(error.context("the browser did not answer once it was closed"));
        };

        self.tab = Some(left?);
        viewport.forget_all();
        self.warnings.push(error);
        Ok(())
    }

    /// End this browser, whose page holds up every command, and open another in
    /// its place.
    async fn replace(&mut self) -> Result<()> {
        self.webdriver.terminate().await?;
        let slot = self.slot.take();
        let mut fresh = Self::launch(self.staged).await?;
        fresh.slot = slot;
        fresh.warnings = std::mem::take(&mut self.warnings);
        fresh.warnings.push(anyhow!(
            "the page the last test left does not answer, so its browser was replaced"
        ));
        // The run says what this waits for where the test overruns.
        fresh.driver.waiting = self.driver.waiting.clone();
        *self = fresh;
        Ok(())
    }

    /// Ready the page the last test left for [`Fixture::recycle`]. Returns
    /// `false`, having said why, where there is no page to recycle: the test
    /// closed its tab, or the page does not answer.
    /// The page has its ordinary size again by then.
    ///
    /// The last test's state is cleared here rather than after the hook, which
    /// may itself start what the next test needs, such as the error watch.
    async fn keep_page(&mut self) -> Result<bool> {
        self.clear_state();

        let kept = time::timeout(KEEP_TIMEOUT, async {
            let kept = self.clear_session().await?;
            self.driver.unsize_page().await?;
            self.driver.inner.execute(waking::STOP, Vec::new()).await?;
            anyhow::Ok(kept)
        })
        .await;

        let kept = match kept {
            Err(_) => {
                self.stuck = true;
                self.loads_afresh(&[Stuck.to_string()]);
                return Ok(false);
            }
            Ok(Err(error)) => {
                self.abandon_windows(error).await?;
                false
            }
            Ok(Ok(kept)) => {
                self.forget_log();
                self.tab.as_ref() == Some(&kept)
            }
        };

        if !kept {
            self.loads_afresh(&["a closed tab"]);
        }

        Ok(kept)
    }

    /// Put the browser on a fresh tab, and close every other window.
    async fn change_tab(&mut self) -> Result<()> {
        // Input is let go of on the old page, so that the fresh one hears
        // nothing of it.
        let old = self.clear_session().await?;
        let driver = &self.driver.inner;
        let fresh = driver.new_tab().await?;
        driver.switch_to_window(fresh.clone()).await?;
        driver.switch_to_window(old).await?;
        driver.close_window().await?;
        driver.switch_to_window(fresh.clone()).await?;
        self.tab = Some(fresh);

        if let Some(viewport) = &self.driver.viewport {
            viewport.forget_all();
        }

        Ok(())
    }

    /// Take the application of the last test down in the page it is in, while
    /// its server is still there, so that [`Browser::reset`] can show it again.
    ///
    /// Where that cannot be done, the application left something behind, or the
    /// page's history has grown past [`history_limit`], the page is let go of,
    /// and the next one is loaded from another address: one that nothing is
    /// stored for.
    async fn clear_stage(&mut self) {
        self.cleared = false;

        if self.driver.forward.is_none() {
            self.loads_afresh(&["the fixture is not plain HTTP on this machine"]);
            return;
        }

        let driver = &self.driver.inner;
        let limit = history_limit(self.webdriver.engine());

        let left = match phase(Phase::StageDown, crate::stage::down(driver, false)).await {
            Ok(Some(left)) if left.is_empty() => match crate::stage::history(driver).await {
                Ok(entries) if entries <= limit => {
                    self.cleared = true;
                    return;
                }
                Ok(_) => vec![format!("a page with more than {limit} history entries")],
                Err(error) => vec![self.not_answered(&error)],
            },
            Ok(Some(left)) => left,
            Ok(None) => vec![String::from("a page without a stage")],
            Err(error) => vec![self.not_answered(&error)],
        };

        self.loads_afresh(&left);
        self.driver.forward = None;
    }

    /// Why the page is not kept where `error` came of a command to it, noting
    /// whether it is [`Stuck`].
    fn not_answered(&mut self, error: &anyhow::Error) -> String {
        if !error.is::<Stuck>() {
            return format!("{error:#}");
        }

        self.stuck = true;
        Stuck.to_string()
    }

    /// Say why the page of the last test is not kept, where the suite is staged.
    fn loads_afresh(&self, left: &[impl AsRef<str>]) {
        if !self.staged {
            return;
        }

        let left = left.iter().map(AsRef::as_ref).collect::<Vec<_>>();
        tracing::info!("Loading a fresh page: {}", left.join(", "));
        crate::stage::pages().load(left);
    }

    /// Show the application again in the page [`Browser::clear_stage`] cleared,
    /// now with `fixture` behind it. Answers `false`, having done nothing, where
    /// the fixture's page cannot be shown there.
    async fn reuse_stage<F: Fixture>(&mut self, fixture: &mut F, url: &Url) -> Result<bool> {
        let Some(forward) = &mut self.driver.forward else {
            return Ok(false);
        };

        if !forward.point(url).await {
            self.loads_afresh(&["a fixture at another host"]);
            return Ok(false);
        }

        let Some(at) = forward.through(url) else {
            return Ok(false);
        };

        // Once the server before is cut off, so that nothing more comes of it.
        let forgotten = phase(
            Phase::CacheClear,
            crate::stage::forget(&self.driver.inner, self.webdriver.engine(), forward),
        )
        .await;

        let forgotten = match forgotten {
            Err(error) if error.is::<Stuck>() => {
                let why = self.not_answered(&error);
                self.loads_afresh(&[why]);
                return Ok(false);
            }
            forgotten => forgotten?,
        };

        if !forgotten {
            self.loads_afresh(&["a cache the browser does not clear"]);
            return Ok(false);
        }

        phase(Phase::TabReset, async {
            empty_dir(self.driver.downloads.path())?;
            let (width, height) = crate::harness::window_size();
            self.driver.set_window_size(width, height).await
        })
        .await?;
        self.forget_log();
        phase(Phase::FixturePrepare, fixture.prepare(&mut self.driver)).await?;

        let shown = phase(
            Phase::StageUp,
            crate::stage::up(&self.driver.inner, crate::stage::path(&at), false),
        )
        .await;

        match shown {
            Ok(Shown::Yes) => crate::stage::pages().keep(),
            // Preparing the browser may have taken it to another page, which is
            // the suite's own choice and nothing to say of.
            Ok(Shown::NoStage) => {
                self.goto(at.as_str()).await?;
            }
            Ok(Shown::Late) => {
                self.loads_afresh(&["a page that did not show the application again in time"]);
                return Ok(false);
            }
            Err(error) if error.is::<Stuck>() => {
                let why = self.not_answered(&error);
                self.loads_afresh(&[why]);
                return Ok(false);
            }
            Err(error) => return Err(error),
        }

        Ok(true)
    }

    /// Ready the browser for a test and go to `fixture`'s page: in the page the
    /// last test left where that was cleared, and on a fresh tab otherwise.
    ///
    /// Answers whether the page was kept.
    async fn reset<F: Fixture>(&mut self, fixture: &mut F) -> Result<bool> {
        self.forget_log();

        let url = match self.staged {
            true => fixture.url().parse::<Url>().ok(),
            false => None,
        };

        if let Some(url) = &url
            && std::mem::take(&mut self.cleared)
            && self.reuse_stage(fixture, url).await?
        {
            return Ok(true);
        }

        if self.stuck {
            self.replace().await?;
        }

        self.driver.forward = match &url {
            Some(url) => Forward::open(url).await?,
            None => None,
        };

        self.load(fixture).await?;
        Ok(false)
    }

    /// Put the browser on a fresh tab, let `fixture` prepare it, then go to
    /// the fixture's page.
    ///
    /// The preceding document is closed rather than navigated away from. A
    /// WebDriver navigation leaves session history behind; long runs showed
    /// memory growth that closing the previous tab removed.
    async fn load<F: Fixture>(&mut self, fixture: &mut F) -> Result<()> {
        self.clear_state();
        phase(Phase::TabReset, async {
            if let Err(error) = self.change_tab().await {
                self.abandon_windows(error).await?;
            }

            // Only now that the page is gone, so that it cannot start another
            // download into the emptied directory.
            empty_dir(self.driver.downloads.path())?;
            let (width, height) = crate::harness::window_size();
            self.driver.set_window_size(width, height).await
        })
        .await?;
        self.forget_log();
        phase(Phase::FixturePrepare, fixture.prepare(&mut self.driver)).await?;
        let url = self.driver.address(&fixture.url());
        self.goto(&url).await
    }

    /// Load the fixture's page from `url`. Where that fails, as when the page is
    /// never done loading, an error status it was answered with is named.
    async fn goto(&self, url: &str) -> Result<()> {
        let Err(error) = phase(Phase::Goto, self.driver.inner.goto(url)).await else {
            return Ok(());
        };

        let refusal = time::timeout(REFUSAL_TIMEOUT, self.driver.refusal()).await;
        let error = anyhow::Error::from(error);

        Err(match refusal {
            Ok(Some(refusal)) => error.context(refusal),
            _ => error,
        })
    }

    /// Ready a browser whose fixture was recycled, keeping the current tab and
    /// document. The last test's state is gone already, and what
    /// [`Fixture::recycle`] set up is left alone; see [`Browser::keep_page`].
    async fn reset_recycled(&mut self) -> Result<()> {
        self.driver.waiting.clear();
        empty_dir(self.driver.downloads.path())?;
        phase(Phase::TabReset, async {
            self.driver.inner.enter_default_frame().await?;
            let (width, height) = crate::harness::window_size();
            self.driver.set_window_size(width, height).await
        })
        .await
    }

    /// [`browser_death`], as this browser's driver stands.
    fn death(&self, error: &anyhow::Error) -> Option<&'static str> {
        browser_death(error, self.webdriver.address, self.webdriver.ended())
    }

    /// Take the browser and its driver down.
    ///
    /// A quit that only timed out comes back as `Ok(Some(_))` once the
    /// driver's process group is reaped: nothing is left running, so it is a
    /// warning for the caller to say rather than a failure.
    pub(crate) async fn close(mut self) -> Result<Option<anyhow::Error>> {
        // Keep the original handle alive until Drop marks it leaked. Otherwise
        // cancelling quit would invoke thirtyfour's synchronous fallback before
        // the timeout future could return and before we could kill the driver.
        let driver = self.driver.inner.clone();
        let quit = self
            .webdriver
            .during(time::Instant::now() + QUIT_TIMEOUT, "quit", async {
                Ok(driver.quit().await?)
            })
            .await;
        let reaped = self.webdriver.terminate().await;
        match (quit, reaped) {
            (Ok(()), reaped) => reaped.map(|()| None),
            (Err(error), Ok(())) if error.downcast_ref::<driver::TimedOut>().is_some() => {
                Ok(Some(error))
            }
            (Err(error), reaped) => Err(with_cleanup(error, reaped)),
        }
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        // `leak` marks the shared session as already quit; it leaks no memory.
        // Our Driver owns process teardown, including cancellation and crashes.
        let _ = self.driver.inner.clone().leak();
    }
}

/// Remove everything in the download directory `path`, following no symlink out
/// of it. The browser may still be renaming or removing a partial download, so
/// an entry that is already gone is not an error.
fn empty_dir(path: &Path) -> Result<()> {
    let emptying = || format!("emptying the download directory {}", path.display());

    for entry in std::fs::read_dir(path).with_context(emptying)? {
        let entry = entry.with_context(emptying)?;
        gone(remove(&entry))
            .with_context(|| format!("removing {}", entry.path().display()))
            .with_context(emptying)?;
    }

    Ok(())
}

/// Remove one entry of a directory, whatever it is.
fn remove(entry: &std::fs::DirEntry) -> std::io::Result<()> {
    // The type of the entry itself: a symlink to a directory is not one.
    if entry.file_type()?.is_dir() {
        std::fs::remove_dir_all(entry.path())
    } else {
        std::fs::remove_file(entry.path())
    }
}

/// The result of removing something, which may be gone already.
pub(crate) fn gone(removed: std::io::Result<()>) -> std::io::Result<()> {
    match removed {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        removed => removed,
    }
}

/// What a command to a window answered, or `None` where the window has closed.
fn unless_closed<T>(answer: WebDriverResult<T>) -> WebDriverResult<Option<T>> {
    match answer {
        Err(error) if matches!(error.as_inner(), WebDriverErrorInner::NoSuchWindow(..)) => Ok(None),
        answer => answer.map(Some),
    }
}

/// The capability asking for a WebDriver BiDi connection.
const BIDI: &str = "webSocketUrl";

/// The capability saying what becomes of a dialog that a command finds open.
const DIALOGS: &str = "unhandledPromptBehavior";

/// How many dialogs in a row are dismissed for a page that opens another each
/// time.
const DIALOG_LIMIT: usize = 20;

/// How long leaving the window of such a page may take.
const ABANDON_TIMEOUT: Duration = Duration::from_secs(10);

/// How long readying the page of the last test for the next may take. A page in
/// a script that does not end holds up the first command to it.
const KEEP_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a page that failed to load has to say what it was answered with.
const REFUSAL_TIMEOUT: Duration = Duration::from_secs(2);

/// How long the next dialog of a page that opens them by itself is looked for,
/// once a command to it has failed.
const NEXT_DIALOG: Duration = Duration::from_millis(100);

/// Ask for a session with a WebDriver BiDi connection.
///
/// With one, a browser closes every dialog as it opens, before a test can
/// answer it, unless told to leave them alone.
pub(crate) fn ask_for_bidi(caps: &mut Capabilities) -> Result<()> {
    caps.set(BIDI, true)?;
    caps.set(DIALOGS, "ignore")?;
    Ok(())
}

/// Whether the driver would not open a session as asked, which one that does
/// not know [`BIDI`] says.
fn refused(error: &WebDriverError) -> bool {
    matches!(
        error.as_inner(),
        WebDriverErrorInner::SessionNotCreated(..) | WebDriverErrorInner::InvalidArgument(..)
    )
}

/// The window every test starts with where [`Config::window_size`] says nothing;
/// see [`Browser::reset`].
///
/// [`Config::window_size`]: crate::Config::window_size
pub(crate) const WINDOW: (u32, u32) = (1600, 1000);

/// The words a session that is no longer there says, matched against every link
/// of an error's chain but a script's own error. `invalid session id` is the
/// WebDriver protocol's own answer to a command for a session that is gone,
/// and `session id is invalid` is thirtyfour's wrapper over it; the page crash
/// is how the session dies without a command naming it; marionette's
/// undecodable response is how geckodriver answers the first command after
/// Firefox, or the content process it was talking to, was killed; the last is
/// the runner's own answer when the driver process has ended.
///
/// They are looked for in plain text too, because a test that unwraps or
/// reformats a WebDriver error leaves nothing else of it.
const SESSION_DEATH: &[&str] = &[
    "invalid session id",
    "session id is invalid",
    "session deleted because of page crash",
    "the webdriver server's output ended",
    "failed to decode response from marionette",
];

/// What the HTTP client says of any request it could not send, whoever it was
/// sent to.
const UNSENT: &str = "error sending request";

/// Whether an error is the browser or its driver being gone, and the words
/// that said so.
///
/// `driver` is where the driver answers, and `ended` whether its process is
/// gone. A request that could not be sent is a death only when it was for the
/// driver, or the driver has ended: a test also makes requests of its own, and
/// one its application refuses is that test's failure.
pub(crate) fn browser_death(
    error: &anyhow::Error,
    driver: SocketAddr,
    ended: bool,
) -> Option<&'static str> {
    let driver = format!("http://{driver}/");

    error.chain().find_map(|error| {
        match error
            .downcast_ref::<WebDriverError>()
            .map(WebDriverError::as_inner)
        {
            Some(WebDriverErrorInner::InvalidSessionId(..)) => return Some("invalid session id"),
            Some(WebDriverErrorInner::FatalError(..)) => return Some("session terminated"),
            // What the page's own script threw, in the application's words.
            Some(WebDriverErrorInner::JavascriptError(..)) => return None,
            _ => {}
        }

        let said = error.to_string().to_lowercase();

        if said.contains(UNSENT) && (ended || said.contains(&driver)) {
            return Some(UNSENT);
        }

        SESSION_DEATH
            .iter()
            .copied()
            .find(|mark| said.contains(mark))
    })
}

/// What a dead browser reports: what said the session was gone and what the
/// driver had to say for itself, over the `error` that said it. Without the
/// first a session death reads as whatever the test was last waiting for,
/// which is how one dead browser becomes two wrong tests.
fn went_away(browser: &Browser, mark: &str, error: anyhow::Error) -> anyhow::Error {
    let name = browser.webdriver.engine().driver();
    let killed = killed(
        name,
        browser.webdriver.killed_by(),
        browser.oom_kills,
        driver::oom_kills(),
    );

    gone_report(name, mark, &killed, &driver_said(browser), error)
}

/// The wording of [`went_away`], which keeps `error` as its cause.
pub(crate) fn gone_report(
    name: &str,
    mark: &str,
    killed: &str,
    said: &str,
    error: anyhow::Error,
) -> anyhow::Error {
    error.context(format!(
        "the browser went away ({mark}){killed}; {name} last said: {said}"
    ))
}

/// Why a browser went away, where something says it was killed: its driver
/// ending by `signal`, or the kernel's OOM killer having killed in the run's
/// cgroup between `before` and `after`. Empty when nothing says so.
pub(crate) fn killed(
    name: &str,
    signal: Option<i32>,
    before: Option<u64>,
    after: Option<u64>,
) -> String {
    #[cfg(unix)]
    const MEMORY_SIGNALS: [i32; 2] = [libc::SIGKILL, libc::SIGABRT];
    #[cfg(not(unix))]
    const MEMORY_SIGNALS: [i32; 2] = [9, 6];

    let oom = match (before, after) {
        (Some(before), Some(after)) if after > before => Some(after - before),
        _ => None,
    };

    match (signal, oom) {
        (_, Some(kills)) => {
            let processes = if kills == 1 { "process" } else { "processes" };
            format!(
                ": browser process killed (signal {}), likely out of memory; the kernel's \
                 OOM killer killed {kills} {processes} in this run's cgroup while it was open",
                signal.unwrap_or(9)
            )
        }
        (Some(signal), None) if MEMORY_SIGNALS.contains(&signal) => {
            format!(": {name} process killed (signal {signal}), likely out of memory")
        }
        (Some(signal), None) => format!(": {name} process killed (signal {signal})"),
        (None, None) => String::new(),
    }
}

/// The tail of what the driver said, stderr first, for the one line the report
/// has room for.
fn driver_said(browser: &Browser) -> String {
    let said = browser.webdriver.diagnostics();

    said.lines()
        .rev()
        .take(3)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join(" | ")
}

/// What [`run_one`] hands back to its worker: the test's result, the fixture
/// kept for the next test when it passed, and any non-fatal warnings raised
/// while recycling or quitting the preceding fixture.
pub(crate) struct RunOutcome<F> {
    pub(crate) result: Result<()>,
    pub(crate) fixture: Option<F>,
    pub(crate) warnings: Vec<anyhow::Error>,
    /// How long the test took, its fixture's start included, and neither its
    /// own cleanup nor that of the test before it.
    pub(crate) took: Duration,
}

/// Start (or recycle) the fixture for one test, run it, and either keep the
/// fixture on pass or take it down on failure.
pub(crate) async fn run_one<F: Fixture>(
    browser: &mut Browser,
    kept: Option<F>,
    start: crate::harness::Start<F>,
    setup: F::Setup,
    limit: Option<Duration>,
) -> RunOutcome<F> {
    let mut warnings = Vec::new();
    let mut recycled_fixture = None;
    let mut began = time::Instant::now();

    if let Some(mut prev) = kept {
        let recycled = phase(Phase::FixtureRecycle, async {
            let kept = browser.keep_page().await;
            began = time::Instant::now();
            let kept = kept?;
            let recycled = kept && prev.recycle(&mut browser.driver, &setup).await?;
            Ok((kept, recycled))
        })
        .await;
        warnings.append(&mut browser.warnings);

        match recycled {
            Ok((_, true)) => {
                recycled_fixture = Some(prev);
            }
            Ok((kept, false)) => {
                if kept {
                    browser.clear_stage().await;
                }

                if let Err(error) = phase(Phase::FixtureQuit, prev.quit()).await {
                    warnings.push(error.context("quitting the previous fixture"));
                }

                began = time::Instant::now();
            }
            Err(error) => {
                if let Some(mark) = browser.death(&error) {
                    let took = began.elapsed();
                    let fixture_result = phase(Phase::FixtureQuit, prev.quit()).await;
                    let mut error = went_away(browser, mark, error);

                    if let Err(quit) = fixture_result {
                        error = error.context(format!("the fixture also failed to quit: {quit:#}"));
                    }

                    return RunOutcome {
                        result: Err(error),
                        fixture: None,
                        warnings,
                        took,
                    };
                }

                browser.loads_afresh(&["a fixture that was not recycled"]);
                warnings.push(error.context("recycling the previous fixture"));

                if let Err(error) = phase(Phase::FixtureQuit, prev.quit()).await {
                    warnings.push(error.context("quitting the previous fixture"));
                }

                began = time::Instant::now();
            }
        }
    }

    let (mut fixture, recycled) = match recycled_fixture {
        Some(fixture) => (fixture, true),
        None => match phase(Phase::FixtureStart, F::start(setup)).await {
            Ok(fixture) => (fixture, false),
            Err(error) => {
                return RunOutcome {
                    result: Err(error),
                    fixture: None,
                    warnings,
                    took: began.elapsed(),
                };
            }
        },
    };

    let prepared = if recycled {
        browser.reset_recycled().await.map(|()| true)
    } else {
        browser.reset(&mut fixture).await
    };
    warnings.append(&mut browser.warnings);

    let result = match prepared {
        Ok(kept) => {
            phase(
                Phase::Body,
                drive_one(browser, &mut fixture, kept, start, limit),
            )
            .await
        }
        Err(error) => Err(error),
    };

    let took = began.elapsed();

    let Err(error) = result else {
        return RunOutcome {
            result: Ok(()),
            fixture: Some(fixture),
            warnings,
            took,
        };
    };

    // Ahead of the server going away, which pages may have words for as well.
    let mut errors = String::new();
    let _ = write_thrown(&mut errors, &browser.driver.errors_behind(&error).await);
    let fixture_result = phase(Phase::FixtureQuit, fixture.quit()).await;

    if let Some(mark) = browser.death(&error) {
        let error = match errors.is_empty() {
            true => error,
            false => error.context(errors.trim_end().to_owned()),
        };
        let mut error = went_away(browser, mark, error);

        if let Err(quit) = fixture_result {
            error = error.context(format!("the fixture also failed to quit: {quit:#}"));
        }

        return RunOutcome {
            result: Err(error),
            fixture: None,
            warnings,
            took,
        };
    }

    let _ = write_chain(&mut errors, "Test error", &error);

    if let Err(quit_error) = fixture_result {
        let _ = write_chain(&mut errors, "Fixture error", &quit_error);
    }

    RunOutcome {
        result: Err(anyhow!("{errors}")),
        fixture: None,
        warnings,
        took,
    }
}

/// The errors of a test's pages, ahead of the failure they may be behind.
fn write_thrown(errors: &mut String, thrown: &[Entry]) -> std::fmt::Result {
    if thrown.is_empty() {
        return Ok(());
    }

    writeln!(errors, "The page threw or wrote as errors:")?;

    for entry in thrown {
        for line in entry.to_string().lines().filter(|line| !line.is_empty()) {
            writeln!(errors, "  {line}")?;
        }
    }

    Ok(())
}

/// One failure of a test's report: `label` and what the error says, then every
/// cause under it, one to a line.
fn write_chain(errors: &mut String, label: &str, error: &anyhow::Error) -> std::fmt::Result {
    writeln!(errors, "{label}: {error}")?;

    for cause in error.chain().skip(1) {
        writeln!(errors, "  Caused by: {cause}")?;
    }

    Ok(())
}

/// **The test itself, against `--timeout` and with the driver's output being
/// read the whole time.**
///
/// The cap is here rather than around the whole run so that a test which
/// overruns is still followed by the fixture being taken down: a run that
/// dropped the fixture where it stood would leave its application serving for
/// the rest of the suite. What the report says is the same either way, and names
/// what the test was last waiting for, which is the only thing on hand to say
/// where it stopped.
async fn drive_one<F: Fixture>(
    browser: &mut Browser,
    fixture: &mut F,
    kept: bool,
    start: crate::harness::Start<F>,
    limit: Option<Duration>,
) -> Result<()> {
    let mut timeout = pin!(async move {
        match limit {
            Some(limit) => time::sleep(limit).await,
            None => std::future::pending::<()>().await,
        }
    });

    let Browser {
        webdriver, driver, ..
    } = browser;

    let waiting = driver.waiting.clone();

    let outcome = {
        let task = AssertUnwindSafe(start(driver, fixture)).catch_unwind();
        let mut task = pin!(task);

        loop {
            tokio::select! {
                _ = timeout.as_mut() => {
                    break Err(overran(limit, &waiting));
                }
                result = task.as_mut() => {
                    break Ok(result);
                }
                result = webdriver.io() => {
                    if !result? {
                        break Err("the WebDriver server's output ended".to_string());
                    }
                }
            }
        }
    };

    match outcome {
        // A page that was kept may still be watched for a test before this one.
        Ok(Ok(Ok(()))) if kept && !driver.watching.load(Ordering::Relaxed) => Ok(()),
        Ok(Ok(Ok(()))) => driver.ensure_no_errors().await,
        Ok(Ok(result)) => result,
        Ok(Err(panicked)) => bail!("the test panicked: {}", panic_message(&panicked)),
        Err(error) => bail!(error),
    }
}

/// **What a test that ran out of time is reported as.** The runner and the run
/// itself both have a way of giving up on a test, and both say it this way.
pub(crate) fn overran(limit: Option<Duration>, waiting: &Waiting) -> String {
    let seconds = limit.map_or(0, |limit| limit.as_secs());

    format!(
        "the test was still running after {seconds}s, which is --timeout{}",
        waiting.clause()
    )
}

/// What a caught panic said, for the one line the report has room for.
fn panic_message(payload: &Box<dyn std::any::Any + Send>) -> &str {
    if let Some(message) = payload.downcast_ref::<&'static str>() {
        return message;
    }

    if let Some(message) = payload.downcast_ref::<String>() {
        return message;
    }

    "a payload that is neither a string nor a &str"
}

#[cfg(test)]
mod browser_tests {
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};

    use anyhow::{Context, Result, ensure};
    use thirtyfour::error::WebDriverErrorInner;
    use thirtyfour::{By, Key};

    use super::{Browser, empty_dir, gone, remove, run_one, write_chain};
    use crate::direct::{Press, Target};
    use crate::{Engine, Fixture, TestDriver};

    /// The page at an address, kept for the next test.
    struct Page(&'static str);

    impl Fixture for Page {
        type Setup = &'static str;

        async fn start(url: &'static str) -> Result<Self> {
            Ok(Self(url))
        }

        fn url(&self) -> String {
            self.0.to_owned()
        }

        async fn recycle(&mut self, _: &mut TestDriver, _: &&'static str) -> Result<bool> {
            Ok(true)
        }

        async fn quit(self) -> Result<()> {
            Ok(())
        }
    }

    /// A page with something to press, noting what is let go of in it and what
    /// was held when the pointer last moved.
    const INPUT: &str = "data:text/html,<p id='pad'>pad</p>\
        <iframe id='child' srcdoc='<p>inside</p>'></iframe>\
        <script>\
        window.heard = [];\
        for (const kind of ['pointerup', 'keyup'])\
            document.addEventListener(kind, () => heard.push(kind));\
        document.addEventListener('pointermove', e => { window.moved = [e.buttons, e.altKey]; });\
        </script>";

    async fn eval(driver: &TestDriver, script: &str) -> Result<serde_json::Value> {
        let value = driver.inner.execute(script, Vec::new()).await?;
        Ok(value.json().clone())
    }

    /// Leave a button and a key held, and a second window open.
    async fn leave_input_and_window(driver: &TestDriver) -> Result<()> {
        driver.find_one_by("#pad").await?.drag_by(20, 0).await?;
        driver.hold_key(Key::Alt.into()).await?;
        eval(driver, "window.open('about:blank');").await?;
        let windows = driver.inner.windows().await?.len();
        ensure!(windows == 2, "{windows} windows open");
        Ok(())
    }

    /// Nothing [`leave_input_and_window`] left is here.
    async fn ensure_nothing_left(driver: &TestDriver) -> Result<()> {
        let windows = driver.inner.windows().await?.len();
        ensure!(windows == 1, "{windows} windows open");

        driver.find_one_by("#pad").await?.hover().await?;
        let moved = eval(driver, "return window.moved;").await?;
        ensure!(
            moved == serde_json::json!([0, false]),
            "the pointer moved with buttons and alt {moved}"
        );
        Ok(())
    }

    async fn throw(driver: &TestDriver, message: &str) -> Result<()> {
        let script = format!(
            "const script = document.createElement('script'); \
             script.textContent = \"throw new Error('{message}')\"; \
             document.body.appendChild(script);"
        );
        eval(driver, &script).await?;
        Ok(())
    }

    /// A browser of the kind `E2E_BROWSER` names, or a detected one.
    async fn open() -> Result<Browser> {
        crate::harness::settle_engine()?;
        Browser::open().await
    }

    /// The same, as a staged suite has it.
    async fn open_staged() -> Result<Browser> {
        crate::harness::settle_engine()?;
        Browser::open_as(true).await
    }

    async fn close(browser: Browser, result: Result<()>) -> Result<()> {
        match (result, browser.close().await) {
            (Ok(()), Ok(_)) => Ok(()),
            (Err(error), Ok(_)) | (Ok(()), Err(error)) => Err(error),
            (Err(error), Err(cleanup)) => Err(super::driver::with_cleanup(error, Err(cleanup))),
        }
    }

    /// Chrome keeps what is held for the whole session, so a fresh tab alone
    /// does not take it from the next test.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_reset_lets_go_of_input_and_closes_other_windows() -> Result<()> {
        let mut browser = open().await?;

        let result = async {
            browser.reset(&mut Page(INPUT)).await?;
            leave_input_and_window(&browser.driver).await?;

            browser.reset(&mut Page(INPUT)).await?;
            let heard = eval(&browser.driver, "return window.heard;").await?;
            ensure!(
                heard == serde_json::json!([]),
                "the fresh page heard {heard}"
            );
            ensure_nothing_left(&browser.driver).await
        }
        .await;

        close(browser, result).await
    }

    /// A page asking something when the drag held over it is let go of does not
    /// fail the test after.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_dialog_raised_by_letting_go_is_dismissed() -> Result<()> {
        crate::harness::settle_engine()?;

        for staged in [false, true] {
            let mut browser = Browser::open_as(staged).await?;

            let result = async {
                browser.reset(&mut Page(INPUT)).await?;
                eval(
                    &browser.driver,
                    "for (const kind of ['pointerup', 'keyup']) \
                         document.addEventListener(kind, () => confirm(kind));",
                )
                .await?;
                leave_input_and_window(&browser.driver).await?;

                browser.reset(&mut Page(INPUT)).await?;
                ensure_nothing_left(&browser.driver).await
            }
            .await;

            close(browser, result).await?;
        }

        Ok(())
    }

    /// A popup that closes itself when the input held in it is let go of is
    /// closed as wanted, along with the windows after it.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_popup_closing_itself_when_let_go_of_does_not_fail_the_reset() -> Result<()> {
        let mut browser = open().await?;

        let result = async {
            browser.reset(&mut Page(INPUT)).await?;
            leave_input_and_window(&browser.driver).await?;

            let driver = &browser.driver.inner;
            let first = driver.window().await?;
            let popup = driver
                .windows()
                .await?
                .into_iter()
                .find(|window| *window != first)
                .context("the popup")?;
            driver.new_tab().await?;
            driver.switch_to_window(popup).await?;
            eval(
                &browser.driver,
                "for (const kind of ['pointerup', 'keyup']) \
                     window.addEventListener(kind, () => window.close());",
            )
            .await?;
            browser.driver.hold_key(Key::Shift.into()).await?;

            browser.reset(&mut Page(INPUT)).await?;
            ensure_nothing_left(&browser.driver).await
        }
        .await;

        close(browser, result).await
    }

    /// A page with a corner to press and a box to drag, noting its sizes, its
    /// media query and where the pointer went.
    const SIZED: &str = "data:text/html,<style>\
        body { margin: 0; }\
        button { position: fixed; right: 0; bottom: 0; width: 60px; height: 40px; }\
        div { position: absolute; left: 300px; top: 700px; width: 40px; height: 40px; }\
        </style><button id='corner'></button><div id='box'></div><script>\
        window.heard = [];\
        addEventListener('resize', () => heard.push(innerWidth));\
        matchMedia('(max-width: 499px)').addEventListener('change', e => heard.push(e.matches));\
        for (const kind of ['click', 'pointerdown', 'pointerup'])\
            document.addEventListener(kind, e => { window[kind] = [e.target.id, e.clientX, e.clientY]; });\
        </script>";

    /// What `SIZED` heard since this was last asked, and its size.
    async fn heard_and_size(driver: &TestDriver) -> Result<serde_json::Value> {
        let script = "const page = window.wrappedJSObject ?? window; \
             return [page.heard.splice(0), window.innerWidth, window.innerHeight];";
        eval(driver, script).await
    }

    /// The page is sized where it is, and what is done to it lands where it
    /// should.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_page_is_sized_without_a_frame() -> Result<()> {
        let mut browser = open_staged().await?;

        let result = async {
            browser.reset(&mut Page(SIZED)).await?;
            let driver = &browser.driver;
            let ordinary = heard_and_size(driver).await?;
            let last = |kind: &str| format!("return (window.wrappedJSObject ?? window)['{kind}'];");

            // Chrome tells the page only some time after it has answered.
            for _ in 0..10 {
                driver.in_frame(390, 844).await?;
                let phone = heard_and_size(driver).await?;
                ensure!(
                    phone == serde_json::json!([[390, true], 390, 844]),
                    "{phone}"
                );

                driver.leave_frame().await?;
                let back = heard_and_size(driver).await?;
                let expected = serde_json::json!([[ordinary[1], false], ordinary[1], ordinary[2]]);
                ensure!(back == expected, "{back}, not {expected}");
            }

            ensure!(driver.leave_frame().await.is_err(), "left it twice");

            driver.in_frame(390, 844).await?;
            driver.press_nth("#corner", 0).await?;
            let click = eval(driver, &last("click")).await?;
            ensure!(click == serde_json::json!(["corner", 360, 824]), "{click}");

            driver.find_one_by("#box").await?.drag_by(-100, 50).await?;
            let down = eval(driver, &last("pointerdown")).await?;
            ensure!(down == serde_json::json!(["box", 320, 720]), "{down}");
            driver.release_all_input().await?;
            let up = eval(driver, &last("pointerup")).await?;
            ensure!(up == serde_json::json!(["", 220, 770]), "{up}");

            let ratio = eval(driver, "return window.devicePixelRatio;").await?;
            let ratio = ratio.as_f64().context("a ratio")?;
            let png = driver.screenshot_png().await?;
            let side = |at: usize| -> Result<f64> {
                let bytes = png.get(at..at + 4).context("a PNG")?;
                Ok(f64::from(u32::from_be_bytes(bytes.try_into()?)))
            };
            let shown = (side(16)?, side(20)?);
            ensure!(
                shown == (390.0 * ratio, 844.0 * ratio),
                "it shows {shown:?}"
            );

            // The window is sized behind the page, and shows once it is left.
            driver.set_window_size(1200, 900).await?;
            let phone = heard_and_size(driver).await?;
            ensure!(phone[1] == 390 && phone[2] == 844, "{phone}");
            driver.leave_frame().await?;
            let back = heard_and_size(driver).await?;
            ensure!(back[1] == 1200, "{back}");
            Ok(())
        }
        .await;

        close(browser, result).await
    }

    /// Whether the page is kept for the next test or the one before failed.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn the_next_test_starts_at_the_ordinary_size() -> Result<()> {
        let mut browser = open_staged().await?;

        let result = async {
            let mut fixture = None;

            for fails in [false, true, true] {
                let start: crate::harness::Start<Page> = match fails {
                    false => |driver, _| {
                        Box::pin(async move {
                            let size = heard_and_size(driver).await?;
                            ensure!(size[1] == 1600, "it starts at {size}");
                            driver.in_frame(390, 844).await
                        })
                    },
                    true => |driver, _| {
                        Box::pin(async move {
                            let size = heard_and_size(driver).await?;
                            ensure!(size[1] == 1600, "it starts at {size}");
                            driver.in_frame(390, 844).await?;
                            anyhow::bail!("failed as meant")
                        })
                    },
                };

                let ran = run_one::<Page>(&mut browser, fixture.take(), start, SIZED, None).await;
                ensure!(ran.warnings.is_empty(), "{:?}", ran.warnings);

                match ran.result {
                    Ok(()) => ensure!(!fails, "it did not fail"),
                    Err(error) => {
                        let said = format!("{error:#}");
                        ensure!(fails && said.contains("failed as meant"), "{said}");
                    }
                }

                fixture = ran.fixture;
            }

            Ok(())
        }
        .await;

        close(browser, result).await
    }

    /// A page noting what it is told, with buttons whose dialogs open from a
    /// timer, as they would otherwise hold up the click.
    const ASKING: &str = "data:text/html,<p id='pad'>pad</p><p id='told'></p>\
        <button id='ask' onclick='setTimeout(ask)'></button>\
        <button id='twice' onclick='setTimeout(() => { ask(); ask(); })'></button>\
        <button id='late' onclick='setTimeout(ask, 80)'></button>\
        <script>\
        function ask() { told.textContent += confirm('Really?') + ' '; }\
        </script>";

    /// Press what opens a dialog, and wait for it.
    async fn ask(driver: &TestDriver, button: &str) -> Result<()> {
        driver.press_nth(button, 0).await?;
        asked(driver).await
    }

    async fn asked(driver: &TestDriver) -> Result<()> {
        driver
            .wait_until("a dialog", async || {
                match driver.inner.get_alert_text().await {
                    Ok(text) => Ok(text == "Really?"),
                    Err(error)
                        if matches!(error.as_inner(), WebDriverErrorInner::NoSuchAlert(..)) =>
                    {
                        Ok(false)
                    }
                    Err(error) => Err(error.into()),
                }
            })
            .await
    }

    /// A staged suite's browser leaves a dialog for the test to answer, and one
    /// nobody expected fails the test in the words it had.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_dialog_is_the_tests_to_answer() -> Result<()> {
        let mut browser = open_staged().await?;

        let result = async {
            browser.reset(&mut Page(ASKING)).await?;
            let driver = &browser.driver;
            ensure!(driver.viewport.is_some(), "pages are not sized over BiDi");

            ask(driver, "#ask").await?;
            driver.inner.accept_alert().await?;
            driver.wait_text("#told", "true").await?;

            ask(driver, "#ask").await?;

            for _ in 0..2 {
                let Err(error) = driver.wait_text("#told", "true").await else {
                    anyhow::bail!("the dialog did not fail the test");
                };
                let said = format!("{error:#}");
                ensure!(said.contains("Really?"), "{said}");
            }

            driver.inner.dismiss_alert().await?;
            driver.wait_text("#told", "true false").await?;

            // One that opens only once the wait for it is under way.
            ask(driver, "#late").await?;
            driver.inner.accept_alert().await?;
            driver.wait_text("#told", "true false true").await
        }
        .await;

        close(browser, result).await
    }

    /// Serve `page` at every address of a port of its own, at `/slow` only after
    /// a while.
    async fn serve(page: &'static str) -> Result<(String, tokio::task::JoinHandle<()>)> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/", listener.local_addr()?);

        let server = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = [0; 8192];
                _ = stream.read(&mut request).await;
                if request.starts_with(b"GET /slow ") {
                    tokio::time::sleep(tokio::time::Duration::from_millis(200)).await;
                }
                let answer = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: {}\r\n\
                     connection: close\r\n\r\n{page}",
                    page.len()
                );
                _ = stream.write_all(answer.as_bytes()).await;
            }
        });

        Ok((url, server))
    }

    /// Run `test` on `page` in the browser of a staged suite.
    async fn on_served(
        page: &'static str,
        test: impl AsyncFnOnce(&TestDriver) -> Result<()>,
    ) -> Result<()> {
        let (url, server) = serve(page).await?;
        let mut browser = open_staged().await?;

        let result = async {
            browser.reset(&mut Page("data:text/html,")).await?;
            let driver = &browser.driver;
            driver.inner.goto(&url).await?;
            let chrome = browser.webdriver.engine() == Engine::Chrome;
            ensure!(driver.direct.is_some() == chrome, "it presses another way");
            test(driver).await
        }
        .await;

        server.abort();
        close(browser, result).await
    }

    const PRESSED: &str = r#"<!doctype html>
        <button id="one">one</button> <input id="field"> <input id="box" type="checkbox">
        <select id="pick"><option>1</option><option id="second">2</option></select>
        <script>
        window.heard = [];
        for (const kind of ["click", "dblclick"]) {
            one.addEventListener(kind, e => heard.push([kind, e.detail, e.isTrusted, e.ctrlKey]));
        }
        </script>"#;

    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_press_is_what_a_user_does() -> Result<()> {
        on_served(PRESSED, async |driver| {
            driver.press_nth("#one", 0).await?;
            driver.find_one_by("#one").await?.click().await?;
            let heard = eval(driver, "return heard.splice(0);").await?;
            let click = serde_json::json!(["click", 1, true, false]);
            ensure!(heard == serde_json::json!([click, click]), "{heard}");
            ensure!(eval(driver, "return one.matches(':hover');").await? == true);

            driver.press_nth(By::XPath("//input"), 0).await?;
            let field = driver.find_one_by("#field").await?;
            ensure!(driver.focused_attr("id").await?.as_deref() == Some("field"));
            field.send_keys("ab").await?;
            driver.press_key(Key::Backspace).await?;
            ensure!(field.value().await? == "a");

            driver.press_nth("#box", 0).await?;
            ensure!(eval(driver, "return box.checked;").await? == true);
            driver.press_nth("#second", 0).await?;
            ensure!(eval(driver, "return pick.value;").await? == "2");

            // Firefox's driver keeps what is held from its clicks.
            if driver.direct.is_some() {
                driver.hold_key(Key::Control.into()).await?;
                driver.press_nth("#one", 0).await?;
                driver.release_key(Key::Control.into()).await?;
                let heard = eval(driver, "return heard.splice(0);").await?;
                ensure!(
                    heard == serde_json::json!([["click", 1, true, true]]),
                    "{heard}"
                );
            }

            Ok(())
        })
        .await
    }

    const UNUSUAL: &str = r#"<!doctype html>
        <style>
        #under, #over { position: fixed; left: 0; top: 0; width: 80px; height: 30px; }
        #slides, #swings { position: fixed; left: 200px; top: 0; width: 80px; height: 24px; }
        #swings { left: 400px; animation: swing 1s infinite linear; }
        @keyframes swing { from { top: 0; } to { top: 700px; } }
        </style>
        <button id="under">under</button><div id="over"></div>
        <p style="margin-top: 60px"><button id="plain">plain</button> <button id="off" disabled>off</button>
        <button id="hidden" style="visibility: hidden">hidden</button> <input id="files" type="file">
        <select id="pick"><option id="first">1</option></select></p>
        <button id="slides">slides</button><button id="swings">swings</button>
        <iframe id="child" srcdoc="<button id='inside'>inside</button>"></iframe>
        <div style="height: 3000px"></div><button id="far">far</button>
        <script>
        window.pressed = [];
        addEventListener("click", e => pressed.push(e.target.id));
        </script>"#;

    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn only_an_ordinary_press_is_made_without_the_driver() -> Result<()> {
        on_served(UNUSUAL, async |driver| {
            let Some(direct) = &driver.direct else {
                return Ok(());
            };

            let page = driver.inner.handle();
            let press = async |by: &str| direct.press(page, Target::Nth(By::Css(by), 0)).await;

            for (by, expected) in [
                ("#plain", Press::Pressed),
                ("#far", Press::Pressed),
                ("#missing", Press::Missing),
                ("#under", Press::NotHere),
                ("#off", Press::NotHere),
                ("#hidden", Press::NotHere),
                ("#files", Press::NotHere),
                ("#pick", Press::NotHere),
                ("#first", Press::NotHere),
                ("#swings", Press::NotHere),
                ("no[[selector", Press::NotHere),
            ] {
                let came = press(by).await?;
                ensure!(came == expected, "{by}: {came:?}");
            }

            driver.hold_key('a').await?;
            ensure!(press("#plain").await? == Press::NotHere, "with a key held");
            driver.release_key('a').await?;
            ensure!(press("#plain").await? == Press::Pressed);

            let pressed = eval(driver, "return pressed;").await?;
            ensure!(
                pressed == serde_json::json!(["plain", "far", "plain"]),
                "{pressed}"
            );

            driver.inner.enter_frame(0).await?;
            ensure!(press("#inside").await? == Press::NotHere, "in a frame");
            driver.press_nth("#inside", 0).await?;
            driver.inner.enter_default_frame().await?;
            ensure!(press("#plain").await? == Press::Pressed, "out of it");

            let gone = driver.find_one_by("#far").await?;
            eval(driver, "far.remove();").await?;
            let Err(error) = gone.click().await else {
                anyhow::bail!("an element that is gone was pressed");
            };
            ensure!(crate::finding::is_stale(&error), "{error:#}");
            Ok(())
        })
        .await
    }

    /// Pressing where it was would miss it.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn what_slides_is_pressed_once_it_rests() -> Result<()> {
        on_served(UNUSUAL, async |driver| {
            if driver.direct.is_none() {
                return Ok(());
            }

            for time in 0..13 {
                // No frames are drawn there, and it slides all the same.
                if time == 10 {
                    driver.inner.minimize_window().await?;
                    ensure!(eval(driver, "return document.hidden;").await? == true);
                }

                eval(
                    driver,
                    "slides.animate([{ transform: 'translateY(700px)' }, { transform: 'none' }], \
                     { duration: 120, easing: 'ease-out' });",
                )
                .await?;
                driver.press_nth("#slides", 0).await?;
                let pressed = eval(driver, "return pressed.splice(0);").await?;
                ensure!(pressed == serde_json::json!(["slides"]), "{pressed}");
            }

            Ok(())
        })
        .await
    }

    const ANIMATED: &str = r#"<!doctype html>
        <style>
        .box {
            width: 200px; height: 60px; overflow: auto;
            animation: contain linear, contain linear; animation-timeline: scroll(self x), scroll(self y);
        }
        #driven { animation: shift linear; animation-timeline: scroll(nearest); }
        #pulse, #beats { display: inline-block; animation: pulse 1s infinite; }
        #filled { animation: shift 1ms forwards; }
        #paused { animation: shift 1s infinite paused; }
        #instant { animation: shift 0s both; }
        #late { animation: shift 1s 1000s both; }
        #revealed { animation: reveal linear both; animation-timeline: view(); animation-range: entry; }
        @keyframes contain { from, to { overscroll-behavior: contain; } }
        @keyframes shift { to { transform: translateY(3px); } }
        @keyframes pulse { to { transform: scale(1.3); } }
        @keyframes reveal { from { transform: translateY(150px); } }
        </style>
        <div class="box"><button id="fits">fits</button></div>
        <div class="box"><button id="overflows">overflows</button><div style="height: 900px"></div></div>
        <div class="box"><button id="driven">driven</button></div>
        <button id="around">around <i id="pulse">o</i></button>
        <button id="beats">beats</button> <button id="filled">filled</button> <button id="paused">paused</button>
        <button id="instant">instant</button> <button id="late">late</button>
        <button id="pending">pending</button> <button id="timeless">timeless</button>
        <div style="height: 2000px"></div><button id="revealed">revealed</button><div style="height: 900px"></div>
        <script>
        window.pressed = [];
        addEventListener("click", e => pressed.push(e.target.closest("button")?.id));
        const shift = [{ transform: "none" }, { transform: "translateY(300px)" }];
        const restarted = pending.animate(shift, 9000);
        const restart = () => { restarted.cancel(); restarted.play(); requestAnimationFrame(restart); };
        restart();
        new Animation(new KeyframeEffect(timeless, shift, 9000), null).play();
        </script>"#;

    /// An animation may say that it is running and move nothing, for ever.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn what_does_not_move_is_pressed_at_once() -> Result<()> {
        use tokio::time::{Duration, Instant};

        on_served(ANIMATED, async |driver| {
            let Some(direct) = &driver.direct else {
                return Ok(());
            };

            let page = driver.inner.handle();

            for id in [
                "fits",
                "overflows",
                "driven",
                "around",
                "beats",
                "filled",
                "paused",
                "instant",
                "late",
                "pending",
                "timeless",
                "revealed",
            ] {
                let by = format!("#{id}");
                let mut fastest = Duration::MAX;

                for _ in 0..3 {
                    eval(driver, "scrollTo(0, 0);").await?;
                    let began = Instant::now();
                    let came = direct.press(page, Target::Nth(By::Css(&*by), 0)).await?;
                    fastest = fastest.min(began.elapsed());
                    ensure!(came == Press::Pressed, "{id}: {came:?}");
                }

                let pressed = eval(driver, "return pressed.splice(0);").await?;
                ensure!(
                    pressed == serde_json::json!([id, id, id]),
                    "{id}: {pressed}"
                );
                ensure!(fastest < Duration::from_millis(100), "{id}: {fastest:?}");
            }

            Ok(())
        })
        .await
    }

    /// The browser says nothing of a press until the dialog it opened closes.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_press_that_opens_a_dialog_is_done() -> Result<()> {
        const PAGE: &str = r#"<!doctype html><button id="ask">ask</button><p id="told"></p>
            <script>
            const really = () => { told.textContent += confirm("Really?") + " "; };
            ask.onclick = really;
            onkeydown = really;
            </script>"#;

        on_served(PAGE, async |driver| {
            if driver.direct.is_none() {
                return Ok(());
            }

            driver.press_nth("#ask", 0).await?;
            ensure!(driver.inner.get_alert_text().await? == "Really?");
            driver.inner.accept_alert().await?;
            driver.wait_text("#told", "true").await?;

            driver.press_key(Key::Escape).await?;
            driver.inner.dismiss_alert().await?;
            driver.wait_text("#told", "true false").await?;

            driver.press_nth("#ask", 0).await?;
            driver.inner.accept_alert().await?;
            driver.wait_text("#told", "true false true").await
        })
        .await
    }

    /// What follows a press that leaves the page is done to the next one.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_press_that_leaves_the_page_is_followed() -> Result<()> {
        const PAGE: &str = r#"<!doctype html><a id="link" href="/next">next</a>
            <button id="script" onclick="location = '/next'">next</button>
            <button id="add" onclick="told.textContent += 'x'">add</button><p id="told"></p>"#;

        on_served(PAGE, async |driver| {
            if driver.direct.is_none() {
                return Ok(());
            }

            for by in ["#link", "#script", "#link", "#script"] {
                eval(driver, "window.old = true;").await?;
                driver.press_nth(by, 0).await?;
                driver.press_nth("#add", 0).await?;
                let seen = eval(driver, "return [window.old === true, told.textContent];").await?;
                ensure!(seen == serde_json::json!([false, "x"]), "{by}: {seen}");
            }

            Ok(())
        })
        .await
    }

    /// A key reaches the page a press opened, however long that takes to come.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_key_after_a_press_that_leaves_the_page_is_heard_on_the_next() -> Result<()> {
        const PAGE: &str = r#"<!doctype html><a id="link" href="/slow">next</a>
            <button id="script" onclick="location = '/slow'">next</button><p id="told"></p>
            <script>onkeydown = e => { told.textContent += e.key; };</script>"#;

        on_served(PAGE, async |driver| {
            // Firefox's driver now and then answers before the next page is there.
            if driver.direct.is_none() {
                return Ok(());
            }

            for by in ["#link", "#script", "#link", "#script"] {
                eval(driver, "window.old = true;").await?;
                driver.press_nth(by, 0).await?;
                driver.press_key(Key::Home).await?;
                let seen = eval(driver, "return [window.old === true, told.textContent];").await?;
                ensure!(seen == serde_json::json!([false, "Home"]), "{by}: {seen}");
            }

            Ok(())
        })
        .await
    }

    /// The page does not hear it later either, once the dialog is closed.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_key_while_a_dialog_is_open_fails() -> Result<()> {
        const PAGE: &str = r#"<!doctype html><button id="ask">ask</button>
            <script>
            window.heard = [];
            ask.onclick = () => { heard.push(confirm("Really?")); };
            onkeydown = e => { heard.push(e.key); };
            </script>"#;

        on_served(PAGE, async |driver| {
            driver.press_nth("#ask", 0).await?;
            let Err(error) = driver.press_key(Key::Home).await else {
                anyhow::bail!("a key was pressed with a dialog open");
            };
            ensure!(format!("{error:#}").contains("Really?"), "{error:#}");
            driver.inner.accept_alert().await?;

            driver.press_key(Key::End).await?;
            let heard = eval(driver, "return heard;").await?;
            ensure!(heard == serde_json::json!([true, "End"]), "{heard}");
            Ok(())
        })
        .await
    }

    /// The browser may have no window left to say that the press is done in.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_press_that_closes_its_window_is_made_once() -> Result<()> {
        const PAGE: &str = r#"<!doctype html><button id="down">down</button>
            <button id="click">click</button>
            <script>
            const leave = () => { opener.closed_by += 1; close(); };
            down.onpointerdown = leave;
            click.onclick = leave;
            </script>"#;

        on_served(PAGE, async |driver| {
            let first = driver.inner.window().await?;

            for by in ["#down", "#click", "#down", "#click"] {
                eval(driver, "window.closed_by = 0; window.open('/');").await?;
                let windows = driver.inner.windows().await?;
                let popup = windows.into_iter().find(|window| *window != first);
                let popup = popup.context("no window was opened")?;
                driver.inner.switch_to_window(popup).await?;
                driver.press_nth(by, 0).await?;

                driver.inner.switch_to_window(first.clone()).await?;
                let windows = driver.inner.windows().await?.len();
                let pressed = eval(driver, "return closed_by;").await?;
                ensure!(
                    windows == 1 && pressed == 1,
                    "{by}: {windows} windows, pressed {pressed} times"
                );
            }

            Ok(())
        })
        .await
    }

    /// Whether the test passed or failed, and in whichever window it was left.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_dialog_left_open_does_not_fail_the_next_test() -> Result<()> {
        let mut browser = open_staged().await?;

        let result = async {
            // The first page is not a kept one, which a test only passes on
            // with no dialog open.
            let first = run_one::<Page>(
                &mut browser,
                None,
                |_, _| Box::pin(async move { Ok(()) }),
                ASKING,
                None,
            )
            .await;
            first.result?;
            let mut fixture = first.fixture;

            let left: [(&str, crate::harness::Start<Page>); 5] = [
                ("one", |driver, _| {
                    Box::pin(async move { ask(driver, "#ask").await })
                }),
                ("two in a row", |driver, _| {
                    Box::pin(async move {
                        driver.wait_text("#told", "false").await?;
                        ask(driver, "#twice").await
                    })
                }),
                ("one behind another window", |driver, _| {
                    Box::pin(async move {
                        driver.wait_text("#told", "false false false").await?;
                        let page = driver.inner.window().await?;
                        let other = driver.inner.new_tab().await?;
                        ask(driver, "#ask").await?;
                        driver.inner.switch_to_window(other).await?;
                        ensure!(driver.inner.window().await? != page);
                        Ok(())
                    })
                }),
                ("one in another window", |driver, fixture| {
                    Box::pin(async move {
                        let page = driver.inner.window().await?;
                        let other = driver.inner.new_tab().await?;
                        driver.inner.switch_to_window(other).await?;
                        driver.inner.goto(fixture.0).await?;
                        ask(driver, "#ask").await?;
                        driver.inner.switch_to_window(page).await?;
                        Ok(())
                    })
                }),
                ("one, failing", |driver, _| {
                    Box::pin(async move {
                        ask(driver, "#ask").await?;
                        anyhow::bail!("failed as meant")
                    })
                }),
            ];

            for (what, start) in left {
                let ran = run_one::<Page>(&mut browser, fixture.take(), start, ASKING, None).await;
                ensure!(ran.warnings.is_empty(), "{what}: {:?}", ran.warnings);

                if let Err(error) = ran.result {
                    let said = format!("{error:#}");
                    ensure!(
                        what == "one, failing" && said.contains("failed as meant"),
                        "{what}: {said}"
                    );
                }

                fixture = ran.fixture;
            }

            ensure!(fixture.is_none(), "the last one did not fail");

            let last = run_one::<Page>(
                &mut browser,
                None,
                |driver, _| {
                    Box::pin(async move {
                        let windows = driver.inner.windows().await?.len();
                        ensure!(windows == 1, "{windows} windows open");
                        driver.wait_text("#told", "").await
                    })
                },
                ASKING,
                None,
            )
            .await;
            last.result
        }
        .await;

        close(browser, result).await
    }

    /// A page that never stops asking is let go of with a warning, whether the
    /// test that left it passed or failed.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_page_opening_dialogs_without_end_is_abandoned() -> Result<()> {
        let mut browser = open_staged().await?;

        let result = async {
            // Its first test only passes with no dialog open; see above.
            let first = run_one::<Page>(
                &mut browser,
                None,
                |_, _| Box::pin(async move { Ok(()) }),
                ASKING,
                None,
            )
            .await;
            first.result?;

            let fast = run_one::<Page>(
                &mut browser,
                first.fixture,
                |driver, _| {
                    Box::pin(async move {
                        eval(
                            driver,
                            "setTimeout(() => setInterval(() => confirm('Really?'), 1), 50);",
                        )
                        .await?;
                        asked(driver).await
                    })
                },
                ASKING,
                None,
            )
            .await;
            fast.result?;

            let slower = run_one::<Page>(
                &mut browser,
                fast.fixture,
                |driver, _| {
                    Box::pin(async move {
                        eval(
                            driver,
                            "setTimeout(() => setInterval(() => confirm('Really?'), 20), 50);",
                        )
                        .await?;
                        asked(driver).await?;
                        anyhow::bail!("failed as meant")
                    })
                },
                ASKING,
                None,
            )
            .await;
            let error = slower.result.err().context("it did not fail")?;
            let said = format!("{error:#}");
            ensure!(said.contains("failed as meant"), "{said}");

            let last = run_one::<Page>(
                &mut browser,
                None,
                |driver, _| {
                    Box::pin(async move {
                        let windows = driver.inner.windows().await?.len();
                        ensure!(windows == 1, "{windows} windows open");
                        driver.wait_text("#pad", "pad").await
                    })
                },
                ASKING,
                None,
            )
            .await;
            last.result?;

            for warnings in [slower.warnings, last.warnings] {
                let [warning] = warnings.as_slice() else {
                    anyhow::bail!("not one warning: {warnings:?}");
                };
                let said = format!("{warning:#}");
                ensure!(
                    said.contains("goes on opening dialogs") && said.contains("Really?"),
                    "{said}"
                );
            }

            Ok(())
        }
        .await;

        close(browser, result).await
    }

    /// The kept page hears the input let go of, and the test after it starts
    /// with none held, in the only window.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_recycled_page_is_let_go_of_and_left_alone_in_the_browser() -> Result<()> {
        let mut browser = open().await?;

        let result = async {
            let first = run_one::<Page>(
                &mut browser,
                None,
                |driver, _| {
                    Box::pin(async move {
                        leave_input_and_window(driver).await?;
                        let frame = driver.find_one_by("#child").await?;
                        frame.inner.enter_frame().await?;
                        Ok(())
                    })
                },
                INPUT,
                None,
            )
            .await;
            first.result?;

            let second = run_one::<Page>(
                &mut browser,
                first.fixture,
                |driver, _| {
                    Box::pin(async move {
                        let heard = eval(driver, "return window.heard.sort();").await?;
                        ensure!(
                            heard == serde_json::json!(["keyup", "pointerup"]),
                            "the kept page heard {heard}"
                        );
                        ensure_nothing_left(driver).await
                    })
                },
                INPUT,
                None,
            )
            .await;
            ensure!(second.warnings.is_empty(), "{:?}", second.warnings);
            second.result
        }
        .await;

        close(browser, result).await
    }

    /// A test that closed its own tab left no page to recycle, whatever other
    /// window it left open.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_fixture_whose_tab_was_closed_is_not_recycled() -> Result<()> {
        let mut browser = open().await?;

        let result = async {
            let first = run_one::<Page>(
                &mut browser,
                None,
                |driver, _| {
                    Box::pin(async move {
                        let other = driver.inner.new_tab().await?;
                        driver.inner.close_window().await?;
                        driver.inner.switch_to_window(other).await?;
                        Ok(())
                    })
                },
                INPUT,
                None,
            )
            .await;
            first.result?;

            let second = run_one::<Page>(
                &mut browser,
                first.fixture,
                |driver, _| Box::pin(async move { ensure_nothing_left(driver).await }),
                INPUT,
                None,
            )
            .await;
            ensure!(second.warnings.is_empty(), "{:?}", second.warnings);
            second.result
        }
        .await;

        close(browser, result).await
    }

    /// The listeners of a test that watched outlive it on a recycled page. What
    /// they hear fails neither a test that does not watch, nor one that begins
    /// to only later.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_recycled_page_is_checked_only_for_a_test_that_watches() -> Result<()> {
        let mut browser = open().await?;

        let result = async {
            let watched = run_one::<Page>(
                &mut browser,
                None,
                |driver, _| Box::pin(async move { driver.watch_for_errors().await }),
                INPUT,
                None,
            )
            .await;
            watched.result?;

            let unwatched = run_one::<Page>(
                &mut browser,
                watched.fixture,
                |driver, _| Box::pin(async move { throw(driver, "unwatched").await }),
                INPUT,
                None,
            )
            .await;
            unwatched
                .result
                .context("a test that does not watch failed on a throw")?;

            let again = run_one::<Page>(
                &mut browser,
                unwatched.fixture,
                |driver, _| {
                    Box::pin(async move {
                        driver.watch_for_errors().await?;
                        let seen = driver.error_seen().await?;
                        ensure!(seen.is_none(), "watching began with {seen:?}");
                        throw(driver, "watched").await
                    })
                },
                INPUT,
                None,
            )
            .await;
            let error = again
                .result
                .err()
                .context("a throw did not fail the test watching for it")?;
            let error = format!("{error:#}");
            ensure!(
                error.contains("watched") && !error.contains("unwatched"),
                "{error}"
            );
            Ok(())
        }
        .await;

        close(browser, result).await
    }

    /// A test that begins to watch only in a second tab does not answer for
    /// what the recycled page threw in an earlier one, but does for what the
    /// page throws from then on.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_watch_begun_in_a_second_tab_forgets_what_the_first_threw_before() -> Result<()> {
        let mut browser = open().await?;

        let result = async {
            let watched = run_one::<Page>(
                &mut browser,
                None,
                |driver, _| Box::pin(async move { driver.watch_for_errors().await }),
                INPUT,
                None,
            )
            .await;
            watched.result?;

            let stale = run_one::<Page>(
                &mut browser,
                watched.fixture,
                |driver, _| Box::pin(async move { throw(driver, "stale").await }),
                INPUT,
                None,
            )
            .await;
            stale.result?;

            let second = run_one::<Page>(
                &mut browser,
                stale.fixture,
                |driver, _| {
                    Box::pin(async move {
                        let first = driver.inner.window().await?;

                        driver
                            .in_second_tab(async || {
                                driver.watch_for_errors().await?;

                                let tab = driver.inner.window().await?;
                                driver.inner.switch_to_window(first).await?;
                                let seen = driver.error_seen().await?;
                                ensure!(seen.is_none(), "the first page kept {seen:?}");
                                throw(driver, "own").await?;
                                driver.inner.switch_to_window(tab).await?;
                                Ok(())
                            })
                            .await
                            .context("in the second tab")
                    })
                },
                INPUT,
                None,
            )
            .await;
            let error = second
                .result
                .err()
                .context("a throw after the watch began did not fail the test")?;
            let error = format!("{error:#}");
            ensure!(
                error.contains("own")
                    && !error.contains("stale")
                    && !error.contains("in the second tab"),
                "{error}"
            );
            Ok(())
        }
        .await;

        close(browser, result).await
    }

    /// A watch started while recycling is the next test's: it finds nothing of
    /// the test before, and a throw fails the test it was started for.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_watch_started_while_recycling_is_kept_for_the_test() -> Result<()> {
        struct Watched;

        impl Fixture for Watched {
            type Setup = ();

            async fn start((): ()) -> Result<Self> {
                Ok(Self)
            }

            fn url(&self) -> String {
                INPUT.to_owned()
            }

            async fn recycle(&mut self, driver: &mut TestDriver, (): &()) -> Result<bool> {
                ensure!(
                    !driver.watching.load(Ordering::Relaxed),
                    "still watching for the test before"
                );
                driver.watch_for_errors().await?;
                Ok(true)
            }

            async fn quit(self) -> Result<()> {
                Ok(())
            }
        }

        let mut browser = open().await?;

        let result = async {
            let first = run_one::<Watched>(
                &mut browser,
                None,
                |driver, _| Box::pin(async move { driver.watch_for_errors().await }),
                (),
                None,
            )
            .await;
            first.result?;

            let second = run_one::<Watched>(
                &mut browser,
                first.fixture,
                |driver, _| Box::pin(async move { throw(driver, "thrown").await }),
                (),
                None,
            )
            .await;
            ensure!(second.warnings.is_empty(), "{:?}", second.warnings);
            let error = second
                .result
                .err()
                .context("a throw did not fail the test recycling watched for")?;
            let error = format!("{error:#}");
            ensure!(error.contains("the page threw"), "{error}");
            Ok(())
        }
        .await;

        close(browser, result).await
    }

    /// Whatever a test left among its downloads is removed, and nothing that a
    /// symlink there points at.
    #[test]
    fn a_download_directory_is_emptied_of_everything() -> Result<()> {
        let outside = tempfile::tempdir()?;
        std::fs::write(outside.path().join("kept.txt"), b"kept")?;

        let downloads = tempfile::tempdir()?;
        let path = downloads.path();
        std::fs::write(path.join("saved.json"), b"{}")?;
        std::fs::create_dir_all(path.join("folder/nested"))?;
        std::fs::write(path.join("folder/nested/file.txt"), b"old")?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(outside.path(), path.join("link"))?;

        empty_dir(path)?;

        assert_eq!(std::fs::read_dir(path)?.count(), 0);
        assert!(outside.path().join("kept.txt").is_file());
        Ok(())
    }

    /// A partial download the browser took away after it was listed is as good
    /// as removed.
    #[test]
    fn a_download_that_is_already_gone_is_not_an_error() -> Result<()> {
        let downloads = tempfile::tempdir()?;
        std::fs::write(downloads.path().join("file.part"), b"half")?;
        let entry = std::fs::read_dir(downloads.path())?
            .next()
            .context("the partial download")??;
        std::fs::remove_file(entry.path())?;

        gone(remove(&entry))?;
        Ok(())
    }

    #[test]
    fn a_download_directory_that_cannot_be_emptied_is_named() -> Result<()> {
        let downloads = tempfile::tempdir()?;
        let missing = downloads.path().join("missing");

        let error = empty_dir(&missing).unwrap_err();
        assert!(
            error.to_string().contains(&missing.display().to_string()),
            "{error:#}"
        );
        Ok(())
    }

    /// A failure reads as its label and message, then each cause on a line
    /// of its own.
    #[test]
    fn a_report_names_every_cause() -> Result<()> {
        let error = anyhow::anyhow!("the root")
            .context("the middle")
            .context("the top");

        let mut errors = String::new();
        write_chain(&mut errors, "Test error", &error)?;

        assert_eq!(
            errors,
            "Test error: the top\n  Caused by: the middle\n  Caused by: the root\n"
        );
        Ok(())
    }

    /// Each test gets a document with no predecessor retained in its browser.
    ///
    /// This uses the real WebDriver because only a browser can say which tabs
    /// and history entries survived. Replacing `Browser::reset` with a plain
    /// `goto` makes the second URL retain the first tab and add a history entry.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_reset_discards_the_preceding_document() -> Result<()> {
        let mut browser = open().await?;

        let result = async {
            browser.reset(&mut Page("data:text/html,first")).await?;
            let first = browser.driver.inner.window().await?;
            browser.driver.threw_before().push("an error".to_owned());

            browser.reset(&mut Page("data:text/html,second")).await?;
            let second = browser.driver.inner.window().await?;
            let windows = browser.driver.inner.windows().await?;
            let history = browser
                .driver
                .inner
                .execute("return history.length", Vec::new())
                .await?
                .json()
                .as_u64()
                .context("browser history length")?;

            ensure!(first != second, "the second reset kept the first tab");
            ensure!(
                browser.driver.threw_before().is_empty(),
                "reset kept what the last test's page threw"
            );
            ensure!(windows == [second], "reset left tabs behind: {windows:?}");
            ensure!(history <= 2, "the fresh tab has {history} history entries");
            Ok(())
        }
        .await;

        match (result, browser.close().await) {
            (Ok(()), Ok(_)) => Ok(()),
            (Err(error), Ok(_)) | (Ok(()), Err(error)) => Err(error),
            (Err(error), Err(cleanup)) => Err(super::driver::with_cleanup(error, Err(cleanup))),
        }
    }

    /// The history entries of every test add up in a page that is kept, and a
    /// browser that holds no more of them stops counting: a test then sees
    /// `history.length` stay the same as it opens a link.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_staged_page_with_a_long_history_is_not_kept() -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::task::JoinHandle;

        use crate::stage::history_limit;

        const STAGE: &str = "<p>staged</p><script>\
            window.rehearsalStage = {\
                down: async () => '[]',\
                up: async path => history.replaceState(null, '', path),\
            };\
            </script>";

        struct Staged {
            port: u16,
            server: JoinHandle<()>,
        }

        impl Fixture for Staged {
            type Setup = ();

            async fn start((): ()) -> Result<Self> {
                let listener = TcpListener::bind("127.0.0.1:0").await?;
                let port = listener.local_addr()?.port();

                let server = tokio::spawn(async move {
                    while let Ok((mut stream, _)) = listener.accept().await {
                        // A connection may be opened and nothing asked on it.
                        tokio::spawn(async move {
                            let Ok(1..) = stream.read(&mut [0; 8192]).await else {
                                return;
                            };
                            let response = format!(
                                "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\n\
                                 content-length: {}\r\nconnection: close\r\n\r\n{STAGE}",
                                STAGE.len()
                            );
                            _ = stream.write_all(response.as_bytes()).await;
                        });
                    }
                });

                Ok(Self { port, server })
            }

            fn url(&self) -> String {
                format!("http://127.0.0.1:{}/", self.port)
            }

            async fn quit(self) -> Result<()> {
                self.server.abort();
                Ok(())
            }
        }

        /// Push entries until the page has `entries` of them.
        async fn fill(driver: &TestDriver, entries: u64) -> Result<()> {
            let script = format!(
                "for (let i = 0; history.length < {entries} && i < {entries}; i++) \
                     history.pushState(null, ''); \
                 return history.length;"
            );
            let length = eval(driver, &script).await?;
            ensure!(length == entries, "{length} entries, not {entries}");
            Ok(())
        }

        /// How many entries there are before and after one more is pushed.
        async fn push(driver: &TestDriver) -> Result<(u64, u64)> {
            let lengths = eval(
                driver,
                "const before = history.length; \
                 history.pushState(null, '', '/pushed'); \
                 return [before, history.length];",
            )
            .await?;
            Ok(serde_json::from_value(lengths)?)
        }

        let mut browser = open_staged().await?;
        let engine = browser.webdriver.engine();
        let limit = history_limit(engine);

        let result = async {
            let mut fixture = Staged::start(()).await?;
            let kept = browser.reset(&mut fixture).await?;
            ensure!(!kept, "there was no page to keep");

            fill(&browser.driver, limit).await?;
            browser.clear_stage().await;
            let kept = browser.reset(&mut fixture).await?;
            ensure!(kept, "a page with a short history was not kept");

            let lengths = push(&browser.driver).await?;
            ensure!(lengths == (limit, limit + 1), "a push made {lengths:?}");

            let back = browser
                .driver
                .inner
                .execute_async(
                    "const done = arguments[0]; \
                     onpopstate = () => done([location.pathname, history.length]); \
                     history.back();",
                    Vec::new(),
                )
                .await?;
            let back = back.json();
            ensure!(
                *back == serde_json::json!(["/", limit + 1]),
                "back at {back}"
            );

            // More than the 200 in 10 seconds that a browser takes when it is
            // not driven. The first replaces the entry gone back from.
            let rushed = eval(
                &browser.driver,
                "for (let i = 1; i <= 300; i++) history.pushState(i, '', '/' + i); \
                 return [history.state, location.pathname, history.length];",
            )
            .await?;
            let length = (limit + 300).min(engine.history_entries());
            ensure!(
                rushed == serde_json::json!([300, "/300", length]),
                "300 pushes in a row left {rushed}, not {length} entries"
            );

            // The browser keeps as many as it is taken to.
            fill(&browser.driver, engine.history_entries()).await?;
            browser.clear_stage().await;
            let kept = browser.reset(&mut fixture).await?;
            ensure!(!kept, "a page with a long history was kept");

            let (before, after) = push(&browser.driver).await?;
            ensure!(before <= 2, "the fresh page has {before} history entries");
            ensure!(after == before + 1, "a push made {after} of {before}");

            fill(&browser.driver, limit + 1).await?;
            browser.clear_stage().await;
            let kept = browser.reset(&mut fixture).await?;
            ensure!(!kept, "a page just past the limit was kept");

            fixture.quit().await
        }
        .await;

        close(browser, result).await
    }

    /// A server whose every answer says its name, and may be kept by a browser
    /// for years.
    struct Named {
        port: u16,
        /// Whether preparing the browser leaves the page.
        leaves: bool,
        asked: Arc<Mutex<Vec<String>>>,
        server: tokio::task::JoinHandle<()>,
    }

    impl Named {
        /// `policy` is the Content-Security-Policy of its pages.
        async fn start(name: &'static str, policy: &'static str) -> Result<Self> {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let port = listener.local_addr()?.port();
            let asked = Arc::<Mutex<Vec<String>>>::default();
            let hears = asked.clone();

            let server = tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let hears = hears.clone();

                    // A connection may be opened and nothing asked on it.
                    tokio::spawn(async move {
                        let mut request = [0; 8192];
                        let Ok(n @ 1..) = stream.read(&mut request).await else {
                            return;
                        };
                        let request = String::from_utf8_lossy(&request[..n]);
                        let path = request.split(' ').nth(1).unwrap_or_default();
                        hears.lock().unwrap().push(path.to_owned());

                        let (kind, body) = match path {
                            "/data" => ("text/plain", name.to_owned()),
                            "/worker.js" => (
                                "text/javascript",
                                "fetch('/data').then(got => got.text()).then(postMessage);"
                                    .to_owned(),
                            ),
                            _ => (
                                "text/html",
                                format!(
                                    "<p id='who'>{name}</p><a href='/other'>other</a><script>\
                                     window.rehearsalStage = {{\
                                         down: async () => '[]',\
                                         up: async path => history.replaceState(null, '', path),\
                                     }};\
                                     </script>"
                                ),
                            ),
                        };
                        let response = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\n\
                             last-modified: Mon, 01 Jan 2001 00:00:00 GMT\r\n\
                             content-security-policy: {policy}\r\n\
                             content-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        _ = stream.write_all(response.as_bytes()).await;
                    });
                }
            });

            Ok(Self {
                port,
                leaves: false,
                asked,
                server,
            })
        }

        /// How often `path` was asked for.
        fn asked(&self, path: &str) -> usize {
            let asked = self.asked.lock().unwrap();
            asked.iter().filter(|asked| *asked == path).count()
        }
    }

    impl Fixture for Named {
        type Setup = &'static str;

        async fn start(name: &'static str) -> Result<Self> {
            Self::start(name, "").await
        }

        fn url(&self) -> String {
            format!("http://127.0.0.1:{}/", self.port)
        }

        async fn prepare(&mut self, driver: &mut TestDriver) -> Result<()> {
            if self.leaves {
                driver.inner.goto("about:blank").await?;
            }

            Ok(())
        }

        async fn quit(self) -> Result<()> {
            self.server.abort();
            Ok(())
        }
    }

    /// The server the page came from.
    async fn page_from(driver: &TestDriver) -> Result<String> {
        driver.find_one_by("#who").await?.text().await
    }

    /// The server `/data` comes from, asked for by the page or by a worker.
    async fn data_from(driver: &TestDriver, worker: bool) -> Result<String> {
        let script = match worker {
            true => {
                "const done = arguments[0]; \
                 const worker = new Worker('/worker.js'); \
                 worker.onmessage = said => { worker.terminate(); done(said.data); };"
            }
            false => {
                "const done = arguments[0]; \
                 fetch('/data').then(got => got.text()).then(done, error => done(`${error}`));"
            }
        };
        let answer = driver.inner.execute_async(script, Vec::new()).await?;
        Ok(answer.json().as_str().context("a name")?.to_owned())
    }

    /// Run a test on `one` that asks it for everything it has, end it, and
    /// ready the browser for one on `two`. Answers whether the page was kept.
    async fn follow(browser: &mut Browser, mut one: Named, two: &mut Named) -> Result<bool> {
        browser.reset(&mut one).await?;
        let driver = &browser.driver;

        for path in ["other", ""] {
            let at = driver.address(&format!("{}{path}", one.url()));
            driver.inner.goto(at).await?;
            ensure!(page_from(driver).await? == "one");
        }

        if !one.leaves {
            ensure!(data_from(driver, false).await? == "one");
            ensure!(data_from(driver, true).await? == "one");
        }

        browser.clear_stage().await;
        one.quit().await?;
        browser.reset(two).await
    }

    /// The address is the same from test to test, and what a browser keeps goes
    /// by the address, so a test could be given the page of the one before.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_staged_page_that_was_left_is_loaded_from_its_own_server() -> Result<()> {
        let mut browser = open_staged().await?;

        let result = async {
            let one = Named::start("one", "").await?;
            let mut two = Named::start("two", "").await?;
            two.leaves = true;
            let kept = follow(&mut browser, one, &mut two).await?;
            ensure!(kept, "the address was not kept");

            let from = page_from(&browser.driver).await?;
            ensure!(from == "two", "the page came from {from}");
            two.quit().await
        }
        .await;

        close(browser, result).await
    }

    /// What a test asks for in a page that was kept comes from its own server,
    /// and is kept for as long as the test runs.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_kept_page_is_given_nothing_of_an_earlier_server() -> Result<()> {
        let mut browser = open_staged().await?;

        let result = async {
            let one = Named::start("one", "").await?;
            let mut two = Named::start("two", "").await?;
            let kept = follow(&mut browser, one, &mut two).await?;
            ensure!(kept, "the page was not kept");
            let driver = &browser.driver;

            for worker in [true, false] {
                let from = data_from(driver, worker).await?;
                ensure!(from == "two", "with worker {worker}, data came from {from}");
            }

            let asked = two.asked("/data");
            ensure!(asked == 1, "the same test asked {asked} times");

            driver.find_one_by("a").await?.click().await?;
            driver.wait_text("#who", "two").await?;

            driver.inner.goto(driver.address(&two.url())).await?;
            let from = page_from(driver).await?;
            ensure!(from == "two", "a page that was loaded came from {from}");

            driver.reload().await?;
            let from = page_from(driver).await?;
            ensure!(from == "two", "a page that was reloaded came from {from}");
            two.quit().await
        }
        .await;

        close(browser, result).await
    }

    /// Run `script` as the page's own.
    async fn in_page(driver: &TestDriver, script: &str) -> Result<()> {
        let script = format!(
            "const script = document.createElement('script'); \
             script.textContent = {}; \
             document.body.append(script); \
             script.remove();",
            serde_json::json!(script)
        );
        eval(driver, &script).await?;
        Ok(())
    }

    /// What the driver's own methods put on a page is taken off it, whichever
    /// lies over which, so the page is kept and does what it did.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_page_is_kept_after_what_the_driver_put_on_it() -> Result<()> {
        const FUNCTIONS: &str = "[WebSocket, WebSocket.prototype.send, fetch, \
            navigator.clipboard.writeText, CanvasRenderingContext2D.prototype.clearRect]";

        let mut browser = open_staged().await?;

        let result = async {
            let mut one = Named::start("one", "").await?;
            let mut two = Named::start("two", "").await?;
            browser.reset(&mut one).await?;
            let driver = &browser.driver;
            in_page(driver, &format!("window.were = {FUNCTIONS};")).await?;

            driver.track_websockets().await?;
            driver.delay_websocket_sends(60_000).await?;
            driver.hold_websocket_sends(None).await?;
            driver.disconnect_websockets().await?;
            driver.hold_fetches("").await?;
            driver.capture_clipboard().await?;
            driver.capture_downloads().await?;
            driver.mark_page().await?;
            ensure!(driver.mark("#who").await? == 1);
            ensure!(driver.kept_marked("#who").await? == 1);
            let who = driver.find_one_by("#who").await?;
            driver.watch_mutations(&who).await?;
            driver.watch_mutations(&who).await?;

            in_page(
                driver,
                "document.body.dataset.replaced = \
                     were.slice(0, 4).filter((was, n) => was !== [WebSocket, WebSocket.prototype.send, \
                         fetch, navigator.clipboard.writeText][n]).length;",
            )
            .await?;
            let replaced = eval(driver, "return document.body.dataset.replaced;").await?;
            // Firefox keeps the watch for mutations out of the page's sight.
            ensure!(replaced == "4", "{replaced} functions are replaced");

            browser.clear_stage().await;
            one.quit().await?;
            ensure!(browser.reset(&mut two).await?, "the page was not kept");
            let driver = &browser.driver;

            in_page(
                driver,
                &format!(
                    "document.body.dataset.replaced = \
                         {FUNCTIONS}.filter((is, n) => is !== were[n]).length; \
                     document.body.dataset.names = \
                         Object.getOwnPropertyNames(window).filter(n => n.startsWith('__e2e'));"
                ),
            )
            .await?;
            let seen = eval(
                driver,
                "return [document.body.dataset.replaced, document.body.dataset.names];",
            )
            .await?;
            ensure!(seen == serde_json::json!(["0", ""]), "it left {seen}");
            ensure!(!driver.page_kept().await?, "the page is marked");
            ensure!(driver.kept_marked("#who").await? == 0, "it is marked");
            ensure!(driver.mark("a").await? == 1);
            ensure!(driver.kept_marked("#who").await? == 0, "marked by another");
            ensure!(driver.mutations().await.is_err(), "it is watched");
            ensure!(data_from(driver, false).await? == "two");
            two.quit().await
        }
        .await;

        close(browser, result).await
    }

    /// Have the page of one test do `script` as its last, and ready the browser
    /// for the next, which has to get a page of its own. Answers how long that
    /// took, and with what warnings.
    async fn follow_stuck(script: &str) -> Result<(std::time::Duration, Vec<String>)> {
        let mut browser = open_staged().await?;
        let mut said = Vec::new();
        let mut took = std::time::Duration::ZERO;

        let result = async {
            let mut one = Named::start("one", "").await?;
            let mut two = Named::start("two", "").await?;
            browser.reset(&mut one).await?;
            in_page(&browser.driver, script).await?;
            // A page in a loop cannot be asked whether it is.
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;

            let began = std::time::Instant::now();

            if browser.keep_page().await? {
                browser.clear_stage().await;
            }

            one.quit().await?;
            ensure!(!browser.reset(&mut two).await?, "the page was kept");
            took = began.elapsed();
            said.extend(browser.warnings.iter().map(|said| format!("{said:#}")));

            let from = page_from(&browser.driver).await?;
            ensure!(from == "two", "the page came from {from}");
            ensure!(data_from(&browser.driver, false).await? == "two");

            // The page after it is kept as ever.
            ensure!(browser.keep_page().await?, "the next page is not kept");
            browser.clear_stage().await;
            ensure!(browser.reset(&mut two).await?, "nor shown again");
            two.quit().await
        }
        .await;

        close(browser, result).await?;
        Ok((took, said))
    }

    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_page_never_done_taking_down_is_not_waited_for() -> Result<()> {
        let script = "rehearsalStage.down = () => new Promise(() => {});";
        let (took, said) = follow_stuck(script).await?;
        ensure!(took.as_secs() < 10, "it took {took:?}");
        ensure!(said.is_empty(), "{said:?}");
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_page_never_done_showing_is_not_waited_for() -> Result<()> {
        let script = "rehearsalStage.up = () => new Promise(() => {});";
        let (took, said) = follow_stuck(script).await?;
        ensure!(took.as_secs() < 10, "it took {took:?}");
        ensure!(said.is_empty(), "{said:?}");
        Ok(())
    }

    /// It holds up every command, to other tabs too, so the browser goes.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_page_that_loops_when_taken_down_is_left_with_its_browser() -> Result<()> {
        let (took, said) = follow_stuck("rehearsalStage.down = () => { for (;;) {} };").await?;
        ensure!(took.as_secs() < 20, "it took {took:?}");
        ensure!(said.len() == 1 && said[0].contains("replaced"), "{said:?}");
        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_page_that_loops_already_is_left_with_its_browser() -> Result<()> {
        let (took, said) = follow_stuck("setTimeout(() => { for (;;) {} }, 100);").await?;
        ensure!(took.as_secs() < 20, "it took {took:?}");
        ensure!(said.len() == 1 && said[0].contains("replaced"), "{said:?}");
        Ok(())
    }

    /// Nobody can tell what waits for a request that is never made.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_page_with_a_request_held_is_not_kept() -> Result<()> {
        let mut browser = open_staged().await?;

        let result = async {
            let mut one = Named::start("one", "").await?;
            let mut two = Named::start("two", "").await?;
            browser.reset(&mut one).await?;
            let driver = &browser.driver;
            driver.hold_fetches("/data").await?;
            in_page(driver, "fetch('/data');").await?;
            ensure!(driver.held_fetches().await? == 1);

            browser.clear_stage().await;
            one.quit().await?;
            ensure!(!browser.reset(&mut two).await?, "the page was kept");
            two.quit().await
        }
        .await;

        close(browser, result).await
    }

    /// Firefox is told to forget by an answer the page asks for, which a page
    /// may forbid.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_page_that_cannot_be_told_to_forget_is_not_kept() -> Result<()> {
        const POLICY: &str = "connect-src 'none'";

        let mut browser = open_staged().await?;

        let result = async {
            let mut one = Named::start("one", POLICY).await?;
            let mut two = Named::start("two", POLICY).await?;
            // Asking for data is forbidden as well.
            one.leaves = true;
            let kept = follow(&mut browser, one, &mut two).await?;
            let engine = browser.webdriver.engine();
            ensure!(kept == (engine == Engine::Chrome), "kept: {kept}");

            let driver = &browser.driver;
            driver.inner.goto(driver.address(&two.url())).await?;
            let from = page_from(driver).await?;
            ensure!(from == "two", "the page came from {from}");
            two.quit().await
        }
        .await;

        close(browser, result).await
    }

    /// An application in a stage, on a page of its own with a policy of its own,
    /// that goes wrong when told to.
    struct Faulty {
        url: String,
        server: tokio::task::JoinHandle<()>,
    }

    impl Faulty {
        const SCRIPT: &str = "\
            const on = (id, run) => document.getElementById(id).addEventListener('click', run);\
            on('panic', () => {\
                console.error('panicked at src/app.rs:1:2: the reason');\
                throw new Error('unreachable executed');\
            });\
            on('repeat', () => {\
                for (let n = 0; n < 3; n++) console.error('again');\
                console.warn('only a warning');\
            });\
            window.rehearsalStage = {\
                down: async () => '[]',\
                up: async path => history.replaceState(null, '', path),\
            };";
    }

    impl Fixture for Faulty {
        /// The Content-Security-Policy of its page.
        type Setup = &'static str;

        async fn start(policy: &'static str) -> Result<Self> {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let url = format!("http://{}/", listener.local_addr()?);

            let server = tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    tokio::spawn(async move {
                        let mut request = [0; 8192];
                        _ = stream.read(&mut request).await;
                        let (kind, body) = match request.starts_with(b"GET /app.js ") {
                            true => ("text/javascript", Self::SCRIPT),
                            false => (
                                "text/html",
                                "<!doctype html><body><button id='panic'>panic</button>\
                                 <button id='repeat'>repeat</button>\
                                 <script src='/app.js'></script>",
                            ),
                        };
                        let answer = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\n\
                             content-security-policy: {policy}\r\n\
                             content-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        _ = stream.write_all(answer.as_bytes()).await;
                    });
                }
            });

            Ok(Self { url, server })
        }

        fn url(&self) -> String {
            self.url.clone()
        }

        async fn quit(self) -> Result<()> {
            self.server.abort();
            Ok(())
        }
    }

    /// Wait for what never comes.
    async fn give_up(driver: &TestDriver) -> Result<()> {
        let within = tokio::time::Duration::from_millis(100);
        driver
            .wait_until_within(within, "the answer", async || Ok(false))
            .await
    }

    /// Where each of `parts` is in `report`, which has them in this order.
    fn ensure_in_order(report: &str, parts: &[&str]) -> Result<()> {
        let mut rest = report;

        for part in parts {
            let (_, after) = rest
                .split_once(part)
                .with_context(|| format!("no {part:?} in its place in:\n{report}"))?;
            rest = after;
        }

        Ok(())
    }

    /// Only the timeout would say nothing of why.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_failed_test_names_what_its_page_threw() -> Result<()> {
        for policy in ["", "script-src 'self'"] {
            let mut browser = open_staged().await?;

            let result = async {
                let ran = run_one::<Faulty>(
                    &mut browser,
                    None,
                    |driver, _| {
                        Box::pin(async move {
                            driver.press_nth("#panic", 0).await?;
                            driver.press_nth("#repeat", 0).await?;
                            give_up(driver).await
                        })
                    },
                    policy,
                    None,
                )
                .await;
                let report = format!("{:#}", ran.result.err().context("it passed")?);
                ensure_in_order(
                    &report,
                    &[
                        "The page threw or wrote as errors:\n",
                        "panicked at src/app.rs:1:2: the reason",
                        "unreachable executed",
                        "3 times: again",
                        "Test error: Timed out",
                        "the answer",
                    ],
                )?;
                ensure!(!report.contains("only a warning"), "{report}");
                Ok(())
            }
            .await;

            close(browser, result).await?;
        }

        Ok(())
    }

    /// A server that answers `status` with `body`, where it `guards` only to
    /// what names another port than its own in `Host`.
    struct Refusing {
        url: String,
        server: tokio::task::JoinHandle<()>,
    }

    #[derive(Default, Clone, Copy)]
    struct Refusal {
        status: &'static str,
        body: &'static str,
        guards: bool,
    }

    const APP: &str = "<!doctype html><body data-page='app'>app</body>";

    impl Fixture for Refusing {
        type Setup = Refusal;

        async fn start(refusal: Refusal) -> Result<Self> {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let own = listener.local_addr()?.to_string();
            let url = format!("http://{own}/");

            let server = tokio::spawn(async move {
                while let Ok((mut stream, _)) = listener.accept().await {
                    let own = own.clone();

                    tokio::spawn(async move {
                        let mut request = [0; 8192];
                        let Ok(n @ 1..) = stream.read(&mut request).await else {
                            return;
                        };
                        let request = String::from_utf8_lossy(&request[..n]).to_lowercase();
                        let expected = request.contains(&format!("\r\nhost: {own}\r\n"));
                        let (status, body) = match refusal.guards && expected {
                            true => ("200 OK", APP),
                            false => (refusal.status, refusal.body),
                        };
                        let answer = format!(
                            "HTTP/1.1 {status}\r\ncontent-type: text/html\r\n\
                             content-length: {}\r\nconnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        _ = stream.write_all(answer.as_bytes()).await;
                    });
                }
            });

            Ok(Self { url, server })
        }

        fn url(&self) -> String {
            self.url.clone()
        }

        async fn quit(self) -> Result<()> {
            self.server.abort();
            Ok(())
        }
    }

    /// How a test waiting for the application of a [`Refusing`] server went, and
    /// the address its page was to come from.
    async fn wait_for_app(staged: bool, refusal: Refusal) -> Result<(Result<()>, String)> {
        let mut browser = match staged {
            true => open_staged().await?,
            false => open().await?,
        };
        browser.driver.load_timeout = tokio::time::Duration::from_millis(500);

        let ran = run_one::<Refusing>(
            &mut browser,
            None,
            |driver, _| Box::pin(async move { driver.wait_page("app").await }),
            refusal,
            None,
        )
        .await;

        let through = browser.driver.forward.as_ref();
        let at = through.map(|forward| forward.base().to_string());
        close(browser, Ok(())).await?;
        Ok((ran.result, at.unwrap_or_default()))
    }

    const HINT: &str = "another port in `Host`";

    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_staged_page_refused_for_its_port_is_reported_as_such() -> Result<()> {
        // A browser may show a page of its own for an answer without a body.
        for body in ["<p>forbidden</p>", ""] {
            let refusal = Refusal {
                status: "403 Forbidden",
                body,
                guards: true,
            };

            let (result, at) = wait_for_app(true, refusal).await?;
            let report = format!("{:#}", result.err().context("it passed")?);
            ensure!(!at.is_empty(), "the page has no address of its own");
            ensure_in_order(&report, &[&at, "was answered with status 403", HINT])?;

            let (result, _) = wait_for_app(false, refusal).await?;
            result.context("the server refused its own port")?;
        }

        Ok(())
    }

    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_page_answered_with_an_error_is_reported_without_a_stage() -> Result<()> {
        let refusal = Refusal {
            status: "403 Forbidden",
            body: "<p>forbidden</p>",
            guards: false,
        };

        let (result, _) = wait_for_app(false, refusal).await?;
        let report = format!("{:#}", result.err().context("it passed")?);
        ensure!(report.contains("was answered with status 403"), "{report}");
        ensure!(!report.contains(HINT), "{report}");
        Ok(())
    }

    /// An application may answer an address it does not know with itself.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_page_answered_with_an_error_that_starts_the_application_passes() -> Result<()> {
        let refusal = Refusal {
            status: "404 Not Found",
            body: APP,
            guards: false,
        };

        let (result, _) = wait_for_app(true, refusal).await?;
        result
    }

    /// An error a page writes at the very end of one test, which passes, is not
    /// in the report of the next, which is in the same page. Nor is one that test
    /// was told to forget.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn an_error_is_not_in_the_report_of_the_next_test() -> Result<()> {
        let mut browser = open_staged().await?;

        let result = async {
            let mut kept = None;

            for _ in 0..10 {
                let ran = run_one::<Faulty>(
                    &mut browser,
                    kept.take(),
                    |driver, _| {
                        Box::pin(async move {
                            eval(driver, "document.title = 'kept';").await?;
                            driver.press_nth("#panic", 0).await
                        })
                    },
                    "",
                    None,
                )
                .await;
                ran.result.context("an error failed a test")?;
                kept = ran.fixture;
            }

            let next = run_one::<Faulty>(
                &mut browser,
                kept,
                |driver, _| {
                    Box::pin(async move {
                        let title = driver.inner.title().await?;
                        ensure!(title == "kept", "the page was loaded again");
                        driver.press_nth("#panic", 0).await?;
                        driver.forget_errors().await?;
                        driver.press_nth("#repeat", 0).await?;
                        anyhow::bail!("at once")
                    })
                },
                "",
                None,
            )
            .await;
            let report = format!("{:#}", next.result.err().context("it passed")?);
            ensure_in_order(&report, &["3 times: again", "Test error: at once"])?;
            ensure!(!report.contains("panicked"), "{report}");
            Ok(())
        }
        .await;

        close(browser, result).await
    }

    /// A browser that is not staged has only the test's own watch to go by.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_failed_test_names_what_its_own_watch_heard() -> Result<()> {
        for watches in [true, false] {
            let mut browser = open().await?;

            let result = async {
                let ran = run_one::<Faulty>(
                    &mut browser,
                    None,
                    match watches {
                        true => |driver, _| {
                            Box::pin(async move {
                                driver.watch_for_errors().await?;
                                driver.press_nth("#panic", 0).await?;
                                give_up(driver).await
                            })
                        },
                        false => |driver, _| {
                            Box::pin(async move {
                                driver.press_nth("#panic", 0).await?;
                                give_up(driver).await
                            })
                        },
                    },
                    "",
                    None,
                )
                .await;
                let report = format!("{:#}", ran.result.err().context("it passed")?);

                if watches {
                    let parts = [
                        "the reason",
                        "unreachable executed",
                        "Test error: Timed out",
                    ];
                    return ensure_in_order(&report, &parts);
                }

                ensure!(report.starts_with("Test error: Timed out"), "{report}");
                Ok(())
            }
            .await;

            close(browser, result).await?;
        }

        Ok(())
    }

    /// `Fixture::prepare` runs on the fresh tab before the first navigation,
    /// so a cookie it sets is sent with the fixture's first page load; a
    /// recycled fixture is not prepared again.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_prepared_cookie_reaches_the_first_page_load() -> Result<()> {
        use std::cell::{Cell, RefCell};
        use std::rc::Rc;

        use thirtyfour::Cookie;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;
        use tokio::task::JoinHandle;

        use crate::timings::{Phase, Timings, within};

        #[derive(Clone, Default)]
        struct CookieSetup {
            prepares: Rc<Cell<usize>>,
        }

        struct CookieFixture {
            port: u16,
            prepares: Rc<Cell<usize>>,
            server: JoinHandle<()>,
        }

        impl Fixture for CookieFixture {
            type Setup = CookieSetup;

            /// Serves every path a page naming the `Cookie` header its request
            /// came with.
            async fn start(setup: Self::Setup) -> Result<Self> {
                let listener = TcpListener::bind("127.0.0.1:0").await?;
                let port = listener.local_addr()?.port();

                let server = tokio::spawn(async move {
                    while let Ok((mut stream, _)) = listener.accept().await {
                        let mut request = [0; 8192];
                        let Ok(n) = stream.read(&mut request).await else {
                            continue;
                        };
                        let request = String::from_utf8_lossy(&request[..n]);
                        let cookie = request
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("cookie").then(|| value.trim())
                            })
                            .unwrap_or("");
                        let body = format!("<p id='cookie'>{cookie}</p>");
                        let response = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/html\r\n\
                             content-length: {}\r\ncache-control: no-store\r\n\
                             connection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = stream.write_all(response.as_bytes()).await;
                    }
                });

                Ok(Self {
                    port,
                    prepares: setup.prepares,
                    server,
                })
            }

            fn url(&self) -> String {
                format!("http://127.0.0.1:{}/page", self.port)
            }

            async fn prepare(&mut self, driver: &mut TestDriver) -> Result<()> {
                self.prepares.set(self.prepares.get() + 1);
                driver
                    .webdriver()
                    .goto(format!("http://127.0.0.1:{}/blank", self.port))
                    .await?;
                driver
                    .webdriver()
                    .add_cookie(Cookie::new("session", "prepared"))
                    .await?;
                Ok(())
            }

            async fn recycle(
                &mut self,
                _driver: &mut TestDriver,
                _next: &Self::Setup,
            ) -> Result<bool> {
                Ok(true)
            }

            async fn quit(self) -> Result<()> {
                self.server.abort();
                Ok(())
            }
        }

        async fn sent_cookie(driver: &TestDriver) -> Result<String> {
            driver
                .inner
                .execute(
                    "return document.getElementById('cookie').textContent;",
                    Vec::new(),
                )
                .await?
                .json()
                .as_str()
                .map(str::to_owned)
                .context("the page's cookie text")
        }

        let mut browser = open().await?;
        let prepares = Rc::new(Cell::new(0));

        let result = async {
            let setup = || CookieSetup {
                prepares: prepares.clone(),
            };

            // 1. Fresh start: the first load of the fixture's page carries the cookie.
            let timings = Rc::new(RefCell::new(Timings::default()));
            let first = within(
                Some(&timings),
                super::run_one::<CookieFixture>(
                    &mut browser,
                    None,
                    |driver, _| {
                        Box::pin(async move {
                            let cookie = sent_cookie(driver).await?;
                            ensure!(
                                cookie == "session=prepared",
                                "the first load sent {cookie:?}"
                            );
                            Ok(())
                        })
                    },
                    setup(),
                    None,
                ),
            )
            .await;
            first.result?;
            let kept = first.fixture.context("passing test should keep fixture")?;
            ensure!(prepares.get() == 1, "prepared {} times", prepares.get());

            let phases = timings
                .borrow()
                .phases
                .iter()
                .map(|(phase, _)| *phase)
                .collect::<Vec<_>>();
            ensure!(
                phases
                    == [
                        Phase::FixtureStart,
                        Phase::TabReset,
                        Phase::FixturePrepare,
                        Phase::Goto,
                        Phase::Body
                    ],
                "unexpected fresh phases: {phases:?}"
            );

            // 2. Recycled: the page is kept and the fixture is not prepared again.
            let timings = Rc::new(RefCell::new(Timings::default()));
            let second = within(
                Some(&timings),
                super::run_one::<CookieFixture>(
                    &mut browser,
                    Some(kept),
                    |_, _| Box::pin(async { Ok(()) }),
                    setup(),
                    None,
                ),
            )
            .await;
            second.result?;
            ensure!(prepares.get() == 1, "a recycled fixture was prepared");
            let phases = timings
                .borrow()
                .phases
                .iter()
                .map(|(phase, _)| *phase)
                .collect::<Vec<_>>();
            ensure!(
                phases == [Phase::FixtureRecycle, Phase::TabReset, Phase::Body],
                "unexpected recycled phases: {phases:?}"
            );

            if let Some(fixture) = second.fixture {
                fixture.quit().await?;
            }

            Ok(())
        }
        .await;

        match (result, browser.close().await) {
            (Ok(()), Ok(_)) => Ok(()),
            (Err(error), Ok(_)) | (Ok(()), Err(error)) => Err(error),
            (Err(error), Err(cleanup)) => Err(super::driver::with_cleanup(error, Err(cleanup))),
        }
    }

    /// A recycled fixture keeps the same tab and document across tests while
    /// still clearing per-test runner state, falling back to a fresh fixture on
    /// `Ok(false)` or `Err`, and quitting immediately on test failure.
    #[tokio::test]
    #[ignore = "requires a real WebDriver"]
    async fn a_recycled_fixture_keeps_its_page_and_clears_per_test_state() -> Result<()> {
        use std::cell::{Cell, RefCell};
        use std::rc::Rc;

        use crate::WINDOW;
        use crate::timings::{Phase, Timings, within};

        #[derive(Clone, Copy, Default)]
        enum Mode {
            #[default]
            Keep,
            Decline,
            Fail,
        }

        #[derive(Clone, Default)]
        struct RecycleSetup {
            mode: Mode,
            starts: Rc<Cell<usize>>,
            quits: Rc<Cell<usize>>,
        }

        struct RecycleFixture {
            quits: Rc<Cell<usize>>,
        }

        impl Fixture for RecycleFixture {
            type Setup = RecycleSetup;

            async fn start(setup: Self::Setup) -> Result<Self> {
                setup.starts.set(setup.starts.get() + 1);
                Ok(Self { quits: setup.quits })
            }

            fn url(&self) -> String {
                "data:text/html,<iframe id='child' srcdoc='<p>inside</p>'></iframe>".to_owned()
            }

            async fn recycle(
                &mut self,
                _driver: &mut TestDriver,
                next: &Self::Setup,
            ) -> Result<bool> {
                match next.mode {
                    Mode::Keep => Ok(true),
                    Mode::Decline => Ok(false),
                    Mode::Fail => anyhow::bail!("recycle-failed-marker"),
                }
            }

            async fn quit(self) -> Result<()> {
                self.quits.set(self.quits.get() + 1);
                Ok(())
            }
        }

        let mut browser = open().await?;
        let starts = Rc::new(Cell::new(0));
        let quits = Rc::new(Cell::new(0));

        let result = async {
            let setup = |mode| RecycleSetup {
                mode,
                starts: starts.clone(),
                quits: quits.clone(),
            };

            // 1. Fresh start: dirty every piece of per-test state and enter an iframe.
            let first = super::run_one::<RecycleFixture>(
                &mut browser,
                None,
                |driver, _| {
                    Box::pin(async move {
                        driver
                            .inner
                            .execute("window.__recycled_marker = 'kept';", Vec::new())
                            .await?;
                        driver.set_window_size(900, 700).await?;
                        std::fs::write(driver.downloads().join("leftover.txt"), b"old")?;
                        driver.watch_for_errors().await?;
                        driver.find_one_by("#child").await?.drag_by(4, 0).await?;
                        driver.waiting.on("stale-wait");
                        let frame = driver.find_one_by("#child").await?;
                        frame.inner.enter_frame().await?;
                        Ok(())
                    })
                },
                setup(Mode::Keep),
                None,
            )
            .await;
            first.result?;
            ensure!(first.warnings.is_empty(), "unexpected warnings");
            let kept = first.fixture.context("passing test should keep fixture")?;
            let first_window = browser.driver.inner.window().await?;
            ensure!(starts.get() == 1 && quits.get() == 0);

            // 2. Recycled: same tab & document, but all per-test state cleared.
            let timings = Rc::new(RefCell::new(Timings::default()));
            let second = within(
                Some(&timings),
                super::run_one::<RecycleFixture>(
                    &mut browser,
                    Some(kept),
                    |driver, _| {
                        Box::pin(async move {
                            let is_top = driver
                                .inner
                                .execute("return window === window.top;", Vec::new())
                                .await?
                                .json()
                                .as_bool();
                            ensure!(is_top == Some(true), "driver stayed inside iframe");

                            let marker = driver
                                .inner
                                .execute("return window.__recycled_marker;", Vec::new())
                                .await?
                                .json()
                                .as_str()
                                .map(str::to_owned);
                            ensure!(
                                marker.as_deref() == Some("kept"),
                                "document was replaced: {marker:?}"
                            );

                            ensure!(
                                driver.waiting.clause().is_empty(),
                                "waiting was not cleared"
                            );
                            ensure!(
                                !driver.watching.load(Ordering::Relaxed),
                                "watching was not cleared"
                            );
                            ensure!(!driver.holding.take(), "holding was not cleared");
                            let leftovers = std::fs::read_dir(driver.downloads())?.count();
                            ensure!(leftovers == 0, "downloads were not cleared: {leftovers}");

                            let rect = driver.inner.get_window_rect().await?;
                            ensure!(
                                (rect.width as u32, rect.height as u32) == WINDOW,
                                "window size was not restored: {rect:?}"
                            );
                            Ok(())
                        })
                    },
                    setup(Mode::Keep),
                    None,
                ),
            )
            .await;
            second.result?;
            ensure!(second.warnings.is_empty(), "unexpected warnings");
            let kept = second
                .fixture
                .context("recycled pass should keep fixture")?;
            let second_window = browser.driver.inner.window().await?;
            ensure!(first_window == second_window, "recycle opened a new tab");
            ensure!(starts.get() == 1 && quits.get() == 0);

            let phases = timings
                .borrow()
                .phases
                .iter()
                .map(|(phase, _)| *phase)
                .collect::<Vec<_>>();
            ensure!(
                phases == [Phase::FixtureRecycle, Phase::TabReset, Phase::Body],
                "unexpected recycled phases: {phases:?}"
            );

            // 3. Declined recycle (Ok(false)): quits old, starts fresh on a new tab.
            let third = super::run_one::<RecycleFixture>(
                &mut browser,
                Some(kept),
                |driver, _| {
                    Box::pin(async move {
                        let marker = driver
                            .inner
                            .execute("return window.__recycled_marker ?? null;", Vec::new())
                            .await?;
                        ensure!(marker.json().is_null(), "fresh tab kept old marker");
                        Ok(())
                    })
                },
                setup(Mode::Decline),
                None,
            )
            .await;
            third.result?;
            ensure!(third.warnings.is_empty(), "unexpected warnings");
            let kept = third.fixture.context("passing test should keep fixture")?;
            let third_window = browser.driver.inner.window().await?;
            ensure!(third_window != second_window, "decline kept old tab");
            ensure!(starts.get() == 2 && quits.get() == 1);

            // 4. Errored recycle (Err): warns, quits old, starts fresh and passes.
            let fourth = super::run_one::<RecycleFixture>(
                &mut browser,
                Some(kept),
                |_, _| Box::pin(async { Ok(()) }),
                setup(Mode::Fail),
                None,
            )
            .await;
            fourth.result?;
            ensure!(fourth.warnings.len() == 1, "expected recycle warning");
            let warning = format!("{:#}", fourth.warnings[0]);
            ensure!(warning.contains("recycle-failed-marker"), "{warning}");
            let kept = fourth.fixture.context("passing test should keep fixture")?;
            ensure!(starts.get() == 3 && quits.get() == 2);

            // 5. Failing test: quits fixture immediately and does not keep it.
            let fifth = super::run_one::<RecycleFixture>(
                &mut browser,
                Some(kept),
                |_, _| Box::pin(async { anyhow::bail!("body-failed") }),
                setup(Mode::Keep),
                None,
            )
            .await;
            ensure!(fifth.result.is_err(), "failing test should fail");
            ensure!(
                fifth.fixture.is_none(),
                "failing test must not keep fixture"
            );
            ensure!(starts.get() == 3 && quits.get() == 3);

            Ok(())
        }
        .await;

        match (result, browser.close().await) {
            (Ok(()), Ok(_)) => Ok(()),
            (Err(error), Ok(_)) | (Ok(()), Err(error)) => Err(error),
            (Err(error), Err(cleanup)) => Err(super::driver::with_cleanup(error, Err(cleanup))),
        }
    }
}
