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
//! configuration.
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
//!
//! Where the application leaves something behind that would reach the next test
//! (a timer, a request, a socket, a listener on the window, an element of its
//! own in the body), the runner says what it was and loads a fresh page
//! instead.
//!
//! **State in a `static` or a `thread_local!` is neither reset nor noticed.**
//! Keep such state in a component or a context under the [`Stage`].
//!
//! [`Config::staged`]: https://docs.rs/rehearsal/latest/rehearsal/struct.Config.html#method.staged
//! [`rehearsal`]: https://docs.rs/rehearsal
//! [Yew]: https://yew.rs
//! [`Stage`]: https://docs.rs/rehearsal-yew023/latest/rehearsal_yew023/struct.Stage.html

#![warn(missing_docs)]
#![deny(rustdoc::broken_intra_doc_links)]

use std::cell::Cell;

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

/// Whether the application is shown, and how many times it has been.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Up(u32),
    Down,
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
#[component(Stage)]
pub fn stage(props: &StageProps) -> Html {
    let shown = use_state_eq(|| Shown::Up(0));

    // While rendering rather than in an effect, so that what the children start
    // is counted from the first.
    {
        let shown = shown.setter();

        use_memo((), move |()| {
            if !driven() {
                return;
            }

            let times = Cell::new(0u32);

            let show = Closure::<dyn Fn(bool)>::new(move |up| {
                if up {
                    times.set(times.get().wrapping_add(1));
                    shown.set(Shown::Up(times.get()));
                } else {
                    shown.set(Shown::Down);
                }
            });

            // Kept for as long as the page is.
            install(show.into_js_value().unchecked_ref());
        });
    }

    use_effect_with(*shown, |shown| match shown {
        Shown::Up(0) => {}
        Shown::Up(_) => is_up(),
        Shown::Down => is_down(),
    });

    match *shown {
        Shown::Up(times) => html! { <key={times}>{props.children.clone()}</> },
        Shown::Down => Html::default(),
    }
}
