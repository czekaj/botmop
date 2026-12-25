//! One worktree at a glance: what it is, whether it can be cleaned, and the
//! commits it adds to the main branch.
use super::*;
use crate::console::{self, app_name, blocker, brief, cleanable, label, unmerged, unmerged_brief};
use botmop::{
    git::{Comparisons, History, Tree},
    inventory::{self, OFFERED, Report, Row},
    policy::DAY,
};
use std::{
    collections::{BTreeMap, VecDeque, btree_map::Entry},
    sync::{Arc, mpsc},
};

#[cfg(test)]
mod tests;

/// What is known about one worktree's commits.
pub(super) enum Commits {
    Reading,
    Read(History),
    /// The project has no main branch to compare with.
    NoBase,
    Failed,
}
impl Commits {
    pub(super) fn finished(&self, row: &Row) -> Option<&History> {
        match self {
            Self::Read(h) if row.finished(h) => Some(h),
            _ => None,
        }
    }
    /// The commits, when they are read and the main branch lacks them.
    pub(super) fn unmerged(&self) -> Option<&History> {
        match self {
            Self::Read(history) if history.unmerged() => Some(history),
            _ => None,
        }
    }
}
/// Reads each worktree's commits. Git answers on its own threads, so a large
/// project can't hold up keys, and only a few run at a time.
pub(super) struct Reader {
    pub(super) cache: Arc<Comparisons>,
    known: BTreeMap<String, Commits>,
    queue: VecDeque<Tree>,
    running: usize,
    /// How many may run at once.
    pub(super) limit: usize,
    tx: mpsc::Sender<Answer>,
    rx: mpsc::Receiver<Answer>,
}
type Answer = (String, Commits);
impl Default for Reader {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            cache: Arc::default(),
            known: BTreeMap::new(),
            queue: VecDeque::new(),
            running: 0,
            limit: 2,
            tx,
            rx,
        }
    }
}
impl Reader {
    /// Read this worktree's commits unless that has started. `first` puts it
    /// ahead of the others, for the card that is open.
    pub(super) fn want(&mut self, tree: &Tree, first: bool) {
        if let Entry::Vacant(new) = self.known.entry(tree.id()) {
            new.insert(Commits::Reading);
            self.queue.push_back(tree.clone());
        }
        if first && let Some(at) = self.queue.iter().position(|t| t.path == tree.path) {
            let tree = self.queue.remove(at).unwrap();
            self.queue.push_front(tree);
        }
    }
    /// History is informational. Removing a checkout checks the base afresh.
    pub(super) fn poll(&mut self) -> bool {
        while let Ok((id, answer)) = self.rx.try_recv() {
            self.running -= 1;
            self.known.insert(id, answer);
        }
        while self.running < self.limit
            && let Some(tree) = self.queue.pop_front()
        {
            let tx = self.tx.clone();
            self.running += 1;
            let cache = Arc::clone(&self.cache);
            std::thread::spawn(move || {
                let answer = match cache.history(&tree) {
                    Ok(Some(h)) => Commits::Read(h),
                    Ok(None) => Commits::NoBase,
                    Err(_) => Commits::Failed,
                };
                let _ = tx.send((tree.id(), answer));
            });
        }
        self.running > 0
    }
    pub(super) fn get(&self, id: &str) -> Option<&Commits> {
        self.known.get(id)
    }
    /// What a cleanup review says about a worktree's commits, when there is
    /// something to say.
    pub(super) fn note(&self, row: &Row) -> Option<String> {
        let note = match self.get(&row.id)? {
            Commits::Reading => "Checking commits…".into(),
            Commits::Failed => "Botmop couldn't read its commits".into(),
            commits => unmerged_brief(commits.unmerged()?),
        };
        Some(format!("{}  ·  {note}", label(row)))
    }
    #[cfg(test)]
    pub(super) fn know(&mut self, id: &str, commits: Commits) {
        self.known.insert(id.into(), commits);
    }
}
/// Whether a worktree can be cleaned: now, later, or not as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tone {
    Go,
    Wait,
    Hold,
}
impl Tone {
    pub(super) fn style(self, t: Theme) -> Style {
        match self {
            Self::Go => t.accent,
            Self::Wait => t.wait,
            Self::Hold => t.muted,
        }
    }
}
/// How a worktree stands, as an icon and a few words.
pub(super) fn state(r: &Row, report: &Report) -> (Tone, &'static str, String) {
    if r.is_waiting() {
        return (Tone::Hold, "◌", "Checking".into());
    }
    let review = inventory::reviewable([r]);
    if review > r.bytes("ready") {
        return (Tone::Wait, "□", format!("Review {}", bytes(review)));
    }
    if cleanable(r).is_some() {
        return (Tone::Go, "●", "Can clean now".into());
    }
    let code = blocker(r);
    let name = brief(code, r, report);
    let app_open = r.outputs.iter().any(|o| o.reason == "app_open");
    if app_open || code == "recent" {
        return (Tone::Wait, "◷", name);
    }
    let icon = match code {
        "locked" => "⊘",
        OFFERED => "↻",
        _ => "◇",
    };
    (Tone::Hold, icon, name)
}
/// What to do about it, when there is something to do.
pub(super) fn advice(r: &Row, report: &Report) -> Option<String> {
    match blocker(r) {
        "app_open" => Some(format!(
            "Quit {} and its helpers, then scan again.",
            app_name(r.tree.owner)
        )),
        "recent" => Some(format!(
            "Needs {} full days without changes or chats before cleanup.",
            report.days
        )),
        "chat_open" => Some(format!(
            "Close the chat. Then it needs {} full days without changes or chats.",
            report.days
        )),
        OFFERED => Some("Press c, then i to check installs.".into()),
        _ => None,
    }
}

/// One worktree's card, drawn under the header.
pub(super) struct Card<'a> {
    pub(super) report: &'a Report,
    pub(super) row: &'a Row,
    /// This worktree's position in the list, and how many the list holds.
    pub(super) place: (usize, usize),
    pub(super) folders: bool,
    pub(super) commits: Option<&'a Commits>,
}
impl Card<'_> {
    fn lines(&self, t: Theme, expanded: bool, roomy: bool) -> Vec<Line<'static>> {
        let r = self.row;
        if expanded {
            let mut detail = console::lines(r, self.report.scanned_at);
            detail.push(String::new());
            match self.commits {
                Some(Commits::Read(h)) => detail.extend(console::commit_lines(r, h)),
                Some(Commits::NoBase) => detail.push("No main branch to compare with.".into()),
                Some(Commits::Failed) => detail.push("Could not read the commits.".into()),
                _ => detail.push("◌ Reading the commits".into()),
            }
            return detail
                .into_iter()
                .enumerate()
                .map(|(i, line)| {
                    let style = if i == 0 {
                        t.title
                    } else if i == 1 || line.starts_with("            ") {
                        t.muted
                    } else {
                        Style::default()
                    };
                    Line::from(span(line, style))
                })
                .collect();
        }

        let mut lines = vec![Line::from(span(label(r), t.title))];
        if roomy {
            lines.push(Line::from(span(human_path(&r.tree.path), t.muted)));
            lines.push(Line::default());
        }
        let idle = self.report.scanned_at.saturating_sub(r.usage.latest) / DAY;
        let git = match self.commits {
            Some(Commits::Read(h)) if h.integrated() => format!("Merged into {}", safe(&h.base)),
            Some(Commits::Read(h)) if h.unmerged() => unmerged(h),
            Some(Commits::Read(h)) => h.standing().unwrap_or_else(|| "Merge uncertain".into()),
            Some(Commits::NoBase | Commits::Failed) => "Base unknown".into(),
            _ => "Checking commits…".into(),
        };
        let active = r.reasons.iter().any(|reason| reason == "recent");
        let info = if active {
            git
        } else {
            format!("Idle {idle}d  ·  {git}")
        };
        lines.push(Line::from(span(info, t.muted)));
        if !r.reasons.is_empty() {
            lines.push(Line::default());
            for reason in &r.reasons {
                lines.push(Line::from(span(brief(reason, r, self.report), t.wait)));
            }
            lines.extend(advice(r, self.report).map(|s| Line::from(span(s, t.muted))));
            return lines;
        }
        let whole = self.commits.is_some_and(|c| c.finished(r).is_some());
        if whole {
            lines.push(Line::default());
            lines.push(Line::from(vec![
                span(" w   ", t.accent),
                span("Remove worktree   ", t.title),
                span(bytes(r.usage.estimate()), t.accent),
            ]));
        }
        if self.folders {
            let ready = r.bytes("ready");
            let (_, review) = inventory::optional_space(&[r]);
            let mut action = Line::from(vec![
                span(" c   ", t.accent),
                span("Choose folders", t.title),
            ]);
            if ready > 0 {
                action.push_span(span(format!("   {} ready", bytes(ready)), t.muted));
            }
            if roomy || !whole {
                lines.push(Line::default());
            }
            lines.push(action);
            if review > 0 && roomy {
                lines.push(Line::from(span(
                    format!("     {} more to review", bytes(review)),
                    t.muted,
                )));
            }
        } else if !whole {
            lines.push(Line::default());
            lines.push(Line::from(span(brief(blocker(r), r, self.report), t.muted)));
        }
        lines
    }

    pub(super) fn draw(
        &self,
        f: &mut Frame,
        area: Rect,
        t: Theme,
        offset: &mut usize,
        expanded: bool,
    ) {
        let (index, count) = self.place;
        header(
            f,
            area,
            t,
            if expanded { "Details" } else { "Worktree" },
            Line::from(span(format!("{} of {count}", index + 1), t.muted)),
        );
        let roomy = area.height >= 16;
        let [_, page, _] = Layout::vertical([
            Length(if roomy { 3 } else { 2 }),
            Min(1),
            Length(if roomy { 2 } else { 1 }),
        ])
        .areas(area);
        let mut lines = self.lines(t, expanded, roomy);
        for note in &self.report.notes {
            lines.push(Line::default());
            lines.push(Line::from(span(note, t.wait)));
        }
        let max = scroll(f, page, t, lines, offset);
        let mut actions = vec![
            ("esc", "back"),
            ("d", if expanded { "less" } else { "details" }),
        ];
        if max > 0 {
            actions.push(("↑↓", "scroll"));
        }
        if expanded && self.folders {
            actions.push(("c", "folders"));
        }
        if count > 1 {
            actions.push(("←→", "worktrees"));
        }
        keys(f, area, t, &actions);
    }
}
