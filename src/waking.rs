//! **How a wait sleeps between looks**: in the page, until its document
//! changes, and for [`POLL_INTERVAL`] at most.
//!
//! Only the sleep is the page's. What a wait asks it asks as before, so
//! nothing reads differently for it, and wherever the page cannot be slept in
//! the interval is slept here.
//!
//! A look takes time too, and the page may change during it, so what hears the
//! changes stays on the document from one sleep to the next. It hears one and
//! then nothing until the next sleep, so a page that changes all the time pays
//! for it once a look.

use std::cell::Cell;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

use bytes::Bytes;
use http::{Method, Request, Response};
use serde_json::{Value, json};
use thirtyfour::error::{WebDriverError, WebDriverErrorInner, WebDriverResult};
use thirtyfour::session::handle::SessionHandle;
use thirtyfour::session::http::{Body, HttpClient};
use tokio::time::error::Elapsed;
use tokio::time::{self, Duration, Instant};

use crate::direct;
use crate::finding::{POLL_INTERVAL, WAIT_TIMEOUT, bounded};
use crate::timings;

/// Where the shortest sleep starts from once a change came to nothing.
const SHORTEST: Duration = Duration::from_millis(4);

/// How much longer than it should a page takes to answer where it is busy.
const LATE: Duration = Duration::from_millis(10);

/// How many sleeps are not the page's once it was busy.
const APART: u32 = 4;

/// Sleep until the document has changed since the sleep that answered `known`,
/// for `least` ms at least and until the time `until` at most, which is never
/// more than `most` ms away. Answers with what to pass as `known` next, and
/// whether there was a change.
///
/// Its state is on the document under a symbol, which keeps it out of the
/// names a page or a stage looks through. Its timers are abort signals, as a
/// page may have replaced `setTimeout` with one that counts or does not run.
const SLEEP: &str = r#"
const [least, most, until, known, done] = arguments;
const key = Symbol.for('rehearsal.changes');
let watch = document[key];
if (!watch) {
    watch = { armed: false, count: Math.floor(Math.random() * 2 ** 40), wake: null, timers: [] };
    watch.observer = new MutationObserver(() => {
        watch.observer.disconnect();
        watch.armed = false;
        watch.count += 1;
        watch.wake?.();
    });
    Object.defineProperty(document, key, { value: watch, configurable: true });
}
const arm = () => {
    if (watch.armed) return;
    watch.observer.observe(document, { subtree: true, childList: true, attributes: true, characterData: true });
    watch.armed = true;
};
const after = (ms, run) => {
    if (ms < 1) return run();
    const timer = AbortSignal.timeout(ms);
    timer.onabort = run;
    watch.timers.push(timer);
};
let changed = known === null ? !watch.armed : watch.count !== known;
let rested = false, over = false;
const end = () => {
    if (over) return;
    over = true;
    watch.wake = null;
    watch.timers = [];
    arm();
    done([watch.count, changed]);
};
const left = Math.min(most, Math.max(0, until - Date.now()));
if (!changed) arm();
watch.wake = () => { changed = true; if (rested) end(); };
after(least - (most - left), () => { rested = true; if (changed) end(); });
if (!over) after(left, end);
"#;

/// Take what [`SLEEP`] left on the document off it.
pub(crate) const STOP: &str = "{ const key = Symbol.for('rehearsal.changes'); \
     document[key]?.observer.disconnect(); delete document[key]; } ";

/// The sleeps of one wait.
pub(crate) struct Sleeps<'a> {
    page: Option<&'a Arc<SessionHandle>>,
    known: Value,
    least: Duration,
    /// Whether to leave a busy page alone.
    spares: bool,
    /// How many sleeps are still to be slept outside the page.
    apart: u32,
}

impl<'a> Sleeps<'a> {
    /// Sleeps in `page`, or none of them in one.
    pub(crate) fn new(page: Option<&'a Arc<SessionHandle>>) -> Self {
        // Firefox returns from a busy page sooner for being slept in all the
        // same, by about 10 ms, where Chrome does so later, by about 3.
        let spares = page.is_some_and(|page| {
            let name = page.capabilities().get("browserName");
            name.and_then(Value::as_str) != Some("firefox")
        });

        Self {
            page,
            spares,
            known: Value::Null,
            least: Duration::ZERO,
            apart: 0,
        }
    }

    /// Sleep until the page changes or [`POLL_INTERVAL`] has passed. `asked`
    /// is what [`noting`] said of the look before.
    ///
    /// Every change that comes to nothing makes the next sleep longer, up to
    /// the whole interval, until one passes without a change. So a page that
    /// changes all the time is looked at as often as if it woke nobody.
    ///
    /// A page that is late to answer is busy, and outside Firefox it is not
    /// slept in for a while. Its sleep would end only once the work under way
    /// has, and the look be asked for after that, when the page may be at work
    /// again. A look asked for during the work is answered as soon as that ends.
    ///
    /// Fails only as the next look would have; see [`met_dialog`].
    pub(crate) async fn sleep(&mut self, asked: Option<Duration>) -> WebDriverResult<()> {
        let began = Instant::now();

        if self.spares && asked.is_some_and(|slowest| slowest > LATE) {
            self.apart = APART;
        }

        let changed = match self.page {
            // Any script dismisses a dialog the page has open, which a look
            // that asks the page nothing may be there to wait for.
            Some(page) if asked.is_some() && self.apart == 0 => {
                let changed = self.sleep_in(page).await?;

                if self.spares && began.elapsed() > POLL_INTERVAL + LATE {
                    self.apart = APART;
                }

                changed
            }
            _ => {
                self.apart = self.apart.saturating_sub(1);
                false
            }
        };

        let (whole, least) = match changed {
            true => (self.least, lengthened(self.least)),
            false => (POLL_INTERVAL, Duration::ZERO),
        };

        self.least = least;

        // However soon the page answered, and whatever it takes the time for.
        if began.elapsed() < whole {
            time::sleep_until(began + whole).await;
        }

        Ok(())
    }

    /// Answers whether the page changed, and `false` at once where it cannot
    /// be slept in: it is being loaded, has a dialog open, or is gone.
    async fn sleep_in(&mut self, page: &Arc<SessionHandle>) -> WebDriverResult<bool> {
        // By the clock, as a busy page gets to the script late.
        let Ok(now) = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH) else {
            return Ok(false);
        };

        let args = vec![
            json!(self.least.as_millis() as u64),
            json!(POLL_INTERVAL.as_millis() as u64),
            json!((now + POLL_INTERVAL).as_millis() as u64),
            self.known.clone(),
        ];

        let slept = time::timeout(bounded(WAIT_TIMEOUT), page.execute_async(SLEEP, args)).await;

        let answer = match slept {
            Ok(Ok(answer)) => answer.json().clone(),
            Ok(Err(error)) => {
                tracing::debug!("Sleeping outside the page: {error}");
                let bound = bounded(WAIT_TIMEOUT);
                met_dialog(error, time::timeout(bound, page.get_alert_text())).await?;
                return Ok(false);
            }
            Err(_) => return Ok(false),
        };

        // Nothing is answered where a dialog opened meanwhile.
        let Some([known, changed]) = answer.as_array().map(Vec::as_slice) else {
            return Ok(false);
        };

        self.known = known.clone();
        Ok(changed.as_bool() == Some(true))
    }
}

/// Fail with the `error` of a sleep's script where that dismissed a dialog the
/// page had opened, as `dialog`, the text of the one open now, tells.
///
/// The next look would have met the dialog and failed the same way. With it
/// gone nothing else would say that there was one. One that is still open is
/// left to that look.
async fn met_dialog(
    error: WebDriverError,
    dialog: impl Future<Output = Result<WebDriverResult<String>, Elapsed>>,
) -> WebDriverResult<()> {
    if !matches!(
        error.as_inner(),
        WebDriverErrorInner::UnexpectedAlertOpen(..)
    ) {
        return Ok(());
    }

    match dialog.await {
        Ok(Err(none)) if matches!(none.as_inner(), WebDriverErrorInner::NoSuchAlert(..)) => {
            Err(error)
        }
        _ => Ok(()),
    }
}

/// The shortest sleep after one of `least` that a change ended for nothing.
fn lengthened(least: Duration) -> Duration {
    (least * 2).clamp(SHORTEST, POLL_INTERVAL)
}

tokio::task_local! {
    /// The longest the page took to answer anything the look under way asked
    /// it, if it asked anything.
    static ASKED: Cell<Option<Duration>>;
}

/// Run `look`, and say how long the slowest thing it asked the page took, or
/// `None` where it asked nothing.
pub(crate) async fn noting<T>(look: impl Future<Output = T>) -> (T, Option<Duration>) {
    let (output, asked) = ASKED
        .scope(Cell::new(None), async {
            let output = look.await;
            (output, ASKED.try_with(Cell::get).ok().flatten())
        })
        .await;

    // It may be part of a look of a wait around this one.
    if let Some(took) = asked {
        note(took);
    }

    (output, asked)
}

/// Say that the page took this long to answer something the look under way
/// asked it.
pub(crate) fn note(took: Duration) {
    _ = ASKED.try_with(|asked| asked.set(asked.get().max(Some(took))));
}

/// Whether the WebDriver command at `path` is one that a dialog the page has
/// open fails, and which dismisses it.
fn asks_page(path: &str) -> bool {
    let command = direct::command(path);

    !(matches!(command, "" | "window" | "window/handles" | "timeouts")
        || command.starts_with("alert/"))
}

/// Whether the WebDriver command at `path` has the browser load a page.
fn loads_page(method: &Method, path: &str) -> bool {
    method == Method::POST && matches!(direct::command(path), "url" | "refresh")
}

/// The HTTP client of a WebDriver session, noting for [`noting`] what is asked
/// through it, for `session` what becomes of it, and in `loads` how many pages
/// it had the browser load.
#[derive(Clone)]
pub(crate) struct Client {
    inner: reqwest::Client,
    session: Arc<direct::Session>,
    loads: Arc<AtomicUsize>,
}

impl Client {
    pub(crate) fn new(
        session: Arc<direct::Session>,
        loads: Arc<AtomicUsize>,
    ) -> reqwest::Result<Self> {
        // What `thirtyfour` gives a client of its own.
        let inner = reqwest::Client::builder()
            .timeout(Duration::from_secs(120))
            .build()?;

        Ok(Self {
            inner,
            session,
            loads,
        })
    }
}

#[async_trait::async_trait]
impl HttpClient for Client {
    async fn send(&self, request: Request<Body<'_>>) -> WebDriverResult<Response<Bytes>> {
        let timed = timings::active().then(|| request.uri().path().to_owned());
        let path = request.uri().path();
        let asks = asks_page(path);
        let sent = self.session.sending(request.method(), path, request.body());

        if loads_page(request.method(), path) {
            self.loads.fetch_add(1, Ordering::Relaxed);
        }

        if asks {
            // Said at once, for a look that gives up on the answer.
            note(Duration::ZERO);
        }

        let began = Instant::now();
        let answer = self.inner.send(request).await;

        if let Some(path) = timed {
            timings::command(began.elapsed(), &path);
        }

        if asks {
            note(began.elapsed());
        }

        if let (Some(sent), Ok(answer)) = (sent, &answer)
            && answer.status().is_success()
        {
            self.session.succeeded(sent, answer.body());
        }

        answer
    }

    async fn new(&self) -> Arc<dyn HttpClient> {
        Arc::new(self.clone())
    }
}

#[cfg(test)]
mod tests {
    use http::Method;
    use thirtyfour::error::{
        WebDriverError, WebDriverErrorInfo, WebDriverErrorInner, WebDriverResult,
    };
    use tokio::time::{Duration, Instant};

    use super::{Sleeps, asks_page, lengthened, loads_page, met_dialog, note, noting};
    use crate::POLL_INTERVAL;

    #[tokio::test(start_paused = true)]
    async fn without_a_page_the_whole_interval_is_slept() {
        let mut sleeps = Sleeps::new(None);

        for asked in [Some(Duration::ZERO), Some(Duration::from_secs(1)), None] {
            let start = Instant::now();
            sleeps.sleep(asked).await.unwrap();
            assert_eq!(start.elapsed(), POLL_INTERVAL);
        }
    }

    /// The page was told "no" for the test, which has to hear of it.
    #[tokio::test]
    async fn only_a_dialog_the_sleep_dismissed_fails_the_wait() {
        let info = |said: &str| WebDriverErrorInfo::new(String::from(said));
        let met = || WebDriverErrorInner::UnexpectedAlertOpen(info("Really?")).into();
        let none = || WebDriverErrorInner::NoSuchAlert(info("no dialog")).into();
        let gone = || WebDriverErrorInner::NoSuchWindow(info("no window")).into();

        async fn fails(error: WebDriverError, dialog: WebDriverResult<String>) -> Option<String> {
            let failed = met_dialog(error, async { Ok(dialog) }).await;
            failed.err().map(|error| error.to_string())
        }

        let said = fails(met(), Err(none())).await;
        assert!(said.is_some_and(|said| said.contains("Really?")));

        // Left open, not to be told, and no dialog at all.
        assert_eq!(fails(met(), Ok(String::from("Really?"))).await, None);
        assert_eq!(fails(met(), Err(gone())).await, None);
        assert_eq!(fails(gone(), Err(none())).await, None);
    }

    #[test]
    fn changes_that_come_to_nothing_lengthen_the_sleep_up_to_the_interval() {
        let mut least = Duration::ZERO;
        let mut slept = Vec::new();

        for _ in 0..6 {
            slept.push(least.as_millis());
            least = lengthened(least);
        }

        assert_eq!(slept, [0, 4, 8, 16, 25, 25]);
    }

    #[test]
    fn only_what_a_dialog_does_not_disturb_asks_the_page_nothing() {
        for path in [
            "/status",
            "/session",
            "/session/1",
            "/session/1/window",
            "/session/1/window/handles",
            "/session/1/timeouts",
            "/session/1/alert/text",
            "/session/1/alert/accept",
        ] {
            assert!(!asks_page(path), "{path}");
        }

        for path in [
            "/session/1/elements",
            "/session/1/element/2/text",
            "/session/1/execute/sync",
            "/session/1/url",
            "/session/1/window/rect",
        ] {
            assert!(asks_page(path), "{path}");
        }
    }

    #[tokio::test]
    async fn the_slowest_answer_is_noted_for_the_looks_around_it() {
        let [quick, slow] = [1, 20].map(Duration::from_millis);

        let ((), outer) = noting(async {
            assert_eq!(noting(async {}).await.1, None);

            let ((), inner) = noting(async {
                note(slow);
                note(quick);
            })
            .await;
            assert_eq!(inner, Some(slow));

            note(quick);
        })
        .await;

        assert_eq!(outer, Some(slow));
        assert_eq!(noting(async {}).await.1, None);
    }

    #[test]
    fn a_page_is_loaded_by_going_to_it_and_by_refreshing() {
        let loads = |method, command| loads_page(&method, &format!("/session/1/{command}"));

        assert!(loads(Method::POST, "url"));
        assert!(loads(Method::POST, "refresh"));
        assert!(!loads(Method::GET, "url"));
        assert!(!loads(Method::POST, "execute/async"));
    }
}
