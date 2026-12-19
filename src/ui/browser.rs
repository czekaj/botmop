use super::*;
use crate::console::{label, unmerged_brief, unmerged_entry, unmerged_short};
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

        let checking = match self.checking {
            Some((done, total)) => format!("Checking {done} of {total}"),
            None if rows
                .iter()
                .any(|r| matches!(self.commits.get(&r.id), Some(card::Commits::Reading))) =>
            {
                "Checking merges…".into()
            }
            None if rows.is_empty() => String::new(),
            None if rows.len() == 1 => "1 worktree".into(),
            None => format!("{} worktrees", rows.len()),
        };
        header(f, area, t, "Worktrees", Line::from(span(checking, t.muted)));

        let included: Vec<_> = rows
            .iter()
            .copied()
            .filter(|r| !self.excluded.contains(&r.id))
            .collect();
        let finished = self.finished(rows);
        let folders = self.cleanable(&included);
        let prompt = if self.editing {
            Line::from(span(format!("Find   {}▏", self.search), t.accent))
        } else if rows.is_empty() {
            Line::from(span("No matches. Esc clears the filter.", t.wait))
        } else if !finished.is_empty() {
            let size = Usage::together(finished.iter().map(|(r, _)| &r.usage));
            Line::from(vec![
                span(" w ", t.accent),
                span(format!("Review {} finished", finished.len()), t.title),
                span(format!("  ·  {}", bytes(size)), t.accent),
            ])
        } else if folders {
            let ready = inventory::freed(included.iter().copied(), &["ready"]);
            let mut line = Line::from(vec![span(" c ", t.accent), span("Choose folders", t.title)]);
            if ready > 0 {
                line.push_span(span(format!("  ·  {} ready", bytes(ready)), t.muted));
            }
            line
        } else {
            Line::from(span("No finished worktrees yet", t.muted))
        };
        let tall = area.height >= 17;
        let top = if tall { 3 } else { 2 };
        let [_, list, foot] =
            Layout::vertical([Length(top + 2), Min(1), Length(if tall { 4 } else { 2 })])
                .areas(area);
        f.render_widget(prompt, row(area, top));
        let width = area.width as usize;
        let status_width = if width >= 62 { 22 } else { 0 };
        let items = rows.iter().enumerate().map(|(i, r)| {
            let focus = self.index == i;
            let skipped = self.excluded.contains(&r.id);
            let commits = self.commits.get(&r.id);
            let mark = match commits.and_then(card::Commits::unmerged) {
                Some(h) if h.ahead > 99 => " ↑99+".into(),
                Some(h) => format!(" ↑{}", h.ahead),
                None => String::new(),
            };
            let name_width = width.saturating_sub(14 + status_width + mark.width());
            let name = if skipped {
                t.muted
            } else if focus {
                t.title
            } else {
                Style::default()
            };
            let narrow_finished =
                status_width == 0 && !skipped && commits.and_then(|c| c.finished(r)).is_some();
            let size = if r.is_waiting() {
                " ".repeat(12)
            } else {
                format!(
                    "{:>10} {}",
                    bytes(r.usage.estimate()),
                    if narrow_finished { "✓" } else { " " }
                )
            };
            let mut line = Line::from(vec![
                span(
                    if skipped {
                        "− "
                    } else if focus {
                        "› "
                    } else {
                        "  "
                    },
                    t.accent,
                ),
                span(fit_path(&label(r), name_width), name),
                span(mark, t.wait),
                span(size, if narrow_finished { t.accent } else { name }),
            ]);
            if status_width > 0 {
                let (tone, icon, message) = self.status(r, report);
                line.push_span(span(
                    fit(&format!("{icon} {message}"), status_width),
                    tone.style(t),
                ));
            }
            line
        });
        choices(f, list, t, self.index, items);

        // Surface a single useful fact about the selection. Everything else
        // stays on the card until requested.
        let info = if self.editing {
            String::new()
        } else if !self.search.is_empty() {
            format!("Filter   {}    esc clears", self.search)
        } else if let Some(warning) = report.warnings.first() {
            safe(warning)
        } else if let Some(r) = rows.get(self.index) {
            if let Some(h) = self.commits.get(&r.id).and_then(card::Commits::unmerged) {
                let full = format!("↑ {}", unmerged_brief(h));
                if full.width() <= width {
                    full
                } else {
                    format!("↑ {}", unmerged_short(h))
                }
            } else if status_width == 0 {
                self.status(r, report).2
            } else if self.oldest {
                "Oldest first".into()
            } else {
                String::new()
            }
        } else {
            String::new()
        };
        f.render_widget(span(fit(&info, width), t.muted), row(foot, u16::from(tall)));
        if self.editing {
            keys(f, area, t, &[("↵", "apply"), ("esc", "clear")])
        } else {
            keys(
                f,
                area,
                t,
                &[
                    ("↵", if width < 44 { "open" } else { "inspect" }),
                    (
                        "c",
                        if folders && !finished.is_empty() {
                            "folders"
                        } else {
                            ""
                        },
                    ),
                    (
                        "space",
                        if !finished.is_empty() || folders {
                            "omit"
                        } else {
                            ""
                        },
                    ),
                    ("q", "quit"),
                    ("/", "find"),
                    ("s", "sort"),
                ],
            )
        }
    }

    fn status(&self, row: &Row, report: &Report) -> (card::Tone, &'static str, String) {
        if self.excluded.contains(&row.id) {
            (card::Tone::Hold, "−", "Omitted".into())
        } else if self
            .commits
            .get(&row.id)
            .and_then(|c| c.finished(row))
            .is_some()
        {
            (card::Tone::Go, "✓", "Finished".into())
        } else {
            card::state(row, report)
        }
    }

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
            let tall = area.height >= 16;
            let [_, intro, content, _] = Layout::vertical([
                Length(if tall { 3 } else { 2 }),
                Length(if tall { 5 } else { 3 }),
                Min(1),
                Length(if tall { 2 } else { 1 }),
            ])
            .areas(area);
            f.render_widget(span(&summary, t.title), row(intro, 0));
            let note = if tall { 2 } else { 1 };
            f.render_widget(
                span("Permanently deletes all files,", t.danger),
                row(intro, note),
            );
            f.render_widget(
                span("even ignored ones. Branches stay.", t.muted),
                row(intro, note + 1),
            );
            let lines = rows
                .iter()
                .map(|(r, h)| {
                    Line::from(vec![
                        span(human_path(&r.tree.path), Style::default()),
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
