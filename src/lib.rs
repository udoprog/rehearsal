//! [<img alt="github" src="https://img.shields.io/badge/github-udoprog/rehearsal-8da0cb?style=for-the-badge&logo=github" height="20">](https://github.com/udoprog/rehearsal)
//! [<img alt="crates.io" src="https://img.shields.io/crates/v/rehearsal.svg?style=for-the-badge&color=fc8d62&logo=rust" height="20">](https://crates.io/crates/rehearsal)
//! [<img alt="docs.rs" src="https://img.shields.io/badge/docs.rs-rehearsal-66c2a5?style=for-the-badge&logoColor=white&logo=data:image/svg+xml;base64,PHN2ZyByb2xlPSJpbWciIHhtbG5zPSJodHRwOi8vd3d3LnczLm9yZy8yMDAwL3N2ZyIgdmlld0JveD0iMCAwIDUxMiA1MTIiPjxwYXRoIGZpbGw9IiNmNWY1ZjUiIGQ9Ik00ODguNiAyNTAuMkwzOTIgMjE0VjEwNS41YzAtMTUtOS4zLTI4LjQtMjMuNC0zMy43bC0xMDAtMzcuNWMtOC4xLTMuMS0xNy4xLTMuMS0yNS4zIDBsLTEwMCAzNy41Yy0xNC4xIDUuMy0yMy40IDE4LjctMjMuNCAzMy43VjIxNGwtOTYuNiAzNi4yQzkuMyAyNTUuNSAwIDI2OC45IDAgMjgzLjlWMzk0YzAgMTMuNiA3LjcgMjYuMSAxOS45IDMyLjJsMTAwIDUwYzEwLjEgNS4xIDIyLjEgNS4xIDMyLjIgMGwxMDMuOS01MiAxMDMuOSA1MmMxMC4xIDUuMSAyMi4xIDUuMSAzMi4yIDBsMTAwLTUwYzEyLjItNi4xIDE5LjktMTguNiAxOS45LTMyLjJWMjgzLjljMC0xNS05LjMtMjguNC0yMy40LTMzLjd6TTM1OCAyMTQuOGwtODUgMzEuOXYtNjguMmw4NS0zN3Y3My4zek0xNTQgMTA0LjFsMTAyLTM4LjIgMTAyIDM4LjJ2LjZsLTEwMiA0MS40LTEwMi00MS40di0uNnptODQgMjkxLjFsLTg1IDQyLjV2LTc5LjFsODUtMzguOHY3NS40em0wLTExMmwtMTAyIDQxLjQtMTAyLTQxLjR2LS42bDEwMi0zOC4yIDEwMiAzOC4ydi42em0yNDAgMTEybC04NSA0Mi41di03OS4xbDg1LTM4Ljh2NzUuNHptMC0xMTJsLTEwMiA0MS40LTEwMi00MS40di0uNmwxMDItMzguMiAxMDIgMzguMnYuNnoiPjwvcGF0aD48L3N2Zz4K" height="20">](https://docs.rs/rehearsal)
//!
//! Browser tests for web applications, and the runner that drives them.
//!
//! Works with any web application, whatever it is written in: a suite names the
//! [`Fixture`] that starts the application under test for every test, and each test
//! is handed a [`TestDriver`] pointed at it. Frontends built with [Trunk], such as
//! [Yew] and [Leptos] applications, are built by the runner itself.
//!
//! What the runner takes care of:
//!
//! * One binary and one entrypoint in place of libtest, declared with
//!   [`harness!`], running several browsers at once (`--parallel`).
//! * Firefox through `geckodriver` or Chrome through `chromedriver`, with a
//!   `chromedriver` matching the installed Chrome fetched when none is on the
//!   `PATH`.
//! * The frontend built once per run with `trunk build` or `trug build`, or served
//!   from `E2E_DIST` when it is already built.
//! * A record of every run, so `--last-session` runs only what did not pass.
//! * One run at a time per build directory (`--lock`).
//! * One budget of open browsers shared by every run on the machine (`--max-browsers`).
//! * Applications reset in the page they are in, rather than loaded again for
//!   every test, where they are wrapped in a [stage](#resetting-in-place).
//! * Waits that say what they were waiting for when they give up, and a report of
//!   what the page was doing when it never came up.
//!
//! <br>
//!
//! ## Example
//!
//! A test is an `async fn` taking the driver and the fixture. The fixture starts
//! the application for one test and says where the browser should go:
//!
//! ```no_run
//! use rehearsal::prelude::*;
//! use rehearsal::{Config, Fixture, Frontend};
//!
//! struct App {
//!     url: String,
//! }
//!
//! impl Fixture for App {
//!     type Setup = ();
//!
//!     fn config() -> Config {
//!         Config::default().frontend(Frontend::None)
//!     }
//!
//!     async fn start((): ()) -> Result<Self> {
//!         // Start the application here, on a port of its own.
//!         Ok(App { url: String::from("http://127.0.0.1:8080") })
//!     }
//!
//!     fn url(&self) -> String {
//!         self.url.clone()
//!     }
//!
//!     async fn quit(self) -> Result<()> {
//!         Ok(())
//!     }
//! }
//!
//! mod greeting {
//!     use rehearsal::prelude::*;
//!
//!     pub async fn says_hello<F>(driver: &mut TestDriver, _: &mut F) -> Result<()> {
//!         driver.wait_texts("h1", ["Hello"]).await
//!     }
//! }
//!
//! rehearsal::harness! {
//!     App;
//!     greeting::{says_hello},
//! }
//! ```
//!
//! The suite is registered as a test without libtest's harness:
//!
//! ```toml
//! [[test]]
//! name = "e2e"
//! path = "tests/e2e/main.rs"
//! harness = false
//! ```
//!
//! A test that needs something other than the bare fixture names it in
//! parentheses after its name, each word setting a `bool` field of the fixture's
//! `Setup`. One preceded by `#[ignore]`, or `#[ignore = "reason"]`, runs only
//! under `--include-ignored` or `--ignored`:
//!
//! ```ignore
//! rehearsal::harness! {
//!     App;
//!     cart::{adds_an_item, removes_an_item},
//!     login::{remembers_the_user(signed_in)},
//!     flaky::{
//!         #[ignore = "waits on the upstream fix"]
//!         races_the_server,
//!     },
//! }
//! ```
//!
//! [`examples/static_page.rs`] is a suite that runs as it is, against a page its
//! fixture serves itself:
//!
//! ```sh
//! cargo run -p rehearsal --example static_page
//! ```
//!
//! <br>
//!
//! ## Resetting in place
//!
//! Loading a page is most of what a short test costs. An application wrapped in a
//! stage is instead taken down and shown afresh in the page it is already in. That is
//! the `Stage` component of [`rehearsal-yew023`] for [Yew] 0.23, and of
//! [`rehearsal-leptos08`] for [Leptos] 0.8:
//!
//! ```text
//! html! { <Stage><App /></Stage> }
//! view! { <Stage><App /></Stage> }
//! ```
//!
//! The suite asks for it with [`Config::staged`]. Every test still gets a fixture
//! of its own, and a fresh page is loaded wherever something was left behind that
//! would reach the next test. [`examples/yew`] and [`examples/leptos`] are
//! applications with such a suite.
//!
//! Within a test, [`TestDriver::route`] goes to another address as a link in the
//! application does, staged or not, and takes nothing down.
//!
//! <br>
//!
//! ## The frontend
//!
//! By default the fixture's frontend is built once per run with `trunk build`, in
//! the workspace root, into `target/e2e-dist`. [`dist()`] says where it is, for
//! the fixture to serve. [`Frontend::Trunk(dir)`] runs it somewhere else under
//! the workspace root, [`Frontend::Trug(dir)`] does the same with `trug build`
//! for an app built with [trug], and [`Frontend::None`] builds nothing, for a
//! fixture that serves its own pages. `E2E_DIST` names a frontend already built,
//! to serve in place of building one.
//!
//! Everything else a run leaves behind goes under the build directory too: the
//! record of every run in `target/e2e-sessions`, the run lock, a fetched
//! `chromedriver` in `target/e2e`, named for the Chrome build it matches so that
//! an updated Chrome fetches a new one. Two suites sharing one build directory give
//! each other room with [`Config::sessions_dir`] and [`Config::lock_name`].
//!
//! <br>
//!
//! ## Running
//!
//! ```sh
//! cargo test -p app-e2e                      # everything
//! cargo test -p app-e2e -- cart::            # everything whose name contains cart::
//! cargo test -p app-e2e -- --exact cart::adds_an_item
//! cargo test -p app-e2e -- --list            # the names, one per line, on stdout
//! cargo test -p app-e2e -- --last-session    # what did not pass last time
//! ```
//!
//! | Flag | |
//! |---|---|
//! | `-j`, `--parallel N` | How many tests run at once, each in its own browser. Defaults to 2. |
//! | `--headed` | Show the browsers. |
//! | `--browser firefox\|chrome` | Which browser to drive. Detected where not given. |
//! | `--exact` | Filters, those of `--skip` too, match whole names rather than parts of them. |
//! | `--skip FILTER` | Leave out the tests this matches. Can be given more than once. |
//! | `--list` | List the selected tests and run nothing. |
//! | `--allow-empty` | A run that selects nothing passes rather than fails. |
//! | `--include-ignored` | Run the tests declared `#[ignore]` as well as the rest. |
//! | `--ignored` | Run only the tests declared `#[ignore]`. |
//! | `--last-session`, `--session NAME` | Run only what did not pass in that session, tests declared `#[ignore]` included. Passes when nothing is left. |
//! | `--timeout SECONDS` | How long one test may run. Defaults to [`Config::timeout`], else 30; 0 waits for ever. |
//! | `--fresh-pages` | Load a fresh page for every test, though the suite is [staged](Config::staged). |
//! | `--timings` | Under each test, how long each phase took (browser open, fixture start, recycle and quit, tab reset, [`Fixture::prepare`], navigation, the test itself), its slowest waits, and how many commands of each kind it sent the browser, with the time they took. |
//! | `--grace SECONDS` | How long a running test is given to finish after Ctrl-C, SIGTERM or SIGHUP. Defaults to 30. A second signal ends the run at once. |
//! | `--lock target\|project\|none` | Which other runs this one waits for: those in the same build directory (the default), every worktree of the Git project, or none. |
//! | `--lock-wait SECONDS` | How long to wait for that lock. Defaults to 300; 0 waits for ever. |
//! | `--max-browsers N` | How many browsers every rehearsal run of this user on the machine may have open at once between them; 0 is no limit. Defaults to the memory available when the run starts over about 1 GiB a Firefox or 512 MiB a Chrome, at least 1 (4 where that cannot be read, off Linux). Runs only share a budget as far as they agree on its size. |
//! | `--max-browsers-wait SECONDS` | How long opening a browser waits for a slot in that budget before the run stops, leaving what is left not run. Defaults to 300; 0 waits for ever. |
//!
//! A headless Chrome is given a mouse and WebGL2, as a desktop browser has them.
//! Pages match `(hover: hover)` and `(pointer: fine)`, and WebGL is drawn on the
//! CPU where Chrome uses no GPU. With `--headed`, it has what the machine has.
//!
//! | Variable | |
//! |---|---|
//! | `E2E_HEADED` | As `--headed`. |
//! | `E2E_BROWSER` | As `--browser`. |
//! | `E2E_INCLUDE_IGNORED` | As `--include-ignored`. |
//! | `E2E_TIMINGS` | As `--timings`. |
//! | `E2E_DIST` | A frontend that is already built, served in place of building one. |
//! | `E2E_THEME` | `dark` or `light`, for the colour scheme the browser reports (Firefox). |
//! | `E2E_MOTION` | `reduce` or `normal`, for the motion preference the browser reports. Overrides [`Config::reduced_motion`]. |
//! | `E2E_SCALE` | The device pixel ratio the browser reports. |
//! | `E2E_SHOTS` | Where [`TestDriver::snapshot`] writes; relative to `target/e2e-shots`. |
//! | `E2E_MAX_BROWSERS` | As `--max-browsers`. Slots are lock files in `$XDG_RUNTIME_DIR/rehearsal`, else `rehearsal-<uid>` in the temporary directory. |
//!
//! [`Config::lock_name`]: crate::Config::lock_name
//! [`Config::reduced_motion`]: crate::Config::reduced_motion
//! [`Config::sessions_dir`]: crate::Config::sessions_dir
//! [`Config::timeout`]: crate::Config::timeout
//! [`dist()`]: crate::dist
//! [`examples/static_page.rs`]: https://github.com/udoprog/rehearsal/blob/main/examples/static_page.rs
//! [`Fixture`]: crate::Fixture
//! [`Frontend::None`]: crate::Frontend::None
//! [`Frontend::Trunk(dir)`]: crate::Frontend::Trunk
//! [`Frontend::Trug(dir)`]: crate::Frontend::Trug
//! [`harness!`]: crate::harness!
//! [`TestDriver::route`]: crate::TestDriver::route
//! [`TestDriver::snapshot`]: crate::TestDriver::snapshot
//! [`TestDriver`]: crate::TestDriver
//! [`rehearsal-leptos08`]: https://docs.rs/rehearsal-leptos08
//! [`rehearsal-yew023`]: https://docs.rs/rehearsal-yew023
//! [`examples/leptos`]: https://github.com/udoprog/rehearsal/tree/main/examples/leptos
//! [`examples/yew`]: https://github.com/udoprog/rehearsal/tree/main/examples/yew
//! [Leptos]: https://leptos.dev
//! [Trunk]: https://trunkrs.dev
//! [trug]: https://github.com/udoprog/trug
//! [Yew]: https://yew.rs

#![warn(missing_docs)]
#![warn(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::print_stderr,
    clippy::print_stdout,
    clippy::string_slice,
    clippy::todo,
    clippy::unimplemented,
    clippy::unreachable,
    clippy::unwrap_used
)]
#![deny(rustdoc::broken_intra_doc_links)]

use std::ffi::{OsStr, OsString};
use std::future::Future;
use std::path::PathBuf;

use anyhow::Result;

mod actions;
mod browser;
mod budget;
mod direct;
mod dist;
mod driver;
mod element;
mod fetch;
mod finding;
pub mod harness;
#[cfg(test)]
mod lib_tests;
mod output;
mod page_file;
mod page_log;
mod run_lock;
mod sessions;
mod stage;
mod test_driver;
mod text;
mod timings;
mod waking;

pub use self::dist::{dist, target_dir, workspace_root};
pub use self::driver::Engine;
pub use self::element::TestElement;
pub use self::finding::{IntoBy, POLL_INTERVAL};
pub use self::page_file::PageFile;
pub use self::test_driver::{CanvasSize, TestDriver};

pub(crate) use self::browser::{Browser, Holding, RunOutcome, WINDOW, Waiting, overran, run_one};

/// What a test file needs in scope, in one `use rehearsal::prelude::*;`.
///
/// That is [`anyhow`](mod@anyhow)'s [`Result`] and error macros, the whole of
/// `thirtyfour`'s prelude (among it [`By`], [`Key`] and [`WebDriver`]), and
/// the [`TestDriver`] and [`TestElement`] a test is handed.
///
/// [`Result`]: anyhow::Result
/// [`By`]: thirtyfour::By
/// [`Key`]: thirtyfour::Key
/// [`WebDriver`]: thirtyfour::WebDriver
pub mod prelude {
    pub use anyhow::{Context, Result, anyhow, bail, ensure};
    pub use thirtyfour::prelude::*;

    /// What every test is handed, so its signature can be written without a
    /// `use` per file saying so.
    pub use crate::{TestDriver, TestElement};
}

/// **The application under test**, started afresh for every test and taken
/// down after it.
///
/// A suite names one fixture in [`harness!`], and every test is handed the one
/// started for it beside the browser, so whatever a test needs to reach behind
/// the page (a database, a port, a channel into the server) is its own.
pub trait Fixture: Sized + 'static {
    /// What one test asks of the fixture started for it. [`harness!`] sets a
    /// `bool` field of this for every word in the parentheses after a test's
    /// name; `()` where no test asks for anything.
    type Setup: Default;

    /// How this suite is run: its name, its frontend and its lock.
    fn config() -> Config {
        Config::default()
    }

    /// Install the run's tracing subscriber. The default prints `INFO` and
    /// above.
    fn init_tracing() {
        _ = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            // Reporting that stdout is closed panics where stderr is too.
            .log_internal_errors(false)
            .try_init();
    }

    /// Start the application for one test.
    fn start(setup: Self::Setup) -> impl Future<Output = Result<Self>>;

    /// Where the browser is pointed for this test.
    fn url(&self) -> String;

    /// Prepare the browser before its first navigation to [`Fixture::url`].
    ///
    /// Called after [`Fixture::start`], once the test has a fresh, empty tab
    /// and before the runner goes to the fixture's page, so a fixture can set
    /// what that first load should see: cookies, for one. The default does
    /// nothing.
    ///
    /// WebDriver only adds a cookie for the domain of the current document, so
    /// a fixture setting cookies first navigates to a cheap page on the same
    /// origin, both through [`TestDriver::webdriver`]. Cookies ignore the
    /// port, so one set on `localhost` reaches a server on any port there.
    ///
    /// Not called on a fixture [recycled](Fixture::recycle): its page is kept
    /// and nothing is navigated.
    ///
    /// May be called a second time for the same test: when a page kept from the
    /// test before turns out to be stuck, a fresh one is loaded in its place.
    fn prepare(&mut self, _driver: &mut TestDriver) -> impl Future<Output = Result<()>> {
        async { Ok(()) }
    }

    /// Reuse this fixture and the page already loaded in `driver` for the next
    /// test, configured with `next`.
    ///
    /// Called on a kept fixture after a passing test when the runner keeps its
    /// browser for another test. Returning `Ok(true)` keeps the current tab and
    /// skips [`Fixture::start`] and navigation while still clearing per-test
    /// runner state. Before this is called, what the last test left held is let
    /// go of and every window but its own tab is closed; where it closed that
    /// tab, this is not called and a fresh fixture is started. Returning
    /// `Ok(false)` (the default) or an error quits this fixture and starts a
    /// fresh one on a new tab. A recycled fixture is not
    /// [prepared](Fixture::prepare): set what the next test needs here.
    fn recycle(
        &mut self,
        _driver: &mut TestDriver,
        _next: &Self::Setup,
    ) -> impl Future<Output = Result<bool>> {
        async { Ok(false) }
    }

    /// Take the application down once its test has finished.
    fn quit(self) -> impl Future<Output = Result<()>>;
}

/// How a suite is run; see [`Fixture::config`].
#[derive(Debug, Clone)]
pub struct Config {
    pub(crate) about: String,
    pub(crate) frontend: Frontend,
    pub(crate) frontend_env: Vec<(OsString, OsString)>,
    pub(crate) lock: String,
    pub(crate) reduced_motion: bool,
    pub(crate) sessions: String,
    pub(crate) staged: bool,
    pub(crate) timeout: Option<u16>,
    pub(crate) window_size: (u32, u32),
}

impl Default for Config {
    fn default() -> Self {
        Self {
            about: String::from("A browser suite."),
            frontend: Frontend::Trunk(PathBuf::new()),
            frontend_env: Vec::new(),
            lock: String::from("rehearsal.lock"),
            reduced_motion: false,
            sessions: String::from("e2e-sessions"),
            staged: false,
            timeout: None,
            window_size: WINDOW,
        }
    }
}

impl Config {
    /// The one line `--help` opens with.
    pub fn about(mut self, about: impl Into<String>) -> Self {
        self.about = about.into();
        self
    }

    /// What the suite serves, and how it is built.
    pub fn frontend(mut self, frontend: Frontend) -> Self {
        self.frontend = frontend;
        self
    }

    /// Set an environment variable on the frontend build tool (`trunk` or
    /// `trug`) without changing the test runner's own environment.
    ///
    /// Repeat to pass several variables; a later call for the same key wins.
    /// Ignored when [`Frontend::None`] is used or `E2E_DIST` serves a frontend
    /// that is already built.
    pub fn frontend_env(mut self, key: impl AsRef<OsStr>, value: impl AsRef<OsStr>) -> Self {
        self.frontend_env
            .push((key.as_ref().to_os_string(), value.as_ref().to_os_string()));
        self
    }

    /// What the run lock is called inside whichever directory `--lock` names.
    pub fn lock_name(mut self, name: impl Into<String>) -> Self {
        self.lock = name.into();
        self
    }

    /// Have the browser report that it prefers reduced motion, so that an
    /// application which honours it does not animate and no test waits for it.
    /// `E2E_MOTION=normal` shows a run with its animations all the same.
    pub fn reduced_motion(mut self) -> Self {
        self.reduced_motion = true;
        self
    }

    /// Where under the build directory the record of every run is kept, which
    /// is what `--last-session` reads the newest of. Two suites sharing a
    /// build directory name one each, or each picks up the other's runs.
    pub fn sessions_dir(mut self, name: impl Into<String>) -> Self {
        self.sessions = name.into();
        self
    }

    /// The application is wrapped in a stage, `Stage` from [`rehearsal-yew023`] or
    /// [`rehearsal-leptos08`]: between tests it is taken down and shown afresh in
    /// the page it is already in, instead of its page being loaded again.
    ///
    /// Every test still gets a fixture of its own. What the browser stores for
    /// the page is cleared between them, and so is its cache, so no test is
    /// given an answer of an earlier one's server. What the methods of
    /// [`TestDriver`] put on the page is taken off it. Where the last test or the
    /// application left something else behind that would reach the next, a fresh
    /// page is loaded, as it is where there is no stage, and **the end of the run
    /// says how many pages were, and what was left**. `--fresh-pages` loads one
    /// for every test. A page that has not been taken down or shown again within
    /// 5 seconds is replaced by a fresh one too, and one stuck in a script that
    /// does not end is left along with its browser, with a warning.
    ///
    /// Firefox clears its cache for an answer the page fetches, so a page is
    /// loaded afresh there where its Content-Security-Policy has a `connect-src`
    /// without `'self'`, or its host is a name other than `localhost`.
    ///
    /// The page's history is not cleared between tests, so going back too far
    /// may land on an entry of an earlier test. A page with more than 500 history
    /// entries in Firefox, or 25 in Chrome, is replaced by a fresh one. That is
    /// half of what the browser keeps, so a single test can still reach the most:
    /// 1000 in Firefox, which is told to keep that many, and 50 in Chrome.
    ///
    /// The page is loaded through an address that stays the same from test to
    /// test and leads to the fixture under way, so **the page is not at
    /// [`Fixture::url`]**. [`TestDriver::visit`] takes an address on the fixture
    /// all the same, and shows it in the page it is already in where it can;
    /// for [`TestDriver::webdriver`], [`TestDriver::address`] says what it is
    /// to the page. A fixture that is not plain HTTP on this machine has its
    /// pages loaded from where it is.
    ///
    /// The server is sent the requests as the browser made them, so **`Host` and
    /// `Origin` name the port of that address and not the server's own**. A
    /// server that checks them, against DNS rebinding for one, has to accept a
    /// loopback address on any port in its tests, or it refuses every page.
    ///
    /// [`TestDriver::in_frame`] sizes the page where it is, where the browser
    /// can, instead of opening it again in a frame.
    ///
    /// In Chrome [`TestElement::click`] and [`TestDriver::press_nth`] send an
    /// ordinary press over WebDriver BiDi, which takes a fraction of the time.
    ///
    /// A test that fails is reported with what its pages threw or wrote with
    /// `console.error` until then, whether it watches for errors or not and
    /// whatever their Content-Security-Policy. A test that passes is not failed
    /// for it. Where the suite is not staged, or the browser has no WebDriver
    /// BiDi, only what [`TestDriver::watch_for_errors`] heard is reported.
    ///
    /// **An `alert`, `confirm` or `prompt` stays open until the test answers
    /// it**, through [`TestDriver::webdriver`]. Until then nearly every command
    /// fails with what the dialog says, where in other suites the first to fail
    /// also dismisses it. One still open as a test ends is dismissed before the
    /// next, and the window of a page that goes on opening them is closed, with
    /// a warning.
    ///
    /// [`rehearsal-leptos08`]: https://docs.rs/rehearsal-leptos08
    /// [`rehearsal-yew023`]: https://docs.rs/rehearsal-yew023
    pub fn staged(mut self) -> Self {
        self.staged = true;
        self
    }

    /// How long one test may run, in seconds, where `--timeout` is not given;
    /// zero waits for ever. Without this it is 30.
    pub fn timeout(mut self, seconds: u16) -> Self {
        self.timeout = Some(seconds);
        self
    }

    /// How large the window is as a test starts, in pixels, and that of a tab or
    /// window it opens. Without this it is 1600 by 1000.
    ///
    /// Sizing a window lays its page out anew, which in Firefox can take a few
    /// tenths of a second. So name the size most tests want here rather than in
    /// each of them with [`TestDriver::set_window_size`], which costs next to
    /// nothing where the window has that size already.
    pub fn window_size(mut self, width: u32, height: u32) -> Self {
        self.window_size = (width, height);
        self
    }
}

/// The frontend a suite serves, built once for the whole run; [`dist`] is
/// where it ends up.
#[derive(Debug, Clone)]
pub enum Frontend {
    /// Nothing to build: the fixture serves its own pages.
    None,
    /// `trunk build` run in this directory, relative to the workspace root,
    /// into `e2e-dist` under the build directory. `E2E_DIST` names a frontend
    /// already built in its place.
    Trunk(PathBuf),
    /// `trug build` run in this directory, relative to the workspace root,
    /// into `e2e-dist` under the build directory. `E2E_DIST` names a frontend
    /// already built in its place.
    Trug(PathBuf),
}
