# rehearsal-stage

[<img alt="github" src="https://img.shields.io/badge/github-udoprog/rehearsal-8da0cb?style=for-the-badge&logo=github" height="20">](https://github.com/udoprog/rehearsal)
[<img alt="crates.io" src="https://img.shields.io/crates/v/rehearsal-stage.svg?style=for-the-badge&color=fc8d62&logo=rust" height="20">](https://crates.io/crates/rehearsal-stage)
[<img alt="docs.rs" src="https://img.shields.io/badge/docs.rs-rehearsal--stage-66c2a5?style=for-the-badge&logoColor=white&logo=data:image/svg+xml;base64,PHN2ZyByb2xlPSJpbWciIHhtbG5zPSJodHRwOi8vd3d3LnczLm9yZy8yMDAwL3N2ZyIgdmlld0JveD0iMCAwIDUxMiA1MTIiPjxwYXRoIGZpbGw9IiNmNWY1ZjUiIGQ9Ik00ODguNiAyNTAuMkwzOTIgMjE0VjEwNS41YzAtMTUtOS4zLTI4LjQtMjMuNC0zMy43bC0xMDAtMzcuNWMtOC4xLTMuMS0xNy4xLTMuMS0yNS4zIDBsLTEwMCAzNy41Yy0xNC4xIDUuMy0yMy40IDE4LjctMjMuNCAzMy43VjIxNGwtOTYuNiAzNi4yQzkuMyAyNTUuNSAwIDI2OC45IDAgMjgzLjlWMzk0YzAgMTMuNiA3LjcgMjYuMSAxOS45IDMyLjJsMTAwIDUwYzEwLjEgNS4xIDIyLjEgNS4xIDMyLjIgMGwxMDMuOS01MiAxMDMuOSA1MmMxMC4xIDUuMSAyMi4xIDUuMSAzMi4yIDBsMTAwLTUwYzEyLjItNi4xIDE5LjktMTguNiAxOS45LTMyLjJWMjgzLjljMC0xNS05LjMtMjguNC0yMy40LTMzLjd6TTM1OCAyMTQuOGwtODUgMzEuOXYtNjguMmw4NS0zN3Y3My4zek0xNTQgMTA0LjFsMTAyLTM4LjIgMTAyIDM4LjJ2LjZsLTEwMiA0MS40LTEwMi00MS40di0uNnptODQgMjkxLjFsLTg1IDQyLjV2LTc5LjFsODUtMzguOHY3NS40em0wLTExMmwtMTAyIDQxLjQtMTAyLTQxLjR2LS42bDEwMi0zOC4yIDEwMiAzOC4ydi42em0yNDAgMTEybC04NSA0Mi41di03OS4xbDg1LTM4Ljh2NzUuNHptMC0xMTJsLTEwMiA0MS40LTEwMi00MS40di0uNmwxMDItMzguMiAxMDIgMzguMnYuNnoiPjwvcGF0aD48L3N2Zz4K" height="20">](https://docs.rs/rehearsal-stage)
[<img alt="build status" src="https://img.shields.io/github/actions/workflow/status/udoprog/rehearsal/ci.yml?branch=main&style=for-the-badge" height="20">](https://github.com/udoprog/rehearsal/actions?query=branch%3Amain)

The half of a stage that is the same for every framework, through which
[`rehearsal`] resets an application in place between browser tests.

**This is for crates that provide a stage, not for applications.** Those wrap
themselves in the stage of their framework, such as [`rehearsal-yew023`].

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

[`driven`]: https://docs.rs/rehearsal-stage/latest/rehearsal_stage/fn.driven.html
[`install`]: https://docs.rs/rehearsal-stage/latest/rehearsal_stage/fn.install.html
[`is_down`]: https://docs.rs/rehearsal-stage/latest/rehearsal_stage/fn.is_down.html
[`is_up`]: https://docs.rs/rehearsal-stage/latest/rehearsal_stage/fn.is_up.html
[`rehearsal-yew023`]: https://docs.rs/rehearsal-yew023
[`rehearsal`]: https://docs.rs/rehearsal
