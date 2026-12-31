//! [`TestDriver`], the browser a test is handed, and its methods group by
//! group.

use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Result, bail, ensure};
use thirtyfour::prelude::*;
use tokio::time::{self, Duration};

use crate::direct::Direct;
use crate::finding::common;
use crate::page_log::PageLog;
use crate::{Holding, IntoBy, TestElement, Waiting};

mod attributes;
mod canvas;
mod capture;
mod drag;
mod files;
mod input;
mod keyboard;
mod marks;
mod navigation;
mod pointer;
mod scripts;
mod scroll;
mod sockets;
mod storage;
mod style;
pub(crate) mod viewport;
mod wheel;

pub use self::canvas::CanvasSize;

/// Bind `keep` in a page script to what remembers the property `name` of `of`,
/// and answers with a function that puts it back.
///
/// What a method of [`TestDriver`] leaves in the page is under a name of its own
/// on `window` starting with `__e2e`. Where the page can be put back as it was,
/// that has an `undo`, which does so, takes the name away and answers with an
/// empty string. Otherwise it changes nothing, and answers with what is in the
/// way. A stage calls it before the application is taken down.
macro_rules! keep {
    () => {
        "const keep = (of, name) => { \
             const own = Object.getOwnPropertyDescriptor(of, name); \
             return () => { delete of[name]; if (own) Object.defineProperty(of, name, own); }; \
         }; "
    };
}

use keep;

/// A number handed to a page script as an argument, refused unless it is
/// finite: JSON has no infinity or NaN, so the page would read `null` instead.
fn finite(what: &str, value: f64) -> Result<serde_json::Value> {
    ensure!(value.is_finite(), "{what} must be finite, not {value}");
    Ok(serde_json::json!(value))
}

/// Wrapper for `WebDriver` which adds convenience methods for testing.
pub struct TestDriver {
    pub(crate) inner: WebDriver,
    pub(crate) downloads: tempfile::TempDir,
    pub(crate) wait_timeout: Duration,
    pub(crate) load_timeout: Duration,
    pub(crate) waiting: Waiting,
    /// Whether this test asked for [`TestDriver::watch_for_errors`], so the
    /// helpers that navigate know to watch the page they arrive at too.
    pub(crate) watching: AtomicBool,
    /// What pages this test has since navigated away from threw while it
    /// watched them, oldest first.
    pub(crate) threw_before: Mutex<Vec<String>>,
    pub(crate) holding: Holding,
    /// What presses in place of the browser's driver, where that is quicker.
    pub(crate) direct: Option<Direct>,
    /// The address the page is loaded through, while the suite is
    /// [staged](crate::Config::staged).
    pub(crate) forward: Option<crate::stage::Forward>,
    /// What sizes a page without a frame, where the suite is
    /// [staged](crate::Config::staged) and the browser can.
    pub(crate) viewport: Option<self::viewport::Viewport>,
    /// What hears the errors of every page, where the suite is
    /// [staged](crate::Config::staged) and the browser tells of them.
    pub(crate) log: Option<PageLog>,
}

impl TestDriver {
    /// Files saved by this browser, cleared before each test and removed when it closes.
    pub fn downloads(&self) -> &std::path::Path {
        self.downloads.path()
    }

    /// **`url`, an address on the fixture, as the page is loaded from it.**
    ///
    /// The two differ only where the suite is [staged](crate::Config::staged),
    /// which is when to go through this for [`TestDriver::webdriver`].
    pub fn address(&self, url: &str) -> String {
        let through = self
            .forward
            .as_ref()
            .zip(url.parse().ok())
            .and_then(|(forward, url)| forward.through(&url));

        match through {
            Some(url) => url.into(),
            None => url.to_owned(),
        }
    }

    /// What this browser's test was last waiting for, for the runner to hang
    /// off a report of giving up on it.
    pub(crate) fn waiting(&self) -> Waiting {
        self.waiting.clone()
    }

    pub(crate) fn threw_before(&self) -> MutexGuard<'_, Vec<String>> {
        self.threw_before
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The WebDriver session underneath, for what this wrapper has no method
    /// for.
    pub fn webdriver(&self) -> &WebDriver {
        &self.inner
    }

    /// How long one observation of a page that is already up may take to
    /// agree: the deadline [`Self::wait_until`] and the finds wait against.
    pub fn wait_timeout(&self) -> Duration {
        self.wait_timeout
    }

    /// How long the first look at a page may take: the browser starting, the
    /// bundle being fetched, the wasm compiled, none of which has happened
    /// when a page is first asked for.
    pub fn load_timeout(&self) -> Duration {
        self.load_timeout
    }

    /// **Run `function`, a JavaScript function's source, as the page's own
    /// script**, called with `args`.
    ///
    /// A WebDriver script runs apart from the page in some browsers (Firefox
    /// runs it in a sandbox), so what it puts on `window` or a prototype is
    /// not what the page sees. A `<script>` element added to the document
    /// runs as the page, and runs at once; it cannot read `arguments`, so the
    /// call it makes is built in the page, with `args` as JSON.
    ///
    /// Fails if the page's Content-Security-Policy kept the script from
    /// running, or if `function` threw. Neither reaches WebDriver by itself,
    /// so the script leaves its outcome in an attribute of its own element,
    /// which both sides of the sandbox can read.
    async fn inject(&self, function: &str, args: Vec<serde_json::Value>) -> Result<()> {
        let script = "const [source, args] = arguments; \
             const inject = document.createElement('script'); \
             inject.textContent = `{ \
                 const script = document.currentScript; \
                 try { \
                     (${source})(...${JSON.stringify(args)}); \
                     script.setAttribute('data-outcome', 'finished'); \
                 } catch (e) { \
                     script.setAttribute('data-outcome', 'threw ' + e); \
                 } \
             }`; \
             document.documentElement.appendChild(inject); \
             inject.remove(); \
             return inject.getAttribute('data-outcome');";

        let outcome = self
            .inner
            .execute(
                script,
                vec![serde_json::json!(function), serde_json::json!(args)],
            )
            .await?;

        match outcome.json().as_str() {
            Some("finished") => Ok(()),
            Some(threw) => bail!("a script injected into the page {threw}"),
            None => bail!(
                "a script injected into the page did not run, most likely because the page's \
                 Content-Security-Policy forbids inline scripts"
            ),
        }
    }

    common!();
}
