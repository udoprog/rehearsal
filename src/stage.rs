//! **Resetting an application in the page it is already in**, for a suite that
//! is [staged](crate::Config::staged).
//!
//! The page's half is `window.rehearsalStage`, which a stage such as the one in
//! `rehearsal-yew023` puts there. It has two functions, both answering with a
//! promise:
//!
//! * `down(keep)` takes the application down, and answers with a JSON array of
//!   what it left behind, in words. What the browser stores for the page is
//!   cleared unless `keep`.
//! * `up(path, push)` shows it afresh at `path`, in a history entry of its own
//!   where `push`, and answers once it is there.
//!
//! The page outlives the server it came from, so it is loaded through a
//! [`Forward`]: one address that leads to the server of the test under way.

use std::net::SocketAddr;

use anyhow::{Context, Result, ensure};
use reqwest::Url;
use thirtyfour::WebDriver;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// The most history entries a page may have and still be kept for another test.
///
/// A page cannot shorten its history, so what every test pushes adds up. Firefox
/// keeps 50 entries and then drops the oldest for each new one, so this leaves a
/// test at least half of them.
pub(crate) const HISTORY_LIMIT: u64 = 25;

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
/// What a test put on the page through WebDriver is out of the page's own sight
/// in Firefox, so it is looked for here. What its waits left is taken away.
pub(crate) async fn down(driver: &WebDriver, keep: bool) -> Result<Option<Vec<String>>> {
    let script = script!(
        "const ours = [window, document, WebSocket] \
                     .flatMap(on => Object.getOwnPropertyNames(on)) \
                     .filter(name => name.startsWith('__e2e')); \
                 if (ours.length > 0) { \
                     done(JSON.stringify(ours.map(name => `the test's own ${name}`))); \
                     return; \
                 } \
                 stage.down(arguments[0]).then( \
                     left => done(left), \
                     error => done(JSON.stringify([`an error: ${error}`])));"
    );
    let answer = driver
        .execute_async(
            format!("{}{script}", crate::waking::STOP),
            vec![serde_json::json!(keep)],
        )
        .await
        .context("taking the application down")?;

    let Some(left) = answer.json().as_str() else {
        return Ok(None);
    };

    Ok(Some(
        serde_json::from_str(left).context("what the application left behind")?,
    ))
}

/// Show the application afresh at `path`. Answers `false` where the page has no
/// stage.
pub(crate) async fn up(driver: &WebDriver, path: &str, push: bool) -> Result<bool> {
    let answer = driver
        .execute_async(
            script!(
                "stage.up(arguments[0], arguments[1]).then( \
                     () => done(''), error => done(String(error)));"
            ),
            vec![serde_json::json!(path), serde_json::json!(push)],
        )
        .await
        .context("showing the application again")?;

    let Some(error) = answer.json().as_str() else {
        return Ok(false);
    };

    ensure!(
        error.is_empty(),
        "showing the application again failed: {error}"
    );
    Ok(true)
}

/// How many history entries the page has.
pub(crate) async fn history(driver: &WebDriver) -> Result<u64> {
    driver
        .execute("return history.length;", Vec::new())
        .await
        .context("reading the length of the page's history")?
        .json()
        .as_u64()
        .context("the length of the page's history is not a number")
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

async fn accept(listener: TcpListener, pointed: watch::Receiver<SocketAddr>) {
    loop {
        match listener.accept().await {
            Ok((near, _)) => {
                tokio::spawn(carry(near, pointed.clone()));
            }
            Err(error) => {
                tracing::debug!(%error, "accepting a connection for the page");
                // Out of descriptors, say, which does not pass at once.
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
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

    use super::{Forward, path};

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
