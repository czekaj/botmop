//! Short messages about scheduled cleanup for a Discord or Fluxer channel.
//! Anyone with the address can post there, so treat it as a password. It stays
//! in the private state folder, apart from the journal that commands print.
use crate::{
    bytes,
    disk::{self, valid_path},
    journal::{self, Phase, Receipt, State, Target},
    safe,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::Path,
    process::{Command, Stdio},
};

/// Discord allows 2,000 characters. Leave room for the closing line.
const LIMIT: usize = 1900;
/// As much of a reason as a message has room for. A failure that never fits in one
/// would be news again every hour.
const REASON: usize = 1000;

/// No Debug, so the address can't end up in an error message.
#[derive(Serialize, Deserialize)]
pub struct Channel {
    url: String,
    /// Waiting for a connection, such as right after a computer wakes up.
    #[serde(default)]
    unsent: String,
    /// Report a failure that repeats every hour only once. This is its `mark`.
    #[serde(default)]
    failure: Option<String>,
    /// The cleanups that a report said are back in part. A run can stop right
    /// after it put a worktree back, and then only a later one can say so.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    partly: BTreeSet<String>,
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
            partly: BTreeSet::new(),
        })
    }
    pub fn host(&self) -> &str {
        self.url.split('/').nth(2).unwrap_or_default()
    }
    const FILE: &str = "webhook.json";
    pub fn load(dir: &Path) -> Result<Option<Self>> {
        let path = dir.join(Self::FILE);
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
        journal::store(dir, Self::FILE, &Some(self))
    }
    /// Overwrite the address and say whether there was one.
    pub fn remove(dir: &Path) -> Result<bool> {
        let saved = !matches!(Self::load(dir), Ok(None));
        if saved {
            journal::store(dir, Self::FILE, &None::<Self>)?;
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

    /// The cleanups that a report already said are back in part.
    pub fn told(&self) -> &BTreeSet<String> {
        &self.partly
    }
    /// Send what happened in one scheduled check. An empty report sends nothing.
    /// `partly` has the cleanups that are back in part now, unless the check
    /// couldn't see them. A later report names the ones that didn't fit in this.
    pub fn deliver(
        &mut self,
        dir: &Path,
        changes: &str,
        partly: Option<BTreeSet<String>>,
        failure: Option<String>,
    ) -> Result<()> {
        let short = failure.as_deref().map(brief).unwrap_or_default();
        let failure = failure.as_deref().map(mark);
        let repeated = self.failure == failure;
        let mut partly = partly.unwrap_or_else(|| self.partly.clone());
        let join = |parts: [&str; 2]| {
            let parts = parts.into_iter().filter(|s| !s.is_empty());
            parts.collect::<Vec<_>>().join("\n\n")
        };
        let news = join([&self.unsent, changes]);
        let all = join([&news, if repeated { "" } else { &short }]);
        // An earlier failure that waits here can have the same words as a new one, and
        // other reasons. So the new one is in the text only with room for all of it.
        let room = all.chars().count() <= LIMIT;
        let text = fit(if room { &all } else { &news });
        partly.retain(|id| told(id, &self.partly, &news, &text));
        let cut = news.contains(&short) && !text.contains(&short);
        let left = !room && (cut || !repeated);
        if text.is_empty() && repeated && partly == self.partly {
            return Ok(());
        }
        let sent = if text.is_empty() {
            Ok(())
        } else {
            self.send(&text)
        };
        // A failure that was left out waits for the next report, also when it's over by
        // then. Without a connection, the earlier news keep that place.
        (self.unsent, self.failure) = match sent {
            Ok(()) if left => (short, failure),
            Ok(()) => (String::new(), failure),
            Err(_) => (text, failure.filter(|_| !left)),
        };
        self.partly = partly;
        self.save(dir)?;
        sent
    }
}

/// Whether a report has said that the cleanup is back in part: this `text` does, or
/// an earlier one did. It can be in `all` of the news and still not fit in the text.
fn told(id: &str, earlier: &BTreeSet<String>, all: &str, text: &str) -> bool {
    match back(all, id) {
        true => back(text, id),
        false => earlier.contains(id),
    }
}
/// How the title of the worktrees that are back in part begins.
const BACK: &str = "**Botmop put back ";
/// Whether the text names the cleanup below that title. One that was set aside has
/// the same line below another title, also in a report that wasn't sent yet.
fn back(text: &str, id: &str) -> bool {
    let mut below = false;
    text.lines().any(|line| {
        if line.starts_with("**") {
            below = line.starts_with(BACK);
        }
        below && line.ends_with(&undo(id))
    })
}
/// The command that a report gives for a cleanup.
fn undo(id: &str) -> String {
    format!("`botmop restore {id}`")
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

/// The phase of each receipt, and whether its worktree is back in part. That can
/// change while the phase stays the same.
pub type Before = BTreeMap<String, (Phase, bool)>;
pub fn before(state: &State) -> Before {
    let all = state.receipts.iter();
    all.map(|r| (r.id.clone(), (r.phase.clone(), r.partly_back())))
        .collect()
}

/// The cleanups whose worktree is back in part.
pub fn partly(state: &State) -> BTreeSet<String> {
    let all = state.receipts.iter().filter(|r| r.partly_back());
    all.map(|r| r.id.clone()).collect()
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

/// Describe every receipt that changed since `before`, and each one that is back
/// in part unless a report `told` that already.
pub fn changes(before: &Before, told: &BTreeSet<String>, state: &State) -> String {
    let (mut cleaned, mut trashed, mut retired) = (vec![], vec![], vec![]);
    let (mut staged, mut held) = (vec![], vec![]);
    let (mut freed, mut waiting, mut partly) = (vec![], vec![], vec![]);
    for r in &state.receipts {
        let partly_back = r.partly_back();
        let same = before.get(&r.id) == Some(&(r.phase.clone(), partly_back));
        if same && (!partly_back || told.contains(&r.id)) {
            continue;
        }
        let size = r.output.as_ref().map_or(0, |o| o.bytes);
        let line = format!("- {}", name(r));
        match r.phase {
            Phase::Removed if r.output.is_some() => {
                freed.extend(&r.output);
                cleaned.push(format!("{line} · {}", bytes(size)));
            }
            Phase::Trashed => {
                waiting.extend(&r.output);
                trashed.push(format!("{line} · {}", bytes(size)));
            }
            Phase::Removed => retired.push(line),
            Phase::Staged => {
                let unsure = crate::maintenance::unconfirmed(&r.unsure).map(|s| safe(&s));
                let unsure = unsure.map_or(String::new(), |s| format!(" · {s}"));
                staged.push(format!("{line}{unsure} · {}", undo(&r.id)));
            }
            _ if partly_back => {
                partly.push(format!("{line} · {}", undo(&r.id)));
            }
            Phase::Intent | Phase::Held | Phase::Removing => held.push(line),
            Phase::Restored => {}
        }
    }
    let sections = [
        (
            format!(
                "**Botmop cleaned {}** · about {}",
                count(cleaned.len(), "folder", "folders"),
                bytes(Target::together(freed))
            ),
            cleaned,
        ),
        (
            format!(
                "**Botmop moved {} to Trash** · empty it to free about {}",
                count(trashed.len(), "folder", "folders"),
                bytes(Target::together(waiting))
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
                "{BACK}{} without all of its files** · see `botmop status`",
                count(partly.len(), "worktree", "worktrees")
            ),
            partly,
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

/// A person is using Botmop right now. The next check runs in an hour.
pub fn busy(error: &anyhow::Error) -> bool {
    format!("{error:#}").contains("another Botmop command")
}
/// Explain a failed check without any folder names above the last one.
pub fn failure(error: &anyhow::Error) -> String {
    let reason = private(&format!("{error:#}"));
    format!("**Botmop’s scheduled check failed**\n{reason}\nRun `botmop run` to try again.")
}
/// Explain what keeps automatic cleanup from checking some worktrees.
pub fn problem(text: &str) -> String {
    let text = private(text);
    format!(
        "**Automatic cleanup needs a look**\n{text}.\nRun `botmop` to see which worktrees wait."
    )
}
/// The text without any folder names above the last one of each path.
fn private(text: &str) -> String {
    safe(text)
        .split(' ')
        .map(|word| {
            let start = word.find('/').unwrap_or(word.len());
            let path = Path::new(&word[start..]);
            match path.file_name() {
                Some(last) if path.is_absolute() && valid_path(path) => {
                    format!("{}{}", &word[..start], lasting(&last.to_string_lossy()))
                }
                _ => word.into(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}
/// The name of a file without the random part that Botmop's temporary ones have. With
/// it, the same failure to write one would be news again every hour.
fn lasting(name: &str) -> String {
    let random = |s: &str| s.bytes().all(|b| b.is_ascii_alphanumeric());
    // An error can have a quote or a colon right after the name.
    let over = |s: &str| s.bytes().all(|b| b.is_ascii_punctuation());
    match name.split_at_checked(".tmp123456".len()) {
        Some((start, rest)) if start.strip_prefix(".tmp").is_some_and(random) && over(rest) => {
            format!(".tmp{rest}")
        }
        _ => name.into(),
    }
}
/// What a message says about a failure: the first of its reasons, when there are
/// more than fit.
fn brief(failure: &str) -> String {
    let line = |line: &str| {
        let Some((end, _)) = line.char_indices().nth(REASON) else {
            return line.to_owned();
        };
        let whole = line[..end].rfind(' ').unwrap_or(end);
        format!("{} …", &line[..whole])
    };
    failure.lines().map(line).collect::<Vec<_>>().join("\n")
}
/// Tells one failure from another, also by the reasons that a message leaves out.
fn mark(failure: &str) -> String {
    match brief(failure) == failure {
        true => failure.into(),
        false => blake3::hash(failure.as_bytes()).to_hex().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worktree_that_a_long_report_leaves_out_is_for_the_next_one() {
        let ids: Vec<_> = (1..=60).map(|n| format!("R{n:06}")).collect();
        let lines = ids.iter().map(|id| format!("- `app` · {}\n", undo(id)));
        let all = format!("{BACK}60 worktrees**\n{}", lines.collect::<String>());
        let text = fit(&all);
        let earlier = BTreeSet::from(["R000060".to_string(), "R000070".into()]);
        let told = |id: &str| told(id, &earlier, &all, &text);
        assert!(told("R000001") && !told("R000059"));
        // It was left out again, so it isn't news that anyone saw.
        assert!(!told("R000060"));
        assert!(told("R000070") && !told("R000080"));
    }
    /// The reasons of many projects are longer than a message.
    #[test]
    fn a_failure_with_many_reasons_fits_in_a_message() {
        let one = |n| format!("Botmop can't check project-{n}. GitHub didn't answer");
        let reasons = |n| (1..=n).map(one).collect::<Vec<_>>().join(". ");
        let few = problem(&reasons(2));
        assert!(few.contains("check project-2. GitHub didn't answer.\n"));
        let many = reasons(60);
        for whole in [problem(&many), failure(&anyhow::anyhow!("{many}"))] {
            let text = brief(&whole);
            assert_eq!(fit(&text), text);
            assert!(text.contains("**\nBotmop can't check project-1. GitHub"));
            assert!(text.contains(" …\nRun `botmop"));
            // Another reason at the end is news, and fits in the saved file.
            let other = whole.replace("project-60", "project-61");
            assert_eq!(brief(&other), text);
            assert!(mark(&other) != mark(&whole) && mark(&whole).len() < 100);
        }
        assert_eq!((brief(&few), mark(&few)), (few.clone(), few));
    }
    /// Botmop writes a file under a random name first. When it can't, the error has
    /// that name, which is another one in each check.
    #[test]
    fn a_file_that_cannot_be_saved_is_the_same_failure_in_each_check() {
        let fail = || {
            // This makes no file, and one that is open for reading takes no text.
            let open = |_: &Path| std::fs::File::open("/dev/null");
            let file = tempfile::Builder::new().make_in("/gone/botmop", open);
            let error = file.unwrap().write_all(b"x").unwrap_err();
            (error.to_string(), failure(&error.into()))
        };
        let ((one, first), (two, second)) = (fail(), fail());
        assert!(one != two && first == second, "{one} {two} {first}");
        assert!(first.contains(" at path \".tmp\"\nRun"), "{first}");
        let others = [
            ".tmp-folder",
            ".tmpé12345",
            ".tmpbuildcache.json",
            ".tmpAb12Cd.json",
        ];
        for name in ["app", ".tmp"].into_iter().chain(others) {
            assert_eq!(lasting(name), name);
        }
    }
    /// A worktree that was set aside has the same line in a report as one that is
    /// back in part.
    #[test]
    fn a_waiting_report_of_a_worktree_set_aside_does_not_say_that_it_is_back() {
        let line = format!("- `app / fix` · {}", undo("R000001"));
        let waiting = format!("**Botmop set aside 1 merged worktree** · undo\n{line}");
        let back = format!("{BACK}1 worktree**\n{line}");
        let all = format!("{waiting}\n\n{back}");
        let told = |earlier: &[&str], text: &str| {
            let earlier = earlier.iter().map(|id| id.to_string()).collect();
            told("R000001", &earlier, &all, text)
        };
        assert!(told(&[], &all));
        for earlier in [&[][..], &["R000001"]] {
            assert!(!told(earlier, &waiting));
            assert!(!told(
                earlier,
                &format!("{waiting}\n\n{BACK}1 worktree**\n")
            ));
        }
        // Another title follows it as well.
        let text = format!("{BACK}1 worktree**\n- `app` · x\n\n{waiting}");
        assert!(!told(&[], &text));
    }
}
