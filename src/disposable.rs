//! Keep development away from real files. Tests and development builds can
//! change files only on a system that is thrown away afterwards.
use anyhow::{Result, ensure};
use std::{env, path::Path};

/// Containers leave a marker that macOS can't have and Linux protects. A
/// self-hosted runner can be someone's computer, so it doesn't count.
pub fn check() -> Result<()> {
    let container = ["/.dockerenv", "/run/.containerenv"]
        .iter()
        .any(|p| Path::new(p).exists());
    let is = |key, value| env::var(key).is_ok_and(|v| v == value);
    ensure!(
        container || (is("GITHUB_ACTIONS", "true") && is("RUNNER_ENVIRONMENT", "github-hosted")),
        "Botmop can delete folders, so tests and development builds run only in a container. Use scripts/test.sh"
    );
    Ok(())
}

/// The only approved way for a test to get a folder. clippy.toml rejects the
/// others.
#[allow(clippy::disallowed_methods)]
pub fn folder() -> Result<tempfile::TempDir> {
    check()?;
    Ok(tempfile::tempdir()?)
}
