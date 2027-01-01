//! A suite whose application is reset in place between tests.
//!
//! ```text
//! cargo test -p leptos-example
//! TRUNK_BUILD_FEATURES=delegation cargo test -p leptos-example
//! ```
//!
//! It is about what is particular to Leptos. What a stage notices and clears
//! whatever the framework is tested in `examples/yew`.
//!
//! It needs `trunk` and the `wasm32-unknown-unknown` target.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rehearsal::prelude::*;
use rehearsal::{Config, Fixture, Frontend};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{Duration, sleep};

/// The application, behind a server of its own for every test.
struct App {
    url: String,
    /// What this server answers with, which no other does.
    name: String,
    /// Whether it keeps whoever asks for its name waiting.
    holding: watch::Sender<bool>,
    server: JoinHandle<()>,
}

impl Fixture for App {
    type Setup = ();

    fn config() -> Config {
        Config::default()
            .about("Browser tests of a Leptos application in a stage.")
            .frontend(Frontend::Trunk(PathBuf::from("examples/leptos")))
            .staged()
    }

    async fn start((): ()) -> Result<Self> {
        static STARTED: AtomicUsize = AtomicUsize::new(0);

        let name = format!("server-{}", STARTED.fetch_add(1, Ordering::Relaxed));
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}", listener.local_addr()?);
        let dist: Arc<Path> = rehearsal::dist()?.into();
        let answer: Arc<str> = name.as_str().into();
        let holding = watch::Sender::new(false);
        let held = holding.subscribe();

        let server = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, dist.clone(), answer.clone(), held.clone()));
            }
        });

        Ok(Self {
            url,
            name,
            holding,
            server,
        })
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
/// The page at `/undriven` is told that no test drives the browser.
async fn serve(
    mut stream: TcpStream,
    dist: Arc<Path>,
    name: Arc<str>,
    mut held: watch::Receiver<bool>,
) -> Result<()> {
    let mut request = Vec::new();

    while !request.ends_with(b"\r\n\r\n") {
        request.push(stream.read_u8().await?);
    }

    let request = String::from_utf8(request)?;
    let path = request.split(' ').nth(1).context("no path")?;
    let path = path.split_once('?').map_or(path, |(path, _)| path);

    let (kind, body) = if path == "/api/name" {
        held.wait_for(|held| !held).await?;
        ("text/plain", name.as_bytes().to_vec())
    } else if path == "/undriven" {
        let page = tokio::fs::read_to_string(dist.join("index.html")).await?;
        let told = "<head><script>\
                    Object.defineProperty(navigator, 'webdriver', { value: false });\
                    </script>";
        ("text/html", page.replace("<head>", told).into_bytes())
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
    async fn is_fresh(&self, driver: &TestDriver) -> Result<()> {
        driver.wait_text(testid("server"), &self.name).await?;
        driver.wait_text(testid("path"), "/start").await?;

        for name in ["count", "shown", "asked", "left"] {
            driver.wait_text(testid(name), "0").await?;
        }

        ensure!(said(driver).await?.is_empty(), "something happened already");
        Ok(())
    }
}

fn testid(name: &str) -> By {
    By::Css(format!("[data-test={name}]"))
}

/// Whether pages are kept, as they are but for `--fresh-pages`.
fn staged() -> bool {
    !std::env::args().any(|arg| arg == "--fresh-pages")
}

/// What `script` returns in the page.
async fn read(driver: &TestDriver, script: &str) -> Result<serde_json::Value> {
    let answer = driver.webdriver().execute(script, Vec::new()).await?;
    Ok(answer.json().clone())
}

/// What the application said on the page that happened.
async fn said(driver: &TestDriver) -> Result<Vec<String>> {
    let said = read(
        driver,
        "return ['blurred', 'cleaned', 'counted'].filter(name => name in document.body.dataset);",
    )
    .await?;
    Ok(serde_json::from_value(said)?)
}

/// When the page was loaded, which tells one load from another.
async fn loaded(driver: &TestDriver) -> Result<f64> {
    let at = read(driver, "return performance.timeOrigin;").await?;
    at.as_f64().context("when the page was loaded")
}

/// How many elements there are in the `<head>`, and the title of the page.
async fn head(driver: &TestDriver) -> Result<(u64, String)> {
    let head = read(
        driver,
        "return [document.head.childElementCount, document.title];",
    )
    .await?;
    Ok(serde_json::from_value(head)?)
}

async fn titled(driver: &TestDriver, title: &str) -> Result<()> {
    driver
        .wait_until(title, async || Ok(head(driver).await?.1 == title))
        .await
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

/// Take the application down as soon as `script` has run, and answer with what the
/// stage says is left.
///
/// It is run in an animation frame, so that the next is as far off as it can be.
async fn take_down_after(driver: &TestDriver, script: &str) -> Result<Vec<String>> {
    let script = format!(
        "const done = arguments[arguments.length - 1]; \
         requestAnimationFrame(() => {{ \
             {script}; \
             (window.wrappedJSObject ?? window).rehearsalStage.down(true) \
                 .then(left => done(JSON.parse(left))); \
         }});"
    );
    let left = driver.webdriver().execute_async(script, Vec::new()).await?;
    Ok(left.convert()?)
}

/// Each finds the application fresh, and leaves it anything but.
mod in_place {
    use super::*;

    async fn used(driver: &TestDriver, fixture: &App) -> Result<()> {
        fixture.is_fresh(driver).await?;
        driver.watch_for_errors().await?;

        for count in ["1", "2"] {
            driver.press_nth(testid("add"), 0).await?;
            driver.wait_text(testid("count"), count).await?;
        }

        titled(driver, "Counted 2").await?;
        driver.press_nth(testid("to-next"), 0).await?;
        driver.wait_text(testid("path"), "/next").await?;
        driver.find_one_by(testid("next")).await?;
        driver.ensure_no_errors().await
    }

    pub async fn one(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        used(driver, fixture).await
    }

    pub async fn two(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        used(driver, fixture).await
    }

    pub async fn three(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        used(driver, fixture).await
    }

    /// The page is the same, and nothing else of what was there is.
    pub async fn at_another_address(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver).await?;
        driver.watch_for_errors().await?;
        let before = loaded(driver).await?;
        let had = head(driver).await?;
        driver.press_nth(testid("add"), 0).await?;
        driver.wait_text(testid("count"), "1").await?;

        driver.go(&format!("{}/next", fixture.url)).await?;
        driver.find_one_by(testid("next")).await?;
        ensure!((loaded(driver).await? == before) == staged());

        // The router hears links, and hears each but once.
        let entries = read(driver, "return history.length;").await?;
        driver.press_nth(testid("to-start"), 0).await?;
        driver.wait_text(testid("count"), "0").await?;
        let entries = (entries, read(driver, "return history.length;").await?);
        ensure!(
            entries.0.as_u64().map(|n| n + 1) == entries.1.as_u64(),
            "one link made entries of {entries:?}"
        );

        // It counts each press once too.
        driver.press_nth(testid("add"), 0).await?;
        driver.wait_text(testid("count"), "1").await?;
        titled(driver, "Counted 1").await?;
        driver.press_nth(testid("add"), 0).await?;
        driver.wait_text(testid("count"), "2").await?;
        driver.webdriver().back().await?;
        driver.find_one_by(testid("next")).await?;
        ensure!(head(driver).await?.0 == had.0, "more is in the head");
        driver.ensure_no_errors().await
    }
}

/// Who hears of an event first is as it is where there is no stage.
mod order {
    use super::*;

    /// Where the link that prevents its own click leads.
    async fn led(driver: &TestDriver) -> Result<String> {
        driver.press_nth(testid("to-nowhere"), 0).await?;
        driver.find_one_by(testid("path")).await?.text().await
    }

    pub async fn of_a_click(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver).await?;
        let first = led(driver).await?;
        driver.go(&fixture.url()).await?;
        fixture.is_fresh(driver).await?;
        let reset = led(driver).await?;

        driver.route(&format!("{}/undriven", fixture.url)).await?;
        driver.reload().await?;
        driver.wait_text(testid("server"), &fixture.name).await?;
        let without = match led(driver).await?.as_str() {
            "/undriven" => String::from("/start"),
            elsewhere => elsewhere.to_owned(),
        };
        ensure!(
            first == without && reset == without,
            "it led to {first}, then to {reset}, and to {without} without a stage"
        );
        Ok(())
    }
}

/// Taking the application down.
mod down {
    use super::*;

    const PRESS: &str = "document.querySelector('[data-test=add]').click()";

    /// Everything of it is gone by the time the stage says so, cleaned up after.
    pub async fn leaves_nothing(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver).await?;
        let left = take_down_after(driver, "").await?;
        ensure!(left.is_empty(), "it left {left:?}");
        ensure!(said(driver).await? == ["cleaned"]);
        ensure!(driver.count("body *:not(script)").await? == 0);
        ensure!(driver.count("head :is(style, [name=description])").await? == 0);
        Ok(())
    }

    /// An effect that has yet to run has signals to read, or does not run.
    pub async fn with_effects_to_run(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver).await?;
        driver.watch_for_errors().await?;
        let left = take_down_after(driver, PRESS).await?;
        ensure!(left.is_empty(), "it left {left:?}");
        driver.ensure_no_errors().await
    }

    /// What is heard of a field losing the focus may read signals.
    pub async fn with_the_focus(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver).await?;
        driver.watch_for_errors().await?;
        let note = driver.find_one_by(testid("note")).await?;
        note.send_keys("noted").await?;
        let left = take_down_after(driver, "").await?;
        ensure!(left.is_empty(), "it left {left:?}");
        ensure!(said(driver).await? == ["blurred", "cleaned"]);
        driver.ensure_no_errors().await
    }

    /// An answer that comes once its resource was disposed of goes nowhere.
    pub async fn with_an_answer_to_come(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver).await?;
        driver.watch_for_errors().await?;
        fixture.holding.send_replace(true);
        driver.press_nth(testid("ask"), 0).await?;

        let answered = async {
            // Well after the application is gone, and before the stage gives up.
            sleep(Duration::from_millis(150)).await;
            fixture.holding.send_replace(false);
        };
        let (left, ()) = tokio::join!(take_down_after(driver, ""), answered);
        let left = left?;
        ensure!(left.is_empty(), "it left {left:?}");
        driver.ensure_no_errors().await
    }

    /// One that does not come in time has the page loaded afresh.
    pub async fn with_no_answer(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver).await?;
        fixture.holding.send_replace(true);
        driver.press_nth(testid("ask"), 0).await?;
        let left = take_down_after(driver, "").await?;
        let request = format!(
            "a request to {}",
            driver.address(&format!("{}/api/name", fixture.url))
        );
        ensure!(left == [request.as_str(); 2], "it left {left:?}");
        Ok(())
    }

    /// The router waits for a frame before a query signal is in the address, and
    /// takes no other until it has come.
    pub async fn with_a_query_to_set(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        const SHOW: &str = "document.querySelector('[data-test=show]').click()";

        fixture.is_fresh(driver).await?;
        let before = loaded(driver).await?;
        let left = take_down_after(driver, SHOW).await?;
        ensure!(left.is_empty(), "it left {left:?}");

        driver.go(&fixture.url()).await?;
        fixture.is_fresh(driver).await?;
        ensure!((loaded(driver).await? == before) == staged());
        driver.press_nth(testid("show"), 0).await?;
        driver.wait_text(testid("shown"), "1").await
    }

    /// What the application hears itself is told from what Leptos and its router do.
    pub async fn with_a_listener(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver).await?;

        for (script, left) in [
            (
                "addEventListener('click', () => {});",
                "a click listener on the window",
            ),
            (
                "addEventListener('keydown', () => {});",
                "a keydown listener on the window",
            ),
            (
                "addEventListener('popstate', () => {});",
                "a popstate listener on the window",
            ),
        ] {
            in_page(driver, script).await?;
            let said = take_down_after(driver, "").await?;
            ensure!(said == [left], "{script} left {said:?}");
            driver.reload().await?;
            driver.wait_text(testid("server"), &fixture.name).await?;
        }

        Ok(())
    }
}

/// Where no test drives the browser.
mod undriven {
    use super::*;

    /// The application is there, and nothing to reset it through.
    pub async fn shows_its_children(driver: &mut TestDriver, fixture: &mut App) -> Result<()> {
        fixture.is_fresh(driver).await?;
        driver.route(&format!("{}/undriven", fixture.url)).await?;
        driver.reload().await?;
        driver.wait_text(testid("server"), &fixture.name).await?;
        driver.press_nth(testid("add"), 0).await?;
        driver.wait_text(testid("count"), "1").await?;
        let staged = read(
            driver,
            "return 'rehearsalStage' in (window.wrappedJSObject ?? window);",
        )
        .await?;
        ensure!(staged == false, "it can be reset");
        Ok(())
    }
}

rehearsal::harness! {
    App;
    in_place::{one, two, three, at_another_address},
    order::{of_a_click},
    down::{leaves_nothing, with_effects_to_run, with_the_focus, with_an_answer_to_come, with_no_answer, with_a_query_to_set, with_a_listener},
    undriven::{shows_its_children},
}
