//! [`TestDriver`], the browser a test is handed, and its methods group by
//! group.

use std::sync::atomic::{AtomicBool, AtomicUsize};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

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
    /// How many pages this browser has loaded, but for those a page went to by
    /// itself.
    pub(crate) loads: Arc<AtomicUsize>,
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

    /// [`finding::read`](crate::finding::read) of the page this driver is on.
    async fn read(&self, script: &str, args: Vec<serde_json::Value>) -> Result<serde_json::Value> {
        crate::finding::read(self.inner.handle(), script, args).await
    }

    /// **Run `function`, a JavaScript function's source, to change what the
    /// page's own scripts see**, called with `args`.
    ///
    /// It runs as a WebDriver script, which no Content-Security-Policy keeps
    /// out. Firefox runs those in a sandbox: `window`, and what is reached
    /// through it, is the page's, but JavaScript's own globals, such as `Error`
    /// and `Promise`, are the sandbox's. What the page hands over is therefore
    /// compared with `window.Error`, and what it is handed is made with
    /// `window.Promise`.
    async fn inject(&self, function: &str, args: Vec<serde_json::Value>) -> Result<()> {
        let script = format!(
            "try {{ ({function})(...arguments); return null; }} \
             catch (e) {{ return String(e); }}"
        );

        let threw = self.inner.execute(script, args).await?;

        match threw.json().as_str() {
            Some(threw) => bail!("a script injected into the page threw {threw}"),
            None => Ok(()),
        }
    }

    common!();
}
