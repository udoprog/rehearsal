//! `in_frame`, `in_frame_at`, `leave_frame` and `TestDriver::PHONE`, the error watch across them,
//! and the calls that navigate from inside the frame.

use std::time::Duration;

use rehearsal::prelude::*;

use crate::{Page, Pages, eval};

pub const PAGE: Page = Page {
    name: "frame",
    body: r##"
<style>
[data-test=layout]::after { content: "wide"; }
@media (max-width: 499px) { [data-test=layout]::after { content: "narrow"; } }
</style>
<output data-test="layout"></output>
<output data-test="query"></output>
<output data-test="loads"></output>
<button data-test="throw">Throw</button>
"##,
    script: r##"
document.querySelector("[data-test=query]").textContent = location.search;
document.querySelector("[data-test=throw]").addEventListener("click", () => {
    setTimeout(() => { throw new Error("thrown in the frame"); });
});
const loads = Number(sessionStorage.getItem("loads") || 0) + 1;
sessionStorage.setItem("loads", String(loads));
document.querySelector("[data-test=loads]").textContent = String(loads);
if (window.self === window.top) {
    setInterval(() => {
        localStorage.setItem("beats", String(Number(localStorage.getItem("beats") || 0) + 1));
    }, 20);
}
"##,
};

/// A page on an origin of its own, by [`ABROAD_POLICY`]. Asked for with
/// `?back`, it goes to [`PAGE`] on the server's origin after a while, long
/// enough for a wait to look at it several times.
///
/// The server by another name would be another origin too, but Chrome blocks a
/// frame from going there, as a request into the local network.
pub const ABROAD: Page = Page {
    name: "abroad",
    body: "",
    script: r##"
if (location.search === "?back") {
    setTimeout(() => location.replace("/frame?back"), 300);
}
"##,
};

pub const ABROAD_POLICY: &str = "content-security-policy: sandbox allow-scripts\r\n";

/// What the `layout` output's media query says, in the document the driver is in.
async fn layout(driver: &TestDriver) -> Result<serde_json::Value> {
    eval(
        driver,
        "return getComputedStyle(document.querySelector('[data-test=layout]'), '::after').content",
    )
    .await
}

/// Whether the driver is in a frame of the window's own document, and not in
/// the window or a frame nested deeper.
async fn framed(driver: &TestDriver) -> Result<bool> {
    Ok(eval(
        driver,
        "return window.self !== window.top && window.parent === window.top",
    )
    .await?
        == true)
}

/// The driver is in the frame, `width` by `height`, and the page it shows is at
/// `address`: its path, query and fragment.
async fn ensure_framed_at(
    driver: &TestDriver,
    (width, height): (u32, u32),
    address: &str,
) -> Result<()> {
    ensure!(framed(driver).await?, "the driver is not in the frame");
    let size = eval(driver, "return [window.innerWidth, window.innerHeight]").await?;
    ensure!(
        size == serde_json::json!([width, height]),
        "the frame is {size}"
    );
    let at = eval(
        driver,
        "return location.pathname + location.search + location.hash",
    )
    .await?;
    ensure!(at == address, "the frame shows {at}");
    Ok(())
}

pub async fn in_frame_shows_the_page_at_the_frames_size(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;
    ensure!(layout(driver).await? == "\"wide\"", "the window is narrow");

    let (width, height) = TestDriver::PHONE;
    ensure!((width, height) == (390, 844), "a phone is {width}x{height}");
    driver.in_frame(width, height).await?;

    ensure!(framed(driver).await?, "the driver is not in the frame");
    let size = eval(driver, "return [window.innerWidth, window.innerHeight]").await?;
    ensure!(size == serde_json::json!([390, 844]), "the frame is {size}");
    ensure!(
        layout(driver).await? == "\"narrow\"",
        "the media query did not see a phone"
    );
    ensure!(
        eval(driver, "return location.pathname").await? == "/frame",
        "the frame shows another page"
    );
    driver.find_one_by("body[data-page=frame]").await?;

    // The window grew to hold the frame whole.
    driver.webdriver().enter_default_frame().await?;
    let inner = eval(driver, "return window.innerHeight").await?;
    ensure!(
        inner.as_u64().is_some_and(|inner| inner >= 844),
        "the window shows {inner}px of the frame's 844"
    );
    Ok(())
}

pub async fn in_frame_keeps_the_watch(driver: &mut TestDriver, pages: &mut Pages) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    driver.in_frame(390, 600).await?;
    ensure!(
        eval(driver, "return document.body.hasAttribute('data-watching')").await? == true,
        "the page in the frame is not watched"
    );

    driver.press_nth("[data-test=throw]", 0).await?;
    driver
        .wait_until("the frame's throw to be heard", async || {
            Ok(driver.error_seen().await?.is_some())
        })
        .await?;

    let threw = driver.error_seen().await?.unwrap_or_default();
    ensure!(threw.contains("thrown in the frame"), "heard {threw:?}");

    // Heard, and forgotten, so the test itself passes.
    eval(driver, "document.body.removeAttribute('data-threw')").await?;
    Ok(())
}

pub async fn in_frame_leaves_an_unwatched_test_unwatched(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    driver.webdriver().goto(pages.address(PAGE.name)).await?;
    driver.find_one_by("body[data-page=frame]").await?;

    driver.in_frame(390, 600).await?;
    ensure!(
        eval(driver, "return document.body.hasAttribute('data-watching')").await? == false,
        "the frame is watched for a test that never asked"
    );
    Ok(())
}

pub async fn in_frame_at_opens_a_path_on_the_page_origin(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    driver.in_frame_at("frame?at=1", 390, 600).await?;
    driver.wait_texts("[data-test=query]", ["?at=1"]).await?;

    // Inside the frame, a relative path resolves against the frame's page,
    // and the frame is opened again rather than nested.
    driver.in_frame_at("/frame?again=1", 400, 500).await?;
    driver.wait_texts("[data-test=query]", ["?again=1"]).await?;
    ensure!(framed(driver).await?, "the frame is nested or gone");
    let size = eval(driver, "return [window.innerWidth, window.innerHeight]").await?;
    ensure!(size == serde_json::json!([400, 500]), "the frame is {size}");
    Ok(())
}

pub async fn in_frame_again_reopens_the_page_in_the_frame(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    driver.in_frame_at("frame?kept=1", 390, 600).await?;
    driver.in_frame(390, 844).await?;
    driver.wait_texts("[data-test=query]", ["?kept=1"]).await?;
    ensure!(framed(driver).await?, "the frame is nested or gone");
    Ok(())
}

pub async fn in_frame_at_refuses_another_origin(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    let Err(error) = driver
        .in_frame_at("http://elsewhere.invalid/frame", 390, 844)
        .await
    else {
        bail!("opened a frame on another origin");
    };

    let said = format!("{error:#}");
    ensure!(said.contains("not on the origin"), "it said {said:?}");
    ensure!(
        !framed(driver).await?,
        "the driver went into a frame anyway"
    );
    driver.find_one_by("body[data-page=frame]").await?;
    Ok(())
}

pub async fn in_frame_at_waits_for_a_page_that_comes_back_from_another_origin(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    driver.in_frame_at("/abroad?back", 390, 600).await?;
    ensure_framed_at(driver, (390, 600), "/frame?back").await
}

pub async fn in_frame_at_gives_up_on_a_page_that_stays_on_another_origin(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    let mut opened = Ok(());

    // The wait for the frame ends with the one it is inside.
    driver
        .wait_until_within(Duration::from_secs(2), "the frame", async || {
            opened = driver.in_frame_at("/abroad", 390, 600).await;
            Ok(true)
        })
        .await?;

    let Err(error) = opened else {
        bail!("entered a frame on another origin");
    };

    let said = format!("{error:#}");
    ensure!(said.contains("Timed out"), "it said {said:?}");
    ensure!(
        said.contains("it may be on another origin"),
        "it said {said:?}"
    );
    Ok(())
}

pub async fn leave_frame_opens_the_page_in_the_window(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    driver.in_frame_at("frame?left=1", 390, 844).await?;
    driver.leave_frame().await?;

    ensure!(
        eval(driver, "return window.self === window.top").await? == true,
        "the driver is still in a frame"
    );
    driver.wait_texts("[data-test=query]", ["?left=1"]).await?;
    ensure!(layout(driver).await? == "\"wide\"", "the window is narrow");
    ensure!(
        driver.count("iframe").await? == 0,
        "the window still hosts the frame"
    );
    ensure!(
        eval(driver, "return document.body.hasAttribute('data-watching')").await? == true,
        "the page is not watched after leaving the frame"
    );
    Ok(())
}

pub async fn leave_frame_refuses_outside_a_frame(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    let Err(error) = driver.leave_frame().await else {
        bail!("left a frame the driver was never in");
    };

    let said = format!("{error:#}");
    ensure!(said.contains("not in a frame"), "it said {said:?}");
    Ok(())
}

/// A hash-routed page is at an address differing from the one the window was
/// opened at by its fragment alone.
pub async fn leave_frame_loads_a_page_that_moved_by_its_fragment(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    driver.in_frame(390, 844).await?;
    eval(driver, "location.hash = '#/b'").await?;
    driver.leave_frame().await?;

    ensure!(
        eval(driver, "return window.self === window.top").await? == true,
        "the driver is still in a frame"
    );
    driver.find_one_by("body[data-page=frame]").await?;
    ensure!(
        driver.count("iframe").await? == 0,
        "the window still hosts the frame"
    );
    let hash = eval(driver, "return location.hash").await?;
    ensure!(hash == "#/b", "the window is at {hash}");
    Ok(())
}

pub async fn in_frame_stops_the_page_behind_it(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    let beats = "return Number(localStorage.getItem('beats') || 0)";
    driver
        .wait_until("the page in the window to beat", async || {
            Ok(eval(driver, beats).await?.as_u64() > Some(0))
        })
        .await?;

    driver.in_frame(390, 844).await?;
    let before = eval(driver, beats).await?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let after = eval(driver, beats).await?;
    ensure!(
        before == after,
        "the page behind the frame went on from {before} to {after}"
    );
    Ok(())
}

pub async fn reload_stays_in_the_frame(driver: &mut TestDriver, pages: &mut Pages) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    driver.in_frame_at("frame?kept=1#/b", 390, 844).await?;
    driver.wait_texts("[data-test=loads]", ["2"]).await?;
    driver.press_nth("[data-test=throw]", 0).await?;
    driver
        .wait_until("the frame's throw to be heard", async || {
            Ok(driver.error_seen().await?.is_some())
        })
        .await?;

    driver.reload().await?;
    ensure_framed_at(driver, (390, 844), "/frame?kept=1#/b").await?;
    driver.wait_texts("[data-test=loads]", ["3"]).await?;
    ensure!(
        eval(driver, "return document.body.hasAttribute('data-watching')").await? == true,
        "the reloaded page is not watched"
    );

    let threw = driver.error_seen().await?.unwrap_or_default();
    ensure!(threw.contains("thrown in the frame"), "heard {threw:?}");
    driver.forget_errors().await
}

pub async fn reopen_with_reopens_the_page_in_the_frame(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    driver.in_frame_at("/marks", 390, 844).await?;
    driver.reopen_with("a=1").await?;
    ensure_framed_at(driver, (390, 844), "/marks?a=1").await?;
    driver.find_one_by("body[data-page=marks]").await?;
    ensure!(
        eval(driver, "return document.body.hasAttribute('data-watching')").await? == true,
        "the reopened page is not watched"
    );
    Ok(())
}

/// Going to the address a page is already at loads nothing when it has a
/// fragment, in the frame and in the window alike.
pub async fn reopen_with_the_same_query_loads_a_page_with_a_fragment(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    driver.in_frame_at("frame?a=1#/b", 390, 844).await?;
    driver.wait_texts("[data-test=loads]", ["2"]).await?;
    driver.reopen_with("a=1").await?;
    ensure_framed_at(driver, (390, 844), "/frame?a=1#/b").await?;
    driver.wait_texts("[data-test=loads]", ["3"]).await?;

    driver.leave_frame().await?;
    driver.wait_texts("[data-test=loads]", ["4"]).await?;
    driver.reopen_with("a=1").await?;
    driver.wait_texts("[data-test=loads]", ["5"]).await
}

pub async fn in_second_tab_and_window_show_the_page_in_the_frame(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;
    driver.in_frame_at("/marks?a=1", 390, 844).await?;

    let driver = &*driver;
    let shows = async || {
        driver.find_one_by("body[data-page=marks]").await?;
        let at = eval(
            driver,
            "return [window.self === window.top, location.pathname + location.search]",
        )
        .await?;
        ensure!(
            at == serde_json::json!([true, "/marks?a=1"]),
            "it shows {at}"
        );
        Ok(())
    };

    driver.in_second_tab(&shows).await?;
    ensure_framed_at(driver, (390, 844), "/marks?a=1").await?;

    driver.in_second_window(&shows).await?;
    ensure_framed_at(driver, (390, 844), "/marks?a=1").await
}

pub async fn visit_from_a_frame_returns_the_address_of_its_page(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    driver.in_frame_at("/marks?a=1", 390, 844).await?;
    let was = driver.visit(&pages.address("frame"), "frame").await?;
    ensure!(was == pages.address("marks?a=1"), "it was at {was}");
    ensure!(!framed(driver).await?, "the driver is still in the frame");
    Ok(())
}
