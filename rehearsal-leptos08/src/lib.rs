//! [<img alt="github" src="https://img.shields.io/badge/github-udoprog/rehearsal-8da0cb?style=for-the-badge&logo=github" height="20">](https://github.com/udoprog/rehearsal)
//! [<img alt="crates.io" src="https://img.shields.io/crates/v/rehearsal-leptos08.svg?style=for-the-badge&color=fc8d62&logo=rust" height="20">](https://crates.io/crates/rehearsal-leptos08)
//! [<img alt="docs.rs" src="https://img.shields.io/badge/docs.rs-rehearsal--leptos08-66c2a5?style=for-the-badge&logoColor=white&logo=data:image/svg+xml;base64,PHN2ZyByb2xlPSJpbWciIHhtbG5zPSJodHRwOi8vd3d3LnczLm9yZy8yMDAwL3N2ZyIgdmlld0JveD0iMCAwIDUxMiA1MTIiPjxwYXRoIGZpbGw9IiNmNWY1ZjUiIGQ9Ik00ODguNiAyNTAuMkwzOTIgMjE0VjEwNS41YzAtMTUtOS4zLTI4LjQtMjMuNC0zMy43bC0xMDAtMzcuNWMtOC4xLTMuMS0xNy4xLTMuMS0yNS4zIDBsLTEwMCAzNy41Yy0xNC4xIDUuMy0yMy40IDE4LjctMjMuNCAzMy43VjIxNGwtOTYuNiAzNi4yQzkuMyAyNTUuNSAwIDI2OC45IDAgMjgzLjlWMzk0YzAgMTMuNiA3LjcgMjYuMSAxOS45IDMyLjJsMTAwIDUwYzEwLjEgNS4xIDIyLjEgNS4xIDMyLjIgMGwxMDMuOS01MiAxMDMuOSA1MmMxMC4xIDUuMSAyMi4xIDUuMSAzMi4yIDBsMTAwLTUwYzEyLjItNi4xIDE5LjktMTguNiAxOS45LTMyLjJWMjgzLjljMC0xNS05LjMtMjguNC0yMy40LTMzLjd6TTM1OCAyMTQuOGwtODUgMzEuOXYtNjguMmw4NS0zN3Y3My4zek0xNTQgMTA0LjFsMTAyLTM4LjIgMTAyIDM4LjJ2LjZsLTEwMiA0MS40LTEwMi00MS40di0uNnptODQgMjkxLjFsLTg1IDQyLjV2LTc5LjFsODUtMzguOHY3NS40em0wLTExMmwtMTAyIDQxLjQtMTAyLTQxLjR2LS42bDEwMi0zOC4yIDEwMiAzOC4ydi42em0yNDAgMTEybC04NSA0Mi41di03OS4xbDg1LTM4Ljh2NzUuNHptMC0xMTJsLTEwMiA0MS40LTEwMi00MS40di0uNmwxMDItMzguMiAxMDIgMzguMnYuNnoiPjwvcGF0aD48L3N2Zz4K" height="20">](https://docs.rs/rehearsal-leptos08)
//!
//! Reset a [Leptos] application in place between the browser tests of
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
//! Wrap the whole application in a [`Stage`], its router included:
//!
//! ```
//! use leptos::prelude::*;
//! use rehearsal_leptos08::Stage;
//!
//! #[component]
//! fn App() -> impl IntoView {
//!     view! { <h1>"Hello"</h1> }
//! }
//!
//! #[component]
//! fn Root() -> impl IntoView {
//!     view! { <Stage><App /></Stage> }
//! }
//! ```
//!
//! Then have the suite use it, with [`Config::staged`] in the fixture's
//! configuration. The page then comes through another port than the server's, so
//! a server that checks the port in `Host` or `Origin` has to accept any on a
//! loopback address in its tests.
//!
//! The children are created anew for every test, so what they capture has to be
//! `Clone`, as for a `<Show>`.
//!
//! Where no test drives the browser, a [`Stage`] only shows its children.
//!
//! **It is for applications rendered in the browser**, with the `csr` feature of
//! Leptos. Those rendered on the server, and islands, cannot be staged.
//!
//! <br>
//!
//! ## What is reset
//!
//! The view and the reactive owner of everything under the [`Stage`] are disposed
//! of and created again. Signals, effects, resources and contexts go with them, and
//! whatever is registered with `on_cleanup` is run. So do the listeners of a
//! `<Router>` and what `leptos_meta` puts in the `<head>`.
//!
//! What the browser stores for the page is cleared too, timers are cancelled, and
//! the address, the title and the attributes of `<html>` and `<body>` are set back.
//! Where something else is left behind that would reach the next test, the runner
//! says what it was and loads a fresh page instead. [What is reset] has the whole of
//! it, and what goes unnoticed.
//!
//! * **State in a `static` or a `thread_local!` is neither reset nor noticed**.
//!   Keep such state in a signal or a context under the [`Stage`].
//! * A `<Title>` where the page has no `<title>` has the browser add one, which
//!   counts as left behind. Have one in `index.html`.
//! * With the `delegation` feature, Leptos hears events on the window for as long as
//!   the page lives. In a test it hears every kind it delegates from the start, so
//!   that a listener the application adds there itself is still noticed.
//! * A task of `spawn_local` is not ended with the application. One that goes on to
//!   read a signal that was disposed of panics, as it does when its component is
//!   taken off the page in any other way.
//! * Animation frames asked for by the time the application is gone are run, not
//!   cancelled: the router cannot go on without its own, and they look like any other.
//!   One of the application's that then reads a signal with `get` panics. Cancel it in
//!   `on_cleanup`, or read with `try_get`.
//!
//! [`Config::staged`]: https://docs.rs/rehearsal/latest/rehearsal/struct.Config.html#method.staged
//! [`rehearsal`]: https://docs.rs/rehearsal
//! [Leptos]: https://leptos.dev
//! [What is reset]: https://docs.rs/rehearsal-stage/latest/rehearsal_stage/#what-is-reset

#![warn(missing_docs)]
#![deny(rustdoc::broken_intra_doc_links)]

use js_sys::Reflect;
use leptos::ev;
use leptos::prelude::*;
use leptos::tachys::renderer::Rndr;
use leptos::task::{spawn_local, tick};
use wasm_bindgen::prelude::*;

#[wasm_bindgen(module = "/src/leptos.js")]
extern "C" {
    /// What Leptos does of its own accord.
    fn framework() -> JsValue;
    /// Hear on the window what `listen` adds to it.
    fn hear(listen: &dyn Fn());
    /// Take the focus off whatever has it.
    fn blur();
}

/// The events Leptos hears on the window with its `delegation` feature.
const DELEGATED: &[&str] = &[
    "hashchange",
    "popstate",
    "rejectionhandled",
    "animationcancel",
    "animationend",
    "animationiteration",
    "animationstart",
    "auxclick",
    "beforeinput",
    "beforetoggle",
    "change",
    "click",
    "compositionend",
    "compositionstart",
    "compositionupdate",
    "contextmenu",
    "dblclick",
    "drag",
    "dragend",
    "dragenter",
    "dragleave",
    "dragover",
    "dragstart",
    "drop",
    "formdata",
    "input",
    "keydown",
    "keypress",
    "keyup",
    "lostpointercapture",
    "mousedown",
    "mousemove",
    "mouseout",
    "mouseover",
    "mouseup",
    "pointercancel",
    "pointerdown",
    "pointermove",
    "pointerout",
    "pointerover",
    "pointerup",
    "reset",
    "securitypolicyviolation",
    "select",
    "selectstart",
    "slotchange",
    "submit",
    "touchcancel",
    "touchend",
    "touchmove",
    "touchstart",
    "transitioncancel",
    "transitionend",
    "transitionrun",
    "transitionstart",
    "webkitanimationend",
    "webkitanimationiteration",
    "webkitanimationstart",
    "webkittransitionend",
    "wheel",
    "DOMContentLoaded",
    "copy",
    "cut",
    "paste",
    "fullscreenchange",
    "fullscreenerror",
    "pointerlockchange",
    "pointerlockerror",
    "visibilitychange",
];

/// Have Leptos hear on the window all that it ever will, which is nothing where it
/// does not delegate events.
fn listen() {
    let element = Rndr::create_element("div", None);
    let key = |name| format!("$$${name}");
    // Is undone as it is dropped.
    let _click = ev::on(ev::click, |_| ()).attach(&element);

    if !Reflect::has(&element, &key("click").into()).unwrap_or_default() {
        return;
    }

    for &name in DELEGATED {
        let nothing = Box::new(|_| ());
        _ = Rndr::add_event_listener_delegated(&element, name.into(), key(name).into(), nothing);
    }
}

/// The outermost component of an application, which the runner resets it
/// through.
///
/// See the [crate documentation](crate) for what is reset.
#[component]
pub fn Stage(
    /// The application.
    children: ChildrenFn,
) -> impl IntoView {
    if !rehearsal_stage::driven() {
        return children();
    }

    let up = RwSignal::new(true);

    // Before the children are there, so that what they start is counted from the
    // first.
    hear(&listen);
    rehearsal_stage::install(&framework(), move |show| {
        // While the signals a listener for it may read are still there. Chrome tells
        // of it as well when it takes a focused element off the page.
        if !show {
            blur();
        }

        up.set(show);
    });

    // Leptos disposes of what the last run created before it runs this again, and
    // changes the page as soon as it returns.
    let view = move || {
        let up = up.get();
        let view = up.then(|| untrack(|| children()));
        hear(&listen);

        spawn_local(async move {
            tick().await;

            if up {
                rehearsal_stage::is_up();
            } else {
                rehearsal_stage::is_down();
            }
        });

        view
    };

    view.into_any()
}
