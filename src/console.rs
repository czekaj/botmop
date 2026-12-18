pub use botmop::bytes;
use botmop::{
    inventory::{Report, Row},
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
            ..
        } => println!(
            "  Retire merged worktrees  ·  {}* → {}  ·  {}  ·  {}",
            safe(prefix),
            safe(base),
            if *existing {
                "Includes past merges"
            } else {
                "Future merges only"
            },
            if *generated {
                "Includes build and package folders"
            } else {
                "Any ignored file blocks removal"
            }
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
pub(super) fn label(r: &Row) -> String {
    let name = r
        .tree
        .repo
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let branch = r.tree.branch.as_deref().unwrap_or(&r.tree.head[..8]);
    safe(&format!("{name} / {branch}"))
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
pub(super) fn verdict(row: &Row, report: &Report) -> String {
    if row.outputs.iter().any(|o| o.reason == "ready") {
        return format!("Can clean now · {}", bytes(row.bytes("ready")));
    }
    let code = row
        .reasons
        .first()
        .map(String::as_str)
        .or_else(|| row.outputs.first().map(|o| o.reason.as_str()))
        .unwrap_or("no_outputs");
    brief(code, row, report)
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
        "downloads_off" => "Needs --downloads",
        "unverified" => "Unverified files",
        "unsupported_git_config" => "Custom Git settings",
        _ => policy::describe(code),
    }
    .into()
}
pub(super) fn lines(r: &Row, now: u64) -> Vec<String> {
    let mut out = vec![
        label(r),
        human_path(&r.tree.path),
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
    ];
    for code in &r.reasons {
        out.push(policy::describe(code).into())
    }
    if r.outputs.is_empty() {
        out.push("No build or cache folders that Botmop can clean.".into())
    }
    for o in &r.outputs {
        out.push(format!(
            "\n{:>10}  {}",
            bytes(o.usage.estimate()),
            o.path.display()
        ));
        out.push(format!(
            "            {} · {}",
            o.kind.label(),
            policy::describe(&o.reason)
        ));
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
pub fn detail(row: &Row, now: u64) {
    for l in lines(row, now) {
        println!("{l}");
    }
    let Ok(Some(history)) = row.tree.history() else {
        return;
    };
    println!("\n{}  ·  {}", commits_title(row), history.ahead);
    if let Some(standing) = history.standing() {
        println!("{standing}");
    }
    for commit in &history.commits {
        println!("{}  {}", commit.id, commit.subject);
    }
    if history.ahead > history.commits.len() {
        println!("and {} older", history.ahead - history.commits.len());
    }
}
/// The totals that head the plain report. Few scans find anything that waits
/// for an app, so that total is named only when one does.
pub(super) fn summary(r: &Report) -> String {
    let mut out = format!("Can clean now  {}", bytes(r.ready_bytes));
    if r.waiting_bytes > 0 {
        out += &format!("    After apps quit  {}", bytes(r.waiting_bytes));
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
            if width < 70 {
                println!(
                    "{}  {:>10}  {}\n  {}",
                    &row.id[..9],
                    bytes(row.usage.estimate()),
                    label(row),
                    verdict(row, r)
                );
            } else {
                println!(
                    "{}  {:>10}  {}  {}",
                    &row.id[..9],
                    bytes(row.usage.estimate()),
                    fit(&label(row), width.saturating_sub(50).min(44)),
                    verdict(row, r)
                );
            }
        }
        println!(
            "\nInspect with botmop explain <ID>  ·  Review a one-time cleanup with botmop clean"
        );
    } else {
        for (code, label) in [("ready", "Can clean now"), ("app_open", "After apps quit")] {
            let items = r.targets(code);
            if !items.is_empty() {
                println!("\n{label}");
                print_targets(&items)
            }
        }
        let mut counts = std::collections::BTreeMap::new();
        for row in &r.rows {
            for o in &row.outputs {
                if o.target.is_none() {
                    *counts.entry(&o.reason).or_insert(0) += 1
                }
            }
        }
        if !counts.is_empty() {
            println!("\nProtected paths");
        }
        for (reason, n) in counts {
            println!("{n:>5}  {}", policy::describe(reason))
        }
    }
    for warning in &r.warnings {
        eprintln!("Skipped check · {}", safe(warning));
    }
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
