//! Short messages about scheduled cleanup for a Discord or Fluxer channel.
//! Anyone with the address can post there, so treat it as a password. It stays
//! in the private state folder, apart from the journal that commands print.
use crate::{
    bytes,
    disk::{self, valid_path},
    journal::{Phase, Receipt, State},
    safe,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// Discord allows 2,000 characters. Leave room for the closing line.
const LIMIT: usize = 1900;

/// No Debug, so the address can't end up in an error message.
#[derive(Serialize, Deserialize)]
pub struct Channel {
    url: String,
    /// Waiting for a connection, such as right after a computer wakes up.
    #[serde(default)]
    unsent: String,
    /// Report a failure that repeats every hour only once.
    #[serde(default)]
    failure: Option<String>,
}
impl Channel {
    pub fn new(url: &str) -> Result<Self> {
        let url = url.trim();
        let (host, path) = url
            .strip_prefix("https://")
            .and_then(|s| s.split_once('/'))
            .unwrap_or_default();
        ensure!(
            url.len() < 1000
                && url
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._~:/%".contains(&b))
                && !host.is_empty()
                && path.split('/').rev().nth(2) == Some("webhooks"),
            "Paste the full webhook address. It starts with https:// and contains /webhooks/"
        );
        Ok(Self {
            url: url.into(),
            unsent: String::new(),
            failure: None,
        })
    }
    pub fn host(&self) -> &str {
        self.url.split('/').nth(2).unwrap_or_default()
    }
    fn file(dir: &Path) -> PathBuf {
        dir.join("webhook.json")
    }
    pub fn load(dir: &Path) -> Result<Option<Self>> {
        let path = Self::file(dir);
        if disk::vacant(&path) {
            return Ok(None);
        }
        let saved = disk::read(&path, 64 * 1024)?;
        // A JSON error can quote what it read.
        serde_json::from_slice(&saved)
            .ok()
            .context("saved webhook is unreadable. Run botmop config reports")
    }
    pub fn save(&self, dir: &Path) -> Result<()> {
        store(dir, Some(self))
    }
    /// Overwrite the address and say whether there was one.
    pub fn remove(dir: &Path) -> Result<bool> {
        let saved = !matches!(Self::load(dir), Ok(None));
        if saved {
            store(dir, None)?;
        }
        Ok(saved)
    }

    /// curl reads the address from standard input, because other programs can
    /// see the arguments of a command.
    pub fn send(&self, text: &str) -> Result<()> {
        let quote = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
        let body = serde_json::json!({
            "content": text,
            "allowed_mentions": {"parse": []},
        });
        let config = format!(
            "url = \"{}\"\nheader = \"Content-Type: application/json\"\ndata-raw = \"{}\"\n",
            quote(&self.url),
            quote(&body.to_string())
        );
        let mut child = Command::new("curl")
            .args(["--disable", "--silent", "--show-error", "--fail"])
            .args(["--proto", "=https", "--max-time", "10"])
            .args(["--output", "/dev/null", "--config", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .context("curl is needed to send reports")?;
        let written = child.stdin.take().unwrap().write_all(config.as_bytes());
        let out = child.wait_with_output()?;
        let error = String::from_utf8_lossy(&out.stderr).replace(&self.url, "the webhook");
        ensure!(out.status.success(), "{}", safe(error.trim()));
        written?;
        Ok(())
    }

    /// Send what happened in one scheduled check. An empty report sends nothing.
    pub fn deliver(&mut self, dir: &Path, changes: &str, failure: Option<String>) -> Result<()> {
        let repeated = self.failure == failure;
        let news = failure.as_deref().filter(|_| !repeated).unwrap_or_default();
        let text = [self.unsent.as_str(), changes, news]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        if text.is_empty() && repeated {
            return Ok(());
        }
        let text = fit(&text);
        let sent = if text.is_empty() {
            Ok(())
        } else {
            self.send(&text)
        };
        self.unsent = if sent.is_ok() { String::new() } else { text };
        self.failure = failure;
        self.save(dir)?;
        sent
    }
}

fn store(dir: &Path, channel: Option<&Channel>) -> Result<()> {
    // Only the owner can read a temporary file, and renaming keeps that.
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(&mut file, &channel)?;
    file.as_file().sync_all()?;
    file.persist(Channel::file(dir))?;
    Ok(())
}

fn fit(text: &str) -> String {
    if text.chars().count() <= LIMIT {
        return text.into();
    }
    let mut out = String::new();
    for line in text.lines() {
        if out.chars().count() + line.chars().count() >= LIMIT {
            break;
        }
        out.push_str(line);
        out.push('\n');
    }
    out + "Run `botmop history` to see the rest."
}

pub type Before = BTreeMap<String, Phase>;
pub fn before(state: &State) -> Before {
    state
        .receipts
        .iter()
        .map(|r| (r.id.clone(), r.phase.clone()))
        .collect()
}

/// Full paths contain the person's account name, so name only the repository,
/// the worktree and the folder inside it.
fn name(r: &Receipt) -> String {
    let last = |p: &Path| {
        p.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    };
    let mut parts = vec![last(&r.tree.repo), last(&r.tree.path)];
    parts.extend(r.output.as_ref().map(|o| o.rel.display().to_string()));
    format!("`{}`", safe(&parts.join(" / ")).replace('`', "'"))
}
fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// Describe every receipt that changed since `before`.
pub fn changes(before: &Before, state: &State) -> String {
    let (mut cleaned, mut trashed, mut retired) = (vec![], vec![], vec![]);
    let (mut staged, mut held) = (vec![], vec![]);
    let (mut freed, mut waiting) = (0, 0);
    for r in &state.receipts {
        if before.get(&r.id) == Some(&r.phase) {
            continue;
        }
        let size = r.output.as_ref().map_or(0, |o| o.bytes);
        let line = format!("- {}", name(r));
        match r.phase {
            Phase::Removed if r.output.is_some() => {
                freed += size;
                cleaned.push(format!("{line} · {}", bytes(size)));
            }
            Phase::Trashed => {
                waiting += size;
                trashed.push(format!("{line} · {}", bytes(size)));
            }
            Phase::Removed => retired.push(line),
            Phase::Staged => staged.push(format!("{line} · `botmop restore {}`", r.id)),
            Phase::Intent | Phase::Held | Phase::Removing => held.push(line),
            Phase::Restored => {}
        }
    }
    let sections = [
        (
            format!(
                "**Botmop cleaned {}** · about {}",
                count(cleaned.len(), "folder", "folders"),
                bytes(freed)
            ),
            cleaned,
        ),
        (
            format!(
                "**Botmop moved {} to Trash** · empty it to free about {}",
                count(trashed.len(), "folder", "folders"),
                bytes(waiting)
            ),
            trashed,
        ),
        (
            format!(
                "**Botmop set aside {}** · undo within an hour",
                count(staged.len(), "merged worktree", "merged worktrees")
            ),
            staged,
        ),
        (
            format!(
                "**Botmop removed {}** · branches kept",
                count(retired.len(), "merged worktree", "merged worktrees")
            ),
            retired,
        ),
        (
            format!(
                "**{} your review** · run `botmop history`",
                count(held.len(), "cleanup needs", "cleanups need")
            ),
            held,
        ),
    ];
    sections
        .into_iter()
        .filter(|(_, lines)| !lines.is_empty())
        .map(|(title, lines)| format!("{title}\n{}", lines.join("\n")))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// Explain a failed check without any folder names above the last one.
pub fn failure(error: &anyhow::Error) -> Option<String> {
    let reason = format!("{error:#}");
    // A person is using Botmop right now. The next check runs in an hour.
    if reason.contains("another Botmop command") {
        return None;
    }
    let reason = safe(&reason)
        .split(' ')
        .map(|word| {
            let start = word.find('/').unwrap_or(word.len());
            let path = Path::new(&word[start..]);
            match path.file_name() {
                Some(last) if path.is_absolute() && valid_path(path) => {
                    format!("{}{}", &word[..start], last.to_string_lossy())
                }
                _ => word.into(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    Some(format!(
        "**Botmop’s scheduled check failed**\n{reason}\nRun `botmop run` to try again."
    ))
}
