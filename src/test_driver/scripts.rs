//! Scripts installed in the page: the clipboard, the WebSocket, the error
//! watch and the mutation count.

use std::sync::atomic::Ordering;

use anyhow::{Context, Result, bail, ensure};
use tokio::time;

use crate::page_log::{Entry, SETTLE_TIMEOUT};
use crate::test_driver::keep;
use crate::{TestDriver, TestElement};

/// What comes ahead of what a page threw, in the words of a failure.
const THREW: &str = "the page threw: ";

impl TestDriver {
    /// Capture clipboard writes in this page without accessing the system clipboard.
    ///
    /// Replaces `navigator.clipboard.writeText` so the text it is handed is
    /// kept on the page instead, where [`Self::wait_copied`] reads it. Lasts
    /// until the page is next loaded or, where the suite is
    /// [staged](crate::Config::staged), left with [`Self::go`] or
    /// [`Self::visit`]. Capturing again forgets what was copied before.
    pub async fn capture_clipboard(&self) -> Result<()> {
        let function = concat!(
            "() => { ",
            keep!(),
            "window.__e2eClipboard?.undo(); \
             document.body.removeAttribute('data-copied'); \
             const { clipboard } = navigator; \
             const restore = keep(clipboard, 'writeText'); \
             const captured = clipboard.writeText = text => new window.Promise(done => { \
                 document.body.setAttribute('data-copied', text); \
                 done(); \
             }); \
             window.__e2eClipboard = { undo: () => { \
                 if (clipboard.writeText !== captured) \
                     return 'navigator.clipboard.writeText replaced'; \
                 restore(); \
                 document.body.removeAttribute('data-copied'); \
                 delete window.__e2eClipboard; \
                 return ''; \
             } }; }"
        );

        self.inject(function, Vec::new()).await
    }

    /// Delay every `WebSocket` send in this page by `millis`, so what the page
    /// shows while a request is in flight can be observed. Lasts until
    /// [`Self::stop_delaying_websocket_sends`], or the page is next loaded or,
    /// where the suite is [staged](crate::Config::staged), left with
    /// [`Self::go`] or [`Self::visit`].
    ///
    /// This defers the call into the real `WebSocket.send`, which means it
    /// must not defer with the caller's own bytes: `send_with_u8_array` hands
    /// JS a raw view over wasm linear memory, not a copy, and musli-web's
    /// client reuses one scratch buffer for every request, clearing it the
    /// moment `send` returns. A connection something else keeps sending on
    /// (a poll on a timer, say) would otherwise overwrite
    /// that memory before a long enough delay's deferred call ever reads it,
    /// corrupting the frame it finally sends. `data.slice()` copies the
    /// bytes out synchronously, before this function returns control to the
    /// caller -- the same moment a real, un-shimmed `send()` would -- so the
    /// delay only ever holds a snapshot, the way a slow network holds bytes
    /// already handed off, never a live alias into memory the caller is free
    /// to keep mutating.
    pub async fn delay_websocket_sends(&self, millis: u64) -> Result<()> {
        let function = concat!(
            "millis => { \
             const d = window.__e2eDelay || (window.__e2eDelay = (() => { ",
            keep!(),
            "const { prototype } = WebSocket; \
             const { send } = prototype; \
             const restore = keep(prototype, 'send'); \
             const d = { waiting: new Set() }; \
             const delayed = prototype.send = function(data) { \
                 const copy = data && typeof data.slice === 'function' \
                     ? data.slice() : data; \
                 const timer = setTimeout(() => { \
                     d.waiting.delete(timer); \
                     if (this.readyState === 1) send.call(this, copy); \
                 }, d.millis); \
                 d.waiting.add(timer); \
             }; \
             d.stop = () => { restore(); delete window.__e2eDelay; }; \
             d.undo = () => { \
                 if (prototype.send !== delayed) return 'WebSocket.send replaced'; \
                 for (const timer of d.waiting) clearTimeout(timer); \
                 d.stop(); \
                 return ''; \
             }; \
             return d; \
             })()); \
             d.millis = millis; }"
        );

        self.inject(function, vec![serde_json::json!(millis)]).await
    }

    /// Undo [`Self::delay_websocket_sends`], now that whatever it was
    /// installed to slow down has been observed. The patched `send` stays in
    /// effect for as long as [`Self::delay_websocket_sends`] says otherwise,
    /// taxing every later request on the same connection by the same delay --
    /// fine for a test that stops looking right after, a trap for one that
    /// keeps going and pays it on every send.
    pub async fn stop_delaying_websocket_sends(&self) -> Result<()> {
        self.inject("() => { window.__e2eDelay?.stop(); }", Vec::new())
            .await
    }

    /// Wait until the text last written to the clipboard since
    /// [`Self::capture_clipboard`] is exactly `text`.
    pub async fn wait_copied(&self, text: &str) -> Result<()> {
        self.wait_until("the full text to be copied", async || {
            let body = self.find_one_by("body").await?;
            Ok(body.inner.attr("data-copied").await?.as_deref() == Some(text))
        })
        .await
    }

    /// Start watching for anything the page throws.
    ///
    /// This works whatever the page's Content-Security-Policy, and claims none
    /// of the page's global names.
    ///
    /// What it records for a thrown error is its message followed by its
    /// stack, since some browsers (Firefox) keep only the frames in the stack.
    /// The first error a page throws comes first, and those after it follow
    /// for as long as they fit in 6000 characters.
    ///
    /// The watch is the test's from here on: [`Self::reload`],
    /// [`Self::reopen_with`], [`Self::in_second_tab`] and
    /// [`Self::in_second_window`] start it again on the page they arrive at,
    /// and a test that never asked for it is left unwatched by them.
    ///
    /// A test that fails for another reason is reported with what it heard.
    pub async fn watch_for_errors(&self) -> Result<()> {
        if !self.watching.load(Ordering::Relaxed) {
            self.forget_stale_errors().await?;
            self.watching.store(true, Ordering::Relaxed);
        }

        self.install_watch().await
    }

    /// Forget what a page kept from an earlier test threw before this test
    /// began to watch it: the listeners that test installed are still there.
    pub(super) async fn forget_stale_errors(&self) -> Result<()> {
        self.inner
            .execute(
                "const forget = view => { \
                     let page; \
                     try { page = view.document; } catch (e) { return; } \
                     const body = page.body; \
                     if (body && body.hasAttribute('data-watching')) { \
                         body.removeAttribute('data-threw'); \
                     } \
                     for (const frame of page.querySelectorAll('iframe, frame')) { \
                         if (frame.contentWindow) { forget(frame.contentWindow); } \
                     } \
                 }; \
                 forget(window.top);",
                Vec::new(),
            )
            .await?;
        Ok(())
    }

    /// Watch the page this has just navigated to, if the test is watching.
    pub(super) async fn rewatch(&self) -> Result<()> {
        if !self.watching.load(Ordering::Relaxed) {
            return Ok(());
        }

        self.install_watch()
            .await
            .context("watching the page again after navigating")
    }

    /// Take what the page threw into the driver's keeping, if the test is
    /// watching, for a navigation about to replace the document that holds it.
    ///
    /// This leaves any frame the driver is in, as the navigation would, and
    /// reads the whole window: the watched page may be in a frame, or hold
    /// the frame the driver was in.
    pub(super) async fn keep_errors(&self) -> Result<()> {
        if !self.watching.load(Ordering::Relaxed) {
            return Ok(());
        }

        self.inner.enter_default_frame().await?;

        let threw = self
            .inner
            .execute(
                "const threw = []; \
                 const take = view => { \
                     let page; \
                     try { page = view.document; } catch (e) { return; } \
                     const body = page.body; \
                     if (body) { \
                         const said = body.getAttribute('data-threw'); \
                         if (said !== null) { threw.push(said); } \
                         body.removeAttribute('data-threw'); \
                     } \
                     for (const frame of page.querySelectorAll('iframe, frame')) { \
                         if (frame.contentWindow) { take(frame.contentWindow); } \
                     } \
                 }; \
                 take(window); \
                 return threw;",
                Vec::new(),
            )
            .await
            .context("reading what the page threw before navigating")?;
        let threw: Vec<String> = serde_json::from_value(threw.json().clone())?;

        self.threw_before().extend(threw);
        Ok(())
    }

    async fn install_watch(&self) -> Result<()> {
        tracing::trace!("Listening for uncaught errors in the page");

        let function = "() => { \
             if (document.body.hasAttribute('data-watching')) { return; } \
             const limit = 6000; \
             const say = tell => { \
                 let what = ''; \
                 try { what = tell(); } catch (e) {} \
                 const body = document.body; \
                 if (!body) { return; } \
                 const before = body.getAttribute('data-threw'); \
                 if (before !== null && before.length >= limit) { return; } \
                 const said = (before === null ? '' : before + '\\n') \
                     + (what || '(no message)'); \
                 body.setAttribute('data-threw', said.slice(0, limit)); \
             }; \
             const text = value => { \
                 let said = '(a value with no text)'; \
                 try { \
                     said = String(value); \
                     if (said !== '[object Object]') { return said; } \
                 } catch (e) {} \
                 try { return JSON.stringify(value) || said; } catch (e) { return said; } \
             }; \
             const told = thrown => { \
                 const head = text(thrown); \
                 if (!(thrown instanceof window.Error)) { return head; } \
                 const stack = String(thrown.stack || ''); \
                 return stack.startsWith(head) ? stack : head + '\\n' + stack; \
             }; \
             window.addEventListener('error', e => say(() => \
                 e.error && typeof e.error === 'object' ? told(e.error) : text(e.message))); \
             window.addEventListener('unhandledrejection', e => say(() => told(e.reason))); \
             const was = console.error; \
             console.error = function (...args) { \
                 say(() => args.map(text).join(' ')); \
                 return was.apply(this, args); \
             }; \
             document.body.setAttribute('data-watching', ''); \
         }";

        self.inject(function, Vec::new()).await
    }

    /// Everything thrown since [`Self::watch_for_errors`], if anything was:
    /// one error to a line, oldest first, each followed by its stack.
    ///
    /// What a page threw is kept when [`Self::visit`], [`Self::reload`],
    /// [`Self::reopen_with`], [`Self::in_frame`], [`Self::in_frame_at`] or
    /// [`Self::leave_frame`] leaves it. It is lost, along with the watch, when
    /// the page navigates by itself or is navigated through
    /// [`Self::webdriver`].
    ///
    /// In [`Self::in_second_tab`] and the like, this is what was thrown there.
    pub async fn error_seen(&self) -> Result<Option<String>> {
        let body = self.find_one_by("body").await?;
        let threw = body.inner.attr("data-threw").await?;

        let mut seen = self.threw_before().clone();
        seen.extend(threw);
        Ok((!seen.is_empty()).then(|| seen.join("\n")))
    }

    /// Forget what [`Self::error_seen`] says, for a test that meant the page
    /// to throw: it is not failed for it, and what is thrown next is still
    /// heard.
    pub async fn forget_errors(&self) -> Result<()> {
        self.inner
            .execute(
                "if (document.body) { document.body.removeAttribute('data-threw'); }",
                Vec::new(),
            )
            .await?;
        self.threw_before().clear();

        if let Some(log) = &self.log {
            log.begin();
        }

        Ok(())
    }

    /// **Fail if the page threw** since [`Self::watch_for_errors`], saying
    /// what it threw. The runner asks the same once a test has passed, though
    /// of a [recycled](crate::Fixture::recycle) page only if the test watches
    /// it; this is for asking it at a point of the test's own choosing, such as
    /// before a step that would hide what went wrong.
    pub async fn ensure_no_errors(&self) -> Result<()> {
        match self.error_seen().await? {
            Some(threw) => bail!("{THREW}{threw}"),
            None => Ok(()),
        }
    }

    /// What the pages of this test threw or wrote as errors, oldest first, for
    /// the report of it failing with `error`, which may name some already.
    ///
    /// Without a connection to hear them over, that is what the test's own watch
    /// has heard, if it began one.
    pub(crate) async fn errors_behind(&self, error: &anyhow::Error) -> Vec<Entry> {
        let mut entries = match &self.log {
            Some(log) => log.take().await,
            None if self.watching.load(Ordering::Relaxed) => {
                let seen = time::timeout(SETTLE_TIMEOUT, self.error_seen()).await;
                let seen = seen.ok().and_then(Result::ok).flatten();
                seen.map(|said| Entry { said, times: 1 })
                    .into_iter()
                    .collect()
            }
            None => Vec::new(),
        };

        let error = format!("{error:#}");

        if let Some((_, named)) = error.split_once(THREW) {
            entries.retain(|entry| {
                let first = entry.said.lines().next();
                !named.lines().any(|line| Some(line) == first)
            });
        }

        entries
    }

    /// **Start counting what changes in the document under `element`**: every
    /// node added or removed, attribute set and text changed there, and the
    /// element itself taken out of the page (moving it does that), and every
    /// canvas in it cleared to be drawn again, read back with
    /// [`Self::mutations`]. Watching again starts the count over.
    pub async fn watch_mutations(&self, element: &TestElement) -> Result<()> {
        self.inner
            .execute(
                concat!(
                    keep!(),
                    "window.__e2eMutations?.undo(); \
                 const watch = { count: 0, kinds: [] }; \
                 const observer = new MutationObserver(records => { \
                   watch.count += records.length; \
                   for (const r of records) { \
                     const classes = r.target.getAttribute && r.target.getAttribute('class'); \
                     watch.kinds.push(r.type + ':' + (r.attributeName || '') + ':' + (classes || r.target.nodeName)); \
                   } \
                 }); \
                 observer.observe(arguments[0], \
                   { subtree: true, childList: true, attributes: true, characterData: true }); \
                 const node = arguments[0]; \
                 const outer = new MutationObserver(records => { \
                   for (const r of records) for (const n of r.removedNodes) \
                     if (n === node || n.contains(node)) { watch.count += 1; watch.kinds.push('removed'); } \
                 }); \
                 outer.observe(document.body, { subtree: true, childList: true }); \
                 const { prototype } = CanvasRenderingContext2D; \
                 const { clearRect } = prototype; \
                 const restore = keep(prototype, 'clearRect'); \
                 const watched = prototype.clearRect = function (...args) { \
                   if (node.contains(this.canvas)) { watch.count += 1; watch.kinds.push('redrawn'); } \
                   return clearRect.apply(this, args); \
                 }; \
                 watch.undo = () => { \
                   if (prototype.clearRect !== watched) \
                     return 'CanvasRenderingContext2D.clearRect replaced'; \
                   observer.disconnect(); \
                   outer.disconnect(); \
                   restore(); \
                   delete window.__e2eMutations; \
                   return ''; \
                 }; \
                 window.__e2eMutations = watch;"
                ),
                vec![element.inner.to_json()?],
            )
            .await?;
        Ok(())
    }

    /// How many changes [`Self::watch_mutations`] has seen, and what each was:
    /// its kind, the attribute where it was one, and the class of the node.
    ///
    /// Fails where the page has no watch: it was never watched, or was since
    /// loaded again or, where the suite is [staged](crate::Config::staged),
    /// left with [`Self::go`] or [`Self::visit`], which takes the watch with it.
    pub async fn mutations(&self) -> Result<(u64, Vec<String>)> {
        let value = self
            .inner
            .execute(
                "const watch = window.__e2eMutations; \
                 return watch ? [watch.count, watch.kinds] : null;",
                Vec::new(),
            )
            .await?;

        ensure!(
            !value.json().is_null(),
            "no mutations are being counted in this page: it was loaded again \
             since watch_mutations, or was never watched"
        );
        Ok(serde_json::from_value(value.json().clone())?)
    }
}
