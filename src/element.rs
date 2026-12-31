//! [`TestElement`], one element a lookup found.

use anyhow::{Context, Result, bail, ensure};
use thirtyfour::common::types::ElementRect;
use thirtyfour::prelude::*;
use tokio::time::{self, Duration};

use crate::actions::{actions, drag_actions};
use crate::direct::{Direct, Press, Target};
use crate::finding::common;
use crate::page_file::{FILE_LIST, encode};
use crate::{Holding, IntoBy, PageFile, Waiting};

/// The first step of a drag along one axis: up to 8px towards `offset`, never
/// past it, so that the rest of the drag moves `offset` less this.
pub(crate) fn drag_nudge(offset: i64) -> i64 {
    offset.clamp(-8, 8)
}

/// `text` without Fluent's isolation marks; see [`TestElement::plain_text`].
fn plain(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\u{2068}' | '\u{2069}'))
        .collect()
}

/// Focus a field and select all it holds, answering whether it holds anything,
/// or with why it cannot be typed over.
///
/// The types listed are those where typing replaces a selection in Firefox and
/// Chrome alike. A date or time is edited part by part, so a text typed there
/// ends up as another value, and `color` and `range` take no text.
const SELECT_ALL: &str = r#"
const [field] = arguments;
const typed = ['text', 'search', 'url', 'tel', 'password', 'email', 'number'];
const input = field.localName === 'input';
const control = input || field.localName === 'textarea';
if (input && !typed.includes(field.type)) return `is an input of type ${field.type}, which text cannot be typed over in`;
if (!control && !field.isContentEditable) return 'is not a text field';
if (!control && field.parentElement?.isContentEditable) return 'is only part of an editable element';
if (control && field.readOnly) return 'is read-only';
field.focus();
if (field.getRootNode().activeElement !== field) return 'does not take focus';
if (control) {
    field.select();
    return field.value !== '' || field.validity.badInput;
}
getSelection().selectAllChildren(field);
return field.textContent !== '' || field.querySelector('img, svg, video, audio, canvas, iframe, input, hr') !== null;
"#;

/// A wrapped WebElement.
pub struct TestElement {
    pub(crate) inner: WebElement,
    pub(crate) wait_timeout: Duration,
    pub(crate) waiting: Waiting,
    pub(crate) holding: Holding,
    pub(crate) direct: Option<Direct>,
}

impl TestElement {
    /// The WebDriver element underneath, for what this wrapper has no method
    /// for.
    pub fn element(&self) -> &WebElement {
        &self.inner
    }

    /// Click the element.
    ///
    /// Returns as soon as the click is done, not once what it opened has come to
    /// rest. In a [staged](crate::Config::staged) suite in Chrome, an element
    /// that is itself sliding is clicked once it rests.
    pub async fn click(&self) -> Result<()> {
        tracing::trace!("Clicking element");

        if let Some(direct) = &self.direct {
            let target = Target::Element(&self.inner);

            if direct.press(self.inner.handle(), target).await? == Press::Pressed {
                return Ok(());
            }
        }

        self.inner.click().await?;
        Ok(())
    }

    /// **Press the element with control held**, which is how a selection is
    /// commonly extended by one item.
    pub async fn extend_click(&self) -> Result<()> {
        tracing::trace!("Extend-clicking element");

        self.inner.scroll_into_view().await?;

        actions(self.inner.handle())
            .key_down(thirtyfour::Key::Control)
            .click_element(&self.inner)
            .key_up(thirtyfour::Key::Control)
            .perform()
            .await?;

        Ok(())
    }

    /// **Press the element with shift held**, which picks the run from the
    /// last item picked to this one in a list that has an order.
    pub async fn shift_click(&self) -> Result<()> {
        tracing::trace!("Shift-clicking element");

        self.inner.scroll_into_view().await?;

        actions(self.inner.handle())
            .key_down(thirtyfour::Key::Shift)
            .click_element(&self.inner)
            .key_up(thirtyfour::Key::Shift)
            .perform()
            .await?;

        Ok(())
    }

    /// Rest the pointer on the element without pressing anything.
    pub async fn hover(&self) -> Result<()> {
        tracing::trace!("Hovering element");

        self.inner.scroll_into_view().await?;

        actions(self.inner.handle())
            .move_to_element_center(&self.inner)
            .perform()
            .await?;

        Ok(())
    }

    /// Press the element twice, as one gesture.
    pub async fn double_click(&self) -> Result<()> {
        tracing::trace!("Double-clicking element");

        self.inner.scroll_into_view().await?;

        actions(self.inner.handle())
            .double_click_element(&self.inner)
            .perform()
            .await?;

        Ok(())
    }

    /// **The same, a given offset from the element's centre**, for one element
    /// covering a whole surface, where on it a gesture lands being what the
    /// gesture is about.
    pub async fn double_click_by(&self, dx: i64, dy: i64) -> Result<()> {
        tracing::trace!(dx, dy, "Double-clicking element off centre");

        self.inner.scroll_into_view().await?;

        actions(self.inner.handle())
            .move_to_element_center(&self.inner)
            .move_by_offset(dx, dy)
            .double_click()
            .perform()
            .await?;

        Ok(())
    }

    /// **Press the element once, a given offset from its centre.** A slider is
    /// one element covering its whole travel, so where on it a press lands is
    /// the whole of what the press says.
    pub async fn click_by(&self, dx: i64, dy: i64) -> Result<()> {
        tracing::trace!(dx, dy, "Clicking element off centre");

        self.inner.scroll_into_view().await?;

        actions(self.inner.handle())
            .move_to_element_center(&self.inner)
            .move_by_offset(dx, dy)
            .click()
            .perform()
            .await?;

        Ok(())
    }

    /// Right-click the element.
    pub async fn context_click(&self) -> Result<()> {
        tracing::trace!("Context-clicking element");

        self.inner.scroll_into_view().await?;

        actions(self.inner.handle())
            .context_click_element(&self.inner)
            .perform()
            .await?;

        Ok(())
    }

    /// Press on this element and drag `dx`, `dy` from where it is, **leaving
    /// the button down**.
    ///
    /// The pointer first steps up to 8px towards the offset, so the page sees
    /// a drag begin, and then moves the rest of the way: it comes to rest
    /// exactly `dx`, `dy` from where it was pressed.
    pub async fn drag_by(&self, dx: i64, dy: i64) -> Result<()> {
        tracing::trace!(dx, dy, "Dragging element");

        let (nx, ny) = (drag_nudge(dx), drag_nudge(dy));

        self.inner.scroll_into_view().await?;

        drag_actions(self.inner.handle())
            .move_to_element_center(&self.inner)
            .click_and_hold()
            .move_by_offset(nx, ny)
            .move_by_offset(dx - nx, dy - ny)
            .perform()
            .await?;
        self.holding.set(true);

        Ok(())
    }

    /// The same begun at a point of the element's own choosing rather than at
    /// its centre, `at_x` and `at_y` being pixels from that centre.
    ///
    /// A sweep that has to begin in one row of a grid cannot begin wherever the
    /// element happens to be halved.
    pub async fn drag_from_by(&self, at_x: i64, at_y: i64, dx: i64, dy: i64) -> Result<()> {
        tracing::trace!(at_x, at_y, dx, dy, "Dragging from a point in an element");

        let (nx, ny) = (drag_nudge(dx), drag_nudge(dy));

        self.inner.scroll_into_view().await?;

        drag_actions(self.inner.handle())
            .move_to_element_center(&self.inner)
            .move_by_offset(at_x, at_y)
            .click_and_hold()
            .move_by_offset(nx, ny)
            .move_by_offset(dx - nx, dy - ny)
            .perform()
            .await?;
        self.holding.set(true);

        Ok(())
    }

    /// [`Self::drag_by`] with `alt` held. [`TestDriver::drop_held_alt`] lets
    /// go of both.
    ///
    /// [`TestDriver::drop_held_alt`]: crate::TestDriver::drop_held_alt
    pub async fn alt_drag_by(&self, dx: i64, dy: i64) -> Result<()> {
        tracing::trace!(dx, dy, "Dragging element with alt held");

        let (nx, ny) = (drag_nudge(dx), drag_nudge(dy));

        self.inner.scroll_into_view().await?;

        drag_actions(self.inner.handle())
            .key_down(thirtyfour::Key::Alt)
            .move_to_element_center(&self.inner)
            .click_and_hold()
            .move_by_offset(nx, ny)
            .move_by_offset(dx - nx, dy - ny)
            .perform()
            .await?;
        self.holding.set(true);

        Ok(())
    }

    /// Get the text contents for this element.
    ///
    /// Text under an element with opacity 0, as while a dialog fades in, reads
    /// as `""`: wait for it with [`TestDriver::wait_text`], or see
    /// [`Config::reduced_motion`].
    ///
    /// [`TestDriver::wait_text`]: crate::TestDriver::wait_text
    /// [`Config::reduced_motion`]: crate::Config::reduced_motion
    pub async fn text(&self) -> Result<String> {
        tracing::trace!("Getting element text");

        let mut texts = crate::text::texts(self.inner.handle(), &[&self.inner]).await?;
        texts.pop().context("the text of an element")
    }

    /// **The element's text without the isolation marks Fluent puts around
    /// what it substitutes** (U+2068 FIRST STRONG ISOLATE and U+2069 POP
    /// DIRECTIONAL ISOLATE), which a translated string carries invisibly and
    /// which no expected text in a test is written with. [`Self::text`] reads
    /// them as the page has them.
    pub async fn plain_text(&self) -> Result<String> {
        Ok(plain(&self.text().await?))
    }

    /// One of the element's DOM properties.
    pub async fn prop(&self, name: &str) -> Result<String> {
        tracing::trace!(name, "Getting element property");
        Ok(self.inner.prop(name).await?.unwrap_or_default())
    }

    /// One of the element's DOM *attributes*, or the empty string when it has
    /// none.
    pub async fn attr(&self, name: &str) -> Result<String> {
        tracing::trace!(name, "Getting element attribute");
        Ok(self.inner.attr(name).await?.unwrap_or_default())
    }

    /// Bring the element into view.
    pub async fn scroll_into_view(&self) -> Result<()> {
        tracing::trace!("Scrolling element into view");
        self.inner.scroll_into_view().await?;
        Ok(())
    }

    /// **Bring the element to the middle of the window**, and of every box
    /// that scrolls it, rather than to whichever edge is nearest as
    /// [`Self::scroll_into_view`] and a WebDriver click do. At an edge a
    /// sticky header or a fixed bottom bar can be on top of it; in the middle
    /// it is clear of both.
    pub async fn scroll_to_center(&self) -> Result<()> {
        tracing::trace!("Scrolling element to the centre");

        let script = "arguments[0].scrollIntoView({ block: 'center', inline: 'center' });";

        self.inner
            .handle()
            .execute(script, vec![self.inner.to_json()?])
            .await?;

        Ok(())
    }

    /// Put keyboard focus here without pressing anything.
    pub async fn focus(&self) -> Result<()> {
        tracing::trace!("Focusing element");
        self.inner.focus().await?;
        Ok(())
    }

    /// Whether the element is displayed, as WebDriver judges it: present in
    /// the page is not enough, it must also not be hidden by CSS
    /// (`display: none`, `visibility: hidden`) or have no size.
    ///
    /// Answers once, at the time of asking; it does not wait.
    pub async fn visible(&self) -> Result<bool> {
        Ok(self.inner.is_displayed().await?)
    }

    /// Where this element is on screen, and how big it is.
    pub async fn rect(&self) -> Result<ElementRect> {
        tracing::trace!("Measuring element");
        Ok(self.inner.rect().await?)
    }

    /// One of the element's *computed* CSS properties, as `getComputedStyle`
    /// serializes it.
    ///
    /// The value is read in the page rather than through WebDriver's own
    /// command, which chromedriver answers with every colour rewritten as
    /// `rgba(...)`: a colour reads `rgb(255, 0, 0)` in every engine alike.
    pub async fn css(&self, name: &str) -> Result<String> {
        tracing::trace!(name, "Getting element style");

        let script = "return getComputedStyle(arguments[0]).getPropertyValue(arguments[1]);";

        let value = crate::finding::read(
            self.inner.handle(),
            script,
            vec![self.inner.to_json()?, serde_json::json!(name)],
        )
        .await?;

        let value = value.as_str().context("a computed style")?;
        Ok(value.to_owned())
    }

    /// **Whether the element has more to show sideways than it has room for**:
    /// its content is wider than its box by more than a pixel, as a line of
    /// text cut off or ellipsized is. The pixel spares the rounding a box of
    /// fractional width reads with.
    pub async fn clipped(&self) -> Result<bool> {
        tracing::trace!("Asking whether an element clips its content");

        let script = "return arguments[0].scrollWidth > arguments[0].clientWidth + 1;";

        let value =
            crate::finding::read(self.inner.handle(), script, vec![self.inner.to_json()?]).await?;

        value
            .as_bool()
            .context("whether the element clips its content")
    }

    /// The element's `value` property.
    pub async fn value(&self) -> Result<String> {
        tracing::trace!("Getting element value");
        Ok(self.inner.prop("value").await?.unwrap_or_default())
    }

    /// Clear the element contents.
    ///
    /// This is WebDriver's own clear, which sends `change` but **no `input`**.
    /// An application that keeps what is typed from `input` never hears that
    /// the field was emptied, and may put the old text back before the next key
    /// is sent. [`Self::replace_text`] types over the old text instead.
    pub async fn clear(&self) -> Result<()> {
        tracing::trace!("Clearing element text");
        self.inner.clear().await?;
        Ok(())
    }

    /// Send the specified input targeting the element.
    pub async fn send_keys(&self, keys: &str) -> Result<()> {
        tracing::trace!(?keys, "Sending keys to element");
        self.inner.send_keys(keys).await?;
        Ok(())
    }

    /// **Type `text` over all that the field holds**, as a person who selects
    /// everything and types does.
    ///
    /// The page hears `input` for every key, and the field is never empty on
    /// the way to a new text, unlike after [`Self::clear`]. An empty `text`
    /// empties the field with Backspace, and sends nothing where it is empty
    /// already.
    ///
    /// Takes a `textarea`, an element with `contenteditable`, and an `input`
    /// that text is typed into, `number` included. Fails on any other, such as
    /// `date`, `color` or `range`, for which there is
    /// [`TestDriver::set_value`], and on a field that is read-only or does not
    /// take focus.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use rehearsal::prelude::*;
    ///
    /// async fn rename(driver: &TestDriver) -> Result<()> {
    ///     let name = driver.find_one_by("[data-test=name]").await?;
    ///     name.replace_text("Ada").await
    /// }
    /// ```
    ///
    /// [`TestDriver::set_value`]: crate::TestDriver::set_value
    pub async fn replace_text(&self, text: &str) -> Result<()> {
        tracing::trace!(?text, "Replacing element text");

        let selected = self
            .inner
            .handle()
            .execute(SELECT_ALL, vec![self.inner.to_json()?])
            .await?;

        let selected = selected.json();

        if let Some(why) = selected.as_str() {
            bail!("cannot replace text: the element {why}");
        }

        let holds_something = selected
            .as_bool()
            .context("whether the element holds anything")?;

        if !text.is_empty() {
            self.inner.send_keys(text).await?;
        } else if holds_something {
            self.inner.send_keys(Key::Backspace).await?;
        }

        Ok(())
    }

    /// Choose `files` in this file input, as picking them in the browser's own
    /// dialog does, without them being on the disk.
    ///
    /// Fails where the element is not a file input, is disabled, or takes one
    /// file and is given several.
    pub async fn choose_files<'a>(
        &self,
        files: impl IntoIterator<Item = &'a PageFile>,
    ) -> Result<()> {
        tracing::trace!("Choosing files");

        let script = format!(
            "{FILE_LIST} \
             const [input, files] = arguments; \
             if (input.type !== 'file') return 'is not a file input'; \
             if (input.disabled) return 'is disabled'; \
             if (files.length > 1 && !input.multiple) return 'takes one file'; \
             input.files = fileList(files).files; \
             input.dispatchEvent(new Event('input', {{ bubbles: true, composed: true }})); \
             input.dispatchEvent(new Event('change', {{ bubbles: true }})); \
             return null;"
        );

        let refused = self
            .inner
            .handle()
            .execute(script, vec![self.inner.to_json()?, encode(files)])
            .await?;

        if let Some(why) = refused.json().as_str() {
            bail!("cannot choose files: the element {why}");
        }

        Ok(())
    }

    /// Whether the element is currently pressed, by `aria-pressed`.
    pub async fn pressed(&self) -> Result<bool> {
        Ok(self.prop("ariaPressed").await? == "true")
    }

    /// Whether the element is checked, by `aria-checked`, as a switch or a
    /// custom checkbox says it is. A `mixed` one is not.
    pub async fn checked(&self) -> Result<bool> {
        Ok(self.prop("ariaChecked").await? == "true")
    }

    /// Whether the element says what it controls is open, by
    /// `aria-expanded`, as a disclosure or a menu button does.
    pub async fn expanded(&self) -> Result<bool> {
        Ok(self.prop("ariaExpanded").await? == "true")
    }

    /// Whether the control can be worked at all.
    pub async fn enabled(&self) -> Result<bool> {
        Ok(self.inner.is_enabled().await?)
    }

    /// Whether the control says it is out of play, by `aria-disabled`. This is
    /// the question to ask of a custom control: `enabled` reads the form
    /// control's `disabled`, which an element that is not a form control
    /// cannot carry, so it answers `true` for one however dead it is.
    pub async fn disabled(&self) -> Result<bool> {
        Ok(self.prop("ariaDisabled").await? == "true")
    }

    common!();
}

#[cfg(test)]
mod tests {
    use super::plain;

    #[test]
    fn plain_drops_only_the_isolation_marks() {
        assert_eq!(plain("Hello, \u{2068}Ada\u{2069}!"), "Hello, Ada!");
        assert_eq!(plain("\u{2067}right\u{200f}"), "\u{2067}right\u{200f}");
    }
}
