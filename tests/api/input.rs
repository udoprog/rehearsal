//! `send_keys`, `clear`, `replace_text`, `focus`, `blur`, `focused_attr`, `text_selection`,
//! `set_value` and `set_text`.

use rehearsal::prelude::*;

use crate::{Page, Pages, logged, logged_exactly};

pub const PAGE: Page = Page {
    name: "input",
    body: r##"
<input data-test="name">
<output data-test="echo"></output>
<input data-test="color" type="color" value="#000000">
<p data-test="label">Original</p>
<div data-test="empty"></div>
<div data-test="quoted" tabindex="0" data-it's="yes">quoted</div>
"##,
    script: r##"
const name = document.querySelector("[data-test=name]");
const echo = document.querySelector("[data-test=echo]");
name.addEventListener("input", () => { echo.textContent = name.value; });
document.querySelector("[data-test=color]").addEventListener("change", e => record(`change ${e.target.value}`));
window.labelNode = document.querySelector("[data-test=label]").firstChild;
"##,
};

/// Fields that log what they hold at each `input`, and one that a timer keeps
/// writing its draft back to.
pub const REPLACE: Page = Page {
    name: "replace",
    body: r##"
<input data-test="line" value="old text">
<input data-test="number" type="number" value="42">
<textarea data-test="area">old
text</textarea>
<div data-test="editable" contenteditable="true">old <b>text</b></div>
<input data-test="draft" value="old text">
<input data-test="date" type="date" value="2020-01-02">
<input data-test="color" type="color" value="#112233">
<input data-test="range" type="range" value="20">
<input data-test="readonly" value="kept" readonly>
<input data-test="disabled" value="kept" disabled>
<p data-test="paragraph">kept</p>
"##,
    script: r##"
const held = field => field.value ?? field.textContent;
for (const name of ["line", "number", "area", "editable"]) {
    const field = document.querySelector(`[data-test=${name}]`);
    field.addEventListener("input", () => record(`${name}=${JSON.stringify(held(field))}`));
}
const draft = document.querySelector("[data-test=draft]");
let heard = draft.value;
draft.addEventListener("input", () => { heard = draft.value; });
setInterval(() => { draft.value = heard; }, 1);
"##,
};

pub async fn send_keys_and_clear_edit_a_field(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    let name = driver.find_one_by("[data-test=name]").await?;

    name.send_keys("hello").await?;
    driver.wait_texts("[data-test=echo]", ["hello"]).await?;
    ensure!(name.value().await? == "hello");

    name.clear().await?;
    ensure!(name.value().await?.is_empty(), "the field was not cleared");

    name.send_keys("again").await?;
    driver.wait_texts("[data-test=echo]", ["again"]).await
}

pub async fn replace_text_types_over_the_old_text(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &REPLACE).await?;

    for (name, text) in [
        ("line", "new"),
        ("number", "17"),
        ("area", "a\nb"),
        ("editable", "new"),
    ] {
        let field = driver.find_one_by(&format!("[data-test={name}]")).await?;
        field.replace_text(text).await?;
    }

    // Every `input` there was: the first key replaces the old text, so no
    // field is seen empty.
    logged_exactly(
        driver,
        [
            r#"line="n""#,
            r#"line="ne""#,
            r#"line="new""#,
            r#"number="1""#,
            r#"number="17""#,
            r#"area="a""#,
            r#"area="a\n""#,
            r#"area="a\nb""#,
            r#"editable="n""#,
            r#"editable="ne""#,
            r#"editable="new""#,
        ],
    )
    .await
}

pub async fn replace_text_empties_a_field_and_says_so(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &REPLACE).await?;

    // The second time each is empty already, and hears nothing.
    for name in ["line", "number", "area", "editable"] {
        let field = driver.find_one_by(&format!("[data-test={name}]")).await?;
        field.replace_text("").await?;
        field.replace_text("").await?;
    }

    logged_exactly(
        driver,
        [r#"line="""#, r#"number="""#, r#"area="""#, r#"editable="""#],
    )
    .await
}

pub async fn replace_text_outlasts_a_redraw_from_a_draft(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &REPLACE).await?;

    let draft = driver.find_one_by("[data-test=draft]").await?;

    for text in ["node.name = first", "", "node.name = second"] {
        draft.replace_text(text).await?;
        let value = draft.value().await?;
        ensure!(value == text, "typed {text:?}, and the field has {value:?}");
    }

    Ok(())
}

pub async fn replace_text_refuses_what_is_not_typed_over(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &REPLACE).await?;

    for (selector, why) in [
        ("[data-test=date]", "type date"),
        ("[data-test=color]", "type color"),
        ("[data-test=range]", "type range"),
        ("[data-test=readonly]", "read-only"),
        ("[data-test=disabled]", "does not take focus"),
        ("[data-test=paragraph]", "not a text field"),
        ("[data-test=editable] b", "only part of an editable"),
    ] {
        let field = driver.find_one_by(selector).await?;
        let before = field.value().await?;

        let Err(error) = field.replace_text("1").await else {
            bail!("{selector} was typed over");
        };

        ensure!(
            format!("{error:#}").contains(why),
            "{selector}: the refusal said {error:#}"
        );
        ensure!(field.value().await? == before, "{selector} was changed");
    }

    Ok(())
}

pub async fn focus_blur_and_focused_attr_follow_focus(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    ensure!(
        driver.focused_attr("data-test").await?.is_none(),
        "something has focus on a fresh page"
    );

    driver
        .find_one_by("[data-test=name]")
        .await?
        .focus()
        .await?;
    ensure!(driver.focused_attr("data-test").await?.as_deref() == Some("name"));
    ensure!(driver.focused_attr("nothing").await?.is_none());

    driver.blur().await?;
    ensure!(
        driver.focused_attr("data-test").await?.is_none(),
        "focus stayed after blur"
    );

    // An attribute name with a quote in it is passed to the page as a value,
    // not spliced into the script.
    driver
        .find_one_by("[data-test=quoted]")
        .await?
        .focus()
        .await?;
    let quoted = driver.focused_attr("data-it's").await?;
    ensure!(quoted.as_deref() == Some("yes"), "read {quoted:?}");

    Ok(())
}

pub async fn set_value_fires_the_named_event(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    let color = driver.find_one_by("[data-test=color]").await?;
    driver.set_value(&color, "#ff0000", "change").await?;

    logged(driver, "change #ff0000").await?;
    ensure!(color.value().await? == "#ff0000");
    Ok(())
}

pub async fn set_text_replaces_the_text_node(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    let label = driver.find_one_by("[data-test=label]").await?;
    driver
        .set_text(&label, "A \"quoted\" name that is\nlonger")
        .await?;

    ensure!(label.prop("textContent").await? == "A \"quoted\" name that is\nlonger");

    let kept = crate::eval(
        driver,
        "return document.querySelector('[data-test=label]').firstChild === window.labelNode",
    )
    .await?;
    ensure!(
        kept == true,
        "the text node was replaced rather than changed"
    );
    Ok(())
}

pub async fn set_text_refuses_an_element_without_text(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    let empty = driver.find_one_by("[data-test=empty]").await?;

    let Err(error) = driver.set_text(&empty, "anything").await else {
        bail!("an element without a text node was given text");
    };

    ensure!(
        format!("{error:#}").contains("no text node"),
        "the refusal said {error:#}"
    );
    Ok(())
}

pub async fn set_text_keeps_text_that_needs_escaping(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    let label = driver.find_one_by("[data-test=label]").await?;

    // A NUL before a digit is what splicing Rust's Debug escaping into the
    // script turned into a legacy octal escape; the rest are quotes,
    // backslashes, a JS line separator and template syntax.
    let text = "nul\u{0}1 back\\slash \\0 \"double\" 'single' \u{2028}line ${not} `tick`";
    driver.set_text(&label, text).await?;

    let read = crate::eval(
        driver,
        "return document.querySelector('[data-test=label]').firstChild.data",
    )
    .await?;
    ensure!(read == text, "read {read:?}");
    Ok(())
}

pub async fn text_selection_reads_the_selection(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    ensure!(
        driver.text_selection().await?.is_empty(),
        "a fresh page has a selection"
    );

    driver
        .webdriver()
        .execute(
            "window.getSelection().selectAllChildren(document.querySelector('[data-test=label]'))",
            Vec::new(),
        )
        .await?;

    let selected = driver.text_selection().await?;
    ensure!(selected == "Original", "the selection is {selected:?}");
    Ok(())
}
