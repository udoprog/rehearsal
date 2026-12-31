//! [<img alt="github" src="https://img.shields.io/badge/github-udoprog/rehearsal-8da0cb?style=for-the-badge&logo=github" height="20">](https://github.com/udoprog/rehearsal)
//! [<img alt="crates.io" src="https://img.shields.io/crates/v/rehearsal-yew023.svg?style=for-the-badge&color=fc8d62&logo=rust" height="20">](https://crates.io/crates/rehearsal-yew023)
//! [<img alt="docs.rs" src="https://img.shields.io/badge/docs.rs-rehearsal--yew023-66c2a5?style=for-the-badge&logoColor=white&logo=data:image/svg+xml;base64,PHN2ZyByb2xlPSJpbWciIHhtbG5zPSJodHRwOi8vd3d3LnczLm9yZy8yMDAwL3N2ZyIgdmlld0JveD0iMCAwIDUxMiA1MTIiPjxwYXRoIGZpbGw9IiNmNWY1ZjUiIGQ9Ik00ODguNiAyNTAuMkwzOTIgMjE0VjEwNS41YzAtMTUtOS4zLTI4LjQtMjMuNC0zMy43bC0xMDAtMzcuNWMtOC4xLTMuMS0xNy4xLTMuMS0yNS4zIDBsLTEwMCAzNy41Yy0xNC4xIDUuMy0yMy40IDE4LjctMjMuNCAzMy43VjIxNGwtOTYuNiAzNi4yQzkuMyAyNTUuNSAwIDI2OC45IDAgMjgzLjlWMzk0YzAgMTMuNiA3LjcgMjYuMSAxOS45IDMyLjJsMTAwIDUwYzEwLjEgNS4xIDIyLjEgNS4xIDMyLjIgMGwxMDMuOS01MiAxMDMuOSA1MmMxMC4xIDUuMSAyMi4xIDUuMSAzMi4yIDBsMTAwLTUwYzEyLjItNi4xIDE5LjktMTguNiAxOS45LTMyLjJWMjgzLjljMC0xNS05LjMtMjguNC0yMy40LTMzLjd6TTM1OCAyMTQuOGwtODUgMzEuOXYtNjguMmw4NS0zN3Y3My4zek0xNTQgMTA0LjFsMTAyLTM4LjIgMTAyIDM4LjJ2LjZsLTEwMiA0MS40LTEwMi00MS40di0uNnptODQgMjkxLjFsLTg1IDQyLjV2LTc5LjFsODUtMzguOHY3NS40em0wLTExMmwtMTAyIDQxLjQtMTAyLTQxLjR2LS42bDEwMi0zOC4yIDEwMiAzOC4ydi42em0yNDAgMTEybC04NSA0Mi41di03OS4xbDg1LTM4Ljh2NzUuNHptMC0xMTJsLTEwMiA0MS40LTEwMi00MS40di0uNmwxMDItMzguMiAxMDIgMzguMnYuNnoiPjwvcGF0aD48L3N2Zz4K" height="20">](https://docs.rs/rehearsal-yew023)
//!
//! Reset a [Yew] application in place between the browser tests of
//! [`rehearsal`], instead of loading its page again for each one.
//!
//! Loading a page means fetching, compiling and starting the application's
//! WebAssembly, which is most of what a short test costs. A [`Stage`] takes the
//! application down and mounts it afresh in the page that is already there.
//!
//! <br>
//!
//! ## Usage
//!
//! Wrap the whole application in a [`Stage`]:
//!
//! ```
//! use rehearsal_yew023::Stage;
//! use yew::prelude::*;
//!
//! #[component(App)]
//! fn app() -> Html {
//!     html! { <h1>{"Hello"}</h1> }
//! }
//!
//! #[component(Root)]
//! fn root() -> Html {
//!     html! { <Stage><App /></Stage> }
//! }
//! ```
//!
//! Then have the suite use it, with [`Config::staged`] in the fixture's
//! configuration. The page then comes through another port than the server's, so
//! a server that checks the port in `Host` or `Origin` has to accept any on a
//! loopback address in its tests.
//!
//! Where no test drives the browser, a [`Stage`] only shows its children.
//!
//! <br>
//!
//! ## What is reset
//!
//! Everything under the [`Stage`] is dropped and created again, so component
//! state, contexts and whatever they clean up after themselves go with it.
//! Local and session storage, IndexedDB and caches are cleared, and the
//! address, the title and the attributes of `<html>` and `<body>` are set back.
//! A database that the browser has not deleted within half a second counts as left
//! behind.
//!
//! Timeouts, intervals, animation frames and idle callbacks the application
//! left running are cancelled. One that may yet clear something away is
//! waited for, for half a second at most.
//!
//! Where the application leaves something behind that would reach the next test
//! (a request, a socket, a listener on the window, the document, `<html>` or
//! `<body>`, an element of its own anywhere on the page), the runner says what it
//! was and loads a fresh page instead.
//!
//! Listeners on other elements outside the [`Stage`], and changes to their
//! attributes, are not noticed. Nor is a listener on `<html>` or `<body>` whose
//! options are a `capture` of `true` and a `passive`, and nothing else: that is
//! how Yew itself listens there.
//!
//! The same goes for what a test replaced in the browser and did not put back:
//! anything of `history`, `navigator`, `document`, `screen`, `performance`,
//! `console`, `Math`, `Date` and the like, and the functions of `window` and of
//! prototypes that tests tend to replace, such as `fetch`, `open` and
//! `WebSocket.prototype.send`. Other prototypes are not looked at.
//!
//! The page's own stylesheets are looked at too, those of its `<link>` and
//! `<style>` elements and `document.adoptedStyleSheets`: rules added, removed or
//! replaced, nested ones included, what `mediaText` says, whether a sheet is
//! `disabled`, and how many properties a rule sets. What is not noticed is a
//! property that was there and has another value, or another selector for the same
//! rule. Nor is anything in a sheet that another one imports, and of a sheet from
//! another origin only its own `disabled` and `mediaText` are seen.
//!
//! A `<link>` the page has enabled counts as changed even where it is disabled and
//! enabled again, as the browser loads a new sheet for it.
//!
//! **State in a `static` or a `thread_local!` is neither reset nor noticed**, and
//! a timer that was to change it may have been cancelled. Keep such state in a
//! component or a context under the [`Stage`].
//!
//! [`Config::staged`]: https://docs.rs/rehearsal/latest/rehearsal/struct.Config.html#method.staged
//! [`rehearsal`]: https://docs.rs/rehearsal
//! [Yew]: https://yew.rs

#![warn(missing_docs)]
#![deny(rustdoc::broken_intra_doc_links)]

use wasm_bindgen::prelude::*;
use yew::prelude::*;

#[wasm_bindgen(module = "/src/stage.js")]
extern "C" {
    /// Whether a test drives the browser, and no other stage is on the page.
    fn driven() -> bool;
    /// Let the runner call `show`, with whether the application is to be there.
    fn install(show: &js_sys::Function);
    #[wasm_bindgen(js_name = isDown)]
    fn is_down();
    #[wasm_bindgen(js_name = isUp)]
    fn is_up();
}

/// Properties of a [`Stage`].
#[derive(Properties, PartialEq)]
pub struct StageProps {
    /// The application.
    #[prop_or_default]
    pub children: Html,
}

/// The outermost component of an application, which the runner resets it
/// through.
///
/// See the [crate documentation](crate) for what is reset.
pub struct Stage {
    /// Whether the application is shown.
    up: bool,
    /// How many times it has been shown again, which keys it so that nothing of
    /// it is reused.
    times: u32,
    /// Whether the runner waits to hear that `up` has been rendered.
    told: bool,
}

impl Component for Stage {
    /// Whether the application is to be shown.
    type Message = bool;
    type Properties = StageProps;

    // Installed here rather than once rendered, so that what the children start
    // is counted from the first.
    fn create(ctx: &Context<Self>) -> Self {
        if driven() {
            let link = ctx.link().clone();
            let show = Closure::<dyn Fn(bool)>::new(move |up| link.send_message(up));

            // Kept for as long as the page is.
            install(show.into_js_value().unchecked_ref());
        }

        Self {
            up: true,
            times: 0,
            told: false,
        }
    }

    fn update(&mut self, _: &Context<Self>, up: bool) -> bool {
        if up {
            self.times = self.times.wrapping_add(1);
        }

        self.up = up;
        self.told = true;
        true
    }

    fn view(&self, ctx: &Context<Self>) -> Html {
        if !self.up {
            return Html::default();
        }

        html! { <key={self.times}>{ctx.props().children.clone()}</> }
    }

    fn rendered(&mut self, _: &Context<Self>, _: bool) {
        if !std::mem::take(&mut self.told) {
            return;
        }

        if self.up {
            is_up();
        } else {
            is_down();
        }
    }
}
