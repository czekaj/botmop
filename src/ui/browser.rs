use super::*;
use crate::console::{
    cleanable, label, other_folders, unmerged_brief, unmerged_entry, unmerged_short,
};
use anyhow::Context;
use botmop::{
    disk::Usage,
    git::{Comparisons, History},
    inventory::{self, Report, Row, Scan},
    journal::{self, Target},
    maintenance::Checkout,
};
use std::collections::{BTreeMap, BTreeSet};
use throbber_widgets_tui::ThrobberState;
use unicode_width::UnicodeWidthStr;

/// The width of the column that counts a worktree's unmerged commits.
const MARK: usize = 5;

fn status(r: &Row, t: Theme, report: &Report) -> Span<'static> {
    let (tone, icon, text) = card::state(r, report);
    span(format!("{icon} {text}"), tone.style(t))
}

fn totals(f: &mut Frame, r: Rect, t: Theme, rows: &[&Row]) {
    let freed = |codes: &[&str]| inventory::freed(rows.iter().copied(), codes);
    let ready = freed(&["ready"]);
    let wait = freed(&["ready", "app_open"]).saturating_sub(ready);
    let (installs, review) = inventory::optional_space(rows);
    let total = Usage::together(rows.iter().map(|v| &v.usage));
    let kept = total.saturating_sub(ready + wait + installs + review);
    let mut parts = vec![("● ", "Can clean now", ready, t.accent)];
    // Few scans find anything that waits for an app, so that total has a
    // place only when one does.
    if wait > 0 {
        let label = if r.width >= 48 {
            "After apps quit"
        } else {
            "App open"
        };
        parts.push(("◷ ", label, wait, t.wait));
    }
    // What choosing every install on the cleanup screen would add.
    if installs > 0 {
        parts.push(("↻ ", "Installs", installs, t.offer));
    }
    if review > 0 {
        parts.push(("□ ", "Review", review, t.wait));
    }
    parts.push(("◇ ", "Not cleaned", kept, t.muted));
    let inline = r.width as usize >= (parts.len() * 25).max(76);
    let areas = Layout::horizontal(vec![Fill(1); parts.len()]).split(r);
    for (i, &(icon, label, amount, color)) in parts.iter().enumerate() {
        let line = if inline {
            Line::from(vec![
                span(icon, color),
                span(format!("{label}  "), t.muted),
                span(bytes(amount), t.title),
            ])
        } else {
            f.render_widget(span(bytes(amount), color), row(areas[i], 1));
            Line::from(span(label, t.muted))
        };
        f.render_widget(line, row(areas[i], 0));
    }
    if inline {
        let bar = parts.iter().map(|p| (p.2, p.3)).collect::<Vec<_>>();
        f.render_widget(card::meter(&bar, total, r.width as usize), row(r, 1));
    }
}

#[derive(Default)]
pub(super) struct Browser {
    search: String,
    editing: bool,
    /// The selected worktree's card is open.
    pub(super) details: bool,
    pub(super) expanded: bool,
    /// What is known about each worktree's commits.
    pub(super) commits: card::Reader,
    /// Also offer the folders that wait for an app to quit.
    pub(super) when_quiet: bool,
    oldest: bool,
    pub(super) index: usize,
    offset: usize,
    pub(super) excluded: BTreeSet<String>,
    /// How many worktrees are checked, and how many there are, until all are.
    pub(super) checking: Option<(usize, usize)>,
    /// The rows as last drawn, to keep the same one selected when they move.
    shown: Vec<String>,
    /// The person chose a row, so stay on it when the rows move. Until then
    /// the list stays at the top, where the largest worktrees are.
    follow: bool,
}

impl Browser {
    pub(super) fn draw(
        &mut self,
        f: &mut Frame,
        area: Rect,
        t: Theme,
        report: &Report,
        rows: &[&Row],
    ) {
        let wide = area.width >= 70;
        let room = area.height >= 19;
        header(
            f,
            area,
            t,
            "Worktrees",
            Line::from(span(
                match self.checking {
                    Some((done, total)) => format!("Checking {done} of {total}"),
                    None if rows.iter().any(|r| {
                        matches!(self.commits.get(&r.id), Some(card::Commits::Reading))
                    }) =>
                    {
                        "Checking merges…".into()
                    }
                    None if rows.len() == 1 => "1 worktree".into(),
                    None => format!("{} worktrees", rows.len()),
                },
                t.muted,
            )),
        );
        if self.details
            && let Some(r) = rows.get(self.index)
        {
            let card = card::Card {
                report,
                row: r,
                place: (self.index, rows.len()),
                commits: self.commits.get(&r.id),
                folders: self.cleanable(&[r]),
            };
            card.draw(f, area, t, &mut self.offset, self.expanded);
            return;
        }
        let top = if room { 3 } else { 2 };
        let included = rows
            .iter()
            .copied()
            .filter(|r| !self.excluded.contains(&r.id))
            .collect::<Vec<_>>();
        let finished = self.finished(rows);
        if finished.is_empty() {
            totals(f, row(area, top).union(row(area, top + 1)), t, &included);
        } else {
            let size = Usage::together(finished.iter().map(|(r, _)| &r.usage));
            f.render_widget(
                Line::from(vec![
                    span(" w ", t.accent),
                    span(format!("Remove {} finished", finished.len()), t.title),
                    span(format!("  ·  {}", bytes(size)), t.accent),
                ]),
                row(area, top),
            );
            f.render_widget(
                span(" Space to omit  ·  Enter to inspect one", t.muted),
                row(area, top + 1),
            );
        }
        let table_y = top + if room { 3 } else { 2 };
        let legend = if self.editing || !self.search.is_empty() {
            span(
                format!(" / {}{}", self.search, if self.editing { "▏" } else { "" }),
                t.accent,
            )
        } else if let Some(warning) = report.warnings.first() {
            span(safe(warning), t.wait)
        } else {
            span(
                if self.oldest {
                    "  Worktree  ↑ oldest"
                } else {
                    "  Worktree  ↓ size"
                },
                t.muted,
            )
        };
        let info_w = 21;
        let size_w = if wide { 25 } else { 12 };
        let name_w = (area.width as usize).saturating_sub(info_w + size_w);
        let [a, b, c] = Layout::horizontal([Fill(1), Length(size_w as u16), Length(info_w as u16)])
            .areas(row(area, table_y));
        let ahead = |r: &Row| {
            let commits = self.commits.get(&r.id).and_then(card::Commits::unmerged);
            commits.map(|h| h.ahead)
        };
        // The column is named once a worktree has something in it.
        let named = if rows.iter().any(|r| ahead(r).is_some()) {
            span("↑ not in main ", t.wait)
        } else {
            span("", t.wait)
        };
        pair(f, a, Line::from(legend), Line::from(named));
        f.render_widget(span("  Estimate", t.muted), b);
        f.render_widget(span("Status", t.muted), c);
        let preview_h = if room { 5 } else { 0 };
        let [_, list, preview, _] = Layout::vertical([
            Length(table_y + 1),
            Min(1),
            Length(preview_h),
            Length(if room { 2 } else { 1 }),
        ])
        .areas(area);
        let biggest = rows
            .iter()
            .map(|r| r.usage.estimate())
            .max()
            .unwrap_or(1)
            .max(1);
        let items = rows.iter().enumerate().map(|(i, r)| {
            let active = self.index == i;
            let skipped = self.excluded.contains(&r.id);
            let marker = if skipped {
                "− "
            } else if active {
                "▌ "
            } else {
                "  "
            };
            let mark = match ahead(r) {
                Some(n) if n > 99 => " ↑99+".into(),
                Some(n) => format!(" ↑{n}"),
                None => String::new(),
            };
            let mut line = Line::from(vec![
                span(marker, t.accent),
                span(
                    fit(&label(r), name_w.saturating_sub(2 + MARK)),
                    if skipped {
                        t.muted
                    } else if active {
                        t.title
                    } else {
                        Style::default()
                    },
                ),
                span(fit(&mark, MARK), t.wait),
                span(
                    if r.is_waiting() {
                        " ".repeat(12)
                    } else {
                        format!("{:>10}  ", bytes(r.usage.estimate()))
                    },
                    t.title,
                ),
            ]);
            if wide && r.is_waiting() {
                line.push_span(span(format!("{}   ", "─".repeat(10)), t.edge));
            } else if wide {
                let n = ((r.usage.estimate() as f64 / biggest as f64 * 10.).round() as usize)
                    .clamp(1, 10);
                line.push_span(span("━".repeat(n), if active { t.accent } else { t.muted }));
                line.push_span(span(format!("{}   ", "─".repeat(10 - n)), t.edge));
            }
            line.push_span(if skipped {
                span("− Omitted", t.muted)
            } else if self
                .commits
                .get(&r.id)
                .and_then(|c| c.finished(r))
                .is_some()
            {
                span("✓ Finished", t.accent)
            } else {
                status(r, t, report)
            });
            ListItem::new(line)
        });
        let mut state = ListState::default()
            .with_selected(Some(self.index))
            .with_offset(self.index.saturating_sub(list.height as usize / 2));
        f.render_stateful_widget(List::new(items).highlight_style(t.focus), list, &mut state);
        if rows.is_empty() {
            f.render_widget(span("  No matches. Press esc to clear.", t.wait), list);
        }
        if room && let Some(r) = rows.get(self.index) {
            let frame = panel(t, false)
                .title(span(format!(" {} ", r.tree.owner.label()), t.accent))
                .title(
                    Line::from(span(
                        format!(" {} of {} ", self.index + 1, rows.len()),
                        t.muted,
                    ))
                    .right_aligned(),
                );
            f.render_widget(frame, preview);
            let body = inner(preview);
            f.render_widget(span(human_path(&r.tree.path), t.title), row(body, 0));
            let age = report.scanned_at.saturating_sub(r.usage.latest) / 86400;
            let mut changed = Line::from(span(
                if r.is_waiting() {
                    "Not checked yet".into()
                } else if r.usage.latest == 0 {
                    "Last change unknown".into()
                } else {
                    format!("Last change {age}d ago")
                },
                t.muted,
            ));
            if let Some(h) = self.commits.get(&r.id).and_then(card::Commits::unmerged) {
                let room = body.width as usize;
                let brief = format!("↑ {}", unmerged_brief(h));
                // Counted in the cells a terminal draws, which a wide letter
                // takes two of.
                if changed.width() + 7 + brief.width() <= room {
                    changed.push_span(span("   ·   ", t.edge));
                    changed.push_span(span(brief, t.wait));
                } else {
                    // A narrow window has room for one of the two. Where the
                    // commits are matters more than the last change, which
                    // the card shows. The column's heading names the branch.
                    let short = format!("↑ {}", unmerged_short(h));
                    let text = if brief.width() <= room { brief } else { short };
                    changed = Line::from(span(fit(&text, room), t.wait));
                }
            }
            f.render_widget(changed, row(body, 1));
            let ready = r.outputs.iter().find(|o| o.reason == "ready");
            let hint = if r.is_waiting() {
                span(
                    "◌ Its size and status appear here when the check ends.",
                    t.muted,
                )
            } else if let Some(h) = self.commits.get(&r.id).and_then(|c| c.finished(r)) {
                span(
                    format!("✓ Merged into {}  ·  Entire worktree can go", h.base),
                    t.accent,
                )
            } else if let Some(choice) = r.outputs.iter().find(|o| o.review.is_some()) {
                span(
                    format!(
                        "□ Review {}   ·   {}   ·   c choose folders",
                        bytes(inventory::reviewable([*r])),
                        safe(&choice.path.display().to_string())
                    ),
                    t.wait,
                )
            } else if let (Some(o), Some(bytes_ready)) = (ready, cleanable(r)) {
                span(
                    format!(
                        "✓ {}   ·   {}   ·   Can clean {} now",
                        o.kind.label(),
                        o.path.display(),
                        bytes(bytes_ready)
                    ),
                    t.accent,
                )
            } else {
                // The same mark and color as this row's status in the list.
                let (tone, icon, _) = card::state(r, report);
                // A worktree whose generated folders Botmop doesn't clean
                // names what is there.
                let unsupported = crate::console::blocker(r) == "unsupported_kind";
                let large = other_folders(r).filter(|_| unsupported);
                let tip = card::kept(r)
                    .or_else(|| card::advice(r, report))
                    .or_else(|| large.map(|named| format!("{named}  ·  Not folders Botmop cleans")))
                    .unwrap_or_else(|| botmop::policy::describe(crate::console::blocker(r)).into());
                span(format!("{icon} {tip}"), tone.style(t))
            };
            f.render_widget(hint, row(body, 2));
        }
        if self.editing {
            keys(f, area, t, &[("↵", "apply"), ("esc", "clear")])
        } else {
            keys(
                f,
                area,
                t,
                &[
                    ("↑↓", "move"),
                    ("↵", "inspect"),
                    (
                        "c",
                        if self.cleanable(&included) {
                            if !finished.is_empty() {
                                "folders"
                            } else if self.checking.is_some() {
                                "clean checked"
                            } else {
                                "clean list"
                            }
                        } else {
                            ""
                        },
                    ),
                    ("q", "quit"),
                    ("/", "find"),
                    ("space", "omit"),
                    ("s", "sort"),
                ],
            )
        }
    }
}

impl Browser {
    pub(super) fn finished<'a>(&'a self, rows: &[&'a Row]) -> Vec<(&'a Row, &'a History)> {
        rows.iter()
            .enumerate()
            .filter_map(|(i, &r)| {
                if !self.included(i, r) {
                    return None;
                }
                Some((r, self.commits.get(&r.id)?.finished(r)?))
            })
            .collect()
    }

    fn included(&self, i: usize, r: &Row) -> bool {
        if self.details {
            i == self.index
        } else {
            !self.excluded.contains(&r.id)
        }
    }

    /// Freeze the displayed scope when review opens. Later scan results
    /// cannot join a batch, and inspecting a card never selects its neighbors.
    pub(super) fn scope<'a>(&self, rows: &[&'a Row]) -> Vec<&'a Row> {
        rows.iter()
            .enumerate()
            .filter_map(|(i, &r)| {
                (self.included(i, r) && !r.is_waiting() && self.cleanable(&[r])).then_some(r)
            })
            .collect()
    }

    /// Whether the cleanup screen would have anything to show for these.
    fn cleanable(&self, rows: &[&Row]) -> bool {
        let folders = |r: &&Row| {
            r.outputs.iter().any(|o| {
                o.reason == "ready"
                    || o.review.is_some()
                    || (self.when_quiet && o.reason == "app_open")
            }) || !r.offers().is_empty()
        };
        rows.iter().any(folders)
    }
}

/// What a visit to the list starts with.
#[derive(Default)]
pub struct Start {
    /// The method saved as the default.
    pub saved: Option<Method>,
    /// The method named on the command line, which no screen asks about.
    pub explicit: Option<Method>,
    /// Also offer the folders that wait for an app to quit.
    pub when_quiet: bool,
}

/// How a visit to the list ended.
pub enum Outcome {
    Quit,
    /// The person approved these folders.
    Clean(cleanup::Approved),
    Remove(Vec<Checkout>),
    /// There was no worktree to list.
    Empty(Report),
}

/// The list is frozen while this screen is open. One confirmation covers the
/// displayed count, even when the paths span more than one page.
fn checkout_review(
    ui: &mut Ui,
    rows: &[(&Row, &History)],
    days: u64,
) -> Result<form::Decision<Vec<Checkout>>> {
    use form::Decision::{Back, Cancel, Next};
    let total = Usage::together(rows.iter().map(|(row, _)| &row.usage));
    let noun = if rows.len() == 1 {
        "worktree"
    } else {
        "worktrees"
    };
    let summary = format!("Remove {} {noun} · {}?", rows.len(), bytes(total));
    let mut offset = 0;
    loop {
        let mut last = 0;
        let key = ui.key(|f, area, t| {
            header(f, area, t, "Remove worktrees", Line::default());
            let [_, intro, content, _] =
                Layout::vertical([Length(3), Length(4), Min(1), Length(2)]).areas(area);
            f.render_widget(span(&summary, t.title), row(intro, 0));
            f.render_widget(
                span("Permanently deletes all files, including", t.danger),
                row(intro, 1),
            );
            f.render_widget(
                span("ignored files. Git branches stay.", t.danger),
                row(intro, 2),
            );
            let lines = rows
                .iter()
                .map(|(r, h)| {
                    Line::from(vec![
                        span(human_path(&r.tree.path), t.title),
                        span(
                            format!("  ·  {}  ·  {}", h.base, bytes(r.usage.estimate())),
                            t.muted,
                        ),
                    ])
                })
                .collect();
            last = scroll(f, content, t, lines, &mut offset);
            keys(
                f,
                area,
                t,
                &[
                    ("y", "remove"),
                    ("esc", "back"),
                    ("↑↓", if last > 0 { "scroll" } else { "" }),
                    ("q", "quit"),
                ],
            );
        })?;
        match key {
            Key::Char('y') => {
                let plans = rows
                    .iter()
                    .map(|(row, h)| Checkout::review(row, h, days))
                    .collect::<Option<Vec<_>>>()
                    .context("Worktree selection changed")?;
                return Ok(Next(plans));
            }
            Key::Esc | Key::Char('n') => return Ok(Back),
            Key::Null | Key::Char('q') => return Ok(Cancel),
            _ => {
                move_by(key, &mut offset, last + 1, 6);
            }
        }
    }
}

/// Sizes first, with the worktrees still being checked at the end.
fn arrange(rows: &mut [Row]) {
    rows.sort_by_key(|r| (r.is_waiting(), std::cmp::Reverse(r.usage.estimate())));
}

/// Open the list as soon as the worktrees are known, and fill each row in when
/// its check ends. Only completed rows can enter review.
pub fn browse(scan: Scan, motion: bool, start: Start) -> Result<Outcome> {
    let dir = journal::location()?;
    let cache = std::sync::Arc::new(Comparisons::load(&dir));
    let result = show(scan, motion, start, cache.clone());
    cache.save(&dir);
    result
}

fn show(
    scan: Scan,
    motion: bool,
    start: Start,
    cache: std::sync::Arc<Comparisons>,
) -> Result<Outcome> {
    let mut ui = Ui::open()?;
    let mut b = Browser {
        when_quiet: start.when_quiet,
        ..Default::default()
    };
    b.commits.cache = cache;
    let mut spin = ThrobberState::default();
    let mut frame = 0;
    let mut view = Report::new(vec![], vec![], &scan.options);
    let mut listed = false;
    let mut scan = Some(scan);
    loop {
        let anchor = b.shown.get(b.index).filter(|_| b.follow).cloned();
        let mut changed = false;
        if let Some(live) = &mut scan {
            let checked = live.poll()?;
            let tally = &mut live.tally;
            if let Some(trees) = tally.trees.as_ref().filter(|_| !listed) {
                view.rows = trees.iter().map(Row::waiting).collect();
                listed = true;
            }
            for i in checked {
                let id = tally.trees.as_ref().map(|t| t[i].id());
                let Some(at) = view.rows.iter().position(|r| Some(&r.id) == id.as_ref()) else {
                    continue;
                };
                match tally.take_row(i) {
                    Some(row) => {
                        b.commits.want(&row.tree, false);
                        view.rows[at] = row
                    }
                    None => {
                        view.rows.remove(at);
                    }
                }
                view.warnings = tally.warnings();
                changed = true;
            }
            if tally.finished() {
                view = Report::new(view.rows, tally.warnings(), &live.options);
                scan = None;
                b.checking = None;
                b.commits.limit = 6;
                changed = true;
                if view.rows.is_empty() {
                    return Ok(Outcome::Empty(view));
                }
            } else {
                b.checking = tally.trees.as_ref().map(|t| (tally.checked, t.len()));
                if changed {
                    arrange(&mut view.rows);
                }
            }
        }
        let report = &view;
        if let Some(live) = scan.as_ref().filter(|_| report.rows.is_empty()) {
            let status = progress::Status::of(&live.tally);
            ui.terminal
                .draw(|f| progress::draw(f, ui.theme, &status, &mut spin, frame, motion))?;
            spin.calc_next();
            frame += 1;
            if progress::stopped(progress::tick(motion))? {
                return Ok(Outcome::Quit);
            }
            continue;
        }
        let needle = b.search.to_lowercase();
        let mut rows = report
            .rows
            .iter()
            .filter(|r| {
                needle.is_empty()
                    || format!(
                        "{} {} {} {}",
                        label(r),
                        r.id,
                        r.tree.owner.label(),
                        r.tree.path.display()
                    )
                    .to_lowercase()
                    .contains(&needle)
            })
            .collect::<Vec<_>>();
        if b.oldest {
            rows.sort_by_key(|r| (r.is_waiting(), r.usage.latest))
        }
        if changed
            && let Some(id) = anchor
            && let Some(at) = rows.iter().position(|r| r.id == id)
        {
            b.index = at;
        }
        b.index = b.index.min(rows.len().saturating_sub(1));
        b.shown = rows.iter().map(|r| r.id.clone()).collect();
        if b.details
            && let Some(r) = rows.get(b.index)
        {
            b.commits.want(&r.tree, true);
        }
        let reading = b.commits.poll();
        let wait = (scan.is_some() || reading).then(|| progress::tick(motion));
        let Some(key) = ui.turn(wait, &mut |f, r, t| b.draw(f, r, t, report, &rows))? else {
            continue;
        };
        if key == Key::Null {
            break;
        }
        if b.editing {
            match key {
                Key::Char(c) if !c.is_control() => b.search.push(c),
                Key::Backspace => {
                    b.search.pop();
                }
                Key::Esc => {
                    b.search.clear();
                    b.editing = false
                }
                Key::Enter => b.editing = false,
                _ => {}
            }
            b.index = 0;
            b.follow = false;
            continue;
        }
        if b.details && matches!(key, Key::Left | Key::Right | Key::Char('h' | 'l')) {
            // Step over the worktrees that have no card yet.
            let back = matches!(key, Key::Left | Key::Char('h'));
            let checked = |i: &usize| !rows[*i].is_waiting();
            let next = if back {
                (0..b.index).rev().find(checked)
            } else {
                (b.index + 1..rows.len()).find(checked)
            };
            if let Some(next) = next {
                b.index = next;
                b.offset = 0;
            }
            continue;
        }
        let moved = if b.details {
            move_by(key, &mut b.offset, usize::MAX, 8)
        } else {
            move_by(key, &mut b.index, rows.len(), 8)
        };
        if moved {
            if !b.details {
                b.follow = b.index != 0;
            }
            continue;
        }
        match key {
            Key::Char('q') => break,
            Key::Esc if b.details => b.details = false,
            Key::Esc => b.search.clear(),
            Key::Enter if rows.get(b.index).is_some_and(|r| !r.is_waiting()) => {
                b.details = !b.details;
                b.expanded = false;
                b.follow = true;
                b.offset = 0
            }
            Key::Char('w') => {
                let finished = b.finished(&rows);
                if finished.is_empty() {
                    continue;
                }
                match checkout_review(&mut ui, &finished, report.days)? {
                    form::Decision::Next(plan) => return Ok(Outcome::Remove(plan)),
                    form::Decision::Cancel => break,
                    form::Decision::Back => {}
                }
            }
            Key::Char('d') if b.details => {
                b.expanded = !b.expanded;
                b.offset = 0;
            }
            Key::Char('c' | 'C') => {
                let included = b.scope(&rows);
                if included.is_empty() {
                    continue;
                }
                let targets = |code: &str| -> Vec<Target> {
                    let mut list: Vec<Target> = included
                        .iter()
                        .flat_map(|r| &r.outputs)
                        .filter(|o| o.reason == code)
                        .filter_map(|o| o.target.clone())
                        .collect();
                    list.sort_by_key(|t| std::cmp::Reverse(t.bytes));
                    list
                };
                let mut ready = targets("ready");
                ready.extend(
                    included
                        .iter()
                        .flat_map(|r| &r.outputs)
                        .filter_map(|o| o.review.clone()),
                );
                ready.sort_by_key(|t| std::cmp::Reverse(t.bytes));
                let waiting = if b.when_quiet {
                    targets("app_open")
                } else {
                    vec![]
                };
                let mut installs: Vec<_> = included.iter().flat_map(|r| r.offers()).collect();
                installs.sort_by_key(|o| std::cmp::Reverse(o.usage.estimate()));
                // Folders keep their checkout. Show warnings already available
                // from the scan without making the picker wait on history.
                let unmerged: BTreeMap<String, String> = included
                    .iter()
                    .filter_map(|r| {
                        let h = b.commits.get(&r.id)?.unmerged()?;
                        Some((r.tree.id(), unmerged_entry(r, h)))
                    })
                    .collect();
                let batch = cleanup::Batch {
                    ready: &ready,
                    waiting: &waiting,
                    installs,
                    explicit: start.explicit,
                    saved: start.saved,
                    unmerged: &unmerged,
                };
                match cleanup::pick(&mut ui, batch, motion)? {
                    form::Decision::Next(batch) => return Ok(Outcome::Clean(batch)),
                    form::Decision::Cancel => break,
                    form::Decision::Back => {}
                }
            }
            Key::Char('/') if !b.details => b.editing = true,
            Key::Char('s') if !b.details => {
                b.oldest = !b.oldest;
                b.index = 0;
                b.follow = false
            }
            Key::Char(' ') if !b.details && !rows.is_empty() => {
                let id = &rows[b.index].id;
                if !b.excluded.remove(id) {
                    b.excluded.insert(id.clone());
                }
                b.follow = true;
            }
            _ => {}
        }
    }
    Ok(Outcome::Quit)
}
