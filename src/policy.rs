//! Time and permission decisions have no I/O. All clocks are Unix seconds.
use serde::{Deserialize, Serialize};
pub const HOUR: u64 = 3600;
pub const DAY: u64 = 24 * HOUR;
pub const OUTPUT_WAIT: u64 = 3 * DAY;
pub const MERGE_WAIT: u64 = DAY;
pub const UNDO: u64 = HOUR;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Watch {
    pub fingerprint: String,
    pub first: u64,
    pub last: u64,
}
impl Watch {
    /// Time without checks still counts, because the key covers every file,
    /// Git and session time. After a long gap someone may have just come back,
    /// so the next check decides.
    pub fn observe(&mut self, key: &str, now: u64, wait: u64) -> bool {
        if self.fingerprint != key || now < self.last {
            self.fingerprint = key.into();
            self.first = now;
        }
        let returned = now.saturating_sub(self.last) > 2 * HOUR;
        self.last = now;
        !returned && now.saturating_sub(self.first) >= wait
    }
    pub fn new(key: String, now: u64) -> Self {
        Self {
            fingerprint: key,
            first: now,
            last: now,
        }
    }
}

pub fn describe(code: &str) -> &'static str {
    match code {
        "ready" => "Can clean now",
        "paused" => "Cleanup is paused",
        "kept" => "Pinned in Botmop",
        "locked" => "Locked in Git",
        "recent" => "Recent changes or new checkout",
        "local_changes" => "Local changes or untracked files",
        "hidden_index" => "Hidden index changes or submodule",
        "unsupported_git_config" => "Custom Git configuration needs review",
        "git_operation" => "Git operation in progress",
        "activity_unavailable" => "Cannot verify open files or processes",
        "in_use" => "Open file or working directory",
        "app_open" => "Agent app or helper still running. Quit it and check again",
        "session_open" => "A recorded session is still open",
        "owner_unknown" => "Conflicting owner evidence",
        "downloads_off" => "Requires --downloads and a new review",
        "tracked_output" => "Contains tracked files",
        "not_ignored" => "Git does not ignore this directory",
        "unverified" => "Output could not be verified",
        "unsafe_entry" => "Link, mount, unusual file or different owner",
        "sensitive_file" => "Local data or credentials inside",
        "later_writes" => "Files changed after the build or install record",
        "staged" => "Staged for recovery",
        "incomplete" => "Incomplete inventory",
        "unknown_cache_file" => "Unrecognized cache contents",
        "extra_files" => "Extra files or directories",
        "missing_install_record" => "No npm installation record",
        "unknown_build" => "Cannot verify the build command",
        "unknown_producer" => "Required build tool not declared",
        "missing_bundle" => "No matching compiled bundle",
        "unexpected_build_entry" => "Unrecognized build contents",
        "unknown_cache_folder" => "Unexpected cache directory",
        "cache_locked" => "Vite may still be using this cache",
        "browser_consumers" => "Browser installation has shared consumers",
        "lock_mismatch" => "Installed packages differ from the lockfile",
        "unknown_package" => "Unexpected package data",
        "no_outputs" => "No supported outputs",
        _ => "A required check did not pass",
    }
}
pub fn code(err: &anyhow::Error) -> String {
    let s = err.to_string();
    if !s.is_empty() && s.bytes().all(|c| c.is_ascii_lowercase() || c == b'_') {
        s
    } else if s.contains("unsafe entry") {
        "unsafe_entry".into()
    } else {
        "unverified".into()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_change_restarts_the_wait_but_sleep_does_not() {
        let mut w = Watch::new("one".into(), 0);
        for i in 1..=72 {
            assert_eq!(w.observe("one", i * HOUR, OUTPUT_WAIT), i == 72)
        }
        assert!(!w.observe("two", 73 * HOUR, OUTPUT_WAIT));
        // Asleep for three days: the first check only notes the return.
        assert!(!w.observe("two", 146 * HOUR, OUTPUT_WAIT));
        assert_eq!(w.first, 73 * HOUR);
        assert!(w.observe("two", 147 * HOUR, OUTPUT_WAIT));
        assert!(!w.observe("three", 148 * HOUR, OUTPUT_WAIT));
        assert_eq!(w.first, 148 * HOUR);
        // A clock that moves backward proves nothing about the past.
        assert!(!w.observe("two", 0, OUTPUT_WAIT));
        assert_eq!(w.first, 0);
    }
}
