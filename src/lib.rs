//! Shared decision engine for interactive and unattended worktree cleanup.
#![deny(unsafe_op_in_unsafe_fn)]

pub mod activity;
pub mod arrival;
pub mod artifact;
pub mod caller;
pub mod carried;
pub mod chats;
pub mod clock;
pub mod copies;
pub mod disk;
pub mod disposable;
pub mod git;
pub mod hooks;
pub mod inventory;
pub mod job;
pub mod journal;
pub mod maintenance;
pub mod policy;
pub mod progress;
pub mod projects;
pub mod provider;
pub mod removal;
pub mod report;
pub mod signals;

pub fn now() -> u64 {
    std::time::UNIX_EPOCH
        .elapsed()
        .unwrap_or_default()
        .as_secs()
}

pub fn safe(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}') {
                '�'
            } else {
                c
            }
        })
        .collect()
}

/// Decimal units, like Finder.
pub fn bytes(n: u64) -> String {
    let mut value = n as f64;
    for unit in ["B", "KB", "MB", "GB", "TB", "PB"] {
        if value < 1000.0 {
            return if value >= 100.0 || unit == "B" {
                format!("{value:.0} {unit}")
            } else if value >= 10.0 {
                format!("{value:.1} {unit}")
            } else {
                format!("{value:.2} {unit}")
            };
        }
        value /= 1000.0;
    }
    format!("{n} B")
}

pub fn id(value: &[u8]) -> String {
    blake3::hash(value).to_hex()[..16].to_string()
}
/// A hash as Git and checksum files write it.
pub(crate) fn hex(hash: &[u8]) -> String {
    hash.iter().map(|b| format!("{b:02x}")).collect()
}
