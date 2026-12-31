//! A suite whose application is reset in place between tests.
//!
//! ```text
//! cargo test -p yew-example
//! cargo test -p yew-example -- --timings
//! cargo test -p yew-example -- --timings --fresh-pages
//! ```
//!
//! It needs `trunk` and the `wasm32-unknown-unknown` target.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use rehearsal::prelude::*;
use rehearsal::{Config, Fixture, Frontend};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// The application, behind a server of its own for every test.
struct App {
    url: String,
    /// What this server answers with, which no other does.
    name: String,
    server: JoinHandle<()>,
}

impl Fixture for App {
    type Setup = ();

    fn config() -> Config {
        Config::default()
            .about("Browser tests of an application in a stage.")
            .frontend(Frontend::Trunk(PathBuf::from("examples/yew")))
            .staged()
    }

    async fn start((): ()) -> Result<Self> {
        static STARTED: AtomicUsize = AtomicUsize::new(0);

        let name = format!("server-{}", STARTED.fetch_add(1, Ordering::Relaxed));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let dist: Arc<Path> = rehearsal::dist()?.into();
        let answer: Arc<str> = name.as_str().into();
        let asked = watch::Sender::new(0);

        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, dist.clone(), answer.clone(), asked.clone()));
            }
        });

        Ok(Self { url, name, server })
    }

    fn url(&self) -> String {
        format!("{}/start", self.url)
    }

    async fn quit(self) -> Result<()> {
        self.server.abort();
        Ok(())
    }
}

/// Answer one request: the server's name, a file, or the page.
///
/// The page at `/late` has two stylesheets more, one of them from another origin.
/// They are held back until the application has asked for the server's name, of
/// which `asked` keeps count, so they are there only after the stage is. The one at
/// `/disabled` has two that are disabled, the second of which is never answered.
async fn serve(
    mut stream: TcpStream,
    dist: Arc<Path>,
    name: Arc<str>,
    asked: watch::Sender<u32>,
) -> Result<()> {
    let mut request = Vec::new();

    while !request.ends_with(b"\r\n\r\n") {
        request.push(stream.read_u8().await?);
    }

    let request = String::from_utf8(request)?;
    let path = request.split(' ').nth(1).context("no path")?;
    let (path, query) = path.split_once('?').unwrap_or((path, ""));

    let (kind, body) = if path == "/api/name" {
        asked.send_modify(|asked| *asked += 1);
        ("text/plain", name.as_bytes().to_vec())
    } else if path == "/late.css" {
        let before = query.parse::<u32>()?;
        asked.subscribe().wait_for(|asked| *asked > before).await?;
        ("text/css", b"main { margin: 0; }".to_vec())
    } else if path == "/late" {
        let page = tokio::fs::read_to_string(dist.join("index.html")).await?;
        let port = stream.local_addr()?.port();
        let before = *asked.borrow();
        // The page does not wait for a sheet that is only for print before it
        // runs its scripts.
        let links = format!(
            "<link rel=stylesheet media=print href=/late.css?{before} \
                 onload=\"this.media = 'all'; \
                 document.documentElement.dataset.staged = 'rehearsalStage' in window\"> \
             <link rel=stylesheet media=print href=http://localhost:{port}/late.css?{before}> \
             </head>"
        );
        ("text/html", page.replace("</head>", &links).into_bytes())
    } else if path == "/disabled" {
        let page = tokio::fs::read_to_string(dist.join("index.html")).await?;
        let links = format!(
            "<link rel=stylesheet disabled href=/late.css?0> \
             <link rel=stylesheet disabled href=/late.css?{}> \
             </head>",
            u32::MAX
        );
        ("text/html", page.replace("</head>", &links).into_bytes())
    } else {
        let file = dist.join(path.trim_start_matches('/'));

        match file.extension().and_then(|kind| kind.to_str()) {
            Some("js") => ("text/javascript", tokio::fs::read(file).await?),
            Some("wasm") => ("application/wasm", tokio::fs::read(file).await?),
            _ => ("text/html", tokio::fs::read(dist.join("index.html")).await?),
        }
    };

    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: {kind}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );

    stream.write_all(head.as_bytes()).await?;
    stream.write_all(&body).await?;
    Ok(())
}

impl App {
    /// Check that nothing of any other test is here.
    async fn is_fresh(&self, driver: &TestDriver, path: &str) -> Result<()> {
        ensure!(
            !watched(driver).await?,
            "the page is still watched for the waits of the test before"
        );
        driver.wait_text(testid("server"), &self.name).await?;
        driver.wait_text(testid("count"), "0").await?;
        driver.wait_text(testid("path"), path).await?;
        // A wait that has to sleep watches the page, though not in its first
        // sleeps where the page was slow to answer.
        driver
            .wait_until("a wait to watch the page", async || watched(driver).await)
            .await?;
        ensure!(driver.local_storage("count").await?.is_none());
        let replaced = driver
            .webdriver()
            .execute(
                "const { history, History } = window.wrappedJSObject ?? window; \
                 return history.pushState !== History.prototype.pushState;",
                Vec::new(),
            )
            .await?;
        ensure!(
            !replaced.convert::<bool>()?,
            "history.pushState is replaced"
        );
        ensure!(driver.webdriver().title().await? == "Counter");
        let ran = ran(driver).await?;
        ensure!(ran.is_empty(), "still running: {ran:?}");
        let databases = databases(driver).await?;
        ensure!(databases.is_empty(), "it has {databases:?}");
        let size = size(driver).await?;
        ensure!(size.0 == 1600, "it starts at {size:?}");
        Ok(())
    }
}

fn testid(name: &str) -> By {
    By::Css(format!("[data-test={name}]"))
}

/// Whether the page is watched for changes that wake a wait.
async fn watched(driver: &TestDriver) -> Result<bool> {
    let watched = driver
        .webdriver()
        .execute(
            "return Symbol.for('rehearsal.changes') in document;",
            Vec::new(),
        )
        .await?;
    Ok(watched.json().as_bool() == Some(true))
}

/// When the page was loaded, which tells one load from another.
async fn loaded(driver: &TestDriver) -> Result<f64> {
    let at = driver
        .webdriver()
        .execute("return performance.timeOrigin;", Vec::new())
        .await?;
    at.json().as_f64().context("when the page was loaded")
}

/// Run `script` as the page's own.
async fn in_page(driver: &TestDriver, script: &str) -> Result<()> {
    driver
        .webdriver()
        .execute(
            "const script = document.createElement('script'); \
             script.textContent = `{ ${arguments[0]} }`; \
             document.head.append(script); \
             script.remove();",
            vec![script.into()],
        )
        .await?;
    Ok(())
}

/// Which of the timers [`left_behind::timers`] starts have run since the
/// application was shown.
async fn ran(driver: &TestDriver) -> Result<Vec<String>> {
    let ran = driver
        .webdriver()
        .execute(
            "return ['timeout', 'interval', 'frame'] \
                 .filter(name => name in document.body.dataset);",
            Vec::new(),
        )
        .await?;
    Ok(ran.convert()?)
}

/// Take the application down, and answer with what the stage says is left.
///
/// What the browser stores for the page is cleared unless `keep`.
async fn take_down(driver: &TestDriver, keep: bool) -> Result<Vec<String>> {
    let left = driver
        .webdriver()
        .execute_async(
            "const done = arguments[arguments.length - 1]; \
             (window.wrappedJSObject ?? window).rehearsalStage.down(arguments[0]) \
                 .then(left => done(JSON.parse(left)));",
            vec![keep.into()],
        )
        .await?;
    Ok(left.convert()?)
}

/// The names of the databases the browser has for the page.
async fn databases(driver: &TestDriver) -> Result<Vec<String>> {
    let names = driver
        .webdriver()
        .execute_async(
            "const done = arguments[0]; \
             indexedDB.databases().then(all => done(all.map(({ name }) => name).sort()));",
            Vec::new(),
        )
        .await?;
    Ok(names.convert()?)
}

/// The size of the page.
async fn size(driver: &TestDriver) -> Result<(u32, u32)> {
    let size = driver
        .webdriver()
        .execute(
            "return [window.innerWidth, window.innerHeight];",
            Vec::new(),
        )
        .await?;
    Ok(size.convert()?)
}

/// Whether pages are kept, as they are but for `--fresh-pages`.
fn staged() -> bool {
    !std::env::args().any(|arg| arg == "--fresh-pages")
}

/// Each finds the application fresh, and leaves it anything but.
mod in_place {
    use super::*;

    pub async fn count_up(driver: &TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;
        driver.watch_for_errors().await?;

        for count in ["1", "2", "3"] {
            driver.press_nth(testid("add"), 0).await?;
            driver.wait_text(testid("count"), count).await?;
        }

        // For the next test to find gone.
        driver
            .webdriver()
            .execute(
                "document.title = 'Left'; document.body.className = 'left'; \
                 history.pushState(null, '', '/left');",
                Vec::new(),
            )
            .await?;
        Ok(())
    }

    pub async fn one(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        count_up(driver, fixture).await
    }

    pub async fn two(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        count_up(driver, fixture).await
    }

    pub async fn three(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        count_up(driver, fixture).await
    }
}

/// What the application or a test leaves on the page does not reach the next.
mod left_behind {
    use super::*;

    pub async fn a_timer(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;
        driver.press_nth(testid("leak"), 0).await
    }

    /// They are cancelled, and the page is kept.
    pub async fn timers(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        // Longer than a timer is ever waited for.
        const START: &str = "\
            const run = name => { document.body.dataset[name] = ''; }; \
            const frame = () => { run('frame'); requestAnimationFrame(frame); }; \
            setTimeout(run, 600, 'timeout'); \
            setInterval(run, 5, 'interval'); \
            frame();";

        fixture.is_fresh(driver, "/start").await?;
        let before = loaded(driver).await?;
        in_page(driver, START).await?;
        driver
            .wait_until("the timers to run", async || {
                Ok(ran(driver).await? == ["timeout", "interval", "frame"])
            })
            .await?;

        in_page(driver, START).await?;
        let started = Instant::now();
        driver.go(&format!("{}/next", fixture.url)).await?;
        driver.wait_text(testid("path"), "/next").await?;
        ensure!((loaded(driver).await? == before) == staged());
        driver
            .wait_until("the timeout to be due", async || {
                Ok(started.elapsed() > Duration::from_millis(650))
            })
            .await?;
        let ran = ran(driver).await?;
        ensure!(ran.is_empty(), "still running: {ran:?}");

        // For the next test to find gone.
        in_page(driver, START).await
    }

    /// A timer is waited for where it may be the end of something, and no other.
    pub async fn timers_that_end(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;
        in_page(
            driver,
            "let turns = 5; \
             const turn = () => { \
                 if (turns-- > 0) setTimeout(turn); \
                 else document.body.dataset.turned = ''; \
             }; \
             turn(); \
             setTimeout(() => { document.body.dataset.late = ''; }, 450);",
        )
        .await?;
        let said = take_down(driver, true).await?;
        ensure!(said.is_empty(), "it left {said:?}");
        ensure!(
            driver.count("body[data-turned]").await? == 1,
            "it was cut off"
        );
        ensure!(driver.count("body[data-late]").await? == 0, "it was late");

        for script in [
            "const leaving = document.createElement('aside'); \
             document.body.append(leaving); \
             setTimeout(() => leaving.remove(), 100);",
            "const leaving = document.createElement('aside'); \
             document.getElementById('overlays').append(leaving); \
             setTimeout(() => leaving.remove(), 100);",
            "const hear = () => {}; \
             document.body.addEventListener('click', hear); \
             setTimeout(() => document.body.removeEventListener('click', hear), 100);",
        ] {
            driver.reload().await?;
            driver.wait_text(testid("server"), &fixture.name).await?;
            in_page(driver, script).await?;
            let said = take_down(driver, true).await?;
            ensure!(said.is_empty(), "{script} left {said:?}");
        }

        Ok(())
    }

    /// What a cancelled timer would have ended, and what cannot be cancelled.
    pub async fn what_a_timer_leaves(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;

        for (script, left) in [
            (
                "const leaving = document.createElement('aside'); \
                 document.body.append(leaving); \
                 setTimeout(() => leaving.remove(), 10000);",
                "a <aside> in the body",
            ),
            (
                "const leaving = document.createElement('aside'); \
                 leaving.append(document.createElement('p')); \
                 document.getElementById('overlays').append(leaving); \
                 setTimeout(() => leaving.remove(), 10000);",
                "a <aside> in the div#overlays",
            ),
            (
                "const hear = () => {}; \
                 document.body.addEventListener('click', hear); \
                 setTimeout(() => document.body.removeEventListener('click', hear), 10000);",
                "a click listener on the body",
            ),
            (
                "document.documentElement.addEventListener('click', () => {}, true);",
                "a click listener on the html",
            ),
            (
                "const hear = () => {}; \
                 addEventListener('resize', hear); \
                 setTimeout(() => removeEventListener('resize', hear), 10000);",
                "a resize listener on the window",
            ),
            (
                "navigator.locks.request('mine', () => new Promise(done => setTimeout(done, 10000)));",
                "the lock mine",
            ),
            (
                "const turn = () => setTimeout(turn); turn();",
                "a timeout of 0 ms",
            ),
        ] {
            in_page(driver, script).await?;
            let said = take_down(driver, true).await?;
            ensure!(said == [left], "{script} left {said:?}");
            driver.reload().await?;
            driver.wait_text(testid("server"), &fixture.name).await?;
        }

        Ok(())
    }

    /// They are deleted together, and a browser that does not say it has done so
    /// is not waited for.
    pub async fn stored(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        const NAMES: [&str; 6] = ["1", "2", "3", "4", "5", "6"];
        const OPEN: &str = "\
            for (const name of '123456') { \
                indexedDB.open(name).onsuccess = ({ target }) => target.result.close(); \
            }";
        const HOLD: &str = "for (const name of '123456') indexedDB.open(name);";
        // Out of the stage's sight, and gone with the page.
        const NEVER: &str = "IDBFactory.prototype.deleteDatabase = () => ({});";

        fixture.is_fresh(driver, "/start").await?;

        for (script, never, left) in [
            (OPEN, "", ""),
            (OPEN, NEVER, ", which the browser did not delete"),
            (HOLD, "", ""),
        ] {
            in_page(driver, script).await?;
            driver
                .wait_until("the databases", async || {
                    Ok(databases(driver).await? == NAMES)
                })
                .await?;
            in_page(driver, never).await?;

            let left = match (script, never) {
                (OPEN, "") => Vec::new(),
                _ => NAMES
                    .map(|name| format!("the database {name}{left}"))
                    .to_vec(),
            };
            let started = Instant::now();
            let mut said = take_down(driver, false).await?;
            let took = started.elapsed();
            said.sort();
            ensure!(said == left, "{script} {never} left {said:?}");

            // One after the other they would take three seconds.
            ensure!(
                never.is_empty() || took < Duration::from_millis(2500),
                "{script} {never} took {took:?}"
            );

            driver.reload().await?;
            driver.wait_text(testid("server"), &fixture.name).await?;
        }

        // For the next test to find gone.
        in_page(driver, OPEN).await?;
        in_page(driver, NEVER).await
    }

    pub async fn a_hold(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;
        driver.hold_fetches("").await
    }

    /// The next test could not navigate with it.
    pub async fn a_replaced_function(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;
        in_page(
            driver,
            "history.pushState = () => { throw new Error('too many calls'); };",
        )
        .await
    }

    /// Each is named, and has the page loaded again.
    pub async fn replaced_functions(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;

        for (script, left) in [
            (
                "history.pushState = () => { throw new Error('too many calls'); };",
                "history.pushState replaced",
            ),
            (
                "Object.defineProperty(navigator, 'clipboard', \
                     { value: undefined, configurable: true });",
                "navigator.clipboard replaced",
            ),
            ("Math.random = () => 0;", "Math.random replaced"),
            ("window.open = () => null;", "open replaced"),
            (
                "XMLHttpRequest.prototype.open = () => {};",
                "XMLHttpRequest.open replaced",
            ),
        ] {
            let before = loaded(driver).await?;
            in_page(driver, script).await?;
            let said = take_down(driver, true).await?;
            ensure!(said == [left], "{script} left {said:?}");

            driver.go(&format!("{}/start", fixture.url)).await?;
            driver.wait_text(testid("server"), &fixture.name).await?;
            ensure!(loaded(driver).await? != before, "{script} is still there");
        }

        Ok(())
    }

    /// Each is named, and has the page loaded again.
    pub async fn changed_stylesheets(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        const HIDE: &str = "document.styleSheets[0].insertRule('main { display: none; }', 0);";

        fixture.is_fresh(driver, "/start").await?;

        for (script, left) in [
            (HIDE, "<style> 1"),
            ("document.styleSheets[0].deleteRule(0);", "<style> 1"),
            (
                "document.styleSheets[0].cssRules[1].insertRule('main { color: red; }');",
                "<style> 1",
            ),
            (
                "document.styleSheets[0].cssRules[1].media.mediaText = 'all';",
                "<style> 1",
            ),
            (
                "document.styleSheets[0].cssRules[0].style.display = 'none';",
                "<style> 1",
            ),
            ("document.styleSheets[0].disabled = true;", "<style> 1"),
            ("document.querySelector('style').remove();", "<style> 1"),
            (
                "document.adoptedStyleSheets = [new CSSStyleSheet()];",
                "document.adoptedStyleSheets",
            ),
        ] {
            let before = loaded(driver).await?;
            in_page(driver, script).await?;
            let said = take_down(driver, true).await?;
            let left = format!("a stylesheet changed: {left}");
            ensure!(said == [left], "{script} left {said:?}");

            driver.go(&format!("{}/start", fixture.url)).await?;
            driver.wait_text(testid("server"), &fixture.name).await?;
            ensure!(loaded(driver).await? != before, "{script} is still there");
        }

        // For the next test to find gone.
        in_page(driver, HIDE).await
    }

    /// Neither what was put back nor what the application has of its own.
    pub async fn stylesheets_as_they_were(
        driver: &mut TestDriver,
        fixture: &mut App,
    ) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;
        in_page(
            driver,
            "const [sheet] = document.styleSheets; \
             const [main, { media }] = sheet.cssRules; \
             const { mediaText } = media; \
             sheet.insertRule('main { display: none; }', 0); \
             sheet.deleteRule(0); \
             media.mediaText = 'all'; \
             media.mediaText = mediaText; \
             main.style.display = 'none'; \
             main.style.display = ''; \
             sheet.disabled = true; \
             sheet.disabled = false; \
             document.adoptedStyleSheets = [new CSSStyleSheet()]; \
             document.adoptedStyleSheets = []; \
             document.querySelector('main style').sheet.insertRule('b { color: red; }');",
        )
        .await?;
        let said = take_down(driver, true).await?;
        ensure!(said.is_empty(), "it left {said:?}");
        Ok(())
    }

    /// Those that load after the stage is there are looked at from then on.
    pub async fn late_stylesheets(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;
        driver.route(&format!("{}/late", fixture.url)).await?;

        for (script, left) in [
            ("", None),
            (
                "document.querySelector('link[media=all]').sheet.deleteRule(0);",
                Some("a stylesheet changed: /late.css?"),
            ),
            (
                "document.querySelector('link[media=print]').sheet.disabled = true;",
                Some("a stylesheet changed: http://localhost:"),
            ),
        ] {
            driver.reload().await?;
            driver.wait_text(testid("server"), &fixture.name).await?;
            ensure!(
                driver.count("html[data-staged=true]").await? == 1,
                "it loaded before the stage was there"
            );
            in_page(driver, script).await?;
            let said = take_down(driver, true).await?;
            let named = match (left, &said[..]) {
                (None, []) => true,
                (Some(left), [said]) => said.starts_with(left),
                _ => false,
            };
            ensure!(named, "{script} left {said:?}");
        }

        Ok(())
    }

    /// A `<link>` the page came with disabled has no sheet until it is enabled.
    pub async fn disabled_stylesheets(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        const FIRST: &str = "a stylesheet changed: /late.css?0";
        const UNANSWERED: &str = "a stylesheet changed: /late.css?4294967295";

        fixture.is_fresh(driver, "/start").await?;
        let page = format!("{}/disabled", fixture.url);
        driver.route(&page).await?;

        for (script, left) in [
            ("done();", None),
            ("first.onload = done; first.disabled = false;", Some(FIRST)),
            (
                "first.onload = () => { first.disabled = true; done(); }; \
                 first.disabled = false;",
                None,
            ),
            ("second.disabled = false; done();", Some(UNANSWERED)),
            ("first.remove(); done();", Some(FIRST)),
        ] {
            driver.reload().await?;
            driver.wait_text(testid("server"), &fixture.name).await?;
            let before = loaded(driver).await?;
            in_page(
                driver,
                &format!(
                    "const [first, second] = document.querySelectorAll('link[disabled]'); \
                     const done = () => {{ document.documentElement.dataset.done = ''; }}; \
                     {script}"
                ),
            )
            .await?;
            driver
                .wait_until("the script to be done", async || {
                    Ok(driver.count("html[data-done]").await? == 1)
                })
                .await?;
            let said = take_down(driver, true).await?;
            ensure!(said.iter().eq(left.iter()), "{script} left {said:?}");

            if left.is_some() {
                driver.go(&page).await?;
                driver.wait_text(testid("server"), &fixture.name).await?;
                ensure!(loaded(driver).await? != before, "{script} is still there");
            }
        }

        Ok(())
    }

    /// Neither what was put back nor what an application sets as it goes.
    pub async fn nothing(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;
        driver.watch_for_errors().await?;
        in_page(
            driver,
            "const { pushState } = history; \
             history.pushState = () => {}; \
             history.pushState = pushState; \
             document.title = 'Another'; \
             document.onkeydown = () => {}; \
             document.cookie = 'a=b';",
        )
        .await?;
        let said = take_down(driver, true).await?;
        ensure!(said.is_empty(), "it left {said:?}");
        Ok(())
    }

    pub async fn a_mark(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;
        ensure!(!driver.page_kept().await?, "marked by another test");
        driver.mark_page().await
    }

    /// Everything the driver's own methods put on the page is taken off it.
    pub async fn helpers(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;
        ensure!(!driver.page_kept().await?, "marked by another test");
        ensure!(driver.mutations().await.is_err(), "watched by another test");
        let before = loaded(driver).await?;

        driver.delay_websocket_sends(60_000).await?;
        driver.track_websockets().await?;
        in_page(
            driver,
            "const socket = new WebSocket(`ws://${location.host}/api/name`); \
             socket.send('delayed');",
        )
        .await?;
        driver.hold_websocket_sends(None).await?;
        in_page(
            driver,
            "new WebSocket(`ws://${location.host}/api/name`).send('held');",
        )
        .await?;
        ensure!(driver.held_websocket_sends().await? == 1);
        driver.disconnect_websockets().await?;

        driver.hold_fetches("/api/name").await?;
        in_page(driver, "fetch('/api/name').then(got => got.text());").await?;
        ensure!(driver.held_fetches().await? == 1);
        driver.release_fetches().await?;

        driver.capture_clipboard().await?;
        in_page(driver, "navigator.clipboard.writeText('copied');").await?;
        driver.wait_copied("copied").await?;

        driver.capture_downloads().await?;
        in_page(
            driver,
            "const link = document.createElement('a'); \
             link.href = '/api/name'; \
             link.download = 'name.txt'; \
             document.body.append(link); \
             link.click(); \
             link.remove();",
        )
        .await?;
        driver.take_download().await?;

        driver.mark("body").await?;
        driver.mark_page().await?;
        ensure!(driver.page_kept().await?, "the mark is gone");
        let main = driver.find_one_by("main").await?;
        driver.watch_mutations(&main).await?;
        driver.press_nth(testid("add"), 0).await?;
        driver.wait_text(testid("count"), "1").await?;
        ensure!(driver.mutations().await?.0 > 0, "nothing was counted");

        driver.go(&format!("{}/next", fixture.url)).await?;
        driver.wait_text(testid("path"), "/next").await?;
        ensure!((loaded(driver).await? == before) == staged());
        ensure!(driver.kept_marked("body").await? == 0);
        ensure!(driver.held_websocket_sends().await? == 0);

        // For the next test to find gone.
        driver.hold_websocket_sends(None).await?;
        driver.hold_fetches("").await?;
        driver.capture_clipboard().await?;
        driver.capture_downloads().await?;
        driver.mark_page().await
    }

    /// A socket opened before the driver was asked about any, and quiet since, is
    /// closed with the others.
    pub async fn a_quiet_socket(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;

        // It takes the connection and never answers.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let open = format!(
            "new WebSocket('ws://{}/').onclose = \
                 () => {{ document.documentElement.dataset.socket = 'closed'; }};",
            listener.local_addr()?
        );
        in_page(driver, &open).await?;

        driver.disconnect_websockets().await?;

        if staged() {
            driver.find_one_by("html[data-socket=closed]").await?;
        }

        Ok(())
    }

    pub async fn a_size(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;
        let (width, height) = TestDriver::PHONE;
        driver.in_frame(width, height).await
    }

    pub async fn a_closed_tab(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;
        let driver = driver.webdriver();
        let tab = driver.new_tab().await?;
        driver.close_window().await?;
        driver.switch_to_window(tab).await?;
        Ok(())
    }
}

/// Going to another address.
mod going {
    use super::*;

    /// Going to another address keeps what the page stores and the page itself.
    pub async fn in_place(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;
        let before = loaded(driver).await?;
        driver.press_nth(testid("add"), 0).await?;
        driver.wait_text(testid("count"), "1").await?;

        driver.go(&format!("{}/next", fixture.url)).await?;
        driver.wait_text(testid("path"), "/next").await?;
        driver.wait_text(testid("count"), "1").await?;
        driver.wait_text(testid("pressed"), "0").await?;
        driver.wait_text(testid("server"), &fixture.name).await?;
        ensure!((loaded(driver).await? == before) == staged());

        driver.webdriver().back().await?;
        let at = driver.webdriver().current_url().await?;
        ensure!(at.path() == "/start", "back at {at}");
        Ok(())
    }

    /// Going there as a link does keeps the application too, whatever it has
    /// running.
    pub async fn as_a_link_does(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;
        let before = loaded(driver).await?;
        driver.press_nth(testid("add"), 0).await?;
        driver.press_nth(testid("leak"), 0).await?;
        driver.wait_text(testid("pressed"), "1").await?;
        driver.mark(testid("path")).await?;

        driver.route(&format!("{}/next", fixture.url)).await?;
        driver.wait_text(testid("path"), "/next").await?;
        driver.wait_text(testid("pressed"), "1").await?;
        ensure!(driver.kept_marked(testid("path")).await? == 1);
        ensure!(loaded(driver).await? == before, "the page was loaded again");

        driver.webdriver().back().await?;
        driver.wait_text(testid("path"), "/start").await
    }

    /// Something left behind has the page loaded instead.
    pub async fn afresh_where_something_is_left(
        driver: &mut TestDriver,
        fixture: &mut App,
    ) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;
        let before = loaded(driver).await?;
        in_page(driver, "addEventListener('resize', () => {});").await?;
        driver.go(&format!("{}/next", fixture.url)).await?;
        driver.wait_text(testid("path"), "/next").await?;
        ensure!(loaded(driver).await? != before, "the page was kept");
        Ok(())
    }
}

/// The application as a phone shows it.
mod on_a_phone {
    use super::*;

    /// It is sized where it is, with what it had.
    pub async fn in_place(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;
        driver.watch_for_errors().await?;
        let before = loaded(driver).await?;
        let ordinary = size(driver).await?;
        driver.press_nth(testid("add"), 0).await?;
        driver.wait_text(testid("count"), "1").await?;

        for count in ["2", "3"] {
            driver.in_frame(390, 844).await?;
            ensure!(size(driver).await? == (390, 844));
            ensure!((loaded(driver).await? == before) == staged());
            driver.press_nth(testid("add"), 0).await?;
            driver.wait_text(testid("count"), count).await?;

            driver.leave_frame().await?;
            ensure!((loaded(driver).await? == before) == staged());
            driver.wait_text(testid("count"), count).await?;
        }

        ensure!(!staged() || size(driver).await? == ordinary);
        Ok(())
    }

    /// Another address is shown at that size, a reload keeps it, and going
    /// elsewhere leaves it.
    pub async fn at_another_address(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver, "/start").await?;

        driver.in_frame_at("/next", 390, 844).await?;
        driver.wait_text(testid("path"), "/next").await?;
        ensure!(size(driver).await? == (390, 844));

        let before = loaded(driver).await?;
        driver.reload().await?;
        driver.wait_text(testid("path"), "/next").await?;
        ensure!(loaded(driver).await? != before, "it was not loaded again");
        ensure!(size(driver).await? == (390, 844));

        driver
            .in_second_tab(async || {
                driver.wait_text(testid("path"), "/next").await?;
                ensure!(size(driver).await?.0 == 1600);
                Ok(())
            })
            .await?;
        ensure!(size(driver).await? == (390, 844));

        let before = loaded(driver).await?;
        driver.route(&format!("{}/start", fixture.url)).await?;
        driver.wait_text(testid("path"), "/start").await?;
        ensure!(size(driver).await? == (390, 844));
        ensure!(loaded(driver).await? == before, "routing loaded it again");

        driver.go(&format!("{}/start", fixture.url)).await?;
        driver.wait_text(testid("path"), "/start").await?;
        ensure!(size(driver).await?.0 == 1600);
        ensure!(driver.leave_frame().await.is_err(), "it was left already");
        Ok(())
    }
}

rehearsal::harness! {
    App;
    in_place::{one, two, three},
    left_behind::{a_timer, timers, timers_that_end, what_a_timer_leaves, stored, a_hold, a_replaced_function, replaced_functions, changed_stylesheets, stylesheets_as_they_were, late_stylesheets, disabled_stylesheets, nothing, a_mark, helpers, a_quiet_socket, a_size, a_closed_tab},
    going::{in_place, as_a_link_does, afresh_where_something_is_left},
    on_a_phone::{in_place, at_another_address},
}
