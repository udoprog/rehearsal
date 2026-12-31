//! Sizing the page itself rather than its window, over WebDriver BiDi, so that
//! it can be as narrow as a phone without being loaded again in a frame.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, Once, PoisonError};

use anyhow::{Context, Result, bail};
use thirtyfour::bidi::modules::browsing_context::CreateType;
use thirtyfour::bidi::{BiDi, BidiError, BrowsingContextId};
use thirtyfour::prelude::*;
use tokio::time::{self, Duration, Instant};

use crate::TestDriver;
use crate::output::say_error;

/// How long the browser may take to answer over BiDi. It says nothing at all
/// where the connection has ended.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a page that has its new size is given to hear of it. One that is
/// not being drawn, as in a tab behind another, does not.
const HEAR_TIMEOUT: Duration = Duration::from_millis(500);

/// How often a page being sized is looked at. It takes a frame or two.
const LOOK_INTERVAL: Duration = Duration::from_millis(2);

/// Say, once in a run, that pages are sized in a frame and why.
pub(crate) fn unavailable(why: impl std::fmt::Display) {
    static SAID: Once = Once::new();

    SAID.call_once(|| {
        say_error!(
            "the browser cannot size a page over WebDriver BiDi, so in_frame opens it again \
             in a frame: {why}"
        );
    });
}

/// A page with a size of its own.
#[derive(Clone)]
struct Sized {
    window: WindowHandle,
    size: (u32, u32),
    /// What it was before, as its window made it.
    was: (u32, u32),
}

/// What sizes the pages of one browser, and which of them it has sized.
pub(crate) struct Viewport {
    bidi: BiDi,
    /// The browser would not size a page, so frames are used from then on.
    refused: AtomicBool,
    sized: Mutex<Vec<Sized>>,
}

impl Viewport {
    /// Connect to a session opened with the `webSocketUrl` capability, or say
    /// why there is none to connect to.
    pub(crate) async fn connect(driver: &WebDriver) -> Option<Self> {
        let bidi = match time::timeout(ANSWER_TIMEOUT, driver.bidi()).await {
            Ok(Ok(bidi)) => bidi,
            Ok(Err(error)) => {
                unavailable(error);
                return None;
            }
            Err(_) => {
                unavailable("connecting timed out");
                return None;
            }
        };

        Some(Self {
            bidi,
            refused: AtomicBool::new(false),
            sized: Mutex::default(),
        })
    }

    fn held(&self) -> MutexGuard<'_, Vec<Sized>> {
        self.sized.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn of(&self, window: &WindowHandle) -> Option<Sized> {
        self.held()
            .iter()
            .find(|sized| sized.window == *window)
            .cloned()
    }

    fn forget(&self, window: &WindowHandle) {
        self.held().retain(|sized| sized.window != *window);
    }

    /// Forget every page sized, for when their windows are gone.
    pub(crate) fn forget_all(&self) {
        self.held().clear();
    }

    /// Open a tab, which no dialog open in another holds up.
    pub(crate) async fn open_tab(&self) -> Result<WindowHandle> {
        let opened = time::timeout(
            ANSWER_TIMEOUT,
            self.bidi.browsing_context().create(CreateType::Tab),
        )
        .await
        .context("the browser did not answer when told to open a tab")?
        .context("opening a tab")?;

        Ok(WindowHandle::from(opened.context.to_string()))
    }

    /// Close `window`, whatever dialog it has open, unless it has closed.
    pub(crate) async fn close_tab(&self, window: &WindowHandle) -> Result<()> {
        let context = BrowsingContextId::from(window.to_string());
        let closed = time::timeout(ANSWER_TIMEOUT, self.bidi.browsing_context().close(context))
            .await
            .context("the browser did not answer when told to close a window")?;

        match closed {
            Err(error) if error.error == "no such frame" => Ok(()),
            closed => closed.context("closing a window"),
        }
    }

    /// Size the page `window` shows, or leave that to the window again. The
    /// inner result is what the browser answered.
    async fn set(
        &self,
        window: &WindowHandle,
        size: Option<(u32, u32)>,
    ) -> Result<Result<(), BidiError>> {
        let viewport = size.map(|(width, height)| {
            serde_json::json!({
                "width": width,
                "height": height,
            })
        });

        // Sent as it is because `set_viewport` leaves a `None` out, which asks
        // for no change, where a null asks for the window's size.
        let params = serde_json::json!({
            "context": window.to_string(),
            "viewport": viewport,
        });

        let answer = time::timeout(
            ANSWER_TIMEOUT,
            self.bidi.send_raw("browsingContext.setViewport", params),
        )
        .await
        .context("the browser did not answer when told to size the page")?;

        Ok(answer.map(drop))
    }
}

impl TestDriver {
    /// Size the page the window shows, and wait until it has heard of it.
    /// Answers `false`, having done nothing, where pages are sized in a frame.
    pub(super) async fn size_page(&self, width: u32, height: u32) -> Result<bool> {
        let Some(viewport) = &self.viewport else {
            return Ok(false);
        };

        if viewport.refused.load(Ordering::Relaxed) {
            return Ok(false);
        }

        let size = (width, height);
        let window = self.inner.window().await?;
        self.inner.enter_default_frame().await?;

        let now = self.page_size().await?;
        let before = viewport.of(&window);

        // Noted ahead of the command, which may be carried out unanswered.
        viewport.forget(&window);
        viewport.held().push(Sized {
            window: window.clone(),
            size,
            was: before.as_ref().map_or(now, |before| before.was),
        });

        if now != size {
            self.listen_for_resize().await?;
        }

        if let Err(error) = viewport.set(&window, Some(size)).await? {
            if before.is_some() {
                return Err(error).context("sizing the page again");
            }

            self.stop_listening_for_resize().await?;
            viewport.forget(&window);
            viewport.refused.store(true, Ordering::Relaxed);
            unavailable(error);
            return Ok(false);
        }

        if now != size {
            self.wait_resized(|now| now == size)
                .await
                .with_context(|| format!("sizing the page to {width}x{height}"))?;
        }

        Ok(true)
    }

    /// Give the page the window shows the size its window gives it, and wait
    /// until it has heard of it. Answers `false` where
    /// [`Self::size_page`] did not size it.
    pub(crate) async fn unsize_page(&self) -> Result<bool> {
        let Some((viewport, sized)) = self.sized_page().await? else {
            return Ok(false);
        };

        self.inner.enter_default_frame().await?;
        let changes = sized.size != sized.was;

        if changes {
            self.listen_for_resize().await?;
        }

        viewport
            .set(&sized.window, None)
            .await?
            .context("giving the page the size of its window")?;
        viewport.forget(&sized.window);

        if changes {
            self.wait_resized(|now| now != sized.size)
                .await
                .context("giving the page the size of its window")?;
        }

        Ok(true)
    }

    /// The size [`Self::size_page`] gave the page the window shows, if any.
    pub(super) async fn page_sized(&self) -> Result<Option<(u32, u32)>> {
        Ok(self.sized_page().await?.map(|(_, sized)| sized.size))
    }

    async fn sized_page(&self) -> Result<Option<(&Viewport, Sized)>> {
        let Some(viewport) = &self.viewport else {
            return Ok(None);
        };

        if viewport.held().is_empty() {
            return Ok(None);
        }

        let window = self.inner.window().await?;
        Ok(viewport.of(&window).map(|sized| (viewport, sized)))
    }

    async fn page_size(&self) -> Result<(u32, u32)> {
        let size = self
            .inner
            .execute(
                "return [Math.round(window.innerWidth), Math.round(window.innerHeight)];",
                Vec::new(),
            )
            .await?;
        serde_json::from_value(size.json().clone()).context("the page's inner size")
    }

    /// Have the page note that it heard of its next size.
    async fn listen_for_resize(&self) -> Result<()> {
        self.inner
            .execute(
                "window.__e2eResized = false; \
                 window.addEventListener('resize', () => { \
                     if ('__e2eResized' in window) { window.__e2eResized = true; } \
                 }, { once: true });",
                Vec::new(),
            )
            .await?;
        Ok(())
    }

    /// Take what [`Self::listen_for_resize`] put on the page off it again,
    /// answering whether it heard.
    async fn stop_listening_for_resize(&self) -> Result<bool> {
        let heard = self
            .inner
            .execute(
                "const heard = window.__e2eResized === true; \
                 delete window.__e2eResized; \
                 return heard;",
                Vec::new(),
            )
            .await?;
        Ok(heard.json().as_bool() == Some(true))
    }

    /// Wait for the page to have a `right` size and to have heard of it.
    ///
    /// Chrome answers before either: the page is told as it is next drawn, with
    /// its media queries.
    async fn wait_resized(&self, right: impl Fn((u32, u32)) -> bool) -> Result<()> {
        let began = Instant::now();

        loop {
            let seen = self
                .inner
                .execute(
                    "return [Math.round(window.innerWidth), Math.round(window.innerHeight), \
                         window.__e2eResized === true];",
                    Vec::new(),
                )
                .await?;
            let (width, height, heard): (u32, u32, bool) =
                serde_json::from_value(seen.json().clone()).context("the page's inner size")?;
            let right = right((width, height));

            if right && (heard || began.elapsed() >= HEAR_TIMEOUT) {
                break;
            }

            if began.elapsed() >= self.wait_timeout {
                self.stop_listening_for_resize().await?;
                bail!("the page is still {width}x{height}");
            }

            time::sleep(LOOK_INTERVAL).await;
        }

        if !self.stop_listening_for_resize().await? {
            tracing::debug!("The page has its new size and has not heard of it");
        }

        Ok(())
    }
}
