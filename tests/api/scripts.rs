//! What is injected into the page: `watch_for_errors`, `error_seen`,
//! `ensure_no_errors`, `forget_errors`,
//! `capture_clipboard`, `wait_copied`, `delay_websocket_sends`,
//! `stop_delaying_websocket_sends`, `watch_mutations` and `mutations`, also on a
//! page that forbids inline scripts.

use rehearsal::prelude::*;

use crate::{BRIEF, Page, Pages, eval, logged, logged_exactly};

pub const PAGE: Page = Page {
    name: "scripts",
    body: r##"
<button data-test="throw">Throw</button>
<button data-test="reject">Reject</button>
<button data-test="complain">Complain</button>
<button data-test="reject-empty">Reject with nothing said</button>
<button data-test="complain-empty">Complain with nothing said</button>
<button data-test="complain-symbol">Complain of a symbol</button>
<button data-test="reject-object">Reject with an object</button>
<button data-test="panic">Panic</button>
<button data-test="copy">Copy</button>
<button data-test="lose-clipboard">Lose the clipboard</button>
<button data-test="send">Send</button>
<button data-test="mutate">Mutate</button>
<button data-test="recolour">Recolour</button>
<button data-test="redraw">Redraw</button>
<button data-test="remove">Remove</button>
<button data-test="declare">Declare</button>
<div data-test="watched"><span class="leaf">leaf</span><svg class="drawn"></svg><canvas width="10" height="10"></canvas></div>
"##,
    script: r##"
const on = (test, run) => document.querySelector(`[data-test=${test}]`).addEventListener("click", run);
on("throw", () => setTimeout(() => { throw new Error("boom"); }));
on("reject", () => { Promise.reject("nope"); });
on("complain", () => console.error("complained", 1));
on("reject-empty", () => { Promise.reject(""); });
on("complain-empty", () => console.error(""));
const complain = console.error;
console.error = (...args) => { record(`console took ${args.length}`); complain(...args); };
on("complain-symbol", () => {
    try {
        console.error("a", Symbol("x"));
        record("complained");
    } catch (e) {
        record(`console threw ${e}`);
    }
});
on("reject-object", () => { Promise.reject({ code: 7 }); });
on("panic", () => {
    console.error("panicked at src/app.rs: the real reason");
    setTimeout(() => { throw new Error("unreachable executed"); });
});
on("copy", () => { navigator.clipboard.writeText("copied text"); });
on("lose-clipboard", () => {
    Object.defineProperty(navigator, "clipboard", { value: undefined });
    record("no clipboard");
});
const original = WebSocket.prototype.send;
on("send", () => record(WebSocket.prototype.send === original ? "original send" : "patched send"));
const watched = document.querySelector("[data-test=watched]");
on("mutate", () => {
    watched.dataset.state = "on";
    watched.append(document.createElement("i"));
});
on("recolour", () => watched.querySelector("svg").setAttribute("fill", "red"));
on("redraw", () => watched.querySelector("canvas").getContext("2d").clearRect(0, 0, 10, 10));
on("remove", () => watched.remove());
on("declare", () => {
    const script = document.createElement("script");
    script.textContent = "const say = 'said'; const was = 'was'; record(`declared ${say} ${was}`);";
    document.body.append(script);
});
"##,
};

/// Where [`LOCKED`] is served, as [`Page::name`] is.
pub const LOCKED_NAME: &str = "locked";

/// A page that forbids inline scripts, served with [`LOCKED_POLICY`]. Its
/// script is [`LOCKED_SCRIPT`], so it is not a [`Page`].
pub const LOCKED: &str = r##"<!doctype html>
<html>
<head><title>locked</title></head>
<body>
<button data-test="throw">Throw</button>
<button data-test="reject">Reject</button>
<button data-test="complain">Complain</button>
<button data-test="copy">Copy</button>
<button data-test="store">Store</button>
<button data-test="fetch">Fetch</button>
<button data-test="send">Send</button>
<a data-test="save" href="/download.json" download>Save</a>
<ol data-test="log"></ol>
<script src="/locked.js"></script>
</body>
</html>
"##;

/// Where [`LOCKED_SCRIPT`] is served.
pub const LOCKED_SCRIPT_NAME: &str = "locked.js";

/// The script of [`LOCKED`].
pub const LOCKED_SCRIPT: &str = r##"
const record = line => {
    const item = document.createElement("li");
    item.textContent = line;
    document.querySelector("[data-test=log]").append(item);
};
const on = (test, run) => document.querySelector(`[data-test=${test}]`).addEventListener("click", run);
on("throw", () => setTimeout(() => { throw new Error("boom"); }));
on("reject", () => { Promise.reject(new TypeError("nope")); });
on("complain", () => console.error("complained", { code: 7 }));
on("copy", () => {
    const copied = navigator.clipboard.writeText("copied text");
    record(`copying is a promise: ${copied instanceof Promise}`);
});
on("store", () => {
    try {
        record(`read ${localStorage.getItem("key")}`);
    } catch (e) {
        record(`blocked ${e.name}`);
    }
});
on("fetch", () => {
    const answer = fetch("/download.json");
    record(`fetching is a promise: ${answer instanceof Promise}`);
    answer.then(response => record(`answered ${response.status}`));
});
on("send", () => {
    const socket = new WebSocket(`ws://${location.host}/socket`);
    socket.binaryType = "arraybuffer";
    socket.addEventListener("open", () => socket.send(new TextEncoder().encode("hello").buffer));
    socket.addEventListener("message", e => record(`echoed ${new TextDecoder().decode(e.data)}`));
});
document.body.dataset.page = "locked";
"##;

/// The header [`LOCKED`] is served with.
pub const LOCKED_POLICY: &str = "content-security-policy: script-src 'self'\r\n";

/// A page whose own globals have the names the error watcher uses inside.
pub const COLLIDE: Page = Page {
    name: "collide",
    body: r##"
<button data-test="reject">Reject</button>
"##,
    script: r##"
const say = "the page's say";
let was = "the page's was";
document.querySelector("[data-test=reject]").addEventListener("click", () => {
    Promise.reject(`collided with ${say} and ${was}`);
});
"##,
};

/// Forget what the page threw, once the test has heard it, so the runner
/// does not fail the test for it.
async fn forget_the_throw(driver: &TestDriver) -> Result<()> {
    eval(driver, "document.body.removeAttribute('data-threw')").await?;
    ensure!(
        driver.error_seen().await?.is_none(),
        "the throw was not forgotten"
    );
    Ok(())
}

/// Wait for the page to have thrown something that says `what`.
async fn threw(driver: &TestDriver, what: &str) -> Result<()> {
    driver
        .wait_until(format_args!("the page to throw {what:?}"), async || {
            Ok(driver
                .error_seen()
                .await?
                .is_some_and(|threw| threw.contains(what)))
        })
        .await
}

pub async fn watch_for_errors_hears_a_throw(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    // Watching twice installs one listener, not two.
    driver.watch_for_errors().await?;
    ensure!(driver.error_seen().await?.is_none(), "a quiet page threw");

    driver.press_nth("[data-test=throw]", 0).await?;
    // What it said, and where it was thrown.
    threw(driver, "Error: boom").await?;
    ensure!(
        driver
            .error_seen()
            .await?
            .is_some_and(|threw| threw.contains(&format!("{}:", pages.address("scripts")))),
        "the throw did not say where it was thrown"
    );
    forget_the_throw(driver).await?;

    driver.press_nth("[data-test=complain]", 0).await?;
    threw(driver, "complained 1").await?;
    forget_the_throw(driver).await
}

pub async fn ensure_no_errors_fails_on_what_the_page_threw(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    driver.ensure_no_errors().await?;

    driver.press_nth("[data-test=throw]", 0).await?;
    threw(driver, "Error: boom").await?;

    let Err(error) = driver.ensure_no_errors().await else {
        bail!("a page that threw passed");
    };

    ensure!(
        error.to_string().starts_with("the page threw: ") && error.to_string().contains("boom"),
        "the failure said {error:#}"
    );

    forget_the_throw(driver).await?;
    driver.ensure_no_errors().await
}

pub async fn watch_for_errors_hears_a_rejection(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    driver.press_nth("[data-test=reject]", 0).await?;
    threw(driver, "nope").await?;
    forget_the_throw(driver).await
}

/// A Rust panic says why on the console, then traps: the reason must outlive
/// the trap.
pub async fn watch_for_errors_keeps_the_first_error_first(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    driver.press_nth("[data-test=panic]", 0).await?;
    threw(driver, "unreachable executed").await?;

    let seen = driver.error_seen().await?.unwrap_or_default();
    ensure!(
        seen.starts_with("panicked at src/app.rs: the real reason\n"),
        "heard {seen:?}"
    );
    forget_the_throw(driver).await
}

pub async fn watch_for_errors_hears_an_empty_message(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    for button in ["reject-empty", "complain-empty"] {
        driver
            .press_nth(&format!("[data-test={button}]"), 0)
            .await?;
        threw(driver, "(no message)")
            .await
            .with_context(|| button.to_owned())?;
        forget_the_throw(driver).await?;
    }

    Ok(())
}

pub async fn watch_for_errors_takes_values_that_are_not_text(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    // Neither the page nor the console it had before notices the watch.
    driver.press_nth("[data-test=complain-symbol]", 0).await?;
    logged_exactly(driver, ["console took 2", "complained"]).await?;
    threw(driver, "a Symbol(x)").await?;
    forget_the_throw(driver).await?;

    driver.press_nth("[data-test=reject-object]", 0).await?;
    threw(driver, r#"{"code":7}"#).await?;
    forget_the_throw(driver).await
}

/// What the page threw is still there after `how` navigated away from it, and
/// still fails the test, until the test forgets it.
async fn kept_after(driver: &TestDriver, how: &str) -> Result<()> {
    let seen = driver.error_seen().await?.unwrap_or_default();
    ensure!(
        seen.matches("Error: boom").count() == 1,
        "after {how}, heard {seen:?}"
    );
    ensure!(
        driver.ensure_no_errors().await.is_err(),
        "after {how}, a page that threw passed"
    );

    driver.forget_errors().await?;
    driver
        .ensure_no_errors()
        .await
        .with_context(|| format!("forgetting after {how}"))
}

pub async fn error_seen_keeps_what_was_thrown_before_a_navigation(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    let throw = async || {
        driver.press_nth("[data-test=throw]", 0).await?;
        threw(driver, "Error: boom").await
    };

    throw().await?;
    driver.reload().await?;
    kept_after(driver, "reload").await?;

    throw().await?;
    driver.reopen_with("again=1").await?;
    kept_after(driver, "reopen_with").await?;

    throw().await?;
    driver.visit(&pages.address(PAGE.name), PAGE.name).await?;
    kept_after(driver, "visit").await?;

    throw().await?;
    driver.in_frame(390, 600).await?;
    kept_after(driver, "in_frame").await?;

    throw().await?;
    driver.in_frame(400, 600).await?;
    kept_after(driver, "in_frame again").await?;

    throw().await?;
    driver.leave_frame().await?;
    kept_after(driver, "leave_frame").await?;

    // What is thrown on either side of a navigation is told in order.
    throw().await?;
    driver.reload().await?;
    driver.press_nth("[data-test=complain]", 0).await?;
    threw(driver, "complained 1").await?;
    let seen = driver.error_seen().await?.unwrap_or_default();
    ensure!(
        seen.starts_with("Error: boom") && seen.ends_with("complained 1"),
        "heard {seen:?}"
    );
    driver.forget_errors().await?;

    // What was forgotten before a navigation does not come back after it.
    throw().await?;
    forget_the_throw(driver).await?;
    driver.reload().await?;
    driver.ensure_no_errors().await
}

pub async fn watch_for_errors_keeps_out_of_the_page_globals(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    // A page with globals of the watcher's names is still watched.
    pages.open(driver, &COLLIDE).await?;
    driver.press_nth("[data-test=reject]", 0).await?;
    threw(driver, "collided with the page's say and the page's was").await?;
    forget_the_throw(driver).await?;

    // And a page that declares them once it is watched still can.
    pages.open(driver, &PAGE).await?;
    driver.press_nth("[data-test=declare]", 0).await?;
    logged_exactly(driver, ["declared said was"]).await
}

pub async fn capture_clipboard_and_wait_copied(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    driver.capture_clipboard().await?;
    driver.press_nth("[data-test=copy]", 0).await?;
    driver.wait_copied("copied text").await
}

pub async fn capture_clipboard_again_forgets_an_earlier_copy(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    driver.capture_clipboard().await?;
    driver.press_nth("[data-test=copy]", 0).await?;
    driver.wait_copied("copied text").await?;

    driver.capture_clipboard().await?;

    // Nothing copied is not an empty text copied either.
    for text in ["copied text", ""] {
        let waited = driver
            .wait_until_within(BRIEF, "a copy", async || {
                driver.wait_copied(text).await.map(|()| true)
            })
            .await;
        ensure!(waited.is_err(), "{text:?} was copied before the capture");
    }

    driver.press_nth("[data-test=copy]", 0).await?;
    driver.wait_copied("copied text").await
}

/// As outside a secure context, where a page has no clipboard to capture.
pub async fn capture_clipboard_fails_on_a_page_without_one(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    driver.press_nth("[data-test=lose-clipboard]", 0).await?;
    logged_exactly(driver, ["no clipboard"]).await?;

    let Err(error) = driver.capture_clipboard().await else {
        bail!("captured a clipboard the page does not have");
    };

    let said = format!("{error:#}");
    ensure!(said.contains("threw TypeError"), "it said {said:?}");
    Ok(())
}

pub async fn watch_for_errors_hears_a_page_that_blocks_scripts(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    driver.webdriver().goto(pages.address(LOCKED_NAME)).await?;
    driver.wait_page(LOCKED_NAME).await?;
    ensure!(driver.error_seen().await?.is_none(), "a quiet page threw");

    let script = format!("{}:", pages.address(LOCKED_SCRIPT_NAME));

    for (button, says) in [("throw", "Error: boom"), ("reject", "TypeError: nope")] {
        driver
            .press_nth(&format!("[data-test={button}]"), 0)
            .await?;
        threw(driver, says).await?;

        // What it said comes first and once, then where it was thrown.
        let seen = driver.error_seen().await?.unwrap_or_default();
        ensure!(
            seen.starts_with(says) && seen.matches(says).count() == 1 && seen.contains(&script),
            "heard {seen:?}"
        );
        forget_the_throw(driver).await?;
    }

    driver.press_nth("[data-test=complain]", 0).await?;
    threw(driver, r#"complained {"code":7}"#).await?;
    forget_the_throw(driver).await
}

pub async fn injected_scripts_run_on_a_page_that_blocks_scripts(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    driver.webdriver().goto(pages.address(LOCKED_NAME)).await?;
    driver.wait_page(LOCKED_NAME).await?;

    driver.capture_clipboard().await?;
    driver.press_nth("[data-test=copy]", 0).await?;
    driver.wait_copied("copied text").await?;

    driver.block_local_storage().await?;
    driver.press_nth("[data-test=store]", 0).await?;

    driver.hold_fetches("download").await?;
    driver.press_nth("[data-test=fetch]", 0).await?;
    ensure!(driver.held_fetches().await? == 1, "the fetch is not held");
    driver.release_fetches().await?;
    logged(driver, "answered 200").await?;

    driver.hold_websocket_sends(Some("hello")).await?;
    driver.delay_websocket_sends(10).await?;
    driver.press_nth("[data-test=send]", 0).await?;
    driver
        .wait_until("the send to be held", async || {
            Ok(driver.held_websocket_sends().await? == 1)
        })
        .await?;
    driver.stop_delaying_websocket_sends().await?;
    driver.release_websocket_sends().await?;

    logged_exactly(
        driver,
        [
            "copying is a promise: true",
            "blocked SecurityError",
            "fetching is a promise: true",
            "answered 200",
            "echoed hello",
        ],
    )
    .await?;

    driver.disconnect_websockets().await?;
    driver.reconnect_websockets().await?;

    driver.capture_downloads().await?;
    driver.press_nth("[data-test=save]", 0).await?;
    let saved = driver.take_download().await?;
    ensure!(saved.name() == "download.json", "saved {:?}", saved.name());
    Ok(())
}

pub async fn delay_websocket_sends_patches_and_restores_send(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    driver.press_nth("[data-test=send]", 0).await?;
    driver.delay_websocket_sends(10).await?;
    // A second delay does not stack on the first: the one it restores is
    // still the page's own.
    driver.delay_websocket_sends(20).await?;
    driver.press_nth("[data-test=send]", 0).await?;
    driver.stop_delaying_websocket_sends().await?;
    driver.press_nth("[data-test=send]", 0).await?;

    logged_exactly(driver, ["original send", "patched send", "original send"]).await
}

pub async fn watch_mutations_counts_changes(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    unwatched(driver).await?;

    let watched = driver.find_one_by("[data-test=watched]").await?;
    driver.watch_mutations(&watched).await?;

    driver.press_nth("[data-test=mutate]", 0).await?;
    let seen = mutations_reach(driver, 2).await?;
    ensure!(
        seen == ["attributes:data-state:DIV", "childList::DIV"],
        "saw {seen:?}"
    );

    driver.press_nth("[data-test=recolour]", 0).await?;
    let seen = mutations_reach(driver, 3).await?;
    ensure!(
        seen.last()
            .is_some_and(|kind| kind == "attributes:fill:drawn"),
        "saw {seen:?}"
    );

    // Watching again starts over.
    driver.watch_mutations(&watched).await?;
    ensure!(
        driver.mutations().await? == (0, Vec::new()),
        "the count carried over"
    );

    driver.press_nth("[data-test=redraw]", 0).await?;
    driver.press_nth("[data-test=remove]", 0).await?;
    let seen = mutations_reach(driver, 2).await?;
    ensure!(seen == ["redrawn", "removed"], "saw {seen:?}");
    Ok(())
}

pub async fn mutations_refuses_a_page_loaded_again(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    let watched = driver.find_one_by("[data-test=watched]").await?;
    driver.watch_mutations(&watched).await?;
    ensure!(driver.mutations().await? == (0, Vec::new()));

    driver.reload().await?;
    driver.press_nth("[data-test=mutate]", 0).await?;
    unwatched(driver).await
}

/// [`TestDriver::mutations`] fails for want of a watch.
async fn unwatched(driver: &TestDriver) -> Result<()> {
    let Err(error) = driver.mutations().await else {
        bail!("counted mutations in a page that is not watched");
    };
    ensure!(
        format!("{error:#}").contains("no mutations are being counted"),
        "the refusal said {error:#}"
    );
    Ok(())
}

/// Wait for [`TestDriver::mutations`] to have counted `count`, and say what
/// they were.
async fn mutations_reach(driver: &TestDriver, count: u64) -> Result<Vec<String>> {
    driver
        .wait_until(format_args!("{count} mutations"), async || {
            Ok(driver.mutations().await?.0 >= count)
        })
        .await?;

    let (seen, kinds) = driver.mutations().await?;
    ensure!(seen == count, "counted {seen}: {kinds:?}");
    Ok(kinds)
}
