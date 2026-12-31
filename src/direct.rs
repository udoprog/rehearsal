//! **Presses sent to Chrome itself**, over WebDriver BiDi.
//!
//! chromedriver takes some 10 ms over a click, most of them its own. Here one
//! script finds the element and checks what a WebDriver click does, and the
//! browser is then told where to press. The input is as real either way.
//!
//! The script goes through chromedriver, which first waits for a page that is
//! being loaded, so a press after one that left the page is made on the next.
//!
//! Only the ordinary press is made here. In a frame, with something held down,
//! or wherever the script does not find one, nothing has been pressed, and it is
//! left to WebDriver: that presses what needs more than the pointer, and has the
//! words for what is wrong.
//!
//! Keys are WebDriver's too. BiDi sends one to the page that is there, even as it
//! is being left or has a dialog open, and asking first takes all that it gains.
//!
//! Firefox is not spoken to like this. Its driver's own clicks are about as
//! quick, and they wait for the page a click opens, which these would not.

use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result};
use futures_util::StreamExt;
use http::Method;
use serde_json::{Value, json};
use thirtyfour::bidi::{BiDi, BidiError, RawEventStream};
use thirtyfour::common::command::Selector;
use thirtyfour::error::WebDriverErrorInner;
use thirtyfour::prelude::*;
use thirtyfour::session::handle::SessionHandle;
use thirtyfour::session::http::Body;
use tokio::time::{self, Duration, Instant};

use crate::finding::{WAIT_TIMEOUT, bounded};
use crate::waking;

/// How long the browser may take over input before it is looked into.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);

/// The event of a dialog opening.
const DIALOG_OPENED: &str = "browsingContext.userPromptOpened";

/// Answers with where to press the element, bringing it into view as WebDriver
/// does. That is `null` where there is no such element, and `false` where the
/// press is not an ordinary one or would not land on it.
///
/// The browser presses a point, which something sliding has left by the time
/// the press arrives. So where time may be moving the element, it is looked at a
/// frame apart until it stays where it is, which an animation that never ends is
/// not waited for. A frame tells little where the animation has just begun, and
/// has moved nothing yet, or where no time has gone. But three with nothing moved
/// are enough whatever they tell, as some animations are forever about to begin.
///
/// A page out of sight draws no frames, though what is on it moves, so there a
/// timer stands in for them. Where they are late otherwise, it is not pressed
/// here.
///
/// What scrolling moves, and not time, says that it is running for as long as it
/// is there. It matters only once the element was scrolled to, and is in its
/// place a frame later.
const FIND: &str = r#"
const [using, what, index] = arguments;
let el = what;
if (using === 'css selector') {
    el = document.querySelectorAll(what)[index];
} else if (using === 'xpath') {
    el = document.evaluate(what, document, null, XPathResult.ORDERED_NODE_SNAPSHOT_TYPE, null).snapshotItem(index);
}
if (!el) return null;
if (el.nodeType !== Node.ELEMENT_NODE) return false;
if (el.matches('select, option, optgroup, input[type=file], :disabled')) return false;
const middle = (from, to, size) => Math.floor((Math.max(0, from) + Math.min(size, to)) / 2);
const place = () => {
    const box = el.getClientRects()[0];
    return box && [middle(box.left, box.right, innerWidth), middle(box.top, box.bottom, innerHeight)];
};
const after = (time, then) => AbortSignal.timeout(time).addEventListener('abort', then);
const frame = () => new Promise(done => {
    if (document.hidden) after(16, () => done(true));
    else requestAnimationFrame(() => done(true));
    after(100, () => done(false));
});
const press = async () => {
    const root = el.getRootNode();
    let at = place();
    if (!at) return false;
    if (!root.elementsFromPoint(...at).includes(el)) {
        el.scrollIntoView({ behavior: 'instant', block: 'end', inline: 'nearest' });
        if (scrolled && !await frame()) return false;
        at = place();
        if (!at) return false;
    }
    return el.contains(root.elementFromPoint(...at)) && at;
};
const still = /^(offset|computedOffset|easing|composite|opacity|visibility|fill|stroke|filter)$|color|shadow|background|outline|decoration|overscroll/i;
const moves = animation => animation.effect.getKeyframes().some(frame => Object.keys(frame).some(name => !still.test(name)));
const found = [];
for (let at = el; at; at = at.assignedSlot ?? at.parentNode ?? at.host) {
    if (at.nodeType === Node.ELEMENT_NODE) found.push(...at.getAnimations().filter(moves));
}
const timed = animation => animation.timeline instanceof DocumentTimeline;
const scrolled = found.some(animation => animation.timeline && !timed(animation));
const moving = found.filter(animation => timed(animation) && animation.playState === 'running');
if (!moving.length) return press();
const endless = moving.some(animation => animation.effect.getComputedTiming().endTime === Infinity);
const look = () => {
    const box = el.getBoundingClientRect();
    return {
        x: box.x + box.width / 2,
        y: box.y + box.height / 2,
        time: document.timeline.currentTime,
        begun: !moving.some(animation => animation.pending),
    };
};
return (async () => {
    const over = AbortSignal.timeout(1000);
    let was = look();
    let rested = 0;
    while (!over.aborted && await frame()) {
        const now = look();
        const tells = now.time - was.time >= 5;
        if (Math.hypot(now.x - was.x, now.y - was.y) >= 1) {
            if (endless) return false;
            rested = 0;
        } else {
            rested += 1;
            if (rested === 3 || (tells && was.begun && now.begun)) return press();
            if (was.begun && !tells) continue;
        }
        was = now;
    }
    return false;
})();
"#;

/// What to press.
pub(crate) enum Target<'a> {
    Element(&'a WebElement),
    /// The one at an index of those a selector matches.
    Nth(By, usize),
}

/// What came of a press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Press {
    Pressed,
    /// Nothing is there to press.
    Missing,
    /// It is WebDriver's to make, or to say why not.
    NotHere,
}

/// Input sent straight to the browser.
#[derive(Clone)]
pub(crate) struct Direct {
    bidi: BiDi,
    session: Arc<Session>,
}

impl Direct {
    /// Take the BiDi connection of `driver`, whose commands `session` hears.
    pub(crate) async fn connect(driver: &WebDriver, session: Arc<Session>) -> Option<Self> {
        let connected = time::timeout(ANSWER_TIMEOUT, async {
            let bidi = driver.bidi().await?;
            bidi.session().subscribe(DIALOG_OPENED).await?;
            anyhow::Ok(bidi)
        })
        .await;

        match connected {
            Ok(Ok(bidi)) => Some(Self { bidi, session }),
            Ok(Err(error)) => {
                tracing::debug!("Every press is made through WebDriver: {error}");
                None
            }
            Err(_) => {
                tracing::debug!("Every press is made through WebDriver: no answer over BiDi");
                None
            }
        }
    }

    /// Press the middle of `target` once, if that is all there is to it.
    ///
    /// An error is one of a press that may have been made.
    pub(crate) async fn press(
        &self,
        page: &Arc<SessionHandle>,
        target: Target<'_>,
    ) -> Result<Press> {
        let Some(window) = self.window(page).await else {
            return Ok(Press::NotHere);
        };

        let args = match target {
            Target::Element(element) => match element.to_json() {
                Ok(element) => vec![Value::Null, element],
                Err(_) => return Ok(Press::NotHere),
            },
            Target::Nth(by, index) => {
                let Selector { name, query } = by.into();

                if !matches!(&*name, "css selector" | "xpath") {
                    return Ok(Press::NotHere);
                }

                vec![json!(&*name), json!(&*query), json!(index)]
            }
        };

        // Whatever is wrong is WebDriver's to say.
        let found = time::timeout(bounded(WAIT_TIMEOUT), page.execute(FIND, args)).await;
        let Ok(Ok(found)) = found else {
            return Ok(Press::NotHere);
        };

        let (x, y) = match found.json() {
            Value::Null => return Ok(Press::Missing),
            found => match serde_json::from_value::<(i64, i64)>(found.clone()) {
                Ok(at) => at,
                Err(_) => return Ok(Press::NotHere),
            },
        };

        let pointer = json!({
            "type": "pointer",
            "id": "rehearsal-mouse",
            "parameters": { "pointerType": "mouse" },
            "actions": [
                { "type": "pointerMove", "x": x, "y": y },
                { "type": "pointerDown", "button": 0 },
                { "type": "pointerUp", "button": 0 },
            ],
        });

        Ok(match self.perform(page, &window, pointer).await? {
            true => Press::Pressed,
            false => Press::NotHere,
        })
    }

    /// The window the test is in, if input can be sent to it from here.
    ///
    /// What WebDriver holds down is unknown to BiDi, so a press with a key held
    /// has to be WebDriver's too.
    async fn window(&self, page: &Arc<SessionHandle>) -> Option<String> {
        if !self.session.is_plain() {
            return None;
        }

        match self.session.window() {
            Some(window) => Some(window),
            None => Some(page.window().await.ok()?.to_string()),
        }
    }

    /// Have the browser perform `source`, or answer `false` where it did none
    /// of it.
    async fn perform(
        &self,
        page: &Arc<SessionHandle>,
        window: &str,
        source: Value,
    ) -> Result<bool> {
        // Said at once, for a wait that gives up on the answer.
        waking::note(Duration::ZERO);

        let began = Instant::now();
        let events = self.bidi.subscribe_raw();
        let params = json!({ "context": window, "actions": [source] });
        let input = self.bidi.send_raw("input.performActions", params);
        let performed = performed(page, window, events, input).await;

        waking::note(began.elapsed());
        performed
    }
}

/// Wait for the answer to `input`, or for the dialog it opened: the browser
/// does not answer until that is closed, which is for the test to do.
async fn performed(
    page: &Arc<SessionHandle>,
    window: &str,
    mut events: RawEventStream,
    input: impl Future<Output = Result<Value, BidiError>>,
) -> Result<bool> {
    let dialog = async {
        while let Some(event) = events.next().await {
            let at = event.params.get("context").and_then(Value::as_str);

            if event.method == DIALOG_OPENED && at == Some(window) {
                return;
            }
        }

        std::future::pending().await
    };

    let answered = async {
        tokio::pin!(input);

        let answer = match time::timeout(ANSWER_TIMEOUT, &mut input).await {
            Ok(answer) => answer,
            Err(_) => {
                // The page may be busy, which this waits for. It fails where
                // the browser is gone, of which nothing is heard over BiDi.
                page.current_url().await?;

                time::timeout(ANSWER_TIMEOUT, &mut input)
                    .await
                    .context("the browser did not answer when told to press")?
            }
        };

        match answer {
            Ok(_) => Ok(true),
            Err(error) if error.error == "move target out of bounds" => Ok(false),
            // A press closing its window as the button goes down ends so too.
            Err(error) if error.error == "no such frame" => Ok(is_closed(page).await),
            Err(error) => Err(error.into()),
        }
    };

    tokio::select! {
        biased;
        answer = answered => answer,
        () = dialog => Ok(true),
    }
}

/// Whether the window commands go to is gone.
async fn is_closed(page: &SessionHandle) -> bool {
    let Err(error) = page.current_url().await else {
        return false;
    };

    matches!(error.as_inner(), WebDriverErrorInner::NoSuchWindow(_))
}

/// What the commands sent to a WebDriver session have made of it.
#[derive(Default)]
pub(crate) struct Session {
    state: Mutex<State>,
}

#[derive(Clone, Default)]
struct State {
    window: Option<String>,
    /// Commands go to a frame of the window, or may do.
    framed: bool,
    /// The keys and buttons held down, each by its device.
    held: HashSet<(String, String)>,
}

impl Session {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether commands go to a window itself, with nothing held down.
    fn is_plain(&self) -> bool {
        let state = self.state();
        !state.framed && state.held.is_empty()
    }

    fn window(&self) -> Option<String> {
        self.state().window.clone()
    }

    /// Hear of a command about to be sent. What it answered is for the
    /// [`Sent`] returned, if it changes anything.
    pub(crate) fn sending(&self, method: &Method, path: &str, body: &Body<'_>) -> Option<Sent> {
        let body = match body {
            Body::Json(body) => Some(*body),
            Body::Empty => None,
        };

        let sent = match (method.as_str(), command(path)) {
            ("GET", "window") => Sent::Window(None),
            ("POST", "window") => {
                let window = body?.get("handle")?.as_str()?;
                Sent::Window(Some(window.to_owned()))
            }
            ("DELETE", "window") => {
                self.state().window = None;
                return None;
            }
            ("POST", "frame") if body?.get("id")?.is_null() => Sent::Unframed,
            ("POST", "frame" | "frame/parent") => {
                self.state().framed = true;
                return None;
            }
            ("POST", "actions") => {
                let mut state = self.state();
                let mut held = state.held.clone();

                for (down, input) in inputs(body?) {
                    match down {
                        true => {
                            state.held.insert(input.clone());
                            held.insert(input);
                        }
                        false => {
                            held.remove(&input);
                        }
                    }
                }

                // Where it fails, some of it may have been performed.
                Sent::Held(held)
            }
            ("DELETE", "actions") => Sent::Held(HashSet::new()),
            _ => return None,
        };

        Some(sent)
    }

    /// Hear that `sent` succeeded, answering `body`.
    pub(crate) fn succeeded(&self, sent: Sent, body: &[u8]) {
        let mut state = self.state();

        match sent {
            Sent::Window(Some(window)) => {
                state.window = Some(window);
                state.framed = false;
            }
            Sent::Window(None) => {
                let answer = serde_json::from_slice::<Value>(body).unwrap_or_default();
                let window = answer.get("value").and_then(Value::as_str);
                state.window = window.map(str::to_owned);
            }
            Sent::Unframed => state.framed = false,
            Sent::Held(held) => state.held = held,
        }
    }
}

/// A command that changes a [`Session`] once it has succeeded.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Sent {
    /// To the window named, or asking which it is.
    Window(Option<String>),
    Unframed,
    /// What is held after it.
    Held(HashSet<(String, String)>),
}

/// The command at `path`, without the session it is for.
pub(crate) fn command(path: &str) -> &str {
    path.split_once("/session/")
        .and_then(|(_, rest)| rest.split_once('/'))
        .map_or("", |(_, command)| command)
}

/// Every key and button `body` has pressed, and whether it goes down, in the
/// order each device does so.
fn inputs(body: &Value) -> Vec<(bool, (String, String))> {
    let list = |value: &Value| value.get("actions").and_then(Value::as_array).cloned();
    let mut inputs = Vec::new();

    for source in list(body).unwrap_or_default() {
        let device = source.get("id").map(Value::to_string).unwrap_or_default();

        for action in list(&source).unwrap_or_default() {
            let down = match action.get("type").and_then(Value::as_str) {
                Some("keyDown" | "pointerDown") => true,
                Some("keyUp" | "pointerUp") => false,
                _ => continue,
            };

            let which = action.get("value").or(action.get("button"));
            let which = which.map(Value::to_string).unwrap_or_default();
            inputs.push((down, (device.clone(), which)));
        }
    }

    inputs
}

#[cfg(test)]
mod tests {
    use http::Method;
    use serde_json::{Value, json};
    use thirtyfour::session::http::Body;

    use super::Session;

    /// Send a command which succeeds, or fails.
    fn send(session: &Session, method: Method, command: &str, body: Option<Value>, works: bool) {
        let path = format!("/session/1/{command}");
        let sent = session.sending(&method, &path, &Body::from(body.as_ref()));

        if let (true, Some(sent)) = (works, sent) {
            session.succeeded(sent, br#"{"value":"asked"}"#);
        }
    }

    #[test]
    fn a_session_is_plain_outside_frames_only() {
        let session = Session::default();
        let post = |command, body, works| send(&session, Method::POST, command, body, works);
        assert!(session.is_plain());

        post("frame", Some(json!({ "id": 0 })), false);
        assert!(!session.is_plain(), "it may have gone there");
        post("frame", Some(json!({ "id": null })), false);
        assert!(!session.is_plain());
        post("frame", Some(json!({ "id": null })), true);
        assert!(session.is_plain());

        post("frame", Some(json!({ "id": 0 })), true);
        post("frame/parent", None, true);
        assert!(!session.is_plain(), "the parent may be a frame too");
        post("window", Some(json!({ "handle": "other" })), true);
        assert!(session.is_plain());
    }

    #[test]
    fn the_window_is_the_last_one_told_or_answered() {
        let session = Session::default();
        assert_eq!(session.window(), None);

        send(&session, Method::GET, "window", None, true);
        assert_eq!(session.window().as_deref(), Some("asked"));

        let other = Some(json!({ "handle": "other" }));
        send(&session, Method::POST, "window", other.clone(), false);
        assert_eq!(session.window().as_deref(), Some("asked"));
        send(&session, Method::POST, "window", other, true);
        assert_eq!(session.window().as_deref(), Some("other"));

        send(&session, Method::GET, "window/handles", None, true);
        assert_eq!(session.window().as_deref(), Some("other"));
        send(&session, Method::DELETE, "window", None, true);
        assert_eq!(session.window(), None);
    }

    #[test]
    fn a_session_is_plain_with_nothing_held() {
        let act = |actions: Value| Some(json!({ "actions": [{ "id": "a", "actions": actions }] }));
        let session = Session::default();
        let post = |body, works| send(&session, Method::POST, "actions", body, works);

        let (down, up) = (
            json!({ "type": "keyDown", "value": "a" }),
            json!({ "type": "keyUp", "value": "a" }),
        );

        post(act(json!([down, up, { "type": "pause" }])), true);
        assert!(session.is_plain());
        post(act(json!([down])), true);
        assert!(!session.is_plain());
        post(act(json!([{ "type": "keyUp", "value": "b" }])), true);
        assert!(!session.is_plain(), "another key was let go of");
        post(act(json!([up])), false);
        assert!(!session.is_plain(), "it may not have been let go of");
        post(act(json!([up])), true);
        assert!(session.is_plain());

        post(act(json!([{ "type": "pointerDown", "button": 0 }])), false);
        assert!(!session.is_plain(), "it may have gone down");
        send(&session, Method::DELETE, "actions", None, true);
        assert!(session.is_plain());
    }
}
