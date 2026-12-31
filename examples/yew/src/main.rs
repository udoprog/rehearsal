//! A small application in a [`Stage`], for `tests/suite.rs` to drive.

use gloo_timers::callback::Interval;
use rehearsal_yew023::Stage;
use web_sys::Storage;
use yew::prelude::*;
use yew_router::prelude::*;

const KEY: &str = "count";

fn storage() -> Option<Storage> {
    web_sys::window()?.local_storage().ok()?
}

/// Ask the server, whichever it is, what it is called.
fn ask(into: UseStateSetter<String>) {
    wasm_bindgen_futures::spawn_local(async move {
        if let Ok(answer) = gloo_net::http::Request::get("/api/name").send().await {
            into.set(answer.text().await.unwrap_or_default());
        }
    });
}

#[component(App)]
fn app() -> Html {
    let count = use_state(|| {
        let stored = storage().and_then(|storage| storage.get_item(KEY).ok()?);
        stored.and_then(|count| count.parse().ok()).unwrap_or(0u32)
    });

    // Kept nowhere else, so it starts over with the application.
    let pressed = use_state(|| 0u32);

    let server = use_state(String::new);

    {
        let server = server.setter();

        use_effect_with((), move |()| {
            ask(server);
            // Dropped with the component, so the stage has nothing to say of it.
            let tick = Interval::new(5000, || {});
            move || drop(tick)
        });
    }

    let add = {
        let count = count.clone();
        let pressed = pressed.clone();

        Callback::from(move |_: MouseEvent| {
            pressed.set(pressed.saturating_add(1));
            let next = *count + 1;

            if let Some(storage) = storage() {
                _ = storage.set_item(KEY, &next.to_string());
            }

            count.set(next);
        })
    };

    let leak = Callback::from(|_: MouseEvent| {
        Interval::new(5000, || {}).forget();
    });

    let path = use_location().map(|location| location.path().to_owned());

    html! {
        <main>
            <style>{"output { color: green; }"}</style>
            <button data-test="add" onclick={add}>{"Add"}</button>
            <button data-test="leak" onclick={leak}>{"Leak"}</button>
            <output data-test="count">{*count}</output>
            <output data-test="pressed">{*pressed}</output>
            <output data-test="path">{path}</output>
            <output data-test="server">{&*server}</output>
        </main>
    }
}

#[component(Root)]
fn root() -> Html {
    html! {
        <>
            <Stage><BrowserRouter><App /></BrowserRouter></Stage>
            // Not the stage's to reset, so what is put in it has to be noticed.
            <div id="overlays"></div>
        </>
    }
}

fn main() {
    yew::Renderer::<Root>::new().render();
}
