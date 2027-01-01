//! A small application in a [`Stage`], for `tests/suite.rs` to drive.

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_meta::{Body, Meta, Style, Title, provide_meta_context};
use leptos_router::components::{A, Route, Router, Routes};
use leptos_router::hooks::{query_signal, use_location};
use leptos_router::path;
use rehearsal_leptos08::Stage;

/// Kept nowhere else, so it starts over with the application.
#[derive(Clone, Copy)]
struct Count {
    count: RwSignal<u32>,
}

/// Ask the server, whichever it is, what it is called.
async fn ask() -> String {
    match gloo_net::http::Request::get("/api/name").send().await {
        Ok(answer) => answer.text().await.unwrap_or_default(),
        Err(error) => error.to_string(),
    }
}

/// Say on the page, where the next test would see it, that `what` happened.
fn say(what: &str) {
    if let Some(body) = document().body() {
        _ = body.dataset().set(what, "");
    }
}

#[component]
fn App() -> impl IntoView {
    provide_meta_context();
    let count = RwSignal::new(0);
    provide_context(Count { count });

    Effect::new(move || {
        if count.get() > 0 {
            say("counted");
        }
    });

    on_cleanup(|| say("cleaned"));

    view! {
        <Title text=move || format!("Counted {}", count.get()) />
        <Meta name="description" content="A counter" />
        <Style>"output { color: green; }"</Style>
        <Body {..} class="counting" />
        <Router>
            <nav>
                <A href="/start" attr:data-test="to-start">"Start"</A>
                <A href="/next" attr:data-test="to-next">"Next"</A>
                // With `delegation`, the router hears of the click before this does.
                <a href="/next" data-test="to-nowhere" on:click=|event| event.prevent_default()>
                    "Nowhere"
                </a>
            </nav>
            <main>
                <Path />
                <Routes fallback=|| "Nothing here">
                    <Route path=path!("/start") view=Counter />
                    <Route path=path!("/undriven") view=Counter />
                    <Route path=path!("/next") view=|| view! { <p data-test="next">"Next"</p> } />
                </Routes>
            </main>
        </Router>
    }
}

#[component]
fn Path() -> impl IntoView {
    let path = use_location().pathname;
    view! { <output data-test="path">{path}</output> }
}

#[component]
fn Counter() -> Option<impl IntoView> {
    let Count { count } = use_context()?;
    let (shown, show) = query_signal::<u32>("shown");
    let server = LocalResource::new(ask);
    let asked = RwSignal::new(0);
    let left = RwSignal::new(0);
    let note = RwSignal::new(String::new());

    let add = move |_| count.update(|count| *count = count.saturating_add(1));
    let show_more = move |_| show.set(Some(shown.get().unwrap_or_default().saturating_add(1)));

    // The one is ended with the application, and the other goes on.
    let ask_again = move |_| {
        server.refetch();

        spawn_local(async move {
            ask().await;
            asked.try_update(|asked: &mut u32| *asked = asked.saturating_add(1));
        });
    };

    let leave = move |_| {
        say("blurred");
        left.set(note.get_untracked().len());
    };

    Some(view! {
        <button data-test="add" on:click=add>"Add"</button>
        <button data-test="show" on:click=show_more>"Show"</button>
        <button data-test="ask" on:click=ask_again>"Ask"</button>
        <input data-test="note" bind:value=note on:blur=leave />
        <output data-test="count">{count}</output>
        <output data-test="shown">{move || shown.get().unwrap_or_default()}</output>
        <output data-test="asked">{asked}</output>
        <output data-test="left">{left}</output>
        <Suspense fallback=|| "Asking">
            <output data-test="server">{move || server.get()}</output>
        </Suspense>
    })
}

fn main() {
    mount_to_body(|| view! { <Stage><App /></Stage> });
}
