# rehearsal-stage

[<img alt="github" src="https://img.shields.io/badge/github-udoprog/rehearsal-8da0cb?style=for-the-badge&logo=github" height="20">](https://github.com/udoprog/rehearsal)
[<img alt="crates.io" src="https://img.shields.io/crates/v/rehearsal-stage.svg?style=for-the-badge&color=fc8d62&logo=rust" height="20">](https://crates.io/crates/rehearsal-stage)
[<img alt="docs.rs" src="https://img.shields.io/badge/docs.rs-rehearsal--stage-66c2a5?style=for-the-badge&logoColor=white&logo=data:image/svg+xml;base64,PHN2ZyByb2xlPSJpbWciIHhtbG5zPSJodHRwOi8vd3d3LnczLm9yZy8yMDAwL3N2ZyIgdmlld0JveD0iMCAwIDUxMiA1MTIiPjxwYXRoIGZpbGw9IiNmNWY1ZjUiIGQ9Ik00ODguNiAyNTAuMkwzOTIgMjE0VjEwNS41YzAtMTUtOS4zLTI4LjQtMjMuNC0zMy43bC0xMDAtMzcuNWMtOC4xLTMuMS0xNy4xLTMuMS0yNS4zIDBsLTEwMCAzNy41Yy0xNC4xIDUuMy0yMy40IDE4LjctMjMuNCAzMy43VjIxNGwtOTYuNiAzNi4yQzkuMyAyNTUuNSAwIDI2OC45IDAgMjgzLjlWMzk0YzAgMTMuNiA3LjcgMjYuMSAxOS45IDMyLjJsMTAwIDUwYzEwLjEgNS4xIDIyLjEgNS4xIDMyLjIgMGwxMDMuOS01MiAxMDMuOSA1MmMxMC4xIDUuMSAyMi4xIDUuMSAzMi4yIDBsMTAwLTUwYzEyLjItNi4xIDE5LjktMTguNiAxOS45LTMyLjJWMjgzLjljMC0xNS05LjMtMjguNC0yMy40LTMzLjd6TTM1OCAyMTQuOGwtODUgMzEuOXYtNjguMmw4NS0zN3Y3My4zek0xNTQgMTA0LjFsMTAyLTM4LjIgMTAyIDM4LjJ2LjZsLTEwMiA0MS40LTEwMi00MS40di0uNnptODQgMjkxLjFsLTg1IDQyLjV2LTc5LjFsODUtMzguOHY3NS40em0wLTExMmwtMTAyIDQxLjQtMTAyLTQxLjR2LS42bDEwMi0zOC4yIDEwMiAzOC4ydi42em0yNDAgMTEybC04NSA0Mi41di03OS4xbDg1LTM4Ljh2NzUuNHptMC0xMTJsLTEwMiA0MS40LTEwMi00MS40di0uNmwxMDItMzguMiAxMDIgMzguMnYuNnoiPjwvcGF0aD48L3N2Zz4K" height="20">](https://docs.rs/rehearsal-stage)
[<img alt="build status" src="https://img.shields.io/github/actions/workflow/status/udoprog/rehearsal/ci.yml?branch=main&style=for-the-badge" height="20">](https://github.com/udoprog/rehearsal/actions?query=branch%3Amain)

The half of a stage that is the same for every framework, through which
[`rehearsal`] resets an application in place between browser tests.

**This is for crates that provide a stage, not for applications.** Those wrap
themselves in the stage of their framework, [`rehearsal-yew023`] or
[`rehearsal-leptos08`].

It keeps count of what an application starts and has not ended, clears away
what can be cleared, and says what else was left behind. What remains for the
framework is to take the application down and to show it afresh.

<br>

## Usage

A stage that is [`driven`] calls [`install`] before the application starts
anything. It is then told when to show the application and when not, and says
with [`is_up`] and [`is_down`] that the page is so:

```rust
use wasm_bindgen::JsValue;

if rehearsal_stage::driven() {
    let framework = JsValue::from(js_sys::Object::new());

    rehearsal_stage::install(&framework, |up| {
        render(up, if up { rehearsal_stage::is_up } else { rehearsal_stage::is_down });
    });
}
```

<br>

## What is reset

The framework's stage drops everything under it and creates it again. The rest
is the same for every one of them.

Local and session storage, IndexedDB and caches are cleared, and the
address, the title and the attributes of `<html>` and `<body>` are set back.
A database that the browser has not deleted within half a second counts as left
behind.

Timeouts, intervals, animation frames and idle callbacks the application
left running are cancelled. One that may yet clear something away is
waited for, for half a second at most. So is one the framework may not be able
to go on without, which then runs although the application is gone: a timeout
without a delay for Yew, an animation frame for Leptos.

Where the application leaves something behind that would reach the next test
(a request, a socket, a listener on the window, the document, `<html>` or
`<body>`, an element of its own anywhere on the page), the runner says what it
was and loads a fresh page instead.

Listeners on other elements outside the stage, and changes to their
attributes, are not noticed. Nor are listeners for `error` and
`unhandledrejection`.

What a test replaced in the browser and did not put back is noticed too:
anything of `history`, `navigator`, `document`, `screen`, `performance`,
`console`, `Math`, `Date` and the like, and the functions of `window` and of
prototypes that tests tend to replace, such as `fetch`, `open` and
`WebSocket.prototype.send`. Other prototypes are not looked at.

The page's own stylesheets are looked at too, those of its `<link>` and
`<style>` elements and `document.adoptedStyleSheets`: rules added, removed or
replaced, nested ones included, what `mediaText` says, whether a sheet is
`disabled`, and how many properties a rule sets. What is not noticed is a
property that was there and has another value, or another selector for the same
rule. Nor is anything in a sheet that another one imports, and of a sheet from
another origin only its own `disabled` and `mediaText` are seen.

A `<link>` the page has enabled counts as changed even where it is disabled and
enabled again, as the browser loads a new sheet for it.

State in a `static` or a `thread_local!` is neither reset nor noticed, and
a timer that was to change it may have been cancelled.

[`driven`]: https://docs.rs/rehearsal-stage/latest/rehearsal_stage/fn.driven.html
[`install`]: https://docs.rs/rehearsal-stage/latest/rehearsal_stage/fn.install.html
[`is_down`]: https://docs.rs/rehearsal-stage/latest/rehearsal_stage/fn.is_down.html
[`is_up`]: https://docs.rs/rehearsal-stage/latest/rehearsal_stage/fn.is_up.html
[`rehearsal-leptos08`]: https://docs.rs/rehearsal-leptos08
[`rehearsal-yew023`]: https://docs.rs/rehearsal-yew023
[`rehearsal`]: https://docs.rs/rehearsal
