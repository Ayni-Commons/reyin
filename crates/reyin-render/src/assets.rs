//! Asset lookup for documents rendered from a `.rylabel`/`.rytemplate` zip.

use std::collections::{BTreeMap, HashMap};

/// Bytes of an asset referenced by `sha256:…` in a label document (images, QR logos).
///
/// The renderer never reads files itself; the caller (core engine, editor, CLI)
/// provides the assets from the document archive or a library.
pub trait AssetSource {
    /// The asset bytes for `hash` (the reference as it appears in the document, e.g.
    /// `sha256:abcd…`), or `None` if it is missing.
    fn asset(&self, hash: &str) -> Option<&[u8]>;
}

impl AssetSource for HashMap<String, Vec<u8>> {
    fn asset(&self, hash: &str) -> Option<&[u8]> {
        self.get(hash).map(Vec::as_slice)
    }
}

impl AssetSource for BTreeMap<String, Vec<u8>> {
    fn asset(&self, hash: &str) -> Option<&[u8]> {
        self.get(hash).map(Vec::as_slice)
    }
}

/// An empty asset source: documents with no image or logo elements need no assets.
#[derive(Copy, Clone, Debug, Default)]
pub struct NoAssets;

impl AssetSource for NoAssets {
    fn asset(&self, _hash: &str) -> Option<&[u8]> {
        None
    }
}
