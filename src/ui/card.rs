//! One worktree at a glance: what it is, whether it can be cleaned, and the
//! commits it adds to the main branch.
use super::*;
use crate::console::{self, app_name, blocker, brief, cleanable, held, label, unmerged};
use botmop::{
    git::{Comparisons, History, Tree},
    inventory::{self, OFFERED, Report, Row},
    policy::{self, DAY},
};
use std::{
    collections::{BTreeMap, VecDeque, btree_map::Entry},
    sync::{Arc, mpsc},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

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
/// The largest folder a cleanup leaves behind in a worktree that nothing
/// else holds back: what it is, and why it stays.
pub(super) fn kept(r: &Row) -> Option<String> {
    let o = held(r).filter(|_| r.reasons.is_empty())?;
    Some(format!(
        "{}  ·  {}  ·  {}",
        safe(&o.path.display().to_string()),
        bytes(o.usage.estimate()),
        policy::describe(&o.reason)
    ))
}
/// What to do about it, when there is something to do.
pub(super) fn advice(r: &Row, report: &Report) -> Option<String> {
    match blocker(r) {
        "app_open" => Some(format!(
            "Quit {} and its helpers, then scan again.",
            app_name(r.tree.owner)
        )),
        "recent" => Some(format!(
            "Needs {} full days without changes before cleanup.",
            report.days
        )),
        OFFERED => Some("Press c, then i to check installs.".into()),
        _ => None,
    }
}

/// One bar split by share, with a gap between its parts.
pub(super) fn meter(parts: &[(u64, Style)], total: u64, width: usize) -> Line<'static> {
    let mut bar = Line::default();
    let (mut end, mut used) = (0, 0);
    for &(amount, style) in parts {
        used += amount;
        let frac = (used as f64 / total.max(1) as f64).min(1.0);
        let boundary = (frac * width as f64).round() as usize;
        if boundary > end {
            let gap = usize::from(end > 0 && boundary > end + 1);
            bar.push_span(" ".repeat(gap));
            bar.push_span(span("━".repeat(boundary - end - gap), style));
            end = boundary;
        }
    }
    bar
}

fn clip(s: &str, n: usize) -> String {
    fit(s, n).trim_end().to_owned()
}
/// Like `fit`, but keeps the end, where a path says the most.
fn tail(s: &str, n: usize) -> String {
    if s.width() <= n {
        return format!("{s}{}", " ".repeat(n - s.width()));
    }
    let mut left = n.saturating_sub(1);
    let mut kept = vec![];
    for c in s.chars().rev() {
        let width = c.width().unwrap_or(0);
        if width > left {
            break;
        }
        kept.push(c);
        left -= width;
    }
    let end: String = kept.into_iter().rev().collect();
    format!("{}{end}{}", if n > 0 { "…" } else { "" }, " ".repeat(left))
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
    fn lines(&self, w: usize, t: Theme, expanded: bool) -> Vec<Line<'static>> {
        if expanded {
            let mut detail = console::lines(self.row, self.report.scanned_at);
            match self.commits {
                Some(Commits::Read(h)) => detail.extend(console::commit_lines(self.row, h)),
                Some(Commits::NoBase) => detail.push("No main branch to compare with.".into()),
                Some(Commits::Failed) => detail.push("Could not read the commits.".into()),
                _ => detail.push("◌ Reading the commits".into()),
            }
            return detail
                .into_iter()
                .map(|line| Line::from(span(line, t.title)))
                .collect();
        }
        let r = self.row;
        let size = bytes(r.usage.estimate());
        let whole = self.commits.is_some_and(|c| c.finished(r).is_some());
        let amount = if whole && w >= 64 {
            format!("Whole worktree  {size}")
        } else {
            size
        };
        let mut lines = vec![
            Line::from(vec![
                span(
                    fit(&label(r), w.saturating_sub(amount.width() + 2)),
                    t.title,
                ),
                span(format!("  {amount}"), t.title),
            ]),
            Line::from(span(tail(&human_path(&r.tree.path), w), t.muted)),
        ];
        let idle = self.report.scanned_at.saturating_sub(r.usage.latest) / DAY;
        let git = match self.commits {
            Some(Commits::Read(h)) if h.ahead == 0 => format!("All commits in {}", h.base),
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
        let ready = r.bytes("ready");
        let review = inventory::reviewable([r]);
        lines.push(Line::default());
        if ready > 0 || review > 0 {
            let mut amounts = vec![];
            if ready > 0 {
                amounts.push(span(format!("✓ {} ready", bytes(ready)), t.accent));
            }
            if review > 0 {
                if ready > 0 {
                    amounts.push(Span::raw("    "));
                }
                amounts.push(span(format!("□ {} to review", bytes(review)), t.wait));
            }
            lines.push(Line::from(amounts));
        }
        let offers = r.offers();
        let first_folder = lines.len();
        for o in &r.outputs {
            let size = o.usage.estimate();
            if (size == 0 && o.review.is_none())
                || (o.reason == OFFERED && !offers.iter().any(|a| a.path == o.path))
            {
                continue;
            }
            let (icon, style, note) =
                if let Some(detail) = o.review.as_ref().and_then(|t| t.review.as_ref()) {
                    ("□", t.wait, detail.clone())
                } else if o.reason == "ready" {
                    ("✓", t.accent, o.kind.label().to_string())
                } else if o.reason == OFFERED {
                    ("↻", t.offer, "Check install".into())
                } else {
                    ("·", t.muted, brief(&o.reason, r, self.report))
                };
            let path = safe(&o.path.display().to_string());
            let name_w = if w >= 64 { 28 } else { w.saturating_sub(13) };
            let mut line = Line::from(vec![
                span(format!("{icon} "), style),
                span(tail(&path, name_w), t.title),
                span(format!("{:>10}", bytes(size)), style),
            ]);
            if w >= 64 {
                line.push_span(span(format!("   {}", clip(&note, w - 43)), t.muted));
            }
            lines.push(line);
            if w < 64 && o.reason != "ready" {
                lines.push(Line::from(span(format!("  {note}"), t.muted)));
            }
        }
        if lines.len() == first_folder {
            let message = if r.outputs.is_empty() {
                brief(blocker(r), r, self.report)
            } else {
                "No folders to clean separately.".to_owned()
            };
            lines.push(Line::from(span(message, t.muted)));
        }
        if !r.other_folders.is_empty() {
            lines.push(Line::default());
            lines.push(Line::from(span(
                format!("Other files · {}", bytes(r.other_bytes)),
                t.muted,
            )));
            lines.push(Line::from(span(
                crate::console::other_folders(r).unwrap_or_default(),
                t.muted,
            )));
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
        let (r, report, place) = (self.row, self.report, self.place);
        let framed = area.height >= 19 && area.width >= 60;
        let [_, mut body, _] = Layout::vertical([
            Length(2),
            Min(1),
            Length(if framed || area.width < 62 { 2 } else { 1 }),
        ])
        .areas(area);
        // Text keeps two columns clear of the frame, or of the scrollbar.
        let w = (body.width as usize).saturating_sub(if framed { 6 } else { 2 });
        let text = self.lines(w, t, expanded);
        let mut page = body;
        if framed {
            let needed = text
                .iter()
                .map(|l| l.width().max(1).div_ceil(w.max(1)))
                .sum::<usize>();
            body.height = body
                .height
                .min(u16::try_from(needed + 2).unwrap_or(u16::MAX));
            let (tone, ..) = state(r, report);
            let edge = if tone == Tone::Hold {
                t.edge
            } else {
                tone.style(t)
            };
            let frame = Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(edge)
                .title(span(format!(" {} ", r.tree.owner.label()), t.accent))
                .title(
                    Line::from(span(format!(" {} of {} ", place.0 + 1, place.1), t.muted))
                        .right_aligned(),
                );
            f.render_widget(frame, body);
            // The scrollbar rides on the frame's right edge.
            page = Rect::new(body.x + 3, body.y + 1, body.width - 3, body.height - 2);
        }
        let max = scroll(f, page, t, text, offset);
        let navigation = [
            ("d", if expanded { "less" } else { "details" }),
            ("↑↓", if max > 0 { "scroll" } else { "" }),
            ("←→", if place.1 > 1 { "worktrees" } else { "" }),
        ];
        let mut actions = vec![];
        if self.folders {
            actions.push(("c", "folders"));
        }
        if self.commits.is_some_and(|c| c.finished(r).is_some()) {
            actions.push(("w", "remove tree"));
        }
        actions.push(("esc", "back"));
        if area.width < 62 {
            keys(f, row(area, area.height - 2), t, &navigation);
        } else {
            actions.extend(navigation);
        }
        actions.push(("q", "quit"));
        keys(f, area, t, &actions);
    }
}
