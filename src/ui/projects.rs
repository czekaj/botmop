//! One view of the measured space across all projects. A worktree counts
//! once, including when both the whole checkout and a folder are removable.
use super::*;
use botmop::{disk::Usage, inventory::Row};
use std::{
    cmp::Reverse,
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Group {
    Finished,
    Folders,
    Changes,
    Active,
    Recent,
    Other,
    Shared,
    Checking,
}

impl Group {
    fn display(self, t: Theme) -> (&'static str, &'static str, Style) {
        match self {
            Self::Finished => ("Finished", "█", t.accent),
            Self::Folders => ("Folders", "▓", t.offer),
            Self::Changes => ("Changes", "▒", t.wait),
            Self::Active => ("In use", "▥", t.title),
            Self::Recent => ("Recent", "░", t.muted),
            Self::Other => ("Other", "▤", t.muted),
            Self::Shared => ("Shared", "▧", t.muted),
            Self::Checking => ("Checking", "·", t.muted),
        }
    }
}

struct Space {
    label: String,
    bytes: u64,
    groups: BTreeMap<Group, (usize, u64)>,
}

pub(super) struct Chart<'a> {
    projects: Vec<(&'a Path, Space)>,
    index: usize,
    total: u64,
    shared: u64,
    pending: usize,
}

fn share(part: u64, total: u64) -> String {
    if total == 0 {
        return "—".into();
    }
    let pct = 100. * part as f64 / total as f64;
    if part > 0 && pct < 0.1 {
        "<0.1%".into()
    } else {
        format!("{pct:.1}%")
    }
}

impl<'a> Chart<'a> {
    pub(super) fn new(
        rows: &'a [Row],
        browser: &browser::Browser,
        selected: Option<&Path>,
    ) -> Self {
        let mut by_repo = BTreeMap::<&Path, BTreeMap<Group, Vec<&Usage>>>::new();
        let mut pending = 0;
        for row in rows {
            let group = browser.group(row);
            by_repo
                .entry(&row.tree.repo)
                .or_default()
                .entry(group)
                .or_default()
                .push(&row.usage);
            pending += usize::from(group == Group::Checking);
        }
        let mut names = BTreeMap::new();
        for path in by_repo.keys() {
            *names.entry(path.file_name()).or_insert(0) += 1;
        }
        let total = Usage::together(rows.iter().map(|r| &r.usage));
        let mut shared = total;
        // Attribute shared blocks once, at the narrowest level that
        // contains every copy: state, project, or across projects.
        let by_repo = by_repo.into_iter().map(|(path, groups)| {
            let label = if names[&path.file_name()] > 1 {
                human_path(path)
            } else {
                safe(&path.file_name().unwrap_or_default().to_string_lossy())
            };
            let bytes = Usage::together(groups.values().flatten().copied());
            shared = shared.saturating_sub(bytes);
            let mut rest = bytes;
            let mut groups: BTreeMap<_, _> = groups
                .into_iter()
                .map(|(group, usage)| {
                    let count = usage.len();
                    let size = Usage::together(usage);
                    rest = rest.saturating_sub(size);
                    (group, (count, size))
                })
                .collect();
            if rest > 0 {
                groups.insert(Group::Shared, (0, rest));
            }
            (
                path,
                Space {
                    label,
                    bytes,
                    groups,
                },
            )
        });
        let mut projects: Vec<_> = by_repo.collect();
        projects.sort_by_key(|(_, space)| Reverse(space.bytes));
        let index = projects
            .iter()
            .position(|(path, _)| Some(*path) == selected)
            .unwrap_or(0);
        Self {
            projects,
            index,
            total,
            shared,
            pending,
        }
    }

    pub(super) fn selected(&self) -> Option<PathBuf> {
        self.projects
            .get(self.index)
            .map(|(path, _)| path.to_path_buf())
    }

    pub(super) fn step(mut self, key: Key) -> Option<PathBuf> {
        move_by(key, &mut self.index, self.projects.len(), 6);
        self.selected()
    }

    pub(super) fn draw(&self, f: &mut Frame, area: Rect, t: Theme) {
        let Some((path, current)) = self.projects.get(self.index) else {
            return;
        };
        let width = area.width as usize;
        let mut title = bytes(self.total);
        if self.shared > 0 {
            title.push_str(&format!(" · {} shared", bytes(self.shared)));
        } else if self.pending > 0 {
            title.push_str(&format!(" · {} checking", self.pending));
        }
        header(f, area, t, "Projects", Line::from(span(title, t.muted)));
        let columns = (area.width / 36).clamp(1, 3);
        let rows = (current.groups.len() as u16).div_ceil(columns);
        let gap = u16::from(area.height >= 16);
        let show_path = u16::from(area.height >= 12);
        let [_, list, _, mut detail, _] = Layout::vertical([
            Length((1 + gap).min(area.height - rows - 2)),
            Min(1),
            Length(gap),
            Length(rows + show_path + gap),
            Length(1 + gap),
        ])
        .areas(area);
        if self.projects.len() < usize::from(list.height / 2) {
            detail.y = list.y + 2 * self.projects.len() as u16 + gap;
        }
        let name = (width / 3).min(40);
        let bar = width - name - 21;
        let largest = self.projects[0].1.bytes.max(1);
        let items = self.projects.iter().enumerate().map(|(i, (_, space))| {
            let mut line = Line::from(vec![
                span(if i == self.index { "› " } else { "  " }, t.accent),
                span(fit_path(&space.label, name), t.title),
                span(
                    format!(
                        "{:>10} {:>6}  ",
                        bytes(space.bytes),
                        share(space.bytes, self.total)
                    ),
                    t.muted,
                ),
            ]);
            // Round cumulative ends so the segments add up to the bar length.
            let mut sum = 0;
            let mut start = 0;
            for (&group, &(_, size)) in &space.groups {
                sum += size;
                let end = (bar as f64 * sum as f64 / largest as f64).round() as usize;
                let (_, symbol, style) = group.display(t);
                line.push_span(span(symbol.repeat(end - start), style));
                start = end;
            }
            line
        });
        choices(f, list, t, self.index, items);
        if show_path > 0 {
            f.render_widget(
                span(fit_path(&human_path(path), width), t.title),
                row(detail, 0),
            );
        }
        let cell = area.width / columns;
        for (i, (&group, &(count, size))) in current.groups.iter().enumerate() {
            let i = i as u16;
            let (label, symbol, style) = group.display(t);
            let rect = Rect::new(
                detail.x + (i % columns) * cell,
                detail.y + show_path + gap + i / columns,
                cell,
                1,
            );
            let (number, percent) = if group == Group::Checking && size == 0 {
                ("…".into(), "—".into())
            } else {
                (bytes(size), share(size, current.bytes))
            };
            let count = if count > 0 {
                format!("×{count}")
            } else {
                String::new()
            };
            f.render_widget(
                Line::from(vec![
                    span(format!("{symbol} {label:<8}"), style),
                    span(format!(" {count:<4} {number:>10} {percent:>6}"), t.muted),
                ]),
                rect,
            );
        }
        keys(
            f,
            area,
            t,
            &[("↵", "filter"), ("esc", "back"), ("↑↓", "project")],
        );
    }
}
