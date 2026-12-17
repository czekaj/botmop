use super::*;
use crate::console::{label, lines, verdict};
use botmop::{
    disk::Usage,
    inventory::{self, Report, Row},
};

fn status(r: &Row, t: Theme, report: &Report) -> Span<'static> {
    if r.outputs.iter().any(|o| o.reason == "ready") {
        return span("● Can clean now", t.accent);
    }
    let name = verdict(r, report);
    let app_open = r.outputs.iter().any(|o| o.reason == "app_open");
    if app_open || r.reasons.first().is_some_and(|s| s == "recent") {
        return span(format!("◷ {name}"), t.wait);
    }
    let icon = if name == "Locked in Git" {
        "⊘"
    } else {
        "◇"
    };
    span(format!("{icon} {name}"), t.muted)
}

fn totals(f: &mut Frame, r: Rect, t: Theme, rows: &[&Row]) {
    let freed = |codes: &[&str]| inventory::freed(rows.iter().copied(), codes);
    let ready = freed(&["ready"]);
    let wait = freed(&["ready", "app_open"]).saturating_sub(ready);
    let total = Usage::together(rows.iter().map(|v| &v.usage));
    let kept = total.saturating_sub(ready + wait);
    let labels = [
        "Can clean now",
        if r.width >= 48 {
            "After apps quit"
        } else {
            "App open"
        },
        "Protected",
    ];
    let inline = r.width >= 76;
    let mut bar = Line::default();
    let areas = Layout::horizontal([Fill(1); 3]).split(r);
    let mut end = 0;
    let mut used = 0;
    for (i, (amount, color)) in [(ready, t.accent), (wait, t.wait), (kept, t.muted)]
        .into_iter()
        .enumerate()
    {
        used += amount;
        let frac = (used as f64 / total.max(1) as f64).min(1.0);
        let boundary = (frac * r.width as f64).round() as usize;
        if boundary > end {
            let gap = usize::from(end > 0 && boundary > end + 1);
            bar.push_span(" ".repeat(gap));
            bar.push_span(span("━".repeat(boundary - end - gap), color));
            end = boundary;
        }
        let line = if inline {
            Line::from(vec![
                span(["● ", "◷ ", "◇ "][i], color),
                span(format!("{}  ", labels[i]), t.muted),
                span(bytes(amount), t.title),
            ])
        } else {
            f.render_widget(span(bytes(amount), color), row(areas[i], 1));
            Line::from(span(labels[i], t.muted))
        };
        f.render_widget(line, row(areas[i], 0));
    }
    if inline {
        f.render_widget(bar, row(r, 1));
    }
}

#[derive(Default)]
pub(super) struct Browser {
    search: String,
    editing: bool,
    details: bool,
    oldest: bool,
    index: usize,
    offset: usize,
    excluded: std::collections::BTreeSet<String>,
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
                format!("{} worktrees  ·  Preview", rows.len()),
                t.muted,
            )),
        );
        if self.details
            && let Some(r) = rows.get(self.index)
        {
            let [_, body, _] = Layout::vertical([Length(2), Min(1), Length(2)]).areas(area);
            let mut info = lines(r, report.scanned_at)
                .into_iter()
                .map(|s| Line::from(s.trim_start_matches('\n').to_owned()))
                .collect::<Vec<_>>();
            info[0] = Line::from(span(label(r), t.accent));
            scroll(f, body, t, info, &mut self.offset);
            keys(
                f,
                area,
                t,
                &[("↑↓", "scroll"), ("esc", "back"), ("q", "quit")],
            );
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
                span(format!("{:>10}  ", bytes(r.usage.estimate())), t.title),
            ]);
            if wide {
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
                    format!(
                        "{} files   ·   Last change {age}d ago   ·   {}",
                        r.usage.files, r.id
                    ),
                    t.muted,
                ),
                row(body, 1),
            );
            let hint = if let Some(o) = r.outputs.iter().find(|o| o.reason == "ready") {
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
                let reason = r
                    .reasons
                    .first()
                    .or_else(|| r.outputs.first().map(|o| &o.reason))
                    .map_or("no_outputs", String::as_str);
                let tip = match reason {
                    "app_open" => format!(
                        "Quit {} and its helpers, then scan again.",
                        crate::console::app_name(r.tree.owner)
                    ),
                    "recent" => format!(
                        "Needs {} full days without changes before cleanup.",
                        report.days
                    ),
                    _ => botmop::policy::describe(reason).to_string(),
                };
                span(format!("◇ {tip}"), t.wait)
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
                        if included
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

pub fn browse(report: &Report, saved: Option<Method>) -> Result<Option<cleanup::Approved>> {
    let mut ui = Ui::open()?;
    let mut b = Browser::default();
    loop {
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
            rows.sort_by_key(|r| r.usage.latest)
        }
        b.index = b.index.min(rows.len().saturating_sub(1));
        let key = ui.key(|f, r, t| b.draw(f, r, t, report, &rows))?;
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
            continue;
        }
        let moved = if b.details {
            move_by(key, &mut b.offset, usize::MAX, 8)
        } else {
            move_by(key, &mut b.index, rows.len(), 8)
        };
        if moved {
            continue;
        }
        match key {
            Key::Char('q') => break,
            Key::Esc if b.details => b.details = false,
            Key::Esc => b.search.clear(),
            Key::Enter if !rows.is_empty() => {
                b.details = !b.details;
                b.offset = 0
            }
            Key::Char('c' | 'C') if !b.details => {
                let ready = rows
                    .iter()
                    .filter(|r| !b.excluded.contains(&r.id))
                    .flat_map(|r| &r.outputs)
                    .filter(|o| o.reason == "ready")
                    .filter_map(|o| o.target.clone())
                    .collect::<Vec<_>>();
                if !ready.is_empty() {
                    match cleanup::pick(&mut ui, &ready, &[], None, saved)? {
                        form::Decision::Next(batch) => return Ok(Some(batch)),
                        form::Decision::Cancel => break,
                        form::Decision::Back => {}
                    }
                }
            }
            Key::Char('/') if !b.details => b.editing = true,
            Key::Char('s') if !b.details => {
                b.oldest = !b.oldest;
                b.index = 0
            }
            Key::Char(' ') if !b.details && !rows.is_empty() => {
                let id = &rows[b.index].id;
                if !b.excluded.remove(id) {
                    b.excluded.insert(id.clone());
                }
            }
            _ => {}
        }
    }
    Ok(None)
}
