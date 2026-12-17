//! An approved method travels with the job. Only an explicit permanent
//! decision can reach the unlink path.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(
    Clone,
    Copy,
    Debug,
    Default,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Serialize,
    Deserialize,
    clap::ValueEnum,
)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    Trash,
    // Compatibility for journals with explicit permanent grants from 0.1.0.
    #[default]
    Permanent,
}
impl Method {
    pub fn label(self) -> &'static str {
        match self {
            Self::Trash => "macOS Trash",
            Self::Permanent => "Permanent deletion",
        }
    }
    pub fn supported(self) -> Result<Self> {
        ensure!(
            self != Self::Trash || cfg!(target_os = "macos"),
            "macOS Trash is unavailable on this system"
        );
        Ok(self)
    }
}
#[cfg(target_os = "macos")]
pub(crate) fn trash(path: &Path) -> Result<PathBuf> {
    use anyhow::Context;
    use objc2_foundation::{NSFileManager, NSString, NSURL};
    objc2::rc::autoreleasepool(|_| {
        let source = NSURL::fileURLWithPath(&NSString::from_str(
            path.to_str().context("non-UTF-8 staging path")?,
        ));
        let mut destination = None;
        NSFileManager::defaultManager()
            .trashItemAtURL_resultingItemURL_error(&source, Some(&mut destination))
            .map_err(|err| anyhow::anyhow!("macOS could not move this item to Trash ({err})"))?;
        let moved = destination
            .and_then(|url| url.path())
            .context("macOS returned no Trash location. Check Finder before restoring")?;
        Ok(PathBuf::from(moved.to_string()))
    })
}
#[cfg(not(target_os = "macos"))]
pub(crate) fn trash(_: &Path) -> Result<PathBuf> {
    anyhow::bail!("macOS Trash unavailable")
}
