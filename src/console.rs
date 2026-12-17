use anyhow::Result;
use botmop::{
    inventory::{Report, Row},
    journal::Target,
    policy::{self, DAY},
    safe,
};
use crossterm::{
    cursor,
    event::{self, Event, KeyCode, KeyEventKind, KeyModifiers},
    execute, queue,
    style::{Attribute, Color, Print, ResetColor, SetAttribute, SetForegroundColor},
    terminal::{self, Clear, ClearType},
};
use std::{
    collections::BTreeSet,
    io::{self, Write},
    path::Path,
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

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
            ..
        } => println!(
            "  Retire merged worktrees  ·  {}* → {}  ·  {}",
            safe(prefix),
            safe(base),
            if *existing {
                "Includes past merges"
            } else {
                "Future merges only"
            }
        ),
    }
}
fn fit(s: &str, n: usize) -> String {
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
fn label(r: &Row) -> String {
    let name = r
        .tree
        .repo
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let branch = r.tree.branch.as_deref().unwrap_or(&r.tree.head[..8]);
    safe(&format!("{name} / {branch}"))
}
fn verdict(row: &Row) -> String {
    if row.outputs.iter().any(|o| o.reason == "ready") {
        return format!("{} ready", bytes(row.bytes("ready")));
    }
    let code = row
        .reasons
        .first()
        .map(String::as_str)
        .or_else(|| row.outputs.first().map(|o| o.reason.as_str()))
        .unwrap_or("no_outputs");
    match code {
        "recent" => "Recently changed",
        "local_changes" => "Local changes",
        "app_open" => "Waiting for app",
        "activity_unavailable" => "Cannot check activity",
        "session_open" => "Open session",
        "downloads_off" => "Downloads excluded",
        "unverified" => "Unverified files",
        "unsupported_git_config" => "Custom Git settings",
        _ => policy::describe(code),
    }
    .into()
}
fn lines(r: &Row, now: u64) -> Vec<String> {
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
        out.push(format!("{}  ({code})", policy::describe(code)))
    }
    if r.outputs.is_empty() {
        out.push("No supported outputs found.".into())
    }
    for o in &r.outputs {
        out.push(format!(
            "\n{:>10}  {}",
            bytes(o.usage.estimate()),
            o.path.display()
        ));
        out.push(format!(
            "            {} · {} ({})",
            o.kind.label(),
            policy::describe(&o.reason),
            o.reason
        ));
    }
    out
}
pub fn detail(row: &Row, now: u64) {
    for l in lines(row, now) {
        println!("{l}");
    }
}
fn summary(r: &Report) -> String {
    format!(
        "{} ready for review    {} waiting    {} worktrees",
        bytes(r.ready_bytes),
        bytes(r.waiting_bytes),
        r.rows.len()
    )
}
pub fn report(r: &Report, plan: bool, width: usize, color: bool) {
    let header = summary(r);
    if color {
        println!("\x1b[1m{header}\x1b[0m")
    } else {
        println!("{header}")
    }
    println!(
        "{} estimated in all files  ·  {} allocated  ·  {}d minimum age",
        bytes(r.estimated_bytes),
        bytes(r.allocated_bytes),
        r.days
    );
    if r.unknown_bytes > 0 {
        println!(
            "{} of the estimate uses allocated size. Shared blocks may reduce savings.",
            bytes(r.unknown_bytes)
        );
    }
    if r.rows.is_empty() {
        println!("\nNo linked worktrees found. Try botmop scan --repo /path/to/repo");
    } else if !plan {
        println!();
        for row in &r.rows {
            if width < 70 {
                println!(
                    "{}  {:>10}  {}\n  {}",
                    &row.id[..9],
                    bytes(row.usage.estimate()),
                    label(row),
                    verdict(row)
                );
            } else {
                println!(
                    "{}  {:>10}  {}  {}",
                    &row.id[..9],
                    bytes(row.usage.estimate()),
                    fit(&label(row), width.saturating_sub(50).min(44)),
                    verdict(row)
                );
            }
        }
        println!(
            "\nInspect with botmop explain <ID>  ·  Review a one-time cleanup with botmop clean"
        );
    } else {
        for (code, label) in [
            ("ready", "Ready for review"),
            ("app_open", "Waiting for apps to quit"),
        ] {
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
            println!("{n:>5}  {} ({reason})", policy::describe(reason))
        }
    }
    for warning in &r.warnings {
        eprintln!("Skipped check · {}", safe(warning));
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
}
struct Terminal;
impl Drop for Terminal {
    fn drop(&mut self) {
        let _ = execute!(
            io::stdout(),
            ResetColor,
            SetAttribute(Attribute::Reset),
            cursor::Show,
            terminal::LeaveAlternateScreen
        );
        let _ = terminal::disable_raw_mode();
    }
}

fn draw(lines: &[(String, bool)], width: usize, height: usize, color: bool) -> Result<()> {
    let mut out = io::stdout().lock();
    queue!(out, cursor::MoveTo(0, 0), Clear(ClearType::All))?;
    for (index, (s, accent)) in lines.iter().take(height).enumerate() {
        queue!(out, cursor::MoveTo(0, index as u16))?;
        if *accent {
            queue!(out, SetAttribute(Attribute::Bold))?;
            if color {
                queue!(out, SetForegroundColor(Color::Cyan))?;
            }
        }
        queue!(
            out,
            Print(fit(s, width.saturating_sub(1)).trim_end()),
            SetAttribute(Attribute::Reset),
            ResetColor
        )?;
    }
    out.flush()?;
    Ok(())
}

/// Selection only narrows a previously verified set. Approval happens back
/// in scrollback where all paths and consequences remain visible.
pub fn select(items: &[Target], color: bool) -> Result<BTreeSet<std::path::PathBuf>> {
    use std::collections::BTreeMap;
    let mut groups = BTreeMap::new();
    for t in items {
        groups
            .entry((&t.tree.repo, t.kind.label()))
            .or_insert_with(Vec::new)
            .push(t);
    }
    let groups: Vec<_> = groups.into_iter().collect();
    terminal::enable_raw_mode()?;
    let _guard = Terminal;
    execute!(io::stdout(), terminal::EnterAlternateScreen, cursor::Hide)?;
    let mut selected = vec![true; groups.len()];
    let mut cursor = 0usize;
    loop {
        let (w, h) = terminal::size()?;
        let width = w as usize;
        let page = (h as usize).saturating_sub(5).max(1);
        let paths: Vec<_> = groups
            .iter()
            .zip(&selected)
            .filter(|(_, yes)| **yes)
            .flat_map(|((_, ts), _)| ts)
            .collect();
        let total = paths.iter().map(|t| t.bytes).sum();
        let mut view = vec![
            (
                format!(
                    "One-time cleanup    {} selected    {} paths",
                    bytes(total),
                    paths.len()
                ),
                true,
            ),
            (String::new(), false),
        ];
        for (i, ((repo, kind), targets)) in groups
            .iter()
            .enumerate()
            .skip(cursor.saturating_sub(page - 1))
            .take(page)
        {
            let amount = bytes(targets.iter().map(|t| t.bytes).sum());
            view.push((
                format!(
                    "{} [{}] {}  {:<13} {:>10}",
                    if i == cursor { "›" } else { " " },
                    if selected[i] { "x" } else { " " },
                    fit(&human_path(repo), width.saturating_sub(33)),
                    kind,
                    amount
                ),
                i == cursor,
            ));
        }
        view.push((String::new(), false));
        view.push((
            "↑↓ move   space toggle   enter review paths   q cancel".into(),
            false,
        ));
        draw(&view, width, h as usize, color)?;
        let Event::Key(k) = event::read()? else {
            continue;
        };
        if k.kind == KeyEventKind::Release {
            continue;
        }
        match k.code {
            KeyCode::Char('c' | 'q') | KeyCode::Esc => return Ok(BTreeSet::new()),
            KeyCode::Up | KeyCode::Char('k') => cursor = cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => cursor = (cursor + 1).min(groups.len() - 1),
            KeyCode::Char(' ') => selected[cursor] = !selected[cursor],
            KeyCode::Enter => return Ok(paths.iter().map(|t| t.path()).collect()),
            _ => {}
        }
    }
}
pub fn browse(report: &Report, color: bool) -> Result<()> {
    terminal::enable_raw_mode()?;
    let _guard = Terminal;
    execute!(io::stdout(), terminal::EnterAlternateScreen, cursor::Hide)?;
    let mut search = String::new();
    let (mut editing, mut details, mut recent) = (false, false, false);
    let mut index = 0usize;
    let mut offset = 0usize;
    let mut excluded = BTreeSet::new();
    loop {
        let (w, h) = terminal::size()?;
        let (width, height) = (usize::from(w), usize::from(h));
        let mut rows: Vec<_> = report
            .rows
            .iter()
            .filter(|r| {
                format!(
                    "{} {} {} {}",
                    label(r),
                    r.id,
                    r.tree.owner.label(),
                    r.tree.path.display()
                )
                .to_lowercase()
                .contains(&search.to_lowercase())
            })
            .collect();
        if recent {
            rows.sort_by_key(|r| r.usage.latest);
        }
        index = index.min(rows.len().saturating_sub(1));
        let page = height.saturating_sub(6).max(1);
        let mut view = vec![];
        if details && !rows.is_empty() {
            let all = lines(rows[index], report.scanned_at);
            offset = offset.min(all.len().saturating_sub(page));
            for (i, l) in all.iter().skip(offset).take(page).enumerate() {
                view.push((l.trim_matches('\n').into(), i == 0));
            }
            view.push((String::new(), false));
            view.push(("↑↓ scroll   esc back   q quit".into(), false));
        } else {
            let ready = rows
                .iter()
                .filter(|r| !excluded.contains(&r.id))
                .map(|r| r.bytes("ready"))
                .sum();
            let wait = rows
                .iter()
                .filter(|r| !excluded.contains(&r.id))
                .map(|r| r.bytes("app_open"))
                .sum();
            view.push((
                format!(
                    "{} ready    {} waiting    {} worktrees",
                    bytes(ready),
                    bytes(wait),
                    rows.len()
                ),
                true,
            ));
            view.push((
                if !search.is_empty() || editing {
                    format!("Find  /{search}")
                } else if let Some(warning) = report.warnings.first() {
                    safe(warning)
                } else {
                    format!(
                        "Read-only   ·   {} days idle   ·   {}",
                        report.days,
                        if recent {
                            "oldest first"
                        } else {
                            "largest first"
                        }
                    )
                },
                false,
            ));
            view.push((String::new(), false));
            let start = index.saturating_sub(page - 1);
            if rows.is_empty() {
                view.push(("No matches. Press esc to clear search.".into(), false));
            }
            for (i, r) in rows.iter().enumerate().skip(start).take(page) {
                let marker = if i == index { "›" } else { " " };
                let selected = if excluded.contains(&r.id) { "−" } else { " " };
                let line = if width >= 70 {
                    format!(
                        "{marker}{selected}{:>10}  {}  {}",
                        bytes(r.usage.estimate()),
                        fit(&label(r), width - 43),
                        verdict(r)
                    )
                } else {
                    format!(
                        "{marker}{selected}{:>10}  {}",
                        bytes(r.usage.estimate()),
                        label(r)
                    )
                };
                view.push((line, i == index));
            }
            view.push((String::new(), false));
            view.push((
                if editing {
                    "enter apply   esc clear"
                } else if width < 70 {
                    "↑↓ move  enter details  / find  q quit"
                } else {
                    "↑↓ move  space omit from total  enter details  / find  s sort  q quit"
                }
                .into(),
                false,
            ));
        }
        draw(&view, width, height, color)?;
        let Event::Key(k) = event::read()? else {
            continue;
        };
        if k.kind == KeyEventKind::Release {
            continue;
        }
        if k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL) {
            break;
        }
        if editing {
            match k.code {
                KeyCode::Char(c) if !c.is_control() => search.push(c),
                KeyCode::Backspace => {
                    search.pop();
                }
                KeyCode::Esc => {
                    search.clear();
                    editing = false;
                }
                KeyCode::Enter => editing = false,
                _ => {}
            }
            index = 0;
            continue;
        }
        let cursor = if details { &mut offset } else { &mut index };
        match k.code {
            KeyCode::Char('q') => break,
            KeyCode::Esc if details => details = false,
            KeyCode::Esc => search.clear(),
            KeyCode::Up | KeyCode::Char('k') => *cursor = cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => *cursor += 1,
            KeyCode::PageDown => *cursor += page,
            KeyCode::PageUp => *cursor = cursor.saturating_sub(page),
            KeyCode::Enter if !rows.is_empty() => {
                details = !details;
                offset = 0;
            }
            KeyCode::Char('/') if !details => editing = true,
            KeyCode::Char('s') if !details => {
                recent = !recent;
                index = 0;
            }
            KeyCode::Char(' ') if !details && !rows.is_empty() => {
                let id = &rows[index].id;
                if !excluded.remove(id) {
                    excluded.insert(id.clone());
                }
            }
            _ => {}
        }
    }
    Ok(())
}
