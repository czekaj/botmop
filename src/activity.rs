//! Current-user process evidence. Missing visibility is a veto.
use crate::{disk, git::Owner};
use anyhow::{Result, ensure};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Debug, Default, Clone)]
pub struct Activity {
    paths: BTreeSet<PathBuf>,
    codex: bool,
    claude: bool,
    pub unavailable: bool,
}
impl Activity {
    pub fn observe() -> Self {
        Self::inspect().unwrap_or_else(|_| Self {
            unavailable: true,
            ..Self::default()
        })
    }
    fn inspect() -> Result<Self> {
        let uid = disk::uid().to_string();
        let ps = Command::new("/bin/ps")
            .args(["-U", &uid, "-o", "comm="])
            .output()?;
        ensure!(
            ps.status.success() && !ps.stdout.is_empty() && ps.stderr.is_empty(),
            "cannot read processes"
        );
        let names = String::from_utf8(ps.stdout)?.to_lowercase();
        let out = Command::new(if cfg!(target_os = "macos") {
            "/usr/sbin/lsof"
        } else {
            "/usr/bin/lsof"
        })
        .args(["-nP", "-F0pn", "-u", &uid])
        .output()?;
        ensure!(
            out.status.success() && !out.stdout.is_empty() && out.stderr.is_empty(),
            "incomplete lsof"
        );
        let mut paths = BTreeSet::new();
        for part in out.stdout.split(|b| *b == 0) {
            let part = part.strip_prefix(b"\n").unwrap_or(part);
            if let Some(path) = part.strip_prefix(b"n").filter(|p| p.starts_with(b"/")) {
                paths.insert(PathBuf::from(OsStr::from_bytes(path)));
            }
        }
        ensure!(!paths.is_empty(), "no open files reported");
        Ok(Self {
            paths,
            codex: names.contains("codex"),
            claude: names.contains("claude"),
            unavailable: false,
        })
    }
    pub fn using(&self, path: &Path) -> bool {
        self.paths
            .range(path.to_owned()..)
            .next()
            .is_some_and(|p| p.starts_with(path))
    }
    pub fn reason(&self, path: &Path, owner: Owner) -> Option<&'static str> {
        if self.unavailable {
            return Some("activity_unavailable");
        }
        if self.using(path) {
            return Some("in_use");
        }
        match owner {
            Owner::Codex if self.codex => Some("app_open"),
            Owner::Claude if self.claude => Some("app_open"),
            Owner::Unknown => Some("owner_unknown"),
            _ => None,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn respects_component_boundaries() {
        let a = Activity {
            paths: ["/tmp/w2", "/tmp/a/project/server"]
                .map(PathBuf::from)
                .into(),
            codex: true,
            ..Default::default()
        };
        assert!(!a.using(Path::new("/tmp/w")));
        assert!(a.using(Path::new("/tmp/a/project")));
        assert_eq!(
            a.reason(Path::new("/tmp/w"), Owner::Codex),
            Some("app_open")
        );
    }
}
