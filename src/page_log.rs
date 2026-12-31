//! **What the pages of one browser threw or wrote as errors**, heard over
//! WebDriver BiDi, for the report of a test that fails.
//!
//! Nothing is put into a page for it, so no Content-Security-Policy is in its
//! way, and what a page wrote is kept when the page is left.
//!
//! The browser says when an entry was written, and nothing of which test it was
//! written in, as one page may see many. So each test notes when it began, by
//! the clock of the same machine, and what was written before that is not its
//! own, however late it is heard.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use futures_util::future::join_all;
use serde_json::{Value, json};
use thirtyfour::WebDriver;
use thirtyfour::bidi::{BiDi, BidiError, RawEventStream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{self, Duration};

/// The event of a page writing to its console, or of an exception nothing in it
/// caught.
const ENTRY_ADDED: &str = "log.entryAdded";

/// How long subscribing to it may take.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a test that failed waits for its pages to say what they have left.
/// One that is busy, or has a dialog open, does not answer.
pub(crate) const SETTLE_TIMEOUT: Duration = Duration::from_secs(1);

/// The most characters kept of what one test's pages wrote.
const LIMIT: usize = 6000;

/// The most characters of one entry. The stack of a panic alone can have more
/// than all that is kept, and what follows it would not be heard of.
const ENTRY_LIMIT: usize = LIMIT / 2;

/// How many calls of an entry's stack are kept.
const FRAMES: usize = 10;

/// One error, and how many times it was written.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Entry {
    pub(crate) said: String,
    pub(crate) times: usize,
}

impl fmt::Display for Entry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.times > 1 {
            write!(f, "{} times: ", self.times)?;
        }

        f.write_str(&self.said)
    }
}

/// What the test under way has been heard to write.
#[derive(Default)]
struct Heard {
    /// When it began, in milliseconds since the Unix epoch.
    since: u64,
    /// Oldest first, each different from the rest.
    entries: Vec<Entry>,
    /// How many characters `entries` have.
    length: usize,
    /// How many more there were once they had [`LIMIT`].
    left_out: usize,
}

impl Heard {
    fn since(since: u64) -> Self {
        Self {
            since,
            ..Self::default()
        }
    }

    /// Hear one entry, as the browser describes it.
    fn hear(&mut self, entry: &Value) {
        if entry.get("level").and_then(Value::as_str) != Some("error") {
            return;
        }

        let written = entry.get("timestamp").and_then(Value::as_f64);

        if written.is_some_and(|written| written < self.since as f64) {
            return;
        }

        let said = cut(said(entry), ENTRY_LIMIT);

        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.said == said) {
            entry.times = entry.times.saturating_add(1);
            return;
        }

        let room = LIMIT.saturating_sub(self.length);

        if room == 0 {
            self.left_out = self.left_out.saturating_add(1);
            return;
        }

        let said = cut(said, room);
        self.length = self.length.saturating_add(said.chars().count());
        self.entries.push(Entry { said, times: 1 });
    }

    fn take(&mut self) -> Vec<Entry> {
        let mut entries = std::mem::take(&mut self.entries);

        if self.left_out > 0 {
            entries.push(Entry {
                said: format!("({} more left out)", self.left_out),
                times: 1,
            });
        }

        *self = Self::since(self.since);
        entries
    }
}

/// The first `limit` characters of `said`.
fn cut(said: String, limit: usize) -> String {
    match said.char_indices().nth(limit) {
        Some(_) => said.chars().take(limit).collect(),
        None => said,
    }
}

/// What an entry says, with the calls that led to it, a line each, unless it
/// names them itself as a panic does.
fn said(entry: &Value) -> String {
    let mut said = match entry.get("text").and_then(Value::as_str) {
        None | Some("") => String::from("(no message)"),
        Some(text) => text.trim_end().to_owned(),
    };

    let frames = entry
        .pointer("/stackTrace/callFrames")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default();

    let url = |frame: &Value| {
        let url = frame.get("url").and_then(Value::as_str);
        url.unwrap_or_default().to_owned()
    };

    if frames
        .iter()
        .map(url)
        .any(|url| !url.is_empty() && said.contains(&url))
    {
        return said;
    }

    for frame in frames.iter().take(FRAMES) {
        let name = match frame.get("functionName").and_then(Value::as_str) {
            None | Some("") => "(anonymous)",
            Some(name) => name,
        };
        let url = url(frame);

        // The browsers do not agree on what a position in one is.
        if url.ends_with(".wasm") {
            said.push_str(&format!("\n  at {name} ({url})"));
            continue;
        }

        // Counted from 0 there, and from 1 wherever else one reads them.
        let at = |name| {
            let at = frame.get(name).and_then(Value::as_u64);
            at.unwrap_or_default().saturating_add(1)
        };

        said.push_str(&format!(
            "\n  at {name} ({url}:{}:{})",
            at("lineNumber"),
            at("columnNumber")
        ));
    }

    said
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|now| now.as_millis().try_into().ok())
        .unwrap_or_default()
}

/// Hears what the pages of one browser write.
pub(crate) struct PageLog {
    bidi: BiDi,
    heard: Arc<Mutex<Heard>>,
    /// Answered once everything that has arrived is in `heard`.
    asking: mpsc::UnboundedSender<oneshot::Sender<()>>,
    listening: JoinHandle<()>,
}

impl PageLog {
    /// Listen over the BiDi connection of `driver`.
    pub(crate) async fn connect(driver: &WebDriver) -> Option<Self> {
        let connected = time::timeout(ANSWER_TIMEOUT, async {
            let bidi = driver.bidi().await?;
            let events = bidi.subscribe_raw();
            bidi.session().subscribe(ENTRY_ADDED).await?;
            anyhow::Ok((bidi, events))
        })
        .await;

        let (bidi, events) = match connected {
            Ok(Ok(connected)) => connected,
            Ok(Err(error)) => {
                tracing::debug!("What pages write is not heard: {error}");
                return None;
            }
            Err(_) => {
                tracing::debug!("What pages write is not heard: no answer over BiDi");
                return None;
            }
        };

        let heard = Arc::new(Mutex::new(Heard::since(now())));
        let (asking, asked) = mpsc::unbounded_channel();

        Some(Self {
            bidi,
            listening: tokio::spawn(listen(events, asked, heard.clone())),
            heard,
            asking,
        })
    }

    /// Forget what has been written until now, heard yet or not.
    pub(crate) fn begin(&self) {
        *held(&self.heard) = Heard::since(now());
    }

    /// Everything written as an error since [`Self::begin`], oldest first.
    pub(crate) async fn take(&self) -> Vec<Entry> {
        match time::timeout(SETTLE_TIMEOUT, self.reach_pages()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::debug!("Asking what pages have left to say: {error}"),
            Err(_) => tracing::debug!("A page did not answer when asked what it has left to say"),
        }

        let (told, caught_up) = oneshot::channel();

        if self.asking.send(told).is_ok() {
            // Dropped unanswered where the connection has ended.
            _ = caught_up.await;
        }

        held(&self.heard).take()
    }

    /// Have every page run something, whose answer comes after what it wrote
    /// before.
    async fn reach_pages(&self) -> Result<(), BidiError> {
        let tree = self
            .bidi
            .send_raw("browsingContext.getTree", json!({ "maxDepth": 0 }))
            .await?;
        let pages = tree.get("contexts").and_then(Value::as_array);

        let answers = pages.into_iter().flatten().filter_map(|page| {
            let params = json!({
                "expression": "null",
                "target": { "context": page.get("context")? },
                "awaitPromise": false,
            });
            Some(self.bidi.send_raw("script.evaluate", params))
        });

        // One may be closing.
        join_all(answers).await;
        Ok(())
    }
}

impl Drop for PageLog {
    fn drop(&mut self) {
        self.listening.abort();
    }
}

/// A panic while this was held leaves entries that are whole.
fn held(heard: &Mutex<Heard>) -> MutexGuard<'_, Heard> {
    heard.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Hear `events` as they come: only so many are kept for one who is late.
async fn listen(
    mut events: RawEventStream,
    mut asked: mpsc::UnboundedReceiver<oneshot::Sender<()>>,
    heard: Arc<Mutex<Heard>>,
) {
    loop {
        tokio::select! {
            // What has arrived comes ahead of who asks whether it has.
            biased;
            event = events.next() => match event {
                Some(event) if event.method == ENTRY_ADDED => held(&heard).hear(&event.params),
                Some(_) => {}
                None => return,
            },
            asks = asked.recv() => match asks {
                Some(asks) => _ = asks.send(()),
                None => return,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{ENTRY_LIMIT, Heard, LIMIT};

    fn entry(level: &str, text: &str, timestamp: u64) -> Value {
        json!({ "type": "console", "level": level, "text": text, "timestamp": timestamp })
    }

    fn take(heard: &mut Heard) -> Vec<String> {
        heard.take().iter().map(ToString::to_string).collect()
    }

    #[test]
    fn errors_are_kept_in_order_and_counted() {
        let mut heard = Heard::since(10);

        for (level, text) in [
            ("error", "one"),
            ("warn", "careful"),
            ("error", "two"),
            ("info", "hello"),
            ("error", "one"),
            ("error", ""),
        ] {
            heard.hear(&entry(level, text, 10));
        }

        assert_eq!(take(&mut heard), ["2 times: one", "two", "(no message)"]);
        assert!(take(&mut heard).is_empty());
    }

    /// One that arrives late belongs to the test it was written in.
    #[test]
    fn what_was_written_before_the_test_is_not_its_own() {
        let mut heard = Heard::since(10);
        heard.hear(&entry("error", "early", 9));
        heard.hear(&entry("error", "own", 10));
        heard.hear(&entry("error", "early", 9));
        assert_eq!(take(&mut heard), ["own"]);
    }

    #[test]
    fn only_so_much_is_kept() {
        let mut heard = Heard::since(0);
        heard.hear(&entry("error", "first", 1));
        heard.hear(&entry("error", &"å".repeat(LIMIT), 1));
        heard.hear(&entry("error", &"å".repeat(LIMIT), 1));
        heard.hear(&entry("error", &"b".repeat(LIMIT), 1));
        heard.hear(&entry("error", "fourth", 1));
        heard.hear(&entry("error", "fifth", 1));
        heard.hear(&entry("error", "first", 1));

        let said = take(&mut heard);
        assert_eq!(said.len(), 4);
        assert_eq!(said[0], "2 times: first");
        assert_eq!(said[1], format!("2 times: {}", "å".repeat(ENTRY_LIMIT)));
        assert_eq!(said[2], "b".repeat(LIMIT - ENTRY_LIMIT - "first".len()));
        assert_eq!(said[3], "(2 more left out)");
    }

    #[test]
    fn a_stack_follows_what_was_said() {
        let mut heard = Heard::since(0);
        let mut thrown = entry("error", "Error: boom", 1);
        thrown["stackTrace"] = json!({ "callFrames": [
            { "functionName": "add", "url": "http://a/b.js", "lineNumber": 3, "columnNumber": 7 },
            { "functionName": "", "url": "http://a/", "lineNumber": 1, "columnNumber": 2 },
            { "functionName": "f", "url": "http://a/c.wasm", "lineNumber": 0, "columnNumber": 9 },
        ] });
        heard.hear(&thrown);

        assert_eq!(
            take(&mut heard),
            [
                "Error: boom\n  at add (http://a/b.js:4:8)\n  at (anonymous) (http://a/:2:3)\n  at f (http://a/c.wasm)"
            ]
        );
    }

    #[test]
    fn a_stack_is_not_said_twice() {
        let mut heard = Heard::since(0);
        let mut panicked = entry("error", "panicked\nStack:\nadd@http://a/b.js:4:8", 1);
        panicked["stackTrace"] = json!({ "callFrames": [
            { "functionName": "add", "url": "http://a/b.js", "lineNumber": 3, "columnNumber": 7 },
        ] });
        heard.hear(&panicked);
        assert_eq!(
            take(&mut heard),
            ["panicked\nStack:\nadd@http://a/b.js:4:8"]
        );
    }
}
