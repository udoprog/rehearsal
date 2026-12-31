//! Where the browser is: its window, its clock, waiting for a page or window
//! to show, and going to a page again, in a second tab or window, or in a
//! frame sized as a phone is.

use std::cell::Cell;
use std::sync::atomic::Ordering;

use anyhow::{Context, Result, bail, ensure};
use reqwest::Url;
use thirtyfour::By;

use crate::TestDriver;
use crate::driver::with_cleanup;

/// The attribute marking the frame [`TestDriver::in_frame`] makes.
pub(super) const FRAME_MARK: &str = "data-e2e-frame";

impl TestDriver {
    /// **`epoch_ms` on the browser's own clock**: its month (from one), day,
    /// hour and minute, for a test reading a time the page shows in the
    /// reader's zone.
    pub async fn local_clock(&self, epoch_ms: u64) -> Result<[u32; 4]> {
        let read = self
            .inner
            .execute(
                "const d = new Date(arguments[0]); \
                 return [d.getMonth() + 1, d.getDate(), d.getHours(), d.getMinutes()]",
                vec![serde_json::json!(epoch_ms)],
            )
            .await?;
        let parts = read.json().as_array().context("clock array")?;
        let mut clock = [0; 4];

        for (slot, part) in clock.iter_mut().zip(parts) {
            *slot = u32::try_from(part.as_u64().context("clock part")?)?;
        }

        Ok(clock)
    }

    /// Resize the browser window. After [`Self::in_frame`] the page keeps the
    /// size it was given there.
    ///
    /// A window is only as narrow as the browser makes one, which is 500 px in
    /// Firefox. [`Self::in_frame`] shows a page in less.
    pub async fn set_window_size(&self, width: u32, height: u32) -> Result<()> {
        tracing::trace!(width, height, "Sizing the window");

        // Chrome ignores the window's new size for a page with one of its own,
        // even once the page is to have the window's again.
        let sized = self.page_sized().await?;

        if sized.is_some() {
            self.unsize_page().await?;
        }

        let narrowest = crate::harness::engine().narrowest();
        self.inner
            .set_window_rect(0, 0, width.max(narrowest), height)
            .await?;

        if let Some((width, height)) = sized {
            self.size_page(width, height).await?;
        }

        Ok(())
    }

    /// What a page that did not become what was asked for has to say for
    /// itself, as a sentence to hang off a timeout: whether anything is
    /// mounted, what `data-page` the body carries, what it threw, and how the
    /// document and its bundle loaded, with the status of a document answered
    /// with an error.
    pub async fn what_the_page_says(&self) -> Result<String> {
        let script = "const b = document.body; \
             if (!b) { return '; the document has no body at all'; } \
             const page = b.getAttribute('data-page'); \
             const threw = b.getAttribute('data-threw'); \
             const mounted = b.children.length; \
             let out = page ? `; the page showing is '${page}'` \
                 : '; nothing has claimed the page yet'; \
             out += `, ${mounted} element(s) are mounted under the body`; \
             if (threw) { out += `, and the page threw: ${threw}`; } \
             out += `, the document is ${document.readyState}`; \
             out += `, the bundle's exports are ${typeof window.wasmBindings}`; \
             try { new WebAssembly.Module( \
                 new Uint8Array([0, 97, 115, 109, 1, 0, 0, 0])); \
                 out += ', an empty module still compiles'; } \
             catch (e) { out += ', and an empty module will not compile: ' + e; } \
             out += ', history=' + history.length; \
             const nav = performance.getEntriesByType('navigation')[0]; \
             if (nav) { out += `, the document was answered after \
                 ${Math.max(0, Math.round(nav.responseEnd))}ms`; } \
             for (const got of performance.getEntriesByType('resource')) { \
                 if (!/\\.(wasm|js)(\\?|$)/.test(got.name)) { continue; } \
                 out += `, ${got.name.split('/').pop()} was fetched in \
                     ${Math.round(got.duration)}ms`; } \
             return out;";

        let told = self.inner.execute(script, Vec::new()).await?;
        let told = told.json().as_str().unwrap_or_default();

        Ok(match self.refusal().await {
            Some(refusal) => format!("; {refusal}{told}"),
            None => told.to_owned(),
        })
    }

    /// The error status the page's document was answered with, and from where,
    /// in words to go with a failure. An application may well start from such an
    /// answer, so it is no failure of its own.
    pub(crate) async fn refusal(&self) -> Option<String> {
        let script = "const nav = performance.getEntriesByType('navigation')[0]; \
             return nav ? [nav.responseStatus, nav.name] : null;";

        let answered = self.inner.execute(script, Vec::new()).await.ok()?;
        let status = answered.json().get(0)?.as_u64()?;
        let url = answered.json().get(1)?.as_str()?;

        if status < 400 {
            return None;
        }

        let mut refusal = format!("{url} was answered with status {status}");

        if status < 500
            && let Some(forward) = &self.forward
            && url.parse().is_ok_and(|url| forward.is_at(&url))
        {
            refusal.push_str(
                " (the suite is staged, so the server sees another port in `Host` than its own: \
                 see `Config::staged`)",
            );
        }

        Some(refusal)
    }

    /// Wait for the body to carry `data-page` = `page`, then watch the page
    /// for errors. Gives up after [`Self::load_timeout`] with
    /// [`Self::what_the_page_says`].
    pub async fn wait_page(&self, page: &str) -> Result<()> {
        tracing::trace!(page, "Waiting for page");

        let selector = By::Css(format!("body[data-page={}]", css_string(page)));

        let arrived = self
            .wait_until_within(
                self.load_timeout(),
                format_args!("page {page}"),
                async || {
                    Ok(!self
                        .find_all_within(self.load_timeout(), selector.clone())
                        .await?
                        .is_empty())
                },
            )
            .await;

        if let Err(error) = arrived {
            bail!(
                "{error}{}",
                self.what_the_page_says().await.unwrap_or_default()
            );
        }

        self.watch_for_errors().await
    }

    /// Go to `url` and [wait for `page`](Self::wait_page), returning the
    /// address of the page the test was on before. This leaves the frame
    /// [`Self::in_frame`] entered.
    ///
    /// Where the suite is [staged](crate::Config::staged), an address on the
    /// fixture is shown in the page the browser is already in if it can be.
    /// What the page stores is kept, as it is when a page is loaded.
    pub async fn visit(&self, url: &str, page: &str) -> Result<String> {
        let framed = self.hosts_frame().await?;
        let was = self.page_address(framed).await?;

        tracing::trace!(url, %was, page, "Visiting");

        self.go(url).await?;
        self.wait_page(page).await?;
        Ok(was.to_string())
    }

    /// Go to `url`, in the page the browser is in where it has a stage and
    /// nothing is left on it, and by loading it otherwise. A test watching for
    /// errors goes on watching. This leaves the frame [`Self::in_frame`]
    /// entered.
    pub async fn go(&self, url: &str) -> Result<()> {
        tracing::trace!(url, "Going");
        self.unsize_page().await?;
        self.go_as_sized(url).await
    }

    /// [`Self::go`], leaving the page the size it is.
    async fn go_as_sized(&self, url: &str) -> Result<()> {
        self.keep_errors().await?;

        let url = self.address(url);

        if !self.show_in_place(&url).await? {
            self.inner.goto(&url).await?;
        }

        self.rewatch().await
    }

    /// **Go to `url` as a link in the application does**, which keeps the page,
    /// what the application holds and its connections. [`Self::go`] and
    /// [`Self::visit`] start the application afresh instead.
    ///
    /// The address gets a history entry of its own, and the page hears of it
    /// as it does of the back button: a `popstate` event, and a `hashchange`
    /// where the fragment is another. That is what a router listens for, among
    /// them `yew-router`. An application that does not listen shows nothing
    /// new.
    ///
    /// Nothing else is touched: the error watch, [marks](Self::mark_page), held
    /// fetches and the frame the driver is in stay as they are. After
    /// [`Self::in_frame`] it is the page in the frame that goes there.
    ///
    /// This does not wait for the application to have shown the address. Fails,
    /// going nowhere, where `url` is not on the origin of the page.
    ///
    /// ```no_run
    /// # async fn route(driver: &rehearsal::TestDriver, base: &str) -> anyhow::Result<()> {
    /// driver.route(&format!("{base}/settings")).await?;
    /// driver.wait_page("settings").await?;
    /// # Ok(()) }
    /// ```
    pub async fn route(&self, url: &str) -> Result<()> {
        tracing::trace!(url, "Going within the application");

        let to = url
            .parse::<Url>()
            .with_context(|| format!("{url:?} is not a whole address"))?;

        // A staged page is at the address it is loaded through, unless the test
        // went to the server's own.
        let refused = self
            .inner
            .execute(
                "const [mark, ...urls] = arguments; \
                 const frame = window.top.document.querySelector(`iframe[${mark}]`); \
                 const page = frame ? frame.contentWindow : window.top; \
                 const was = new URL(page.location.href); \
                 const to = urls.map(url => new URL(url)) \
                     .find(url => url.origin === was.origin && url.origin !== 'null'); \
                 if (!to) { return `the page is at ${was.href}, on another origin`; } \
                 page.history.pushState(null, '', to.href); \
                 if (page.location.href !== to.href) { \
                     return `the browser left the page at ${page.location.href}`; \
                 } \
                 page.dispatchEvent(new page.PopStateEvent('popstate', { state: null })); \
                 if (to.hash !== was.hash) { \
                     page.dispatchEvent(new page.HashChangeEvent('hashchange', \
                         { oldURL: was.href, newURL: to.href })); \
                 } \
                 return null;",
                vec![
                    serde_json::json!(FRAME_MARK),
                    serde_json::json!(self.address(to.as_str())),
                    serde_json::json!(to.as_str()),
                ],
            )
            .await
            .with_context(|| format!("going to {url} within the application"))?;

        if let Some(why) = refused.json().as_str() {
            bail!("cannot go to {url} within the application: {why}");
        }

        Ok(())
    }

    /// Show `url` in the page the browser is in. Answers `false` where it has
    /// to be loaded instead.
    async fn show_in_place(&self, url: &str) -> Result<bool> {
        let (Some(forward), Ok(to)) = (&self.forward, url.parse::<Url>()) else {
            return Ok(false);
        };

        self.inner.enter_default_frame().await?;
        let at = self.inner.current_url().await?;

        if !forward.is_at(&to) || !forward.is_at(&at) {
            return Ok(false);
        }

        match crate::stage::down(&self.inner, true).await? {
            Some(left) if left.is_empty() => {
                let shown = crate::stage::up(&self.inner, crate::stage::path(&to), true).await?;
                Ok(shown == crate::stage::Shown::Yes)
            }
            Some(left) => {
                tracing::debug!("Loading {url}: the page has {}", left.join(", "));
                Ok(false)
            }
            None => Ok(false),
        }
    }

    /// Wait for a visible element whose `data-window` is `window`, then watch
    /// the page for errors. Gives up after [`Self::load_timeout`] with
    /// [`Self::what_the_page_says`].
    pub async fn wait_window(&self, window: &str) -> Result<()> {
        tracing::trace!(window, "Waiting for window");

        let selector = By::Css(format!("[data-window={}]", css_string(window)));

        let arrived = self
            .wait_until_within(
                self.load_timeout(),
                format_args!("window {window}"),
                async || {
                    for element in self
                        .find_all_within(self.load_timeout(), selector.clone())
                        .await?
                    {
                        if element.visible().await.unwrap_or(false) {
                            return Ok(true);
                        }
                    }

                    Ok(false)
                },
            )
            .await;

        if let Err(error) = arrived {
            bail!(
                "{error}{}",
                self.what_the_page_says().await.unwrap_or_default()
            );
        }

        self.watch_for_errors().await
    }

    /// Reload the page, which is the only way to ask what the *server* holds.
    /// A test watching for errors goes on watching the reloaded page. After
    /// [`Self::in_frame`] it is the page in the frame that is reloaded, and
    /// the driver stays in the frame.
    pub async fn reload(&self) -> Result<()> {
        tracing::trace!("Reloading the page");
        self.keep_errors().await?;

        if self.hosts_frame().await? {
            self.load_in_frame(None).await?;
        } else {
            self.inner.refresh().await?;
        }

        self.rewatch().await
    }

    /// Open the page again with `query` in the address. A test watching for
    /// errors goes on watching the reopened page. After [`Self::in_frame`] it
    /// is the page in the frame that is reopened, and the driver stays in the
    /// frame.
    pub async fn reopen_with(&self, query: &str) -> Result<()> {
        tracing::trace!(query, "Reopening the page");

        self.keep_errors().await?;

        let framed = self.hosts_frame().await?;
        let was = self.page_address(framed).await?;
        let mut url = was.clone();
        url.set_query(Some(query));

        // Going to the address the page is already at loads nothing if it has a
        // fragment, so there the page is reloaded instead.
        let url = (url != was).then_some(url);

        match (framed, url) {
            (true, url) => self.load_in_frame(url.as_ref().map(Url::as_str)).await?,
            (false, Some(url)) => self.inner.goto(url.as_str()).await?,
            (false, None) => self.inner.refresh().await?,
        }

        self.rewatch().await
    }

    /// Run `run` in a second tab showing the page this one shows, then close
    /// it and come back. The tab is sized as every test's first one is, and
    /// the window gets back the size it had once it is closed. `run` is what
    /// waits for the page to come up. A test watching for errors goes on
    /// watching in the second tab, and what the page there threw fails it as
    /// it would the test; a test that never asked for the watch is left
    /// unwatched there too. After [`Self::in_frame`] the tab shows the page in
    /// the frame, and the driver comes back to the frame.
    pub async fn in_second_tab(&self, run: impl AsyncFnOnce() -> Result<()>) -> Result<()> {
        self.in_second_context(true, run).await
    }

    /// The same in a second window.
    pub async fn in_second_window(&self, run: impl AsyncFnOnce() -> Result<()>) -> Result<()> {
        self.in_second_context(false, run).await
    }

    /// [`Self::in_second_tab`], [waiting for `window`](Self::wait_window)
    /// there before `run`.
    pub async fn in_new_tab(
        &self,
        window: &str,
        run: impl AsyncFnOnce() -> Result<()>,
    ) -> Result<()> {
        self.in_second_tab(async move || {
            self.wait_window(window).await?;
            run().await
        })
        .await
    }

    /// [`Self::in_second_window`], [waiting for `window`](Self::wait_window)
    /// there before `run`.
    pub async fn in_new_window(
        &self,
        window: &str,
        run: impl AsyncFnOnce() -> Result<()>,
    ) -> Result<()> {
        self.in_second_window(async move || {
            self.wait_window(window).await?;
            run().await
        })
        .await
    }

    /// **What a phone shows, in CSS pixels**: 390 wide and 844 tall, for
    /// [`Self::in_frame`].
    pub const PHONE: (u32, u32) = (390, 844);

    /// **Open the page this test is on again in a frame `width` by `height`
    /// pixels, and work inside it** until [`Self::leave_frame`].
    ///
    /// Firefox will not size a window below 500px wide, so a page cannot be
    /// shown as a phone shows it by sizing the window. A same-origin frame
    /// can be any size, and the page's media queries evaluate against the
    /// frame's. The window leaves the page for a blank one on the same origin
    /// (a `blob:` address), which hosts the frame, so nothing of the page it
    /// showed goes on running. The window is grown (never shrunk) until the
    /// frame fits in it whole, and the driver enters the frame once its
    /// document has loaded. A test watching for errors goes on watching the
    /// page in the frame.
    ///
    /// Already inside such a frame, the page the frame shows is the one
    /// opened again. [`Self::screenshot_png`] and [`Self::snapshot`] take the
    /// frame alone while the driver is in it.
    ///
    /// **Where the suite is [staged](crate::Config::staged), the page stays
    /// where it is and is itself given the size**, over WebDriver BiDi. It
    /// hears a `resize`, as it would on a phone being turned, and keeps what it
    /// had. [`Self::reload`] opens it again at that size, for a test of how it
    /// starts there. There is no frame to enter then, and the window keeps its
    /// own size. The frame is still used where the browser cannot do this,
    /// which the run says once.
    ///
    /// ```no_run
    /// # async fn phone(driver: &rehearsal::TestDriver) -> anyhow::Result<()> {
    /// let (width, height) = rehearsal::TestDriver::PHONE;
    /// driver.in_frame(width, height).await?;
    /// driver.snapshot("on-a-phone").await?;
    /// driver.leave_frame().await?;
    /// # Ok(()) }
    /// ```
    pub async fn in_frame(&self, width: u32, height: u32) -> Result<()> {
        self.in_frame_at("", width, height).await
    }

    /// [`Self::in_frame`] showing `path`, resolved against the page this test
    /// is on, in place of that page. It must stay on the page's origin, since
    /// a frame on another one could not be read from the window that hosts it.
    ///
    /// Where the suite is [staged](crate::Config::staged), the page is sized as
    /// by [`Self::in_frame`] and then goes to `path` as by [`Self::go`].
    pub async fn in_frame_at(&self, path: &str, width: u32, height: u32) -> Result<()> {
        tracing::trace!(path, width, height, "Opening the page in a frame");

        if path.is_empty() && self.size_page(width, height).await? {
            return Ok(());
        }

        let resolved = self
            .inner
            .execute(
                "const [path, mark] = arguments; \
                 const frame = document.querySelector(`iframe[${mark}]`); \
                 const at = (frame ? frame.contentWindow : window).location; \
                 const url = new URL(path, at.href); \
                 return url.origin === at.origin ? url.href : null;",
                vec![serde_json::json!(path), serde_json::json!(FRAME_MARK)],
            )
            .await?;

        let Some(url) = resolved.json().as_str().map(str::to_owned) else {
            bail!("{path:?} is not on the origin of the page the frame would be opened from");
        };

        if self.size_page(width, height).await? {
            return self.go_as_sized(&url).await;
        }

        self.inner.enter_default_frame().await?;
        self.fit_window(width, height).await?;
        self.keep_errors().await?;

        let host = self
            .inner
            .execute(
                "return URL.createObjectURL(new Blob( \
                     ['<!doctype html><title></title><body>'], { type: 'text/html' }));",
                Vec::new(),
            )
            .await?;
        let host = host
            .json()
            .as_str()
            .context("the address of a blank page to host the frame")?;
        self.inner.goto(host).await?;

        self.inner
            .execute(
                "const [url, width, height, mark] = arguments; \
                 const root = document.documentElement; \
                 root.style.overflow = 'hidden'; \
                 document.body.style.margin = '0'; \
                 const frame = document.createElement('iframe'); \
                 frame.setAttribute(mark, ''); \
                 frame.style.border = '0'; \
                 frame.style.display = 'block'; \
                 frame.style.width = width + 'px'; \
                 frame.style.height = height + 'px'; \
                 frame.src = url; \
                 document.body.appendChild(frame);",
                vec![
                    serde_json::json!(url),
                    serde_json::json!(width),
                    serde_json::json!(height),
                    serde_json::json!(FRAME_MARK),
                ],
            )
            .await?;

        self.enter_loaded_frame(serde_json::Value::Null).await?;

        let size = self
            .inner
            .execute(
                "return [window.innerWidth, window.innerHeight];",
                Vec::new(),
            )
            .await?;
        let size: (f64, f64) =
            serde_json::from_value(size.json().clone()).context("the frame's inner size")?;

        ensure!(
            size == (f64::from(width), f64::from(height)),
            "the frame shows the page {}x{} rather than {width}x{height}",
            size.0,
            size.1
        );

        self.rewatch().await
    }

    /// **Leave the frame [`Self::in_frame`] entered**, opening the page it
    /// shows in the window itself again. The window stays the size
    /// [`Self::in_frame`] grew it to. A test watching for errors goes on
    /// watching the page. Fails, leaving the driver where it is, if it is not
    /// in such a frame.
    ///
    /// Where [`Self::in_frame`] sized the page instead, it is given the size of
    /// the window again, and is not opened again.
    pub async fn leave_frame(&self) -> Result<()> {
        tracing::trace!("Leaving the frame");

        if self.unsize_page().await? {
            return Ok(());
        }

        ensure!(
            self.in_marked_frame().await?,
            "the driver is not in a frame in_frame entered"
        );

        let url = self
            .inner
            .execute("return location.href;", Vec::new())
            .await?;
        let url = url
            .json()
            .as_str()
            .context("the address of the page in the frame")?
            .to_owned();

        self.inner.enter_default_frame().await?;
        self.keep_errors().await?;
        // The host has an address of its own, so this loads the page whatever
        // fragment `url` has.
        self.inner.goto(&url).await?;
        self.rewatch().await
    }

    /// Go to the window's own document, and say whether it hosts the frame
    /// [`Self::in_frame`] made.
    async fn hosts_frame(&self) -> Result<bool> {
        self.inner.enter_default_frame().await?;

        let hosts = self
            .inner
            .execute(
                "return !!document.querySelector(`iframe[${arguments[0]}]`);",
                vec![serde_json::json!(FRAME_MARK)],
            )
            .await?;
        Ok(hosts.json().as_bool() == Some(true))
    }

    /// The address of the page the test is on, from the window's own document:
    /// of the page in the frame if the window hosts one, as
    /// [`Self::hosts_frame`] says, and of the window otherwise.
    async fn page_address(&self, framed: bool) -> Result<Url> {
        let window = self.inner.current_url().await?;

        if !framed {
            return Ok(window);
        }

        let href = self
            .inner
            .execute(
                "return document.querySelector(`iframe[${arguments[0]}]`) \
                     .contentWindow.location.href;",
                vec![serde_json::json!(FRAME_MARK)],
            )
            .await
            .context("reading the address of the page in the frame")?;
        let href = href
            .json()
            .as_str()
            .context("the address of the page in the frame")?;
        Ok(Url::parse(href)?)
    }

    /// Load `url` in the frame the window's document hosts, or the page the
    /// frame shows again without one, and enter the frame.
    async fn load_in_frame(&self, url: Option<&str>) -> Result<()> {
        self.loads.fetch_add(1, Ordering::Relaxed);

        let replaced = self
            .inner
            .execute(
                "const [mark, url] = arguments; \
                 const view = document.querySelector(`iframe[${mark}]`).contentWindow; \
                 const replaced = String(view.performance.timeOrigin); \
                 if (url === null) { view.location.reload(); } \
                 else { view.location.assign(url); } \
                 return replaced;",
                vec![serde_json::json!(FRAME_MARK), serde_json::json!(url)],
            )
            .await
            .context("navigating the page in the frame")?;

        self.enter_loaded_frame(replaced.json().clone()).await
    }

    /// Wait, from the window's document, for the frame it hosts to have loaded
    /// a document other than the one whose `performance.timeOrigin` was
    /// `replaced`, then enter the frame.
    ///
    /// The host is asked rather than the frame, whose own scripts are cut off
    /// as it navigates.
    ///
    /// Firefox may refuse to read a frame for a moment while it goes from one
    /// document to the next, as it does one on another origin, so a frame that
    /// is refused has not loaded yet.
    async fn enter_loaded_frame(&self, replaced: serde_json::Value) -> Result<()> {
        let refused = Cell::new(false);

        let loaded = self
            .wait_until_within(self.load_timeout(), "the frame to load", async || {
                let loaded = self
                    .inner
                    .execute(
                        "const [mark, replaced] = arguments; \
                         const view = document.querySelector(`iframe[${mark}]`).contentWindow; \
                         try { \
                             return view.location.href !== 'about:blank' \
                                 && view.document.readyState === 'complete' \
                                 && String(view.performance.timeOrigin) !== replaced; \
                         } catch (error) { \
                             if (error.name !== 'SecurityError') { throw error; } \
                             return 'refused'; \
                         }",
                        vec![serde_json::json!(FRAME_MARK), replaced.clone()],
                    )
                    .await?;
                let loaded = loaded.json();
                refused.set(loaded.as_str() == Some("refused"));
                Ok(loaded.as_bool() == Some(true))
            })
            .await;

        let entered = self.enter_marked_frame().await;

        if let Err(error) = loaded {
            let refused = if refused.get() {
                "; the page in the frame could not be read, so it may be on another origin"
            } else {
                ""
            };

            bail!(
                "loading the page in the frame: {error}{refused}{}",
                self.what_the_page_says().await.unwrap_or_default()
            );
        }

        entered
    }

    /// Enter the frame the window's document hosts, from that document.
    async fn enter_marked_frame(&self) -> Result<()> {
        let frame = self
            .find_one_by(By::Css(format!("iframe[{FRAME_MARK}]")))
            .await?;
        frame.inner.enter_frame().await?;
        Ok(())
    }

    /// Whether the driver is in the frame [`Self::in_frame`] made, and not
    /// in the window or a frame of the page's own.
    pub(super) async fn in_marked_frame(&self) -> Result<bool> {
        let framed = self
            .inner
            .execute(
                "const frame = window.frameElement; \
                 return !!frame && frame.hasAttribute(arguments[0]);",
                vec![serde_json::json!(FRAME_MARK)],
            )
            .await?;
        Ok(framed.json().as_bool() == Some(true))
    }

    /// Grow the window, never shrinking it, until what it shows of a page is
    /// at least `width` by `height`.
    async fn fit_window(&self, width: u32, height: u32) -> Result<()> {
        let sizes = self
            .inner
            .execute(
                "return [window.outerWidth, window.outerHeight, \
                     window.innerWidth, window.innerHeight];",
                Vec::new(),
            )
            .await?;
        let [outer_width, outer_height, inner_width, inner_height]: [u32; 4] =
            serde_json::from_value(sizes.json().clone()).context("the window's sizes")?;

        if inner_width >= width && inner_height >= height {
            return Ok(());
        }

        let grow = |outer: u32, inner: u32, wanted: u32| {
            outer.max(wanted.saturating_add(outer.saturating_sub(inner)))
        };

        self.set_window_size(
            grow(outer_width, inner_width, width),
            grow(outer_height, inner_height, height),
        )
        .await?;

        let shown = self
            .inner
            .execute(
                "return [window.innerWidth, window.innerHeight];",
                Vec::new(),
            )
            .await?;
        let [shown_width, shown_height]: [u32; 2] =
            serde_json::from_value(shown.json().clone()).context("the window's inner size")?;

        ensure!(
            shown_width >= width && shown_height >= height,
            "the window grew to show {shown_width}x{shown_height}, \
             short of a {width}x{height} frame"
        );
        Ok(())
    }

    async fn in_second_context(
        &self,
        tab: bool,
        run: impl AsyncFnOnce() -> Result<()>,
    ) -> Result<()> {
        let original = self.inner.window().await?;
        let framed = self.hosts_frame().await?;
        let url = self.page_address(framed).await?;
        let rect = self.inner.get_window_rect().await?;

        // `run` may begin the test's watch, which then holds for this page too
        // but can only forget what the page it is begun in threw.
        if !self.watching.load(Ordering::Relaxed) {
            self.forget_stale_errors().await?;
        }

        let opened = if tab {
            self.inner.new_tab().await?
        } else {
            self.inner.new_window().await?
        };

        // What was thrown before is the test's to answer for, not the second
        // context's.
        let before = std::mem::take(&mut *self.threw_before());

        let result = async {
            self.inner.switch_to_window(opened.clone()).await?;
            let (width, height) = crate::harness::window_size();
            self.set_window_size(width, height).await?;
            self.inner.goto(url.as_str()).await?;
            self.rewatch().await?;
            run().await?;
            self.ensure_no_errors().await
        }
        .await;

        *self.threw_before() = before;

        let cleanup = async {
            self.inner.switch_to_window(opened).await?;
            self.inner.close_window().await?;
            self.inner.switch_to_window(original).await?;

            if framed {
                self.enter_marked_frame().await?;
            }

            // A tab shares its window with the first, so sizing one sized both.
            if tab {
                self.inner
                    .set_window_rect(
                        rect.x,
                        rect.y,
                        u32::try_from(rect.width).context("the window's width")?,
                        u32::try_from(rect.height).context("the window's height")?,
                    )
                    .await?;
            }

            Ok(())
        }
        .await;

        match result {
            Ok(()) => cleanup,
            Err(error) => Err(with_cleanup(error, cleanup)),
        }
    }
}

fn css_string(value: &str) -> String {
    format!("'{}'", value.replace('\\', "\\\\").replace('\'', "\\'"))
}
