//! `mark_page`, `page_kept`, `mark` and `kept_marked`.

use std::cell::Cell;
use std::time::Instant;

use anyhow::Error;
use rehearsal::prelude::*;

use crate::{BRIEF, Page, Pages, eval, logged, waits};

pub const PAGE: Page = Page {
    name: "marks",
    body: r##"
<ul data-test="items"><li>one</li><li>two</li><li>three</li></ul>
<button data-test="retext">Retext</button>
<button data-test="replace">Replace</button>
<button data-test="route">Route</button>
"##,
    script: r##"
const items = document.querySelector("[data-test=items]");
document.querySelector("[data-test=retext]").addEventListener("click", () => {
    for (const item of items.children) item.textContent += "!";
    record("retexted");
});
document.querySelector("[data-test=replace]").addEventListener("click", () => {
    const last = items.lastElementChild;
    const copy = document.createElement("li");
    copy.textContent = last.textContent;
    last.replaceWith(copy);
    record("replaced");
});
document.querySelector("[data-test=route]").addEventListener("click", () => {
    history.pushState(null, "", "/marks?routed=1");
    record("routed");
});
"##,
};

pub async fn page_kept_tells_client_side_navigation_from_reload(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    ensure!(!driver.page_kept().await?, "a page never marked was kept");

    driver.mark_page().await?;
    ensure!(driver.page_kept().await?, "a page just marked was not kept");

    driver.press_nth("[data-test=route]", 0).await?;
    logged(driver, "routed").await?;
    ensure!(
        driver.page_kept().await?,
        "a client-side navigation lost the mark"
    );

    driver.reload().await?;
    ensure!(!driver.page_kept().await?, "a reload kept the mark");
    Ok(())
}

/// The page comes back with its body late, and is not taken for loaded before
/// there is one to look at.
pub async fn a_wait_for_the_mark_to_go_ends_once_the_page_is_loaded_again(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;
    driver.mark_page().await?;

    let late = pages.address(&format!(
        "{}/{}",
        waits::LATE.trim_start_matches('/'),
        PAGE.name
    ));
    eval(
        driver,
        &format!("setTimeout(() => location.assign({late:?}), 50);"),
    )
    .await?;

    driver
        .wait_until("the page to be loaded again", async || {
            Ok(!driver.page_kept().await?)
        })
        .await?;

    let body = eval(driver, "return document.body !== null;").await?;
    ensure!(body == true, "the wait ended on a page without a body");
    Ok(())
}

pub async fn kept_marked_counts_elements_a_render_kept(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    ensure!(driver.kept_marked("[data-test=items] li").await? == 0);

    let marked = driver.mark("[data-test=items] li").await?;
    ensure!(marked == 3, "marked {marked}");
    ensure!(driver.kept_marked("[data-test=items] li").await? == 3);

    driver.press_nth("[data-test=retext]", 0).await?;
    logged(driver, "retexted").await?;
    let kept = driver.kept_marked("[data-test=items] li").await?;
    ensure!(kept == 3, "changing their text kept {kept}");

    driver.press_nth("[data-test=replace]", 0).await?;
    logged(driver, "replaced").await?;
    let kept = driver.kept_marked("[data-test=items] li").await?;
    ensure!(kept == 2, "replacing one kept {kept}");

    // The mark is not an attribute the page could see.
    let items = driver.find_one_by("[data-test=items]").await?;
    let html = items.prop("innerHTML").await?;
    ensure!(!html.contains("e2e"), "the markup shows the mark: {html}");

    ensure!(driver.mark("[data-test=nothing]").await? == 0);
    Ok(())
}

/// Run `count` while the elements it looks for are replaced again and again.
///
/// The browser takes one command at a time, in order, and there is always a
/// replacement waiting its turn: one comes between finding the elements and
/// handing them back, so `count` can only answer by looking again once they
/// are left alone.
async fn while_replaced(
    driver: &TestDriver,
    count: impl Future<Output = Result<usize>>,
) -> Result<usize> {
    let until = Instant::now() + BRIEF;
    let left_alone = Cell::new(false);

    let replace = async || {
        while Instant::now() < until {
            eval(
                driver,
                "for (const item of document.querySelectorAll('[data-test=items] li')) \
                     item.replaceWith(item.cloneNode(true));",
            )
            .await?;
        }

        Ok::<_, Error>(())
    };

    let (counted, _) = tokio::try_join!(
        async {
            let counted = count.await?;
            ensure!(
                left_alone.get(),
                "answered {counted} without meeting a stale element"
            );
            Ok(counted)
        },
        async {
            tokio::try_join!(replace(), replace())?;
            left_alone.set(true);
            Ok(())
        }
    )?;

    Ok(counted)
}

pub async fn mark_and_kept_marked_look_again_after_a_stale_element(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    let items = "[data-test=items] li";

    let marked = while_replaced(driver, driver.mark(items)).await?;
    ensure!(marked == 3, "marked {marked}");
    let kept = driver.kept_marked(items).await?;
    ensure!(
        kept == 3,
        "of the elements left in the page, {kept} are marked"
    );

    let kept = while_replaced(driver, driver.kept_marked(items)).await?;
    ensure!(kept == 0, "replacing every element kept {kept}");
    Ok(())
}

pub async fn mark_takes_any_by(driver: &mut TestDriver, pages: &mut Pages) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    let marked = driver.mark(By::XPath("//li[text()='two']")).await?;
    ensure!(marked == 1, "marked {marked}");

    // Selectors with quotes reach the page as given.
    ensure!(driver.kept_marked("li:not([data-x=\"it's\"])").await? == 1);
    Ok(())
}
