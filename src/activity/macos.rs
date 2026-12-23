//! Ask ps and lsof. Any warning or failure means the picture is incomplete.
use super::Seen;
use crate::signals;
use anyhow::{Result, ensure};
use std::{
    collections::BTreeSet, ffi::OsStr, os::unix::ffi::OsStrExt, path::PathBuf, process::Command,
};

/// lsof prints non-ASCII path bytes as escapes unless its locale is UTF-8.
/// launchd jobs start without one, so never inherit it.
fn lsof() -> Command {
    let mut c = Command::new("/usr/sbin/lsof");
    signals::apart(&mut c)
        .env("LC_ALL", "en_US.UTF-8")
        .args(["-nP", "-F0pn"]);
    c
}
/// Keep both readings of a name that contains an escape. A literal backslash
/// looks the same, and an extra path can only protect more worktrees.
fn open_paths(output: &[u8]) -> BTreeSet<PathBuf> {
    let mut paths = BTreeSet::new();
    for part in output.split(|b| *b == 0) {
        let part = part.strip_prefix(b"\n").unwrap_or(part);
        if let Some(path) = part.strip_prefix(b"n").filter(|p| p.starts_with(b"/")) {
            paths.insert(PathBuf::from(OsStr::from_bytes(path)));
            paths.insert(PathBuf::from(OsStr::from_bytes(&unescape(path))));
        }
    }
    paths
}
fn unescape(name: &[u8]) -> Vec<u8> {
    let hex = |b: u8| char::from(b).to_digit(16).map(|n| n as u8);
    let mut out = Vec::with_capacity(name.len());
    let mut rest = name;
    while let Some((&first, tail)) = rest.split_first() {
        if let [b'\\', b'x', a, b, after @ ..] = rest
            && let (Some(a), Some(b)) = (hex(*a), hex(*b))
        {
            out.push(a << 4 | b);
            rest = after;
        } else {
            out.push(first);
            rest = tail;
        }
    }
    out
}

pub(super) fn processes(uid: u32) -> Result<Seen> {
    let uid = uid.to_string();
    let ps = signals::apart(&mut Command::new("/bin/ps"))
        .args(["-U", &uid, "-o", "comm="])
        .output()?;
    ensure!(
        ps.status.success() && !ps.stdout.is_empty() && ps.stderr.is_empty(),
        "cannot read processes"
    );
    let out = lsof().args(["-u", &uid]).output()?;
    ensure!(
        out.status.success() && !out.stdout.is_empty() && out.stderr.is_empty(),
        "incomplete lsof"
    );
    let mut seen = Seen {
        paths: open_paths(&out.stdout),
        ..Seen::default()
    };
    ensure!(!seen.paths.is_empty(), "no open files reported");
    seen.name(&String::from_utf8(ps.stdout)?, false);
    Ok(seen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::activity::Activity;
    use std::path::Path;
    #[test]
    fn escaped_names_still_protect_the_folder() {
        let a = Activity {
            paths: open_paths(b"p42\0\nfcwd\0n/tmp/caf\\xc3\\xa9/fix\0\nf3\0n/tmp/a\\xzz/b\0\n"),
            ..Default::default()
        };
        assert!(a.using(Path::new("/tmp/café")));
        assert!(a.using(Path::new("/tmp/a\\xzz")));
        assert!(!a.using(Path::new("/tmp/caf")));
    }
    #[cfg(target_os = "macos")]
    /// Query one child process so the test needs no view of other programs.
    #[allow(clippy::disallowed_methods)]
    #[test]
    fn finds_a_live_process_in_an_accented_folder() {
        let tmp = crate::disposable::folder().unwrap();
        let dir = tmp.path().canonicalize().unwrap().join("café-工作");
        std::fs::create_dir(&dir).unwrap();
        let mut child = Command::new("/bin/cat")
            .current_dir(&dir)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let pid = child.id().to_string();
        for locale in [None, Some("C")] {
            let mut query = lsof();
            if let Some(locale) = locale {
                query.env("LC_ALL", locale);
            }
            let out = query.args(["-p", &pid]).output().unwrap();
            let a = Activity {
                paths: open_paths(&out.stdout),
                ..Default::default()
            };
            assert!(a.using(&dir), "{locale:?}");
        }
        drop(child.stdin.take());
        child.wait().unwrap();
    }
}
