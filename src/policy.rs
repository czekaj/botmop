//! Time and permission decisions have no I/O. All clocks are Unix seconds.
use serde::{Deserialize, Serialize};
pub const HOUR: u64 = 3600;
pub const DAY: u64 = 24 * HOUR;
pub const OUTPUT_WAIT: u64 = 3 * DAY;
pub const MERGE_WAIT: u64 = DAY;
/// How long work has to stay in a branch on this computer. Until then a
/// person may still undo the merge.
pub const LOCAL_WAIT: u64 = 3 * DAY;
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
    explain(code).unwrap_or("A required check did not pass")
}
/// Say in words why something stopped. Some errors are only a code.
pub fn reason(err: &anyhow::Error) -> String {
    let text = err.to_string();
    let code = if text.contains("unsafe entry") {
        "unsafe_entry"
    } else {
        &text
    };
    explain(code).map_or(text.clone(), String::from)
}
/// Names as in a sentence.
pub fn list(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [all @ .., last] => format!("{} and {last}", all.join(", ")),
    }
}
fn explain(code: &str) -> Option<&'static str> {
    Some(match code {
        "ready" => "Can clean now",
        "paused" => "Cleanup is paused",
        "kept" => "Pinned in Botmop",
        "locked" => "Locked in Git",
        "recent" => "Recent changes, a recent chat or a new checkout",
        "local_changes" => "Local changes or untracked files",
        "hidden_index" => "Hidden index changes or submodule",
        "unsupported_git_config" => "Custom Git configuration needs review",
        "git_operation" => "Git operation in progress",
        "codex_app" => "The Codex app still manages this worktree",
        "git_notes" => "Git left notes from a merge or rebase that may not be finished",
        "activity_unavailable" => "Cannot verify open files or processes",
        "in_use" => "Open file or working directory",
        "app_open" => "Agent app or helper still running. Quit it and check again",
        "session_open" => "A recorded session is still open",
        "chat_open" => "A Claude Code or Codex chat is open here",
        "main_chat" => {
            "A chat is open in the project's main folder, and nothing shows whether it uses this worktree"
        }
        "claude_chats" => "Botmop can't read Claude Code's chats",
        "codex_chats" => "Botmop can't read Codex's chats",
        "next_check" => "Botmop didn't run for a while. The next check decides",
        "not_listed" => "It just became ready. The next check decides",
        "not_reached" => "Botmop ended before its turn. The next check decides",
        "changed_since" => "It changed or is in use again",
        "put_back" => "It was just put back. The next check decides",
        "brought_back" => "Someone brought it back",
        "github_failed" => "GitHub didn't say whether its pull request was merged",
        "disk_full" => "The disk is too full to copy local files first",
        "not_merged" => "Its commits aren't merged",
        "just_merged" => "Merged less than three days ago",
        "pull_request_open" => "Its pull request is still open",
        "no_main_branch" => "No main branch found",
        "owner_unknown" => "Conflicting owner evidence",
        "downloads_off" => "An install. Choose it on the cleanup screen or add --downloads",
        "shared_space" => "Shares its disk space with copies in other folders",
        "tracked_output" => "Contains tracked files",
        "not_ignored" => "Git does not ignore this directory",
        "unverified" => "Output could not be verified",
        "unsafe_entry" => "Link, mount, unusual file or different owner",
        "sensitive_file" => "Local data or credentials inside",
        "later_writes" => "Files changed after the build or install ended",
        "staged" => "Staged for recovery",
        "partly_back" => "Back without all of its files",
        "incomplete" => "Incomplete inventory",
        "nested_repository" => "Holds another Git repository",
        "unknown_cache_file" => "Unrecognized cache contents",
        "extra_files" => "Extra files or directories",
        "electron_download" => {
            "Electron's download isn't in its cache, so Botmop can't check the program in the install"
        }
        "unverified_packages" => "Has packages that Botmop can't verify",
        "missing_install_record" => "No npm or pnpm install record",
        "unknown_build" => "Cannot verify the build command",
        "unknown_producer" => "Required build tool not declared",
        "missing_bundle" => "No matching compiled bundle",
        "unexpected_build_entry" => "Holds files Botmop doesn't recognize",
        "unknown_cache_folder" => "Unexpected cache directory",
        "cache_locked" => "Vite may still be using this cache",
        "browser_consumers" => "Browser installation has shared consumers",
        "lock_mismatch" => "Installed packages differ from the lockfile",
        "unknown_package" => "Unexpected package data",
        "pnpm_patch" => {
            "Has a pnpm patch that isn't saved. Save it with pnpm patch-commit. Then you can delete its folder in node_modules/.pnpm_patches"
        }
        "unconfirmed_packages" => "Has packages that Botmop can't confirm with pnpm's store",
        "changed_package" => "Has a package file that was added or changed after the install",
        "store_changed" => "Botmop can't confirm every file. Choose it again to clean it",
        "no_outputs" => "None of the folders Botmop cleans is here",
        "unsupported_kind" => "Its generated folders are of a kind Botmop doesn't clean",
        "filtered_out" => "Its folders are left out by --kind or --path",
        "expired" => "Approval expired after 24 hours",
        "empty" => "No files inside",
        "submodule" => "Contains a Git submodule",
        "unexpected_path" => "Unsupported folder",
        "different_volume" => "On a different disk than the worktree",
        "external_package" => "Its package.json is outside this worktree",
        "no_build_script" => "No build script in package.json",
        "invalid_build_record" => "Cannot read the file list from the build",
        "cache_signature" => "Cache marker missing or unrecognized",
        "cache_metadata" => "Cannot read the cache details",
        "invalid_cache_index" => "Cannot read the Vite cache index",
        "missing_cache_index" => "No Vite cache index",
        "old_install_record" => "The install record is empty or from a version Botmop can't read",
        "shared_store" => "Its packages are in a pnpm store elsewhere that Botmop can't check",
        "installed_version" => "An installed package differs from the install record",
        "no_swift_package" => "No Package.swift that Git tracks beside it",
        "no_swift_record" => "Cannot read SwiftPM's record of what it fetched",
        "changed_checkout" => "A dependency was changed after SwiftPM fetched it",
        "missing_browser_index" => "No Playwright browser list",
        "unknown_browser" => "Not a browser this Playwright version uses",
        "incomplete_browser" => "Browser download did not finish",
        "head_changed" => "The checked-out commit changed",
        "owner_or_branch" => "Agent worktree, or no branch checked out",
        "other_owner" => "Not recognized as a Codex or Claude Code worktree",
        "target_branch" => "On the branch that others merge into",
        "no_local_target" => "The target branch isn't on this computer",
        "target_moved" => "The target branch changed during the check",
        "not_in_target" => "Its last commit isn't in the target branch on this computer",
        "no_branch_log" => "Git has no log of when this branch changed",
        "unclear_branch_log" => "Git's log doesn't show when the target branch got this work",
        "reverted" => "The target branch reverted this work",
        "no_own_work" => "No commits were made here yet",
        "session_ran" => "A session just ran here, so the quiet period starts again",
        "copy_changed" => "A file copied from the main checkout no longer matches it",
        "copy_incomplete" => "A file changed while Botmop copied it",
        "incomplete_rule" => {
            "An earlier Botmop saved only part of this rule. Disable it and add it again"
        }
        "no_branch" => "No branch checked out",
        "non_regular_tracked_file" => "Git tracks a submodule or an unusual file here",
        "tracked_content_changed" => "Tracked files changed",
        "generated_files_changed" => "Build or package files changed",
        "missing_files" => "Tracked files are missing",
        "large_file" => "Git tracks a file over 128 MB, which Botmop doesn't check",
        "checking" => "Not checked yet",
        "stopped" => "The scan was stopped",
        _ => return None,
    })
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
    /// People see these codes, so each one needs words. Screens and commands
    /// don't create any, and their text would only look like codes.
    #[test]
    fn every_reason_code_has_an_explanation() {
        let screens = [
            "commands",
            "commands.rs",
            "console.rs",
            "main.rs",
            "report.rs",
            "sample.rs",
            "setup.rs",
            "ui",
            "ui.rs",
        ];
        let others = [
            "node_modules",
            "snake_case",
            "id_rsa",
            "default_days",
            // A folder of Codex.
            "archived_sessions",
            // The setting for where Electron keeps its downloads.
            "electron_config_cache",
            // Tables in the index of pnpm's store.
            "package_index",
            "package_index_alias",
            // Fields in GitHub's answers.
            "full_name",
            "merged_at",
            "merge_commit_sha",
        ];
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut found = 0;
        for file in walkdir::WalkDir::new(&root) {
            let file = file.unwrap().into_path();
            let name = file.strip_prefix(&root).unwrap();
            if !file.is_file() || screens.iter().any(|s| name.starts_with(s)) {
                continue;
            }
            let text = std::fs::read_to_string(&file).unwrap();
            let parts: Vec<_> = text.split('"').collect();
            for part in parts.windows(3) {
                let (before, code, after) = (part[0], part[1], part[2]);
                let letters = |c: char| c.is_ascii_lowercase() || c == '_';
                if code.is_empty() || !code.chars().all(letters) || others.contains(&code) {
                    continue;
                }
                let before = before.trim_end();
                let last = before.rsplit(';').next().unwrap();
                let error = before.ends_with("bail!(")
                    || before.ends_with("context(")
                    || (last.contains("ensure!(") && before.ends_with(','));
                let error = error && after.trim_start().starts_with(')');
                let word = code.trim_matches('_').contains('_');
                if word || error {
                    found += 1;
                    assert!(explain(code).is_some(), "{code} in {}", name.display());
                }
            }
        }
        assert!(found > 50, "{found}");
    }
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
