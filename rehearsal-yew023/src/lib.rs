//! [<img alt="github" src="https://img.shields.io/badge/github-udoprog/rehearsal-8da0cb?style=for-the-badge&logo=github" height="20">](https://github.com/udoprog/rehearsal)
//! [<img alt="crates.io" src="https://img.shields.io/crates/v/rehearsal-yew023.svg?style=for-the-badge&color=fc8d62&logo=rust" height="20">](https://crates.io/crates/rehearsal-yew023)
//! [<img alt="docs.rs" src="https://img.shields.io/badge/docs.rs-rehearsal--yew023-66c2a5?style=for-the-badge&logoColor=white" height="20">](https://docs.rs/rehearsal-yew023)
//!
//! Reset a [Yew] application in place between the browser tests of
//! [`rehearsal`], instead of loading its page again for each one.
//!
//! Loading a page means fetching, compiling and starting the application's
//! WebAssembly, which is most of what a short test costs. A [`Stage`] takes the
//! application down and mounts it afresh in the page that is already there.
//!
//! # Usage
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
//! # What is reset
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
