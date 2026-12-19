//! One worktree at a glance: what it is, whether it can be cleaned, and the
//! commits it adds to the main branch.
use super::*;
use crate::console::{
    LITTLE, OTHER, app_name, blocker, brief, cleanable, commits_title, date, held, idle_label,
    label, none, unmerged,
};
use botmop::{
    git::{self, History, Landed, Tree},
    inventory::{self, OFFERED, Report, Row},
    policy::{self, DAY, HOUR},
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque, btree_map::Entry},
    sync::mpsc,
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
    known: BTreeMap<String, Commits>,
    /// What each answer rests on: the project's branches and the worktree's
    /// own, as [`Tree::basis`] numbers them. Nothing when they couldn't be
    /// listed, or when they changed while the answer was read.
    basis: BTreeMap<String, Option<u64>>,
    /// The worktrees a cleanup review asked about, each with the round of
    /// that review, the project's branches at that moment and the worktree
    /// as the review found it.
    asked: BTreeMap<String, (u64, Option<u64>, Tree)>,
    /// Counts the reviews. A read carries the round it started in.
    round: u64,
    queue: VecDeque<Tree>,
    running: usize,
    /// How many may run at once.
    pub(super) limit: usize,
    tx: mpsc::Sender<Answer>,
    rx: mpsc::Receiver<Answer>,
}
/// A worktree, the round its read started in, what the answer rests on and
/// the answer.
type Answer = (Tree, u64, Option<u64>, Result<Option<History>>);
impl Default for Reader {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            known: BTreeMap::new(),
            basis: BTreeMap::new(),
            asked: BTreeMap::new(),
            round: 0,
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
    /// Read this worktree's commits once more, when what it was compared
    /// with has changed since.
    fn again(&mut self, tree: &Tree) {
        if matches!(self.known.get(&tree.id()), Some(Commits::Reading)) {
            return;
        }
        self.known.insert(tree.id(), Commits::Reading);
        self.queue.push_back(tree.clone());
    }
    /// Start a cleanup review. What it shows has to be true now, so the
    /// answers from before it count only where nothing has changed.
    pub(super) fn begin(&mut self) {
        self.round += 1;
    }
    /// Have a current answer for this worktree in the review that began last.
    /// `now` numbers its project's branches as they are. An answer that rests
    /// on other branches is read again, also when it had no main branch to
    /// compare with, and so is one that failed.
    ///
    /// `tree` is the worktree as it is now. A commit made in it since the
    /// scan belongs in the review, so a read that waits its turn starts from
    /// there too.
    pub(super) fn review(&mut self, tree: &Tree, now: Option<u64>) {
        let id = tree.id();
        self.asked
            .insert(id.clone(), (self.round, now, tree.clone()));
        if let Some(waiting) = self.queue.iter_mut().find(|t| t.path == tree.path) {
            *waiting = tree.clone();
        }
        let stale = match self.known.get(&id) {
            None | Some(Commits::Reading) => false,
            Some(Commits::Failed) => true,
            Some(_) => now.is_none() || self.basis.get(&id).copied().flatten() != now,
        };
        if stale {
            self.again(tree);
        }
        self.want(tree, false);
    }
    /// Keep an answer. One that was on its way when a review began counts
    /// for that review only if the branches it rests on are still the ones
    /// the review found. Otherwise the worktree is read once more, and that
    /// read starts after the review did.
    pub(super) fn take(
        &mut self,
        tree: Tree,
        round: u64,
        basis: Option<u64>,
        answer: Result<Option<History>>,
    ) {
        let id = tree.id();
        let asked = self.asked.get(&id);
        let current =
            asked.is_none_or(|(asked, now, _)| round >= *asked || (now.is_some() && basis == *now));
        if !current {
            // The review may have found the worktree at a newer commit than
            // this read knew.
            let tree = asked.map_or(tree, |(_, _, tree)| tree.clone());
            self.queue.push_back(tree);
            return;
        }
        let commits = match answer {
            Ok(Some(history)) => Commits::Read(history),
            Ok(None) => Commits::NoBase,
            Err(_) => Commits::Failed,
        };
        self.known.insert(id.clone(), commits);
        self.basis.insert(id, basis);
    }
    /// Take the answers that have arrived and start the next reads. Returns
    /// whether any are still on their way.
    pub(super) fn poll(&mut self) -> bool {
        while let Ok((tree, round, basis, answer)) = self.rx.try_recv() {
            self.running = self.running.saturating_sub(1);
            self.take(tree, round, basis, answer);
        }
        while self.running < self.limit
            && let Some(tree) = self.queue.pop_front()
        {
            let (tx, round) = (self.tx.clone(), self.round);
            self.running += 1;
            // Nothing here writes, so the program can end while this runs.
            std::thread::spawn(move || {
                // The answer comes from one listing of the branches, and so
                // does the number that says which listing it was.
                let listed = git::tips(&tree.repo);
                let mut basis = listed.as_ref().ok().map(|listed| tree.basis(listed));
                let answer = listed.and_then(|listed| tree.history_from(&listed));
                // Where missing commits are held is read from the remote's
                // branches as they are by then. Had a fetch changed them since
                // the listing, the answer would rest on two listings. It then
                // counts for no later review, which reads it again.
                let missing = |h: &History| h.landed == Some(git::Landed::Missing);
                if matches!(&answer, Ok(Some(h)) if missing(h)) {
                    let after = git::tips(&tree.repo).ok();
                    let after = after.map(|listed| tree.basis(&listed));
                    basis = basis.filter(|_| basis == after);
                }
                let _ = tx.send((tree, round, basis, answer));
            });
        }
        self.running > 0
    }
    pub(super) fn get(&self, id: &str) -> Option<&Commits> {
        self.known.get(id)
    }
    /// The worktrees whose reads wait their turn, as the reader knows them.
    #[cfg(test)]
    pub(super) fn waiting(&self) -> impl Iterator<Item = &Tree> {
        self.queue.iter()
    }
    /// How many of these worktrees have an answer, of how many were asked.
    pub(super) fn read(&self, ids: &BTreeSet<String>) -> usize {
        let done = |id: &&String| !matches!(self.get(id), None | Some(Commits::Reading));
        ids.iter().filter(done).count()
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
        OFFERED => Some("Press c in the list to add installs to a cleanup.".into()),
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

enum Mark {
    Pass,
    Wait,
    Stop,
}
/// Each thing Botmop looked at before it called this worktree safe to clean.
/// A check that another one hides is left out instead of guessed.
fn checks(r: &Row, report: &Report) -> Vec<(Mark, String)> {
    const GIT: [&str; 8] = [
        "locked",
        "git_operation",
        "unsupported_git_config",
        "submodule",
        "hidden_index",
        "local_changes",
        "head_changed",
        "unverified",
    ];
    let has = |code: &str| r.reasons.iter().any(|c| c == code);
    let mut out = vec![];
    if has("recent") {
        let mut text = idle_label(r.usage.latest, report.scanned_at, report.days);
        let idle = report.scanned_at.saturating_sub(r.usage.latest) / DAY;
        if text != "Unknown activity" && report.days <= 10 {
            let done = idle.min(report.days) as usize;
            let left = report.days as usize - done;
            text = format!("{text} {}{}", "●".repeat(done), "○".repeat(left));
        }
        out.push((Mark::Wait, text));
    } else {
        let idle = report.scanned_at.saturating_sub(r.usage.latest) / DAY;
        let unit = if idle == 1 { "day" } else { "days" };
        out.push((Mark::Pass, format!("Idle {idle} {unit}")));
    }
    out.push(match r.reasons.iter().find(|c| GIT.contains(&c.as_str())) {
        None => (Mark::Pass, "No local changes".into()),
        Some(code) => (
            Mark::Stop,
            match code.as_str() {
                "unverified" => "Could not check Git".into(),
                code => brief(code, r, report),
            },
        ),
    });
    let unseen = has("activity_unavailable");
    out.push(if unseen {
        (Mark::Stop, "Activity unknown".into())
    } else if has("in_use") {
        (Mark::Stop, "In use".into())
    } else {
        (Mark::Pass, "Not in use".into())
    });
    // An app that is only open holds nothing back, and a scan doesn't note
    // it. This check is for an app that holds the worktree.
    if has("app_open") {
        out.push((Mark::Wait, format!("{} open", app_name(r.tree.owner))));
    }
    for code in &r.reasons {
        let code = code.as_str();
        let shown = GIT.contains(&code)
            || matches!(
                code,
                "recent" | "activity_unavailable" | "in_use" | "app_open"
            );
        if code == "session_open" {
            out.push((Mark::Wait, "Open session".into()));
        } else if !shown {
            out.push((Mark::Stop, policy::describe(code).into()));
        }
    }
    out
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
/// Put one part at each end of a line. The right part goes when both don't
/// fit.
fn ends(mut left: Vec<Span<'static>>, right: Vec<Span<'static>>, w: usize) -> Line<'static> {
    let used: usize = left.iter().chain(&right).map(Span::width).sum();
    if used < w {
        left.push(Span::raw(" ".repeat(w - used)));
        left.extend(right);
    }
    Line::from(left)
}
/// Lay items out left to right, and start a new line when one doesn't fit.
fn flow(items: Vec<Vec<Span<'static>>>, gap: &Span<'static>, w: usize) -> Vec<Line<'static>> {
    let mut out = vec![Line::default()];
    for item in items {
        let size: usize = item.iter().map(Span::width).sum();
        let used = out.last().map_or(0, Line::width);
        if used > 0 && used + gap.width() + size > w {
            out.push(Line::default());
        } else if used > 0 {
            out.last_mut().unwrap().push_span(gap.clone());
        }
        out.last_mut().unwrap().spans.extend(item);
    }
    out
}
fn ago(seconds: u64) -> String {
    match seconds {
        s if s >= DAY => format!("{}d ago", s / DAY),
        s if s >= HOUR => format!("{}h ago", s / HOUR),
        s => format!("{}m ago", s / 60),
    }
}
/// A sentence or two in one style, wrapped to the card.
fn prose(text: &str, style: Style, w: usize) -> Vec<Line<'static>> {
    let words = text
        .split(' ')
        .map(|word| vec![span(word.to_owned(), style)]);
    flow(words.collect(), &Span::raw(" "), w)
}
/// Whether a worktree's other files are worth a section of the card: when
/// Botmop cleans nothing here, or when they are a large part of it.
fn other(r: &Row) -> bool {
    let large = r.other_bytes.saturating_mul(4) >= r.usage.estimate();
    r.other_bytes >= LITTLE && (r.outputs.is_empty() || large)
}
/// A section's title, with a rule that runs to the card's edge.
fn heading(title: String, note: Option<String>, w: usize, t: Theme) -> Line<'static> {
    let room = note.as_ref().map_or(0, |n| n.width() + 5);
    let mut line = Line::from(span(clip(&title, w.saturating_sub(room + 3)), t.title));
    if let Some(note) = note {
        line.push_span(span(format!("  ·  {note}"), t.muted));
    }
    let rule = w.saturating_sub(line.width() + 2);
    line.push_span(span(format!("  {}", "─".repeat(rule)), t.edge));
    line
}

/// The folders listed before the rest are only counted.
const FOLDERS: usize = 8;

pub(super) fn lines(
    r: &Row,
    report: &Report,
    commits: Option<&Commits>,
    w: usize,
    t: Theme,
) -> Vec<Line<'static>> {
    let muted = |text: String| Line::from(span(text, t.muted));
    let (tone, icon, text) = state(r, report);
    let badge = span(
        format!(" {icon} {text} "),
        tone.style(t).add_modifier(Modifier::REVERSED),
    );
    let name = label(r);
    let room = w.saturating_sub(badge.width() + 2);
    // A narrow card gives the name a line of its own instead of cutting it.
    let mut out = if name.width() <= room || w >= 70 {
        vec![ends(vec![span(clip(&name, room), t.title)], vec![badge], w)]
    } else {
        vec![Line::from(span(clip(&name, w), t.title)), Line::from(badge)]
    };
    out.push(muted(tail(&human_path(&r.tree.path), w).trim_end().into()));
    // Kept apart from the cleanup status: a folder can be safe to clean in a
    // worktree whose work was never merged.
    if let Some(h) = commits.and_then(Commits::unmerged) {
        let text = format!("▲ {}", unmerged(h));
        let words = text
            .split(' ')
            .map(|word| vec![span(word.to_owned(), t.wait)]);
        out.extend(flow(words.collect(), &Span::raw(" "), w));
    }
    out.push(Line::default());

    let ready = r.bytes("ready");
    let wait = inventory::freed([r], &["ready", "app_open"]).saturating_sub(ready);
    let installs = inventory::offered(&[r]);
    let total = r.usage.estimate();
    let kept = total.saturating_sub(ready + wait + installs);
    let mut parts = vec![(ready, t.accent, "●", "Can clean now")];
    // As in the list, a part that few worktrees have shows only when this
    // one does.
    if wait > 0 {
        parts.push((wait, t.wait, "◷", "After apps quit"));
    }
    if installs > 0 {
        parts.push((installs, t.offer, "↻", "Installs"));
    }
    parts.push((kept, t.muted, "◇", "Not cleaned"));
    let legend = |named: bool| {
        let mut legend = Line::default();
        for &(amount, style, icon, name) in &parts {
            if legend.width() > 0 {
                legend.push_span("    ");
            }
            // A part with nothing in it steps back.
            let (style, figure) = if amount == 0 {
                (t.edge, t.muted)
            } else {
                (style, t.title)
            };
            legend.push_span(span(format!("{icon} "), style));
            if named {
                legend.push_span(span(format!("{name}  "), t.muted));
            }
            legend.push_span(span(bytes(amount), figure));
        }
        legend
    };
    // The names go only when the line has no room for all of them.
    let named = legend(true);
    out.push(if named.width() <= w {
        named
    } else {
        legend(false)
    });
    let bar = parts.iter().map(|p| (p.0, p.1)).collect::<Vec<_>>();
    out.push(meter(&bar, total, w));
    out.push(Line::default());

    let marks = checks(r, report).into_iter().map(|(mark, text)| {
        let (icon, style, words) = match mark {
            Mark::Pass => ("✓", t.accent, t.muted),
            Mark::Wait => ("◷", t.wait, t.title),
            Mark::Stop => ("✕", t.wait, t.title),
        };
        vec![
            span(format!("{icon} "), style),
            span(clip(&text, w.saturating_sub(2)), words),
        ]
    });
    out.extend(flow(marks.collect(), &Span::raw("    "), w));
    out.extend(advice(r, report).map(muted));

    out.push(Line::default());
    let count = Some(r.outputs.len().to_string());
    out.push(heading("Folders".into(), count, w, t));
    if r.outputs.is_empty() {
        out.extend(prose(none(r), t.muted, w));
    }
    let biggest = r.outputs.iter().map(|o| o.usage.estimate()).max();
    for o in r.outputs.iter().take(FOLDERS) {
        let size = o.usage.estimate();
        let (icon, style, status) = match o.reason.as_str() {
            // Its space is shared with copies, so cleaning it alone frees
            // nothing.
            "ready" if size == 0 => ("◇", t.muted, brief("shared_space", r, report)),
            "ready" => ("●", t.accent, "Can clean now".to_owned()),
            "app_open" => (
                "◷",
                t.wait,
                format!("After {} quits", app_name(r.tree.owner)),
            ),
            OFFERED => ("↻", t.offer, brief(OFFERED, r, report)),
            code => ("◇", t.muted, brief(code, r, report)),
        };
        // The whole reason, on a line of its own when the short form beside
        // the folder leaves something out.
        let reason = match o.reason.as_str() {
            "ready" if size > 0 => None,
            "ready" => Some(policy::describe("shared_space")),
            "app_open" | "recent" => None,
            _ => Some(r.why(o)),
        };
        let reason = reason.filter(|full| *full != status);
        let path = safe(&o.path.display().to_string());
        let mut line = Line::from(span(format!("{icon} "), style));
        if w >= 84 {
            line.push_span(tail(&path, 28));
            line.push_span(span(format!("  {}", fit(o.kind.label(), 13)), t.muted));
            line.push_span(span(format!("{:>9}  ", bytes(size)), t.title));
            let share = size as f64 / biggest.unwrap_or(1).max(1) as f64;
            let n = ((share * 10.).round() as usize).clamp(1, 10);
            line.push_span(span("━".repeat(n), style));
            line.push_span(span(format!("{}  ", "─".repeat(10 - n)), t.edge));
            line.push_span(span(clip(&status, w - 68), style));
        } else if w >= 56 {
            let name_w = (w - 15) * 2 / 5;
            line.push_span(tail(&path, name_w));
            line.push_span(span(format!("{:>9}  ", bytes(size)), t.title));
            line.push_span(span(clip(&status, w - 15 - name_w), style));
        } else {
            line.push_span(tail(&path, w.saturating_sub(12)));
            line.push_span(span(format!("{:>10}", bytes(size)), t.title));
            if o.reason != "ready" || size == 0 {
                out.push(line);
                line = Line::from(span(format!("  {}", clip(&status, w - 2)), style));
            }
        }
        out.push(line);
        if let Some(reason) = reason {
            let words = reason
                .split(' ')
                .map(|word| vec![span(word.to_owned(), t.muted)]);
            let lines = flow(words.collect(), &Span::raw(" "), w.saturating_sub(2));
            out.extend(lines.into_iter().map(|mut line| {
                line.spans.insert(0, Span::raw("  "));
                line
            }));
        }
    }
    if r.outputs.len() > FOLDERS {
        out.push(muted(format!(
            "and {} more, listed by botmop explain {}",
            r.outputs.len() - FOLDERS,
            r.id.get(..9).unwrap_or(&r.id)
        )));
    }
    // The rest of the worktree, named when it is where the space is.
    if other(r) {
        out.push(Line::default());
        let size = Some(bytes(r.other_bytes));
        out.push(heading("Other files".into(), size, w, t));
        out.extend(prose(OTHER, t.muted, w));
        let name_w = w.saturating_sub(24).min(40);
        for f in &r.other_folders {
            let path = safe(&f.path.display().to_string());
            let mut line = Line::from(span("◇ ", t.muted));
            line.push_span(tail(&path, name_w));
            line.push_span(span(format!("{:>10}  ", bytes(f.bytes)), t.title));
            let share = f.bytes as f64 / r.other_bytes.max(1) as f64;
            let n = ((share * 10.).round() as usize).clamp(1, 10);
            line.push_span(span("━".repeat(n), t.muted));
            line.push_span(span("─".repeat(10 - n), t.edge));
            out.push(line);
        }
    }

    out.push(Line::default());
    match commits {
        Some(Commits::Read(h)) => {
            let count = Some(h.ahead.to_string());
            out.push(heading(commits_title(r).into(), count, w, t));
            if let Some(mut standing) = h.standing() {
                let style = match h.landed {
                    Some(Landed::Same | Landed::Merged) => Tone::Go.style(t),
                    Some(Landed::Missing) => t.wait,
                    None => t.muted,
                };
                if let Some(place) = h.elsewhere() {
                    standing = format!("{standing} {place}");
                }
                let words = standing
                    .split(' ')
                    .map(|word| vec![span(word.to_owned(), style)]);
                out.extend(flow(words.collect(), &Span::raw(" "), w));
            }
            let id_w = h.commits.iter().map(|c| c.id.width()).max().unwrap_or(0);
            for c in &h.commits {
                let mut line = Line::from(span(format!("{}  ", fit(&c.id, id_w)), t.muted));
                let room = w.saturating_sub(id_w + 2);
                if w >= 50 {
                    let age = ago(report.scanned_at.saturating_sub(c.time));
                    line.push_span(fit(&c.subject, room - 10));
                    line.push_span(span(format!("{age:>10}"), t.muted));
                } else {
                    line.push_span(clip(&c.subject, room));
                }
                out.push(line);
            }
            if h.ahead > h.commits.len() {
                out.push(muted(format!("and {} older", h.ahead - h.commits.len())));
            }
            if h.behind > 0 {
                let plural = if h.behind == 1 { "" } else { "s" };
                out.push(muted(format!(
                    "{} has {} newer commit{plural}.",
                    h.base, h.behind
                )));
            }
        }
        other => {
            out.push(heading("Commits".into(), None, w, t));
            out.push(muted(
                match other {
                    Some(Commits::NoBase) => "No main branch to compare with.",
                    Some(Commits::Failed) => "Could not read the commits.",
                    Some(Commits::Reading | Commits::Read(_)) | None => "◌ Reading the commits",
                }
                .into(),
            ));
        }
    }

    out.push(Line::default());
    let changed = if r.usage.latest == 0 {
        "unknown".into()
    } else {
        date(r.usage.latest)
    };
    let facts = [
        format!("{} worktree", r.tree.owner.label()),
        r.id.get(..9).unwrap_or(&r.id).to_owned(),
        format!("commit {}", r.tree.head.get(..12).unwrap_or(&r.tree.head)),
        format!("Last change {changed}"),
    ];
    let facts = facts.map(|fact| vec![span(clip(&fact, w), t.muted)]);
    out.extend(flow(facts.into(), &span("  ·  ", t.edge), w));
    out
}

/// One worktree's card, drawn under the header.
pub(super) struct Card<'a> {
    pub(super) report: &'a Report,
    pub(super) row: &'a Row,
    /// This worktree's position in the list, and how many the list holds.
    pub(super) place: (usize, usize),
    pub(super) commits: Option<&'a Commits>,
}
impl Card<'_> {
    pub(super) fn draw(&self, f: &mut Frame, area: Rect, t: Theme, offset: &mut usize) {
        let (r, report, place) = (self.row, self.report, self.place);
        let framed = area.height >= 19 && area.width >= 60;
        let [_, mut body, _] =
            Layout::vertical([Length(2), Min(1), Length(if framed { 2 } else { 1 })]).areas(area);
        // Text keeps two columns clear of the frame, or of the scrollbar.
        let w = (body.width as usize).saturating_sub(if framed { 6 } else { 2 });
        let text = lines(r, report, self.commits, w, t);
        let mut page = body;
        if framed {
            // The frame is as tall as what it holds.
            let needed = u16::try_from(text.len() + 2).unwrap_or(u16::MAX);
            body.height = body.height.min(needed);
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
        keys(
            f,
            area,
            t,
            &[
                ("↑↓", if max > 0 { "scroll" } else { "" }),
                ("←→", if place.1 > 1 { "worktrees" } else { "" }),
                ("esc", "back"),
                ("q", "quit"),
            ],
        );
    }
}
