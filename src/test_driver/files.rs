//! Files in and out of the page without the disk.

use anyhow::{Context, Result, bail};

use crate::page_file::{FILE_LIST, encode};
use crate::{PageFile, TestDriver, TestElement};

impl TestDriver {
    /// Load `files` into a hidden file input of their own without starting an
    /// import, for [`Self::drag_external_files`].
    ///
    /// Like [`Self::external_files`], with files that are only in memory.
    pub async fn page_files<'a>(
        &self,
        files: impl IntoIterator<Item = &'a PageFile>,
    ) -> Result<TestElement> {
        let script = format!(
            "{FILE_LIST} \
             const input = document.createElement('input'); \
             input.type = 'file'; input.multiple = true; input.hidden = true; \
             input.dataset.test = 'external-files'; \
             input.files = fileList(arguments[0]).files; \
             document.body.appendChild(input); \
             return input;"
        );

        let input = self.inner.execute(script, vec![encode(files)]).await?;

        Ok(TestElement {
            inner: input.element()?,
            wait_timeout: self.wait_timeout,
            waiting: self.waiting.clone(),
            holding: self.holding.clone(),
            direct: self.direct.clone(),
        })
    }

    /// Keep what this page would have the browser save, instead of saving it.
    ///
    /// What following a link with a `download` attribute would save is fetched
    /// and kept in the page, where [`Self::take_download`] reads it. Lasts
    /// until the page is next loaded or, where the suite is
    /// [staged](crate::Config::staged), left with [`Self::go`] or
    /// [`Self::visit`]. Capturing again forgets what was kept before.
    pub async fn capture_downloads(&self) -> Result<()> {
        let function = "() => { \
             for (const kept of document.querySelectorAll('[data-e2e-download]')) kept.remove(); \
             if (window.__e2eDownloads) return; \
             const encode = blob => new Promise((resolve, reject) => { \
                 const reader = new FileReader(); \
                 reader.onload = () => resolve(reader.result.slice(reader.result.indexOf(',') + 1)); \
                 reader.onerror = () => reject(reader.error); \
                 reader.readAsDataURL(blob); \
             }); \
             const keep = async (link, kept) => { \
                 const response = await fetch(link.href); \
                 if (!response.ok) throw new Error(`${link.href} answered ${response.status}`); \
                 const said = response.headers.get('content-disposition') || ''; \
                 const named = /filename=\"([^\"]*)\"/.exec(said); \
                 const name = named ? named[1] : link.download; \
                 kept.setAttribute('data-e2e-download', name || link.pathname.split('/').pop()); \
                 kept.textContent = await encode(await response.blob()); \
                 kept.setAttribute('data-outcome', 'saved'); \
             }; \
             const click = event => { \
                 const link = event.target.closest && event.target.closest('a[download]'); \
                 if (!link) return; \
                 event.preventDefault(); \
                 const kept = document.createElement('script'); \
                 kept.type = 'text/plain'; \
                 kept.setAttribute('data-e2e-download', link.download); \
                 document.head.appendChild(kept); \
                 keep(link, kept).catch(e => kept.setAttribute('data-outcome', 'failed: ' + e)); \
             }; \
             document.addEventListener('click', click, true); \
             window.__e2eDownloads = { undo: () => { \
                 document.removeEventListener('click', click, true); \
                 for (const kept of document.querySelectorAll('[data-e2e-download]')) kept.remove(); \
                 delete window.__e2eDownloads; \
                 return ''; \
             } }; \
         }";

        self.inject(function, Vec::new()).await
    }

    /// The names of what the page has saved since [`Self::capture_downloads`]
    /// and nothing has taken, in the order it saved them, finished or not.
    pub async fn downloads_kept(&self) -> Result<Vec<String>> {
        let names = self
            .inner
            .execute(
                "return Array.from(document.querySelectorAll('[data-e2e-download]'), \
                     kept => kept.getAttribute('data-e2e-download'));",
                Vec::new(),
            )
            .await?;
        Ok(serde_json::from_value(names.json().clone())?)
    }

    /// Wait for the page to have saved a file since
    /// [`Self::capture_downloads`], and take it: the page no longer has it.
    ///
    /// Fails where the page saved more than one, or what it saved could not be
    /// fetched.
    pub async fn take_download(&self) -> Result<PageFile> {
        let mut outcome = None;

        self.wait_until("the page to save a file", async || {
            let kept = self
                .inner
                .execute(
                    "return Array.from(document.querySelectorAll('[data-e2e-download]'), \
                         kept => [kept.getAttribute('data-e2e-download'), \
                             kept.getAttribute('data-outcome')]);",
                    Vec::new(),
                )
                .await?;

            let kept: Vec<(String, Option<String>)> = serde_json::from_value(kept.json().clone())?;

            outcome = match kept.as_slice() {
                [] => None,
                [(name, outcome)] => outcome.clone().map(|outcome| (name.clone(), outcome)),
                several => bail!("the page saved several files: {several:?}"),
            };

            Ok(outcome.is_some())
        })
        .await?;

        let (name, outcome) = outcome.context("the page saved nothing")?;

        if outcome != "saved" {
            bail!("saving {name:?} {outcome}");
        }

        let encoded = self
            .inner
            .execute(
                "const kept = document.querySelector('[data-e2e-download]'); \
                 kept.remove(); \
                 return kept.textContent;",
                Vec::new(),
            )
            .await?;

        PageFile::decode(name, encoded.json().as_str().unwrap_or_default())
    }
}
