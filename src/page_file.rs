//! [`PageFile`], a file on its way into or out of a page.

use std::fmt;

use anyhow::{Context, Result};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

/// A file handed to a page or saved by one, held in memory.
///
/// Hand one to a page with [`TestElement::choose_files`] or
/// [`TestDriver::page_files`], and take what a page saved with
/// [`TestDriver::take_download`].
///
/// [`TestDriver::page_files`]: crate::TestDriver::page_files
/// [`TestDriver::take_download`]: crate::TestDriver::take_download
/// [`TestElement::choose_files`]: crate::TestElement::choose_files
#[derive(Clone, PartialEq, Eq)]
pub struct PageFile {
    name: String,
    bytes: Vec<u8>,
}

impl PageFile {
    /// A file called `name` holding `bytes`.
    ///
    /// # Examples
    ///
    /// ```
    /// use rehearsal::PageFile;
    ///
    /// let file = PageFile::new("notes.txt", "hello");
    /// assert_eq!(file.name(), "notes.txt");
    /// assert_eq!(file.bytes(), b"hello");
    /// ```
    pub fn new(name: impl Into<String>, bytes: impl Into<Vec<u8>>) -> Self {
        Self {
            name: name.into(),
            bytes: bytes.into(),
        }
    }

    /// The name the page sees, without any directory.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// What the file holds.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// What the file holds, to change before the file is handed to a page.
    pub fn bytes_mut(&mut self) -> &mut Vec<u8> {
        &mut self.bytes
    }

    /// What the file holds, without its name.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    pub(crate) fn decode(name: String, encoded: &str) -> Result<Self> {
        let bytes = STANDARD
            .decode(encoded)
            .with_context(|| format!("reading back what the page saved as {name:?}"))?;
        Ok(Self { name, bytes })
    }
}

impl fmt::Debug for PageFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PageFile")
            .field("name", &self.name)
            .field("len", &self.bytes.len())
            .finish()
    }
}

/// `files` as an argument for [`FILE_LIST`].
pub(crate) fn encode<'a>(files: impl IntoIterator<Item = &'a PageFile>) -> serde_json::Value {
    files
        .into_iter()
        .map(|file| serde_json::json!([file.name, STANDARD.encode(&file.bytes)]))
        .collect()
}

/// The JavaScript function making a `DataTransfer` of what [`encode`] gave.
///
/// A character at a time takes Firefox a second and a half for a file of 45 MB.
pub(crate) const FILE_LIST: &str = "const fileList = files => { \
     const data = new DataTransfer(); \
     for (const [name, encoded] of files) { \
         const bytes = Uint8Array.fromBase64?.(encoded) \
             ?? Uint8Array.from(atob(encoded), c => c.charCodeAt(0)); \
         data.items.add(new File([bytes], name)); \
     } \
     return data; \
 };";
