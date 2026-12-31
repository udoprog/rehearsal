//! What `text` and `find_all_texts` read, which is worked out in the page and
//! is to be what WebDriver's own command answers.

use rehearsal::prelude::*;

use crate::{Page, Pages};

pub const PAGE: Page = Page {
    name: "text",
    body: r##"
<style>
#cases { height: 120px; overflow: auto; }
.cut { width: 60px; height: 20px; overflow: hidden; position: relative; }
</style>
<div id="cases">
<div data-case="inline">one <b>two</b><i> three</i>  four
  five</div>
<div data-case="blocks">a<div>b</div>c<p>d</p><section><div>e</div></section></div>
<div data-case="breaks">first<br>second<br><br>fourth</div>
<table data-case="table"><thead><tr><th>Name</th><th>Points</th></tr></thead><tbody><tr><td>Ant</td><td> 5 </td></tr><tr><td></td><td>7</td></tr></tbody></table>
<div data-case="flex" style="display: flex"><span>left</span><span>right</span></div>
<div data-case="contents"><div style="display: contents">in <b>contents</b></div></div>
<div data-case="upper" style="text-transform: uppercase">loud</div>
<div data-case="capital" style="text-transform: capitalize">each word</div>
<pre data-case="pre">  two  spaces
	tab</pre>
<div data-case="pre-line" style="white-space: pre-line">a  b
c</div>
<div data-case="marks">non&nbsp;breaking &nbsp; zero&#x200b;width</div>
<div data-case="none">seen<span style="display: none">not</span></div>
<div data-case="all-none" style="display: none">nothing</div>
<div data-case="invisible" style="visibility: hidden">not<b style="visibility: visible">seen</b></div>
<div data-case="clear" style="opacity: 0">not<b>either</b></div>
<div data-case="faint" style="opacity: 0.1">faint</div>
<div style="opacity: 0"><p data-case="under-clear">not under it</p></div>
<div data-case="flat" style="height: 0">flat<div style="height: 0; overflow: hidden">gone</div></div>
<div data-case="cut" class="cut">in<div style="position: absolute; top: 50px">below</div><div style="position: absolute; left: -200px; width: 50px">left</div></div>
<div data-case="read-out"><span style="position: absolute; width: 1px; height: 1px; overflow: hidden; clip-path: inset(50%)">said</span> shown</div>
<div data-case="scrolled" style="height: 20px; overflow: auto"><p>top</p><p style="margin-top: 200px">further</p></div>
<div data-case="fixed"><span style="position: fixed; left: 5px; top: 5px">pinned</span> here <span style="position: fixed; left: -500px">away</span></div>
<details data-case="shut"><summary>summary</summary>folded <b>away</b></details>
<details data-case="open" open><summary>summary</summary>unfolded</details>
<select data-case="select"><option>One</option><option>Two</option></select>
<div data-case="drawing">icon <svg width="10" height="10"><title>titled</title><text y="9">x</text><path d="M0 0H5" stroke="red"/></svg></div>
<div data-case="shadow">light</div>
<div data-case="fields">label <input value="typed"><textarea>area</textarea><button>press</button></div>
<div data-case="empty"></div>
<div data-case="lone-space" style="height: 0">
&nbsp;</div>
<div data-case="space-line">before<div style="height: 0">
&nbsp;</div>after</div>
<div data-case="broken-line">before<i style="display: inline-block">
</i>after</div>
<div data-case="above" style="position: absolute; top: -500px">above<span style="display: none">not</span></div>
<div data-case="above-unseen" style="position: absolute; top: -500px">above<span style="visibility: hidden; font-size: 0">not</span></div>
<div data-case="above-alone" style="position: absolute; top: -500px">above</div>
<div data-case="slid-out" class="cut"><div style="position: absolute; left: -200px; width: 50px">panel<b style="display: none">not</b></div></div>
</div>
"##,
    script: r##"
document.querySelector("[data-case=shadow]").attachShadow({ mode: "open" }).innerHTML = "<p>dark <slot></slot></p>";
"##,
};

pub async fn text_is_what_webdriver_reads(
    driver: &mut TestDriver,
    pages: &mut Pages,
) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    let cases = driver.find_all("[data-case]").await?;
    let together = driver.find_all_texts("[data-case]").await?;
    ensure!(cases.len() == together.len());

    let mut wrong = Vec::new();

    for (case, together) in cases.iter().zip(together) {
        let name = case.attr("data-case").await?;
        let expected = case.element().text().await?;
        let alone = case.text().await?;

        if alone != expected || together != expected {
            wrong.push(format!(
                "{name}: WebDriver {expected:?}, alone {alone:?}, together {together:?}"
            ));
        }
    }

    ensure!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}

pub async fn text_reads_only_what_shows(driver: &mut TestDriver, pages: &mut Pages) -> Result<()> {
    pages.open(driver, &PAGE).await?;

    for (name, expected) in [
        ("inline", "one two three four five"),
        ("blocks", "a\nb\nc\nd\ne"),
        ("breaks", "first\nsecond\n\nfourth"),
        ("table", "Name Points\nAnt 5\n7"),
        ("upper", "LOUD"),
        ("none", "seen"),
        ("invisible", "seen"),
        ("clear", ""),
        ("under-clear", ""),
        ("cut", "in"),
        ("scrolled", "top\nfurther"),
        ("empty", ""),
    ] {
        let case = driver
            .find_one_by(format!("[data-case={name}]").as_str())
            .await?;
        let text = case.text().await?;
        ensure!(text == expected, "{name} reads {text:?}, not {expected:?}");
    }

    Ok(())
}
