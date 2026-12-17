//! Read open files from /proc. This needs no other program, and a mount the
//! user can't inspect doesn't hide everything else.
use super::Seen;
use anyhow::{Context, Result, ensure};
use std::{
    ffi::OsString,
    fs,
    io::{self, ErrorKind},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

/// A process can exit during the scan or keep its files private.
fn allow_missing<T>(result: io::Result<T>) -> Result<Option<T>> {
    match result {
        Ok(v) => Ok(Some(v)),
        Err(e)
            if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::PermissionDenied)
                || e.raw_os_error() == Some(libc::ESRCH) =>
        {
            Ok(None)
        }
        Err(e) => Err(e.into()),
    }
}

/// Match the real or effective user, like ps and lsof.
fn owned(status: &[u8], uid: u32) -> bool {
    String::from_utf8_lossy(status)
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .is_some_and(|ids| {
            ids.split_whitespace()
                .take(2)
                .any(|id| id.parse() == Ok(uid))
        })
}

struct Mount {
    device: Vec<u8>,
    /// Folder inside the filesystem.
    root: PathBuf,
    /// Where that folder appears.
    at: PathBuf,
}
fn mounts(info: &[u8]) -> Vec<Mount> {
    info.split(|b| *b == b'\n')
        .filter_map(|line| {
            let mut fields = line.split(|b| *b == b' ').skip(2);
            Some(Mount {
                device: fields.next()?.to_vec(),
                root: unescape(fields.next()?),
                at: unescape(fields.next()?),
            })
        })
        .collect()
}
/// The kernel writes spaces, tabs, newlines and backslashes as `\040`.
fn unescape(field: &[u8]) -> PathBuf {
    let mut out = Vec::with_capacity(field.len());
    let mut rest = field;
    while let Some((&first, tail)) = rest.split_first() {
        if let [
            b'\\',
            a @ b'0'..=b'3',
            b @ b'0'..=b'7',
            c @ b'0'..=b'7',
            after @ ..,
        ] = rest
        {
            out.push((a - b'0') << 6 | (b - b'0') << 3 | (c - b'0'));
            rest = after;
        } else {
            out.push(first);
            rest = tail;
        }
    }
    OsString::from_vec(out).into()
}
/// A program in a container sees a shared worktree under another path, such as
/// /workspace. Find the same folder in our own mounts.
fn outside<'a>(
    path: &Path,
    theirs: &[Mount],
    ours: &'a [Mount],
) -> Option<impl Iterator<Item = PathBuf> + use<'a>> {
    let mount = theirs
        .iter()
        .filter(|m| path.starts_with(&m.at))
        .max_by_key(|m| m.at.components().count())?;
    let inner = mount.root.join(path.strip_prefix(&mount.at).ok()?);
    let device = mount.device.clone();
    Some(
        ours.iter()
            .filter(move |m| m.device == device)
            .filter_map(move |m| Some(m.at.join(inner.strip_prefix(&m.root).ok()?))),
    )
}

pub(super) fn processes(uid: u32) -> Result<Seen> {
    let mut seen = Seen::default();
    let mut complete = false;
    let own_space = fs::read_link("/proc/self/ns/mnt")?;
    let own_mounts = mounts(&fs::read("/proc/self/mountinfo")?);
    for entry in fs::read_dir("/proc").context("cannot read processes")? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u32>().ok())
        else {
            continue;
        };
        let dir = entry.path();
        let Some(status) = allow_missing(fs::read(dir.join("status")))? else {
            continue;
        };
        if !owned(&status, uid) {
            continue;
        }
        let cwd = fs::read_link(dir.join("cwd"));
        let hidden = matches!(&cwd, Err(e) if e.kind() == ErrorKind::PermissionDenied);
        complete |= pid == std::process::id() && cwd.is_ok();

        let exe = allow_missing(fs::read_link(dir.join("exe")))?;
        let args = allow_missing(fs::read(dir.join("cmdline")))?.unwrap_or_default();
        let command = args.split(|b| *b == 0).next().unwrap_or_default();
        let mut name = allow_missing(fs::read(dir.join("comm")))?.unwrap_or_default();
        for path in [
            exe.as_deref(),
            Some(Path::new(std::ffi::OsStr::from_bytes(command))),
        ] {
            name.push(b'\n');
            name.extend(
                path.and_then(Path::file_name)
                    .unwrap_or_default()
                    .as_bytes(),
            );
        }
        seen.name(&String::from_utf8_lossy(&name), hidden);

        let mut paths: Vec<PathBuf> = allow_missing(cwd)?.into_iter().chain(exe).collect();
        if let Some(open) = allow_missing(fs::read_dir(dir.join("fd")))? {
            for file in open {
                if let Some(file) = allow_missing(file)? {
                    paths.extend(allow_missing(fs::read_link(file.path()))?);
                }
            }
        }
        // A program can close a file and keep using it through memory.
        for line in allow_missing(fs::read(dir.join("maps")))?
            .unwrap_or_default()
            .split(|b| *b == b'\n')
        {
            if let Some(start) = line.iter().position(|b| *b == b'/') {
                paths.push(OsString::from_vec(line[start..].to_vec()).into());
            }
        }
        paths.retain(|p| p.is_absolute());
        let space = allow_missing(fs::read_link(dir.join("ns/mnt")))?;
        if space.is_some_and(|s| s != own_space) {
            let info = allow_missing(fs::read(dir.join("mountinfo")))?.unwrap_or_default();
            let theirs = mounts(&info);
            for path in &paths {
                seen.paths
                    .extend(outside(path, &theirs, &own_mounts).into_iter().flatten());
            }
        }
        seen.paths.extend(paths);
    }
    ensure!(complete, "cannot read processes");
    Ok(seen)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn finds_a_container_path_in_our_own_mounts() {
        let ours = mounts(
            b"28 1 259:2 / / rw - ext4 /dev/root rw\n\
              61 28 259:5 / /home rw - ext4 /dev/home rw\n\
              90 28 0:50 / /tmp rw - tmpfs tmpfs rw\n",
        );
        let theirs = mounts(
            b"700 600 0:99 / / rw - overlay overlay rw\n\
              710 700 259:5 /me/my\\040trees/fix /workspace rw - ext4 /dev/home rw\n\
              720 700 0:77 / /workspace/node_modules rw - tmpfs tmpfs rw\n",
        );
        let find = |p: &str| -> Vec<PathBuf> {
            outside(Path::new(p), &theirs, &ours)
                .into_iter()
                .flatten()
                .collect()
        };
        assert_eq!(
            find("/workspace/src/a.js"),
            [PathBuf::from("/home/me/my trees/fix/src/a.js")]
        );
        assert_eq!(find("/workspace"), [PathBuf::from("/home/me/my trees/fix")]);
        // Files on the container's own filesystems aren't ours.
        assert!(find("/usr/bin/node").is_empty());
        assert!(find("/workspace/node_modules/x").is_empty());
    }
    #[test]
    fn matches_the_real_or_effective_user() {
        let status = b"Name:\tcat\nUid:\t1000\t1001\t0\t0\nGid:\t5\t5\t5\t5\n";
        assert!(owned(status, 1000) && owned(status, 1001));
        assert!(!owned(status, 0) && !owned(status, 5) && !owned(b"", 0));
    }
}
