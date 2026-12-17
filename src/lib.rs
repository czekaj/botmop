//! Shared decision engine for interactive and unattended worktree cleanup.
#![deny(unsafe_op_in_unsafe_fn)]

pub mod activity;
pub mod artifact;
pub mod disk;
pub mod disposable;
pub mod git;
pub mod inventory;
pub mod journal;
pub mod maintenance;
pub mod policy;
pub mod provider;
pub mod removal;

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

pub fn id(value: &[u8]) -> String {
    blake3::hash(value).to_hex()[..16].to_string()
}
