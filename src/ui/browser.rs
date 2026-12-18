use super::*;
use crate::console::label;
use botmop::{
    disk::Usage,
    inventory::{self, Report, Row, Scan},
};
use throbber_widgets_tui::ThrobberState;

fn status(r: &Row, t: Theme, report: &Report) -> Span<'static> {
    let (tone, icon, text) = card::state(r, report);
    span(format!("{icon} {text}"), tone.style(t))
}

fn totals(f: &mut Frame, r: Rect, t: Theme, rows: &[&Row]) {
    let freed = |codes: &[&str]| inventory::freed(rows.iter().copied(), codes);
    let ready = freed(&["ready"]);
    let wait = freed(&["ready", "app_open"]).saturating_sub(ready);
    let total = Usage::together(rows.iter().map(|v| &v.usage));
    let kept = total.saturating_sub(ready + wait);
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
    parts.push(("◇ ", "Protected", kept, t.muted));
    let inline = r.width >= 76;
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
    /// What each card that was opened knows about its worktree's commits.
    pub(super) commits: std::collections::BTreeMap<String, card::Commits>,
    oldest: bool,
    index: usize,
    offset: usize,
    excluded: std::collections::BTreeSet<String>,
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
            };
            card.draw(f, area, t, &mut self.offset);
            return;
        }
        let top = if room { 3 } else { 2 };
        let included = rows
            .iter()
            .copied()
            .filter(|r| !self.excluded.contains(&r.id))
            .collect::<Vec<_>>();
        totals(f, row(area, top).union(row(area, top + 1)), t, &included);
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
        f.render_widget(legend, a);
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
            let mut line = Line::from(vec![
                span(marker, t.accent),
                span(
                    fit(&label(r), name_w - 2),
                    if skipped {
                        t.muted
                    } else if active {
                        t.title
                    } else {
                        Style::default()
                    },
                ),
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
            f.render_widget(
                span(
                    if r.is_waiting() {
                        "Not checked yet".into()
                    } else if r.usage.latest == 0 {
                        "Last change unknown".into()
                    } else {
                        format!("Last change {age}d ago")
                    },
                    t.muted,
                ),
                row(body, 1),
            );
            let hint = if r.is_waiting() {
                span(
                    "◌ Its size and status appear here when the check ends.",
                    t.muted,
                )
            } else if let Some(o) = r.outputs.iter().find(|o| o.reason == "ready") {
                span(
                    format!(
                        "✓ {}   ·   {}   ·   Can clean {} now",
                        o.kind.label(),
                        o.path.display(),
                        bytes(r.bytes("ready"))
                    ),
                    t.accent,
                )
            } else {
                // The same mark and color as this row's status in the list.
                let (tone, icon, _) = card::state(r, report);
                let tip = card::advice(r, report)
                    .unwrap_or_else(|| botmop::policy::describe(card::blocker(r)).into());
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
                        if self.checking.is_none()
                            && included
                                .iter()
                                .any(|r| r.outputs.iter().any(|o| o.reason == "ready"))
                        {
                            "clean"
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

/// How a visit to the list ended.
pub enum Outcome {
    Quit,
    /// The person approved these folders.
    Clean(cleanup::Approved),
    /// There was no worktree to list.
    Empty(Report),
}

/// Sizes first, with the worktrees still being checked at the end.
fn arrange(rows: &mut [Row]) {
    rows.sort_by_key(|r| (r.is_waiting(), std::cmp::Reverse(r.usage.estimate())));
}

/// Open the list as soon as the worktrees are known, and fill each row in when
/// its check ends. Folders can be cleaned once every check has ended.
pub fn browse(scan: Scan, motion: bool, saved: Option<Method>) -> Result<Outcome> {
    let mut ui = Ui::open()?;
    let mut b = Browser::default();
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
            let tally = &live.tally;
            if let Some(trees) = tally.trees.as_ref().filter(|_| !listed) {
                view.rows = trees.iter().map(Row::waiting).collect();
                listed = true;
            }
            for i in checked {
                let id = tally.trees.as_ref().map(|t| t[i].id());
                let Some(at) = view.rows.iter().position(|r| Some(&r.id) == id.as_ref()) else {
                    continue;
                };
                match tally.row(i) {
                    Some(row) => view.rows[at] = row.early(),
                    None => {
                        view.rows.remove(at);
                    }
                }
                view.warnings = tally.warnings();
                changed = true;
            }
            if tally.finished() {
                view = scan.take().unwrap().report();
                b.checking = None;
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
            b.commits
                .entry(r.id.clone())
                .or_insert_with(|| card::Commits::read(&r.tree));
        }
        let mut reading = false;
        for commits in b.commits.values_mut() {
            reading |= commits.poll();
        }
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
                b.follow = true;
                b.offset = 0
            }
            Key::Char('c' | 'C') if !b.details && scan.is_none() => {
                let ready = rows
                    .iter()
                    .filter(|r| !b.excluded.contains(&r.id))
                    .flat_map(|r| &r.outputs)
                    .filter(|o| o.reason == "ready")
                    .filter_map(|o| o.target.clone())
                    .collect::<Vec<_>>();
                if !ready.is_empty() {
                    match cleanup::pick(&mut ui, &ready, &[], None, saved)? {
                        form::Decision::Next(batch) => return Ok(Outcome::Clean(batch)),
                        form::Decision::Cancel => break,
                        form::Decision::Back => {}
                    }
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
