# rehearsal

[<img alt="github" src="https://img.shields.io/badge/github-udoprog/rehearsal-8da0cb?style=for-the-badge&logo=github" height="20">](https://github.com/udoprog/rehearsal)
[<img alt="crates.io" src="https://img.shields.io/crates/v/rehearsal.svg?style=for-the-badge&color=fc8d62&logo=rust" height="20">](https://crates.io/crates/rehearsal)
[<img alt="docs.rs" src="https://img.shields.io/badge/docs.rs-rehearsal-66c2a5?style=for-the-badge&logoColor=white&logo=data:image/svg+xml;base64,PHN2ZyByb2xlPSJpbWciIHhtbG5zPSJodHRwOi8vd3d3LnczLm9yZy8yMDAwL3N2ZyIgdmlld0JveD0iMCAwIDUxMiA1MTIiPjxwYXRoIGZpbGw9IiNmNWY1ZjUiIGQ9Ik00ODguNiAyNTAuMkwzOTIgMjE0VjEwNS41YzAtMTUtOS4zLTI4LjQtMjMuNC0zMy43bC0xMDAtMzcuNWMtOC4xLTMuMS0xNy4xLTMuMS0yNS4zIDBsLTEwMCAzNy41Yy0xNC4xIDUuMy0yMy40IDE4LjctMjMuNCAzMy43VjIxNGwtOTYuNiAzNi4yQzkuMyAyNTUuNSAwIDI2OC45IDAgMjgzLjlWMzk0YzAgMTMuNiA3LjcgMjYuMSAxOS45IDMyLjJsMTAwIDUwYzEwLjEgNS4xIDIyLjEgNS4xIDMyLjIgMGwxMDMuOS01MiAxMDMuOSA1MmMxMC4xIDUuMSAyMi4xIDUuMSAzMi4yIDBsMTAwLTUwYzEyLjItNi4xIDE5LjktMTguNiAxOS45LTMyLjJWMjgzLjljMC0xNS05LjMtMjguNC0yMy40LTMzLjd6TTM1OCAyMTQuOGwtODUgMzEuOXYtNjguMmw4NS0zN3Y3My4zek0xNTQgMTA0LjFsMTAyLTM4LjIgMTAyIDM4LjJ2LjZsLTEwMiA0MS40LTEwMi00MS40di0uNnptODQgMjkxLjFsLTg1IDQyLjV2LTc5LjFsODUtMzguOHY3NS40em0wLTExMmwtMTAyIDQxLjQtMTAyLTQxLjR2LS42bDEwMi0zOC4yIDEwMiAzOC4ydi42em0yNDAgMTEybC04NSA0Mi41di03OS4xbDg1LTM4Ljh2NzUuNHptMC0xMTJsLTEwMiA0MS40LTEwMi00MS40di0uNmwxMDItMzguMiAxMDIgMzguMnYuNnoiPjwvcGF0aD48L3N2Zz4K" height="20">](https://docs.rs/rehearsal)
[<img alt="build status" src="https://img.shields.io/github/actions/workflow/status/udoprog/rehearsal/ci.yml?branch=main&style=for-the-badge" height="20">](https://github.com/udoprog/rehearsal/actions?query=branch%3Amain)

Browser tests for web applications, and the runner that drives them.

Works with any web application, whatever it is written in: a suite names the
[`Fixture`] that starts the application under test for every test, and each test
is handed a [`TestDriver`] pointed at it. Frontends built with [Trunk], such as
[Yew] and [Leptos] applications, are built by the runner itself.

What the runner takes care of:

* One binary and one entrypoint in place of libtest, declared with
  [`harness!`], running several browsers at once (`--parallel`).
* Firefox through `geckodriver` or Chrome through `chromedriver`, with a
  `chromedriver` matching the installed Chrome fetched when none is on the
  `PATH`.
* The frontend built once per run with `trunk build` or `trug build`, or served
  from `E2E_DIST` when it is already built.
* A record of every run, so `--last-session` runs only what did not pass.
* One run at a time per build directory (`--lock`).
* One budget of open browsers shared by every run on the machine (`--max-browsers`).
* Applications reset in the page they are in, rather than loaded again for
  every test, where they are wrapped in a [stage](#resetting-in-place).
* Waits that say what they were waiting for when they give up, and a report of
  what the page was doing when it never came up.

<br>

## Example

A test is an `async fn` taking the driver and the fixture. The fixture starts
the application for one test and says where the browser should go:

```rust
use rehearsal::prelude::*;
use rehearsal::{Config, Fixture, Frontend};

struct App {
    url: String,
}

impl Fixture for App {
    type Setup = ();

    fn config() -> Config {
        Config::default().frontend(Frontend::None)
    }

    async fn start((): ()) -> Result<Self> {
        // Start the application here, on a port of its own.
        Ok(App { url: String::from("http://127.0.0.1:8080") })
    }

    fn url(&self) -> String {
        self.url.clone()
    }

    async fn quit(self) -> Result<()> {
        Ok(())
    }
}

mod greeting {
    use rehearsal::prelude::*;

    pub async fn says_hello<F>(driver: &mut TestDriver, _: &mut F) -> Result<()> {
        driver.wait_texts("h1", ["Hello"]).await
    }
}

rehearsal::harness! {
    App;
    greeting::{says_hello},
}
```

The suite is registered as a test without libtest's harness:

```toml
[[test]]
name = "e2e"
path = "tests/e2e/main.rs"
harness = false
```

A test that needs something other than the bare fixture names it in
parentheses after its name, each word setting a `bool` field of the fixture's
`Setup`. One preceded by `#[ignore]`, or `#[ignore = "reason"]`, runs only
under `--include-ignored` or `--ignored`:

```rust
rehearsal::harness! {
    App;
    cart::{adds_an_item, removes_an_item},
    login::{remembers_the_user(signed_in)},
    flaky::{
        #[ignore = "waits on the upstream fix"]
        races_the_server,
    },
}
```

[`examples/static_page.rs`] is a suite that runs as it is, against a page its
fixture serves itself:

```sh
cargo run -p rehearsal --example static_page
```

<br>

## Resetting in place

Loading a page is most of what a short test costs. An application wrapped in a
stage is instead taken down and shown afresh in the page it is already in. That is
the `Stage` component of [`rehearsal-yew023`] for [Yew] 0.23, and of
[`rehearsal-leptos08`] for [Leptos] 0.8:

```text
html! { <Stage><App /></Stage> }
view! { <Stage><App /></Stage> }
```

The suite asks for it with [`Config::staged`]. Every test still gets a fixture
of its own, and a fresh page is loaded wherever something was left behind that
would reach the next test. [`examples/yew`] and [`examples/leptos`] are
applications with such a suite.

Within a test, [`TestDriver::route`] goes to another address as a link in the
application does, staged or not, and takes nothing down.

<br>

## The frontend

By default the fixture's frontend is built once per run with `trunk build`, in
the workspace root, into `target/e2e-dist`. [`dist()`] says where it is, for
the fixture to serve. [`Frontend::Trunk(dir)`] runs it somewhere else under
the workspace root, [`Frontend::Trug(dir)`] does the same with `trug build`
for an app built with [trug], and [`Frontend::None`] builds nothing, for a
fixture that serves its own pages. `E2E_DIST` names a frontend already built,
to serve in place of building one.

Everything else a run leaves behind goes under the build directory too: the
record of every run in `target/e2e-sessions`, the run lock, a fetched
`chromedriver` in `target/e2e`, named for the Chrome build it matches so that
an updated Chrome fetches a new one. Two suites sharing one build directory give
each other room with [`Config::sessions_dir`] and [`Config::lock_name`].

<br>

## Running

```sh
cargo test -p app-e2e                      # everything
cargo test -p app-e2e -- cart::            # everything whose name contains cart::
cargo test -p app-e2e -- --exact cart::adds_an_item
cargo test -p app-e2e -- --list            # the names, one per line, on stdout
cargo test -p app-e2e -- --last-session    # what did not pass last time
```

| Flag | |
|---|---|
| `-j`, `--parallel N` | How many tests run at once, each in its own browser. Defaults to 2. |
| `--headed` | Show the browsers. |
| `--browser firefox\|chrome` | Which browser to drive. Detected where not given. |
| `--exact` | Filters, those of `--skip` too, match whole names rather than parts of them. |
| `--skip FILTER` | Leave out the tests this matches. Can be given more than once. |
| `--list` | List the selected tests and run nothing. |
| `--allow-empty` | A run that selects nothing passes rather than fails. |
| `--include-ignored` | Run the tests declared `#[ignore]` as well as the rest. |
| `--ignored` | Run only the tests declared `#[ignore]`. |
| `--last-session`, `--session NAME` | Run only what did not pass in that session, tests declared `#[ignore]` included. Passes when nothing is left. |
| `--timeout SECONDS` | How long one test may run. Defaults to [`Config::timeout`], else 30; 0 waits for ever. |
| `--fresh-pages` | Load a fresh page for every test, though the suite is [staged][Config::staged]. |
| `--timings` | Under each test, how long each phase took (browser open, fixture start, recycle and quit, tab reset, [`Fixture::prepare`], navigation, the test itself), its slowest waits, and how many commands of each kind it sent the browser, with the time they took. |
| `--grace SECONDS` | How long a running test is given to finish after Ctrl-C, SIGTERM or SIGHUP. Defaults to 30. A second signal ends the run at once. |
| `--lock target\|project\|none` | Which other runs this one waits for: those in the same build directory (the default), every worktree of the Git project, or none. |
| `--lock-wait SECONDS` | How long to wait for that lock. Defaults to 300; 0 waits for ever. |
| `--max-browsers N` | How many browsers every rehearsal run of this user on the machine may have open at once between them; 0 is no limit. Defaults to the memory available when the run starts over about 1 GiB a Firefox or 512 MiB a Chrome, at least 1 (4 where that cannot be read, off Linux). Runs only share a budget as far as they agree on its size. |
| `--max-browsers-wait SECONDS` | How long opening a browser waits for a slot in that budget before the run stops, leaving what is left not run. Defaults to 300; 0 waits for ever. |

A headless Chrome is given a mouse and WebGL2, as a desktop browser has them.
Pages match `(hover: hover)` and `(pointer: fine)`, and WebGL is drawn on the
CPU where Chrome uses no GPU. With `--headed`, it has what the machine has.

| Variable | |
|---|---|
| `E2E_HEADED` | As `--headed`. |
| `E2E_BROWSER` | As `--browser`. |
| `E2E_INCLUDE_IGNORED` | As `--include-ignored`. |
| `E2E_TIMINGS` | As `--timings`. |
| `E2E_DIST` | A frontend that is already built, served in place of building one. |
| `E2E_THEME` | `dark` or `light`, for the colour scheme the browser reports (Firefox). |
| `E2E_MOTION` | `reduce` or `normal`, for the motion preference the browser reports. Overrides [`Config::reduced_motion`]. |
| `E2E_SCALE` | The device pixel ratio the browser reports. |
| `E2E_SHOTS` | Where [`TestDriver::snapshot`] writes; relative to `target/e2e-shots`. |
| `E2E_MAX_BROWSERS` | As `--max-browsers`. Slots are lock files in `$XDG_RUNTIME_DIR/rehearsal`, else `rehearsal-<uid>` in the temporary directory. |

[`Config::lock_name`]: https://docs.rs/rehearsal/latest/rehearsal/struct.Config.html#method.lock_name
[`Config::reduced_motion`]: https://docs.rs/rehearsal/latest/rehearsal/struct.Config.html#method.reduced_motion
[`Config::sessions_dir`]: https://docs.rs/rehearsal/latest/rehearsal/struct.Config.html#method.sessions_dir
[`Config::staged`]: https://docs.rs/rehearsal/latest/rehearsal/struct.Config.html#method.staged
[`Config::timeout`]: https://docs.rs/rehearsal/latest/rehearsal/struct.Config.html#method.timeout
[`dist()`]: https://docs.rs/rehearsal/latest/rehearsal/fn.dist.html
[`examples/static_page.rs`]: https://github.com/udoprog/rehearsal/blob/main/examples/static_page.rs
[`Fixture::prepare`]: https://docs.rs/rehearsal/latest/rehearsal/trait.Fixture.html#method.prepare
[`Fixture`]: https://docs.rs/rehearsal/latest/rehearsal/trait.Fixture.html
[`Frontend::None`]: https://docs.rs/rehearsal/latest/rehearsal/enum.Frontend.html#variant.None
[`Frontend::Trunk(dir)`]: https://docs.rs/rehearsal/latest/rehearsal/enum.Frontend.html#variant.Trunk
[`Frontend::Trug(dir)`]: https://docs.rs/rehearsal/latest/rehearsal/enum.Frontend.html#variant.Trug
[`harness!`]: https://docs.rs/rehearsal/latest/rehearsal/macro.harness.html
[`TestDriver::route`]: https://docs.rs/rehearsal/latest/rehearsal/struct.TestDriver.html#method.route
[`TestDriver::snapshot`]: https://docs.rs/rehearsal/latest/rehearsal/struct.TestDriver.html#method.snapshot
[`TestDriver`]: https://docs.rs/rehearsal/latest/rehearsal/struct.TestDriver.html
[`rehearsal-leptos08`]: https://docs.rs/rehearsal-leptos08
[`rehearsal-yew023`]: https://docs.rs/rehearsal-yew023
[`examples/leptos`]: https://github.com/udoprog/rehearsal/tree/main/examples/leptos
[`examples/yew`]: https://github.com/udoprog/rehearsal/tree/main/examples/yew
[Leptos]: https://leptos.dev
[Config::staged]: https://docs.rs/rehearsal/latest/rehearsal/struct.Config.html#method.staged
[Trunk]: https://trunkrs.dev
[trug]: https://github.com/udoprog/trug
[Yew]: https://yew.rs
