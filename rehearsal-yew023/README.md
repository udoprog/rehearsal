# rehearsal-yew023

[<img alt="github" src="https://img.shields.io/badge/github-udoprog/rehearsal-8da0cb?style=for-the-badge&logo=github" height="20">](https://github.com/udoprog/rehearsal)
[<img alt="crates.io" src="https://img.shields.io/crates/v/rehearsal-yew023.svg?style=for-the-badge&color=fc8d62&logo=rust" height="20">](https://crates.io/crates/rehearsal-yew023)
[<img alt="docs.rs" src="https://img.shields.io/badge/docs.rs-rehearsal--yew023-66c2a5?style=for-the-badge&logoColor=white" height="20">](https://docs.rs/rehearsal-yew023)

Reset a [Yew] application in place between the browser tests of
[`rehearsal`], instead of loading its page again for each one.

Loading a page means fetching, compiling and starting the application's
WebAssembly, which is most of what a short test costs. A [`Stage`] takes the
application down and mounts it afresh in the page that is already there.

## Usage

Wrap the whole application in a [`Stage`]:

```rust
use rehearsal_yew023::Stage;
use yew::prelude::*;

#[component(App)]
fn app() -> Html {
    html! { <h1>{"Hello"}</h1> }
}

#[component(Root)]
fn root() -> Html {
    html! { <Stage><App /></Stage> }
}
```

Then have the suite use it, with [`Config::staged`] in the fixture's
configuration.

Where no test drives the browser, a [`Stage`] only shows its children.

## What is reset

Everything under the [`Stage`] is dropped and created again, so component
state, contexts and whatever they clean up after themselves go with it.
Local and session storage, IndexedDB and caches are cleared, and the
address, the title and the attributes of `<html>` and `<body>` are set back.

Where the application leaves something behind that would reach the next test
(a timer, a request, a socket, a listener on the window, an element of its
own in the body), the runner says what it was and loads a fresh page
instead.

**State in a `static` or a `thread_local!` is neither reset nor noticed.**
Keep such state in a component or a context under the [`Stage`].

[`Config::staged`]: https://docs.rs/rehearsal/latest/rehearsal/struct.Config.html#method.staged
[`rehearsal`]: https://docs.rs/rehearsal
[Yew]: https://yew.rs
[`Stage`]: https://docs.rs/rehearsal-yew023/latest/rehearsal_yew023/struct.Stage.html
