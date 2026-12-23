//! Reads what the app needs to know about a clip. The browser's version of
//! `probe.rs`.

use std::path::Path;

use super::clip::ClipInfo;

pub async fn probe(path: &Path) -> Result<ClipInfo, String> {
    Err(format!(
        "ClipCrop cannot open {} in a browser yet.",
        super::file_name(path)
    ))
}
