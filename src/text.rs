//! What an element reads, worked out in the page.
//!
//! WebDriver has a command for it, which asks of every element with text in it
//! whether each of its ancestors shows and cuts it off, one by one: tens of
//! milliseconds for a page's worth of text, and most of a test which reads a
//! lot. [`TEXTS`] answers by the same rules, measuring each element once.

use std::sync::Arc;

use anyhow::{Context, Result};
use thirtyfour::WebElement;
use thirtyfour::session::handle::SessionHandle;

use crate::finding::read;

/// The text of each element of a list as WebDriver reads it, or `false` for one
/// which is left to WebDriver itself: with a shadow tree, the options of a list,
/// an image map, text the stylesheet capitalizes, or what one version of the
/// rules takes to have a size and another does not.
const TEXTS: &str = r#"
const LEFT = {};
const NEWLINE = /^\s*[\n\r\t]\s*$/;
const INLINE = ['inline', 'inline-block', 'inline-table', 'none', 'table-cell', 'table-column', 'table-column-group'];
const html = document.documentElement;
const known = new Map();

// What holds for an element and all above it.
const about = el => {
    let is = known.get(el);
    if (is) return is;
    const up = el.parentElement;
    if (el.shadowRoot || el.assignedSlot || (!up && el !== html)) throw LEFT;
    const above = up ? about(up) : { drawn: true, clear: false };
    const style = getComputedStyle(el);
    const folded = up?.localName === 'details' && !up.open && el.localName !== 'summary';
    is = {
        up,
        style,
        display: style.display,
        position: style.position,
        drawn: above.drawn && style.display !== 'none' && style.contentVisibility !== 'hidden' && !folded,
        clear: above.clear || Number(style.opacity) === 0,
        unseen: style.visibility === 'hidden' || style.visibility === 'collapse',
    };
    known.set(el, is);
    return is;
};

const boxOf = el => {
    const is = about(el);
    if (is.box) return is.box;
    if (el === html) return is.box = { left: 0, top: 0, right: html.clientWidth, bottom: html.clientHeight };
    const { left, top, right, bottom } = el.getBoundingClientRect();
    return is.box = { left, top, right, bottom };
};
const empty = box => box.right <= box.left || box.bottom <= box.top;

// Whether an element has a size, or holds what has one. Browsers come with
// different versions of WebDriver's rules: the older count any text there is,
// the newer none which is not displayed or is only a line break and spaces.
// Where that makes a difference, WebDriver is to say.
const sized = el => {
    const is = about(el);
    return is.sized ??= (() => {
        const box = boxOf(el);
        if (!empty(box)) return true;
        if (el.localName === 'path' && (box.right > box.left || box.bottom > box.top)) return parseInt(is.style.strokeWidth, 10) > 0;
        if (is.style.overflow === 'hidden') return false;
        const texts = [...el.childNodes].filter(node => node.nodeType === 3);
        const seen = !is.unseen && is.drawn;
        if (seen && texts.some(node => !NEWLINE.test(node.data))) return true;
        const held = [...el.children].some(sized);
        if (held ? !seen : texts.length > 0) throw LEFT;
        return held;
    })();
};

// The closest ancestor which may cut an element off: not one laid out in a
// line, and for an absolute element one it is placed by.
const holderOf = el => {
    const { position } = about(el);
    if (position === 'fixed') return el === html ? null : html;
    let up = el.parentElement;
    while (up && up !== html) {
        const is = about(up);
        const passes = is.display.startsWith('inline') || is.display === 'contents' || (position === 'absolute' && is.position === 'static');
        if (!passes) break;
        up = up.parentElement;
    }
    return up;
};

// How an element cuts off what it holds; `html` does as `body` says where it
// says nothing itself, and scrolls at least.
const cutsOf = el => {
    const { style } = about(el);
    let by = style;
    if (about(html).style.overflow === 'visible' && document.body) {
        if (el === document.body) return ['visible', 'visible'];
        if (el === html) by = about(document.body).style;
    }
    const cuts = [by.overflowX, by.overflowY];
    return el === html ? cuts.map(cut => cut === 'visible' ? 'auto' : cut) : cuts;
};

// Whether an element is out of sight in one that cuts it off, where no
// scrolling brings it back.
const lost = el => {
    const is = about(el);
    return is.lost ??= (() => {
        const box = boxOf(el);
        let fixed = false;
        for (let at = el; ;) {
            fixed ||= about(at).position === 'fixed';
            const holder = holderOf(at);
            if (!holder) return false;
            at = holder;
            const [x, y] = cutsOf(holder);
            if (x === 'visible' && y === 'visible') continue;
            const by = boxOf(holder);
            if (by.right === by.left || by.bottom === by.top) return true;
            const before = [x !== 'visible' && box.right < by.left, y !== 'visible' && box.bottom < by.top];
            if ((before[0] && x === 'hidden') || (before[1] && y === 'hidden')) return true;
            if (before[0] || before[1]) {
                const [left, top] = holder === html ? [scrollX, scrollY] : [holder.scrollLeft, holder.scrollTop];
                if (x !== 'visible' && (box.right < by.left - left || box.bottom < by.top - top)) return true;
                return lost(holder);
            }
            const after = [x !== 'visible' && box.left >= by.right, y !== 'visible' && box.top >= by.bottom];
            if ((after[0] && x === 'hidden') || (after[1] && y === 'hidden')) return true;
            if (after[0] || after[1]) {
                if (fixed && (box.left >= html.scrollWidth - scrollX || box.right >= html.scrollHeight - scrollY)) return true;
                return lost(holder);
            }
        }
    })();
};
const allLost = el => lost(el) && [...el.children].every(child => allLost(child) || !sized(child));

const shown = el => {
    if (el === document.body) return true;
    if (['option', 'optgroup', 'map', 'area'].includes(el.localName)) throw LEFT;
    if (el.localName === 'noscript') return false;
    const is = about(el);
    return !is.unseen && is.drawn && !is.clear && sized(el) && !allLost(el);
};

const textOf = root => {
    const lines = [''];
    const open = () => lines[lines.length - 1].trim() !== '';

    const add = (data, space, transform) => {
        let text = data.replace(/[\u200b\u200e\u200f]/g, '').replace(/\r\n|\r/g, '\n');
        if (space === 'normal' || space === 'nowrap') text = text.replace(/\n/g, ' ');
        if (space === 'pre' || space === 'pre-wrap') text = text.replace(/[ \f\t\v\u2028\u2029]/g, '\xa0');
        else text = text.replace(/[ \f\t\v\u2028\u2029]+/g, ' ');
        if (transform === 'capitalize') throw LEFT;
        if (transform === 'uppercase') text = text.toUpperCase();
        if (transform === 'lowercase') text = text.toLowerCase();
        if (lines[lines.length - 1].endsWith(' ') && text.startsWith(' ')) text = text.slice(1);
        lines[lines.length - 1] += text;
    };

    const walk = el => {
        if (el.localName === 'br') {
            lines.push('');
            return;
        }
        if (el.localName === 'slot') throw LEFT;
        const { display, style } = about(el);
        const cell = el.localName === 'td' || display === 'table-cell';
        const block = !cell && !INLINE.includes(display);
        if (block && open()) lines.push('');
        let shows;
        for (const node of el.childNodes) {
            if (node.nodeType === 1) walk(node);
            else if (node.nodeType === 3 && (shows ??= shown(el))) add(node.data, style.whiteSpace, style.textTransform);
        }
        const line = lines[lines.length - 1];
        if (cell && line && !line.endsWith(' ')) lines[lines.length - 1] += ' ';
        if (block && open()) lines.push('');
    };

    walk(root);
    const trim = text => text.replace(/^[^\S\xa0]+|[^\S\xa0]+$/g, '');
    return trim(lines.map(trim).join('\n')).replace(/\xa0/g, ' ');
};

return arguments[0].map(el => {
    try {
        return textOf(el);
    } catch (error) {
        if (error !== LEFT) throw error;
        return false;
    }
});
"#;

/// The text of each of `elements`, as a person sees it.
pub(crate) async fn texts(
    page: &Arc<SessionHandle>,
    elements: &[&WebElement],
) -> Result<Vec<String>> {
    if elements.is_empty() {
        return Ok(Vec::new());
    }

    let list = elements
        .iter()
        .map(|element| element.to_json())
        .collect::<Result<Vec<_>, _>>()?;

    let answer = read(page, TEXTS, vec![serde_json::Value::Array(list)]).await?;
    let answer = answer.as_array().context("a list of texts")?;
    let mut texts = Vec::with_capacity(elements.len());

    for (element, answer) in elements.iter().zip(answer) {
        texts.push(match answer.as_str() {
            Some(text) => text.to_owned(),
            None => element.text().await?,
        });
    }

    Ok(texts)
}
