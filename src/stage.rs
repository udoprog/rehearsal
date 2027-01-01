//! **Resetting an application in the page it is already in**, for a suite that
//! is [staged](crate::Config::staged).
//!
//! The page's half is `window.rehearsalStage`, which `rehearsal-stage` puts there
//! for the stages in `rehearsal-yew023` and `rehearsal-leptos08`. It has two
//! functions, both answering with a promise:
//!
//! * `down(keep)` takes the application down, and answers with a JSON array of
//!   what it left behind, in words. What the browser stores for the page is
//!   cleared unless `keep`.
//! * `up(path, push)` shows it afresh at `path`, in a history entry of its own
//!   where `push`, and answers once it is there.
//!
//! The page outlives the server it came from, so it is loaded through a
//! [`Forward`]: one address that leads to the server of the test under way.
//!
//! A page may answer neither: its application or the browser may never be done, or
//! it has a script that does not end. Drivers take no other command meanwhile, and
//! chromedriver none over WebDriver BiDi either. So a call has the page answer
//! within [`ANSWER`] whatever comes of it, and a page that does not do even that
//! is [`Stuck`], which only another browser gets past.
//!
//! What a browser keeps of a server's answers goes by the address, so it is made
//! to [`forget`] them before another server is behind it.

use std::cmp::Reverse;
use std::collections::HashSet;
use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result, ensure};
use reqwest::Url;
use thirtyfour::WebDriver;
use thirtyfour::error::WebDriverResult;
use thirtyfour::session::scriptret::ScriptRet;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::{self, Duration};

use crate::Engine;

/// The most history entries a page may have and still be kept for another test.
///
/// A page cannot shorten its history, so what every test pushes adds up. A
/// browser that is full drops the oldest entry for each new one, so this leaves
/// a test at least half of what it keeps.
pub(crate) fn history_limit(engine: Engine) -> u64 {
    engine.history_entries() / 2
}

/// How long the page may take to take the application down or to show it. A
/// stage gives up on what the browser does not answer well before.
const ANSWER: Duration = Duration::from_secs(5);

/// How much longer the page has to say that it took too long.
const LATE: Duration = Duration::from_secs(2);

/// The page does not answer, and holds up every other command to the browser.
#[derive(Debug)]
pub(crate) struct Stuck;

impl std::fmt::Display for Stuck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a page that does not answer")
    }
}

impl std::error::Error for Stuck {}

/// What the page answered to `command`, or [`Stuck`].
async fn answer(
    command: impl Future<Output = WebDriverResult<ScriptRet>>,
) -> Result<serde_json::Value> {
    let answer = time::timeout(ANSWER + LATE, command)
        .await
        .map_err(|_| Stuck)??;
    Ok(answer.json().clone())
}

/// Run a `script!`. It answers `true` once it has taken [`ANSWER`], by a timer
/// that the page cannot have replaced or cancelled.
async fn call(
    driver: &WebDriver,
    script: &str,
    args: Vec<serde_json::Value>,
) -> Result<serde_json::Value> {
    let late = format!(
        "const late = AbortSignal.timeout({}); \
         late.onabort = () => arguments[arguments.length - 1](true); ",
        ANSWER.as_millis()
    );

    answer(driver.execute_async(late + script, args)).await
}

/// Binds `stage` to the page's half, or to nothing where there is none, and
/// `done` to what answers the call. Firefox shows a WebDriver script the page's
/// own properties only through `wrappedJSObject`.
macro_rules! script {
    ($script:literal) => {
        concat!(
            "const done = arguments[arguments.length - 1]; \
             const stage = (window.wrappedJSObject ?? window).rehearsalStage; \
             if (!stage) { done(null); return; } ",
            $script
        )
    };
}

/// Take the application down. Answers with what is left of it or of the test
/// before, or `None` where the page has no stage.
///
/// What the methods of [`TestDriver`](crate::TestDriver) put on the page is
/// undone first, where it can be. They may lie over one another, so that goes on
/// for as long as it gets anywhere.
///
/// What a test put on the page through WebDriver is out of the page's own sight
/// in Firefox, so it is looked for here. What its waits left is taken away.
pub(crate) async fn down(driver: &WebDriver, keep: bool) -> Result<Option<Vec<String>>> {
    let script = script!(
        "const page = window.wrappedJSObject ?? window; \
                 const ours = () => [...new Set([page, window, document, WebSocket] \
                     .flatMap(on => Object.getOwnPropertyNames(on)) \
                     .filter(name => name.startsWith('__e2e')))]; \
                 let kept; \
                 for (let undone = true; undone;) { \
                     undone = false; \
                     kept = ours().map(name => { \
                         const undo = (page[name] ?? window[name])?.undo; \
                         const why = undo ? undo() : `the test's own ${name}`; \
                         if (why === '') undone = true; \
                         return why; \
                     }); \
                 } \
                 if (kept.length > 0) { \
                     done(JSON.stringify(kept)); \
                     return; \
                 } \
                 stage.down(arguments[0]).then( \
                     left => done(left), \
                     error => done(JSON.stringify([`an error: ${error}`])));"
    );
    let script = format!("{}{script}", crate::waking::STOP);
    let answer = call(driver, &script, vec![serde_json::json!(keep)])
        .await
        .context("taking the application down")?;

    if answer == true {
        let late = format!(
            "a page still taking the application down after {} s",
            ANSWER.as_secs()
        );
        return Ok(Some(vec![late]));
    }

    let Some(left) = answer.as_str() else {
        return Ok(None);
    };

    Ok(Some(
        serde_json::from_str(left).context("what the application left behind")?,
    ))
}

/// What became of showing the application again.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Shown {
    Yes,
    /// The page has no stage.
    NoStage,
    /// It was not there in time.
    Late,
}

/// Show the application afresh at `path`.
pub(crate) async fn up(driver: &WebDriver, path: &str, push: bool) -> Result<Shown> {
    let script = script!(
        "stage.up(arguments[0], arguments[1]).then( \
             () => done(''), error => done(String(error)));"
    );
    let args = vec![serde_json::json!(path), serde_json::json!(push)];
    let answer = call(driver, script, args)
        .await
        .context("showing the application again")?;

    if answer == true {
        return Ok(Shown::Late);
    }

    let Some(error) = answer.as_str() else {
        return Ok(Shown::NoStage);
    };

    ensure!(
        error.is_empty(),
        "showing the application again failed: {error}"
    );
    Ok(Shown::Yes)
}

/// How many reasons for loading pages afresh are named.
const REASONS: usize = 3;

/// The most characters of a reason that are said.
const REASON_LENGTH: usize = 100;

static PAGES: Mutex<Pages> = Mutex::new(Pages::new());

/// What this run did between tests in a staged browser.
pub(crate) fn pages() -> MutexGuard<'static, Pages> {
    PAGES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How many pages were kept from one test to the next, and why others were not.
pub(crate) struct Pages {
    kept: usize,
    afresh: usize,
    reasons: Vec<Reason>,
}

struct Reason {
    /// What it has in common with those counted as the same.
    general: String,
    said: String,
    pages: usize,
}

impl Pages {
    const fn new() -> Self {
        Self {
            kept: 0,
            afresh: 0,
            reasons: Vec::new(),
        }
    }

    pub(crate) fn keep(&mut self) {
        self.kept += 1;
    }

    /// Count a page loaded afresh for all of `reasons`, each of them once.
    pub(crate) fn load<'a>(&mut self, reasons: impl IntoIterator<Item = &'a str>) {
        self.afresh += 1;
        let mut counted = HashSet::new();

        for said in reasons {
            let line = said.lines().next().unwrap_or_default();
            let said = line.chars().take(REASON_LENGTH).collect::<String>();
            let general = general(&said);
            let first = counted.insert(general.clone());

            match self.reasons.iter_mut().find(|r| r.general == general) {
                Some(reason) => {
                    reason.pages += usize::from(first);

                    if reason.said != said {
                        reason.said = general;
                    }
                }
                None => self.reasons.push(Reason {
                    general,
                    said,
                    pages: 1,
                }),
            }
        }
    }

    /// What to say of it at the end of the run, where there is anything to.
    pub(crate) fn summary(&self) -> Option<String> {
        if self.afresh == 0 {
            return None;
        }

        let mut reasons = self.reasons.iter().collect::<Vec<_>>();
        reasons.sort_by_key(|reason| Reverse(reason.pages));

        let mut said = reasons
            .iter()
            .take(REASONS)
            .map(|reason| format!("{} ({})", reason.said, reason.pages))
            .collect::<Vec<_>>();

        if let Some(more @ 1..) = reasons.len().checked_sub(REASONS) {
            said.push(format!("and {more} more"));
        }

        Some(format!(
            "{} of {} pages loaded afresh between tests: {}",
            self.afresh,
            self.kept + self.afresh,
            said.join(", ")
        ))
    }
}

/// `said` without the addresses and numbers in it.
fn general(said: &str) -> String {
    let general = |word| match word {
        word if str::contains(word, "://") || word.starts_with('/') => "…",
        word if word.starts_with(|c: char| c.is_ascii_digit()) && word.parse::<f64>().is_ok() => {
            "…"
        }
        word => word,
    };

    said.split(' ').map(general).collect::<Vec<_>>().join(" ")
}

/// How many history entries the page has.
pub(crate) async fn history(driver: &WebDriver) -> Result<u64> {
    answer(driver.execute("return history.length;", Vec::new()))
        .await
        .context("reading the length of the page's history")?
        .as_u64()
        .context("the length of the page's history is not a number")
}

/// Have the browser forget every answer it keeps from the address of `forward`,
/// which the page is at. Answers `false` where it may not have.
///
/// Telling it to ask the server every time would not do: in Firefox, what a
/// worker fetches is then still taken from what is kept.
pub(crate) async fn forget(
    driver: &WebDriver,
    engine: Engine,
    forward: &mut Forward,
) -> Result<bool> {
    match engine {
        Engine::Chrome => {
            driver
                .cdp()
                .network()
                .clear_browser_cache()
                .await
                .context("clearing the browser's cache")?;
            Ok(true)
        }
        Engine::Firefox => forward.forget(driver).await,
    }
}

/// The path, query and fragment of `url`.
pub(crate) fn path(url: &Url) -> &str {
    url.as_str()
        .get(url.origin().ascii_serialization().len()..)
        .filter(|path| path.starts_with('/'))
        .unwrap_or("/")
}

/// One address on this machine that leads to whichever server it is pointed at.
pub(crate) struct Forward {
    /// Where the browser goes, with nothing after the port.
    base: Url,
    /// The server a connection is taken to, and the address it is known by.
    to: watch::Sender<SocketAddr>,
    from: Url,
    /// The browser was seen to forget what it keeps from here.
    forgets: bool,
    accepting: JoinHandle<()>,
}

impl Forward {
    /// An address leading to the server `url` names, or `None` where that is
    /// not one a page can be loaded from through another: it has to be plain
    /// HTTP on this machine.
    pub(crate) async fn open(url: &Url) -> Result<Option<Self>> {
        let Some(server) = local(url).await else {
            return Ok(None);
        };

        // The same address family, and below the same name, since cookies go
        // by the name and not by the port.
        let listener = TcpListener::bind((server.ip(), 0))
            .await
            .context("opening an address for the page")?;

        let mut base = url.clone();
        base.set_path("");
        base.set_query(None);
        base.set_fragment(None);
        ensure!(
            base.set_port(Some(listener.local_addr()?.port())).is_ok(),
            "{url} cannot have a port"
        );

        let (to, pointed) = watch::channel(server);

        Ok(Some(Self {
            base,
            to,
            from: url.clone(),
            forgets: false,
            accepting: tokio::spawn(accept(listener, pointed)),
        }))
    }

    /// Lead to the server `url` names from now on, cutting what is still
    /// connected to the one before. Answers `false`, changing nothing, where
    /// this address cannot stand for it.
    pub(crate) async fn point(&mut self, url: &Url) -> bool {
        if url.host() != self.from.host() {
            return false;
        }

        let Some(server) = local(url).await else {
            return false;
        };

        self.to.send_replace(server);
        self.from = url.clone();
        true
    }

    /// Lead to a server that has the browser forget what it keeps from this
    /// address, for as long as the page takes to ask it. Answers `false` where
    /// the browser does not do so, or the page may not ask.
    async fn forget(&mut self, driver: &WebDriver) -> Result<bool> {
        let server = *self.to.borrow();
        let listener = TcpListener::bind((server.ip(), 0))
            .await
            .context("opening an address to clear the cache from")?;
        self.to.send_replace(listener.local_addr()?);

        let answer = tokio::select! {
            answer = answer(driver.execute_async(FORGET, vec![serde_json::json!(!self.forgets)])) => answer,
            never = clear_site_data(listener) => match never {},
        };

        self.to.send_replace(server);

        let answer = answer.context("clearing the browser's cache")?;
        self.forgets = answer == true;
        Ok(self.forgets)
    }

    /// `url` as the page is to be loaded from, where it is on the server this
    /// leads to.
    pub(crate) fn through(&self, url: &Url) -> Option<Url> {
        if url.origin() != self.from.origin() {
            return self.is_at(url).then(|| url.clone());
        }

        let mut through = url.clone();
        through.set_port(self.base.port()).ok()?;
        Some(through)
    }

    #[cfg(test)]
    pub(crate) fn base(&self) -> &Url {
        &self.base
    }

    /// Whether `url` is at this address.
    pub(crate) fn is_at(&self, url: &Url) -> bool {
        url.origin() == self.base.origin()
    }
}

impl Drop for Forward {
    fn drop(&mut self) {
        // What is connected ends with `to`.
        self.accepting.abort();
    }
}

/// The address of the server `url` names, where that is plain HTTP on this
/// machine.
async fn local(url: &Url) -> Option<SocketAddr> {
    if url.scheme() != "http" {
        return None;
    }

    let host = url.host_str()?.trim_matches(['[', ']']);
    let port = url.port_or_known_default()?;

    for server in tokio::net::lookup_host((host, port)).await.ok()? {
        // A name may stand for both families, and the server listen on one.
        if server.ip().is_loopback() && TcpStream::connect(server).await.is_ok() {
            return Some(server);
        }
    }

    None
}

/// Have [`clear_site_data`] make the browser forget what it keeps, and answer
/// whether it did. To check, which is asked for by the argument, it is given
/// something to keep first: a browser says nothing where it takes no notice, as
/// Firefox does of a page whose host is not known to be this machine.
const FORGET: &str = "\
    const [check, done] = arguments; \
    (async () => { \
        if (check) await fetch('/keep', { cache: 'reload' }); \
        await fetch('/forget', { cache: 'no-store' }); \
        if (!check) return true; \
        const kept = { cache: 'only-if-cached', mode: 'same-origin' }; \
        return await fetch('/keep', kept).then(got => !got.ok, () => true); \
    })().then(done, () => done(false));";

/// Answer whoever connects to `listener` that everything kept from there is to
/// be forgotten, or for `/keep` with something to keep.
async fn clear_site_data(listener: TcpListener) -> Infallible {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                // Ends once the address leads elsewhere, which cuts it.
                tokio::spawn(clear(stream));
            }
            Err(error) => {
                tracing::debug!(%error, "accepting a connection to clear the cache");
                time::sleep(Duration::from_millis(10)).await;
            }
        }
    }
}

async fn clear(mut stream: TcpStream) -> std::io::Result<()> {
    let mut request = Vec::new();

    while !request.ends_with(b"\r\n\r\n") {
        if stream.read_buf(&mut request).await? == 0 {
            return Ok(());
        }
    }

    let header = match request.starts_with(b"GET /keep ") {
        true => "cache-control: max-age=3600",
        false => "cache-control: no-store\r\nclear-site-data: \"cache\"",
    };

    let answer =
        format!("HTTP/1.1 200 OK\r\n{header}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
    stream.write_all(answer.as_bytes()).await
}

async fn accept(listener: TcpListener, pointed: watch::Receiver<SocketAddr>) {
    loop {
        match listener.accept().await {
            Ok((near, _)) => {
                tokio::spawn(carry(near, pointed.clone()));
            }
            Err(error) => {
                tracing::debug!(%error, "accepting a connection for the page");
                // Out of descriptors, say, which does not pass at once.
                time::sleep(Duration::from_millis(10)).await;
            }
        }
    }
}

/// Carry one connection for as long as the server it was made to is the one
/// pointed at.
async fn carry(mut near: TcpStream, mut pointed: watch::Receiver<SocketAddr>) {
    let server = *pointed.borrow_and_update();

    let carried = async {
        let mut far = TcpStream::connect(server).await?;
        near.set_nodelay(true)?;
        far.set_nodelay(true)?;
        tokio::io::copy_bidirectional(&mut near, &mut far).await
    };

    tokio::select! {
        _ = pointed.changed() => {}
        // One end going away is how most connections end.
        _ = carried => {}
    }
}

#[cfg(test)]
mod tests {
    use anyhow::{Context, Result};
    use reqwest::Url;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    use super::{Forward, Pages, path};

    #[test]
    fn a_run_that_kept_every_page_has_nothing_to_say() {
        let mut pages = Pages::new();
        assert_eq!(pages.summary(), None);
        pages.keep();
        assert_eq!(pages.summary(), None);
    }

    #[test]
    fn pages_loaded_afresh_are_counted_by_reason() {
        let mut pages = Pages::new();
        pages.keep();
        pages.load(["fetch replaced"]);

        for _ in 0..2 {
            pages.load(["a timeout of 10000 ms", "a timeout of 10000 ms"]);
        }

        assert_eq!(
            pages.summary().as_deref(),
            Some(
                "3 of 4 pages loaded afresh between tests: \
                 a timeout of 10000 ms (2), fetch replaced (1)"
            )
        );
    }

    #[test]
    fn reasons_that_differ_in_an_address_or_a_number_are_one() {
        let mut pages = Pages::new();
        pages.load(["a socket to ws://127.0.0.1:1/a", "a timeout of 600 ms"]);
        pages.load(["a socket to ws://127.0.0.1:2/a", "a timeout of 700.5 ms"]);
        pages.load(["a socket to ws://127.0.0.1:2/a", "a request to /a"]);
        pages.load(["an error: it\nfailed", "a global a1"]);

        assert_eq!(
            pages.summary().as_deref(),
            Some(
                "4 of 4 pages loaded afresh between tests: a socket to … (3), \
                 a timeout of … ms (2), a request to /a (1), and 2 more"
            )
        );
    }

    /// A server that says `name` to whoever connects, and holds on.
    async fn server(name: &'static str) -> Result<Url> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/start?a=b#c", listener.local_addr()?);

        tokio::spawn(async move {
            let mut held = Vec::new();

            while let Ok((mut stream, _)) = listener.accept().await {
                _ = stream.write_all(name.as_bytes()).await;
                held.push(stream);
            }
        });

        Ok(url.parse()?)
    }

    async fn connect(forward: &Forward) -> Result<TcpStream> {
        let port = forward.base.port().context("a port")?;
        Ok(TcpStream::connect(("127.0.0.1", port)).await?)
    }

    async fn hear(stream: &mut TcpStream) -> Result<String> {
        let mut said = [0; 3];
        stream.read_exact(&mut said).await?;
        Ok(String::from_utf8(said.to_vec())?)
    }

    #[tokio::test]
    async fn an_address_leads_to_the_server_it_is_pointed_at_and_cuts_the_last() -> Result<()> {
        let one = server("one").await?;
        let two = server("two").await?;
        let mut forward = Forward::open(&one).await?.context("a local address")?;

        let mut old = connect(&forward).await?;
        assert_eq!(hear(&mut old).await?, "one");

        assert!(forward.point(&two).await);
        assert_eq!(old.read(&mut [0; 1]).await.unwrap_or(0), 0);

        let mut new = connect(&forward).await?;
        assert_eq!(hear(&mut new).await?, "two");
        Ok(())
    }

    #[tokio::test]
    async fn only_the_server_under_test_goes_through_the_address() -> Result<()> {
        let one = server("one").await?;
        let two = server("two").await?;
        let forward = Forward::open(&one).await?.context("a local address")?;

        let through = forward.through(&one).context("the server's own address")?;
        assert!(forward.is_at(&through));
        assert_eq!(path(&through), "/start?a=b#c");
        assert_eq!(forward.through(&through), Some(through));
        assert_eq!(forward.through(&two), None);
        Ok(())
    }

    #[tokio::test]
    async fn a_page_from_elsewhere_has_no_address_here() -> Result<()> {
        for url in [
            "https://127.0.0.1:1/",
            "data:text/html,",
            "http://192.0.2.1/",
        ] {
            assert!(Forward::open(&url.parse()?).await?.is_none(), "{url}");
        }

        Ok(())
    }
}
