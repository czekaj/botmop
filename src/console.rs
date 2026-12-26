pub use botmop::bytes;
use botmop::{
    git::{Held, History, Tree},
    inventory::{OFFERED, Output, Report, Row},
    journal::Target,
    policy::{self, DAY},
    safe,
};
use std::path::Path;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

pub fn date(n: u64) -> String {
    time::OffsetDateTime::from_unix_timestamp(n as i64)
        .map(|d| format!("{} {:02}:{:02} UTC", d.date(), d.hour(), d.minute()))
        .unwrap_or_default()
}
pub fn days(n: u64) -> String {
    format!("{n} {}", if n == 1 { "day" } else { "days" })
}
/// How much a copy holds. It never names the files, which can be secrets.
pub fn local_files(kept: &botmop::copies::Saved) -> String {
    let (files, folders) = (kept.files(), kept.folders());
    if files == 0 {
        let noun = if folders == 1 { "folder" } else { "folders" };
        return format!("{folders} empty {noun}");
    }
    let noun = if files == 1 { "file" } else { "files" };
    format!("{files} local {noun}  ·  {}", bytes(kept.bytes()))
}
pub fn human_path(p: &Path) -> String {
    if let Some(home) = std::env::home_dir()
        && let Ok(sub) = p.strip_prefix(home)
    {
        return safe(&format!("~/{}", sub.display()));
    }
    safe(&p.display().to_string())
}
pub fn rule(rule: &botmop::journal::Rule) {
    use botmop::journal::Action;
    println!(
        "{}  {}  ·  {}",
        rule.id,
        human_path(&rule.repo),
        human_path(&rule.root)
    );
    if rule.incomplete() {
        println!("  {}", policy::describe("incomplete_rule"));
        return;
    }
    match &rule.action {
        Action::Outputs {
            paths,
            days,
            method,
            ..
        } => {
            let paths = paths.iter().map(|p| human_path(p)).collect::<Vec<_>>();
            println!(
                "  {}  ·  {days} quiet days  ·  {}",
                method.label(),
                paths.join(", ")
            );
        }
        Action::Merged {
            prefix,
            base,
            existing,
            generated,
            agents,
            local,
            ignored,
            ..
        } => println!(
            "  Retire merged {}worktrees  ·  {} → {}{}  ·  {}  ·  {}{}",
            if agents.is_some() { "agent " } else { "" },
            match agents.as_ref().map_or(prefix, |a| &a.prefix).as_str() {
                "" if agents.is_some() => "every branch".into(),
                prefix => format!("{}*", safe(prefix)),
            },
            safe(base),
            if *local { " on this computer" } else { "" },
            if *existing {
                "Includes past merges"
            } else {
                "Future merges only"
            },
            if *ignored {
                "Includes build and package folders, and copies other ignored files first"
            } else if *generated {
                "Includes build and package folders"
            } else {
                "Any ignored file blocks removal"
            },
            agents
                .as_ref()
                .map_or(String::new(), |a| format!("  ·  {} quiet days", a.days))
        ),
    }
}
pub(super) fn fit(s: &str, n: usize) -> String {
    if s.width() <= n {
        return format!("{s}{}", " ".repeat(n - s.width()));
    }
    let mut left = n.saturating_sub(1);
    let mut out = String::new();
    for c in s.chars() {
        let width = c.width().unwrap_or(0);
        if width > left {
            break;
        }
        out.push(c);
        left -= width;
    }
    if n > 0 {
        out.push('…')
    }
    out
}
/// Keep the end of a long branch or path visible. Generated worktree names
/// often differ only in their last few characters.
pub(super) fn fit_path(s: &str, width: usize) -> String {
    if s.width() > width
        && let Some((at, _)) = s.char_indices().rev().nth(width / 3)
    {
        let tail = &s[at..];
        if tail.width() < width {
            return fit(&s[..at], width - tail.width()) + tail;
        }
    }
    fit(s, width)
}
pub(super) fn label(r: &Row) -> String {
    name(&r.tree)
}
/// The project and the branch.
pub(super) fn name(t: &Tree) -> String {
    let branch = t.branch.as_deref().unwrap_or(&t.head[..8]);
    safe(&format!("{} / {branch}", project(&t.repo)))
}
pub(super) fn project(repo: &Path) -> String {
    safe(&repo.file_name().unwrap_or_default().to_string_lossy())
}
pub(super) fn app_name(owner: botmop::git::Owner) -> &'static str {
    use botmop::git::Owner;
    match owner {
        Owner::Codex => "Codex",
        Owner::Claude => "Claude Code",
        _ => "Agent",
    }
}
pub(super) fn idle_label(latest: u64, now: u64, days: u64) -> String {
    if latest == 0 || latest > now {
        return "Unknown activity".into();
    }
    let idle = now.saturating_sub(latest) / DAY;
    format!("{idle} of {days} days idle")
}
/// Less than this isn't worth leading with in a worktree that holds twenty
/// times as much.
pub(super) const LITTLE: u64 = 1_000_000;
/// The folders Botmop cleans, said where a worktree has none of them.
pub(super) const NONE: &str = "Botmop cleans Vite and VitePress builds, Swift package builds, \
    Vite and Vitest caches, npm and pnpm packages and Playwright browsers. This worktree has \
    none.";
/// Said instead where a worktree has some that this run was told to skip.
pub(super) const FILTERED: &str = "The folders Botmop cleans here are left out by --kind or \
    --path.";
/// Why a worktree lists no folder.
pub(super) fn none(row: &Row) -> &'static str {
    if row.filtered > 0 { FILTERED } else { NONE }
}
/// What the rest of a worktree is.
pub(super) const OTHER: &str = "The project’s own files, and folders of a kind Botmop doesn’t \
    clean. A cleanup leaves them in place.";
/// What a cleanup frees here now, when that is what the worktree should lead
/// with. One whose space is almost all protected leads with what protects it.
pub(super) fn cleanable(row: &Row) -> Option<u64> {
    let ready = row.bytes("ready");
    let little = ready < LITTLE && ready.saturating_mul(20) < row.usage.estimate();
    (ready > 0 && (!little || held(row).is_none())).then_some(ready)
}
/// The largest folder that a cleanup leaves in place.
pub(super) fn held(row: &Row) -> Option<&Output> {
    let kept = row.outputs.iter().filter(|o| o.reason != "ready");
    kept.max_by_key(|o| o.usage.estimate())
}
/// What holds a worktree back, as a reason code. An open chat or program says
/// more than the recent changes that come with it.
pub(super) fn blocker(row: &Row) -> &str {
    let folder = held(row).map(|o| o.reason.as_str());
    let used = |code: &&String| ["in_use", "chat_open", "session_open"].contains(&code.as_str());
    let first = row.reasons.first().filter(|code| *code == "recent");
    first
        .and_then(|_| row.reasons.iter().find(used))
        .or(row.reasons.first())
        .map(String::as_str)
        .or(folder)
        .unwrap_or(match (row.outputs.is_empty(), row.filtered) {
            // A folder Git ignores is one a tool generated, and Botmop
            // doesn't clean its kind.
            (true, 0) if row.other_folders.iter().any(|f| f.ignored) => "unsupported_kind",
            // Only the project's own files, as after a cleanup.
            (true, 0) => "no_outputs",
            // It has folders Botmop cleans, and this run was told to skip them.
            (true, _) => "filtered_out",
            (false, _) => "shared_space",
        })
}
pub(super) fn verdict(row: &Row, report: &Report) -> String {
    match cleanable(row) {
        Some(ready) => format!("Can clean now · {}", bytes(ready)),
        None => brief(blocker(row), row, report),
    }
}
/// How many commits, in words.
pub(super) fn commits(n: usize) -> String {
    format!("{n} commit{}", if n == 1 { "" } else { "s" })
}
/// What a worktree holds that its main branch lacks, in a sentence or two.
pub(super) fn unmerged(h: &History) -> String {
    let verb = if h.ahead == 1 { "isn't" } else { "aren't" };
    let mut text = format!("{} here {verb} in {}.", commits(h.ahead), safe(&h.base));
    if let Some(place) = h.elsewhere() {
        text = format!("{text} {place}");
    }
    text
}
/// Where else a worktree's unmerged commits are, in a few words.
fn place(h: &History) -> String {
    match &h.held {
        // A remote's branch is known only as it was at the last fetch.
        Some(Held::Remote(name)) => format!(", also on {name} as of last fetch"),
        // A remote holds the older ones.
        Some(Held::Here(only)) if *only < h.ahead => format!(", {only} only on this computer"),
        Some(Held::Here(_)) => ", only on this computer".into(),
        None => String::new(),
    }
}
/// What a worktree holds that its main branch lacks, short enough for one
/// line of a panel.
pub(super) fn unmerged_brief(h: &History) -> String {
    format!("{} not in {}{}", commits(h.ahead), safe(&h.base), place(h))
}
/// A worktree and its unmerged commits, for a list under a heading that
/// already says what the commits lack.
pub(super) fn unmerged_entry(row: &Row, h: &History) -> String {
    format!("{}  ·  {}", label(row), unmerged_short(h))
}
/// The same without the worktree's name, for where that is already shown.
pub(super) fn unmerged_short(h: &History) -> String {
    format!("{}{}", commits(h.ahead), place(h))
}
/// A reason in a few words, short enough for a column.
pub(super) fn brief(code: &str, row: &Row, report: &Report) -> String {
    match code {
        "recent" => return idle_label(row.usage.latest, report.scanned_at, report.days),
        "local_changes" => "Local changes",
        "app_open" => return format!("{} open", app_name(row.tree.owner)),
        "activity_unavailable" => "Activity unknown",
        "in_use" => "In use",
        "session_open" => "Open session",
        "chat_open" => "Open chat",
        OFFERED => "Install, unselected",
        "empty" => "Nothing to clean",
        "no_outputs" => "Nothing to clean",
        "unsupported_kind" => "Nothing supported",
        "filtered_out" => "Filtered out",
        "unverified" => "Unverified files",
        "unsupported_git_config" => "Custom Git settings",
        "shared_space" => "Shared with copies",
        "later_writes" => "Changed after build",
        "unexpected_build_entry" => "Unrecognized files",
        "unknown_producer" => "Tool not declared",
        "unknown_build" => "Unknown build",
        "missing_bundle" => "No compiled bundle",
        "lock_mismatch" => "Lockfile mismatch",
        "sensitive_file" => "Local data inside",
        "unsafe_entry" => "Links or odd files",
        "changed_package" => "Package changed",
        "unconfirmed_packages" => "Unverified files",
        "not_ignored" => "Not ignored by Git",
        "tracked_output" => "Holds tracked files",
        "no_swift_package" => "No Package.swift",
        "no_swift_record" => "No SwiftPM record",
        "changed_checkout" => "Dependency changed",
        "codex_app" => "Codex app worktree",
        "git_notes" => "Git merge notes",
        _ => policy::describe(code),
    }
    .into()
}
pub(super) fn lines(r: &Row, now: u64) -> Vec<String> {
    let mut out = vec![
        label(r),
        human_path(&r.tree.path),
        String::new(),
        format!("{}  {}  {}", r.id, r.tree.owner.label(), &r.tree.head[..12]),
        format!(
            "{} estimated  ·  {} allocated  ·  {} files",
            bytes(r.usage.estimate()),
            bytes(r.usage.allocated),
            r.usage.files
        ),
        format!(
            "Last change {}  ·  {}d ago",
            date(r.usage.latest),
            now.saturating_sub(r.usage.latest) / DAY
        ),
        String::new(),
    ];
    for code in &r.reasons {
        out.push(policy::describe(code).into())
    }
    if r.outputs.is_empty() {
        out.push(none(r).into())
    }
    for o in &r.outputs {
        let size = o.usage.estimate();
        out.push(format!(
            "{:>10}  {}",
            bytes(size),
            safe(&o.path.display().to_string())
        ));
        let why = match &o.review {
            Some(choice) => format!("Review · {}", choice.review.as_deref().unwrap_or_default()),
            None if size == 0 && o.reason == "ready" => policy::describe("shared_space").into(),
            None => match o.target.as_ref().and_then(|t| t.note) {
                Some(note) => format!("{} · {note}", r.why(o)),
                None => r.why(o).to_owned(),
            },
        };
        out.push(format!("            {} · {why}", o.kind.label()));
    }
    // The total stands without a folder to name, as when one file at the
    // top holds the space.
    if r.other_bytes > 0 {
        out.push(format!("{:>10}  Other files", bytes(r.other_bytes)));
        out.push(format!("            {OTHER}"));
        for f in &r.other_folders {
            let path = safe(&f.path.display().to_string());
            out.push(format!("{:>10}  {path}", bytes(f.bytes)));
        }
    }
    out
}
/// What to call a worktree's own commits. It doesn't say where else they
/// are: the line under the heading does.
pub(super) fn commits_title(row: &Row) -> &'static str {
    if row.tree.branch.is_some() {
        "Commits on this branch"
    } else {
        "Commits here"
    }
}
pub(super) fn commit_lines(row: &Row, history: &History) -> Vec<String> {
    let mut out = vec![format!("{}  ·  {}", commits_title(row), history.ahead)];
    out.extend(history.standing());
    out.extend(history.elsewhere());
    for commit in &history.commits {
        out.push(format!("{}  {}", commit.id, commit.subject));
    }
    if history.ahead > history.commits.len() {
        out.push(format!(
            "and {} older",
            history.ahead - history.commits.len()
        ));
    }
    if history.behind > 0 {
        let plural = if history.behind == 1 { "" } else { "s" };
        out.push(format!(
            "{} has {} newer commit{plural}.",
            safe(&history.base),
            history.behind
        ));
    }
    out
}
pub fn detail(row: &Row, now: u64) {
    let mut out = lines(row, now);
    if let Some(history) = &row.history {
        out.extend(commit_lines(row, history));
    }
    println!("{}", out.join("\n"));
}
/// The totals that head the plain report. Few scans find anything that waits
/// for an app, so that total is named only when one does.
pub(super) fn summary(r: &Report) -> String {
    let mut out = format!("Can clean now  {}", bytes(r.ready_bytes));
    if r.waiting_bytes > 0 {
        out += &format!("    After apps quit  {}", bytes(r.waiting_bytes));
    }
    if r.offered_bytes > 0 {
        out += &format!("    Installs  {}", bytes(r.offered_bytes));
    }
    format!("{out}    {} worktrees", r.rows.len())
}
pub fn report(r: &Report, plan: bool, width: usize, color: bool) {
    let header = summary(r);
    if color {
        println!("\x1b[1m{header}\x1b[0m")
    } else {
        println!("{header}")
    }
    println!(
        "{} in all worktrees  ·  {} idle {} before cleanup",
        bytes(r.estimated_bytes),
        r.days,
        if r.days == 1 { "day" } else { "days" }
    );
    if r.unknown_bytes > 0 {
        println!(
            "{} of the estimate may share disk space with other copies, so the savings can be lower.",
            bytes(r.unknown_bytes)
        );
    }
    if r.rows.is_empty() {
        println!(
            "\nNo linked worktrees found. Try botmop scan --repo DIR, or add the folder that holds your projects with botmop config folders DIR"
        );
    } else if !plan {
        println!();
        for row in &r.rows {
            let mut status = verdict(row, r);
            if let Some(h) = row.history.as_ref().filter(|h| h.unmerged()) {
                status = format!("{status}  ·  {}", unmerged_brief(h));
            }
            if width < 70 {
                println!(
                    "{}  {:>10}  {}\n  {status}",
                    &row.id[..9],
                    bytes(row.usage.estimate()),
                    label(row),
                );
            } else {
                println!(
                    "{}  {:>10}  {}  {status}",
                    &row.id[..9],
                    bytes(row.usage.estimate()),
                    fit_path(&label(row), width.saturating_sub(50).min(44)),
                );
            }
        }
        println!("\nInspect with botmop explain <ID>  ·  Open botmop to choose what to clean");
    } else {
        for (code, label) in [("ready", "Can clean now"), ("app_open", "After apps quit")] {
            let items = r.targets(code);
            if !items.is_empty() {
                println!("\n{label}");
                print_targets(&items)
            }
        }
        let folders: Vec<Target> = r
            .rows
            .iter()
            .flat_map(|row| &row.outputs)
            .filter_map(|o| o.target.clone())
            .collect();
        print_unmerged(&r.unmerged(&folders));
        let mut counts = std::collections::BTreeMap::new();
        for row in &r.rows {
            for o in &row.outputs {
                if o.target.is_none() {
                    *counts.entry(&o.reason).or_insert(0) += 1
                }
            }
        }
        if !counts.is_empty() {
            println!("\nNot cleaned");
        }
        for (reason, n) in counts {
            println!("{n:>5}  {}", policy::describe(reason))
        }
    }
    for warning in &r.warnings {
        eprintln!("Skipped check · {}", safe(warning));
    }
    for note in &r.notes {
        eprintln!("{note}");
    }
}
/// What a cleanup leaves alone, said where unmerged work is named.
pub const STAYS: &str =
    "A cleanup removes only the folders listed. Worktrees, branches and commits stay.";
/// Name the worktrees whose commits the main branch lacks.
pub fn print_unmerged(rows: &[&Row]) {
    if rows.is_empty() {
        return;
    }
    println!("\nCommits not in the main branch");
    for line in unmerged_lines(rows) {
        println!("{line}");
    }
    println!("{STAYS}");
}
pub(super) fn unmerged_lines(rows: &[&Row]) -> Vec<String> {
    let lines = rows.iter().filter_map(|row| {
        let h = row.history.as_ref()?;
        Some(format!("  {}", unmerged_entry(row, h)))
    });
    lines.collect()
}
pub const SHARED: &str = "Shared by these folders, freed once all copies are gone";
/// What no check on this computer can find, said before a cleanup.
pub const UNSEEN: &str =
    "Botmop can't see scheduled or remote jobs, or other people using these folders.";
/// What a permanent cleanup removed, and a note when the disk reports less.
/// Sizes are estimates and a disk can report freed space late, so "freed" is
/// said only when the disk's own figure is within a tenth of the estimate.
pub fn freed(folders: usize, removed: u64, observed: Option<i64>) -> (String, Option<String>) {
    if folders == 0 {
        return ("No folders removed".into(), None);
    }
    let count = format!(
        "{folders} {} removed",
        if folders == 1 { "folder" } else { "folders" }
    );
    let size = bytes(removed);
    match observed {
        Some(n) if n >= 0 && n.unsigned_abs() >= removed - removed / 10 => {
            (format!("{count}  ·  {size} freed"), None)
        }
        Some(n) => (
            format!("{count}  ·  {size}"),
            Some(format!(
                "Free space changed by {}{} so far. The disk can report freed space later,\nand snapshots or shared copies can keep it in use.",
                if n < 0 { "−" } else { "+" },
                bytes(n.unsigned_abs())
            )),
        ),
        None => (format!("{count}  ·  {size}"), None),
    }
}
pub fn print_targets(items: &[Target]) {
    for item in items {
        println!(
            "{:>10}  {:<13} {}",
            bytes(item.bytes),
            item.kind.label(),
            human_path(&item.path())
        );
    }
    let shared = Target::shared(items);
    if shared > 0 {
        println!("{:>10}  {SHARED}", bytes(shared));
    }
}
