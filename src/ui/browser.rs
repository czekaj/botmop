use super::*;
use crate::automatic::World;
use crate::console::{days as days_label, label, unmerged_brief, unmerged_short};
use anyhow::Context;
use automatic::{Automatic, Banner, Flow};
use botmop::{
    copies,
    disk::Usage,
    git::{Comparisons, History},
    inventory::{self, Report, Row, Scan},
    journal::{self, Target},
    maintenance::Checkout,
    progress::{self as work, Progress, State, Step},
};
use projects::Group;
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::{Arc, atomic::Ordering::Relaxed},
};
use throbber_widgets_tui::ThrobberState;
use unicode_width::UnicodeWidthStr;

/// Someone or something works in a worktree with one of these reasons.
const ACTIVE: [&str; 4] = ["in_use", "session_open", "chat_open", "app_open"];

#[derive(Default)]
enum Order {
    #[default]
    Size,
    State,
    Age,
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
    order: Order,
    pub(super) project: Option<PathBuf>,
    pub(super) index: usize,
    offset: usize,
    pub(super) excluded: BTreeSet<String>,
    /// How many worktrees are checked, and how many there are, until all are.
    pub(super) checking: Option<(usize, usize)>,
    /// Which one is being checked, and how far that is.
    pub(super) now: Option<String>,
    /// Follow the selected checkout as results arrive. Until the first
    /// selection, show the top of the list.
    anchor: Option<String>,
    /// What the list says about automatic cleanup.
    pub(super) banner: Banner,
    /// What just happened there.
    pub(super) notice: Option<String>,
}

impl Browser {
    pub(super) fn cycle_order(&mut self) {
        self.order = match self.order {
            Order::Size => Order::State,
            Order::State => Order::Age,
            Order::Age => Order::Size,
        };
    }

    pub(super) fn follow(&mut self, rows: &[&Row]) {
        self.anchor = rows.get(self.index).map(|row| row.id.clone());
    }

    pub(super) fn group(&self, row: &Row) -> Group {
        let commits = self.commits.get(&row.id);
        if row.is_waiting() {
            Group::Checking
        } else if commits.and_then(|c| c.finished(row)).is_some() {
            Group::Finished
        } else if self.cleanable(&[row]) {
            Group::Folders
        } else if row.reasons.iter().any(|s| ACTIVE.contains(&s.as_str())) {
            Group::Active
        } else if row.reasons.iter().any(|s| s == "local_changes")
            || commits.and_then(card::Commits::unmerged).is_some()
        {
            Group::Changes
        } else if row.reasons.iter().any(|s| s == "recent") {
            Group::Recent
        } else if matches!(commits, Some(card::Commits::Reading)) {
            Group::Checking
        } else {
            Group::Other
        }
    }

    pub(super) fn rows<'a>(&mut self, report: &'a Report) -> Vec<&'a Row> {
        let needle = self.search.to_lowercase();
        let mut rows = report
            .rows
            .iter()
            .filter(|r| {
                self.project
                    .as_ref()
                    .is_none_or(|path| path == &r.tree.repo)
            })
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
        match self.order {
            Order::Size => rows.sort_by_key(|r| (r.is_waiting(), Reverse(r.usage.estimate()))),
            Order::Age => rows.sort_by_key(|r| (r.is_waiting(), r.usage.latest)),
            Order::State => {
                rows.sort_by_cached_key(|r| (self.group(r), Reverse(r.usage.estimate())))
            }
        }
        if let Some(id) = &self.anchor {
            if let Some(at) = rows.iter().position(|r| r.id == *id) {
                self.index = at;
            } else {
                self.anchor = None;
            }
        }
        self.index = self.index.min(rows.len().saturating_sub(1));
        rows
    }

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
        let title = match self.order {
            Order::Size => "Worktrees",
            Order::State => "By state",
            Order::Age => "Oldest first",
        };
        let progress = span(checking, t.muted);
        if let Some((done, total)) = self.checking
            && total > 0
            && area.width >= 64
        {
            header(f, area, t, title, Line::default());
            let [_, meter] = Layout::horizontal([Min(0), Length(38)]).areas(row(area, 0));
            f.render_widget(gauge(done as f64 / total as f64, t).label(progress), meter);
        } else {
            header(f, area, t, title, Line::from(progress));
        }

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
            Line::from(if report.rows.is_empty() {
                span("No worktrees", t.muted)
            } else {
                span("No matches. Esc clears the filter.", t.wait)
            })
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
        let mut top = if tall { 3 } else { 2 };
        let width = area.width as usize;
        let mut under = None;
        match &self.banner {
            // The keys at the bottom have it in a short window.
            Banner::Hidden => {}
            Banner::Off | Banner::On(_) if !tall => {}
            Banner::Off => under = Some(("Turn on automatic cleanup".into(), String::new())),
            Banner::On(more) => under = Some(("Automatic cleanup is on".into(), more.clone())),
            Banner::Work(text, more) => under = Some((text.clone(), more.clone())),
            Banner::Trouble(text, fix) => {
                let text = Paragraph::new(span(safe(text), t.wait)).wrap(Wrap { trim: true });
                let height = text.line_count(area.width.saturating_sub(3)) as u16;
                let start = top - 1;
                f.render_widget(span(" ! ", t.wait), row(area, start));
                let place = Rect::new(area.x + 3, area.y + start, area.width - 3, height);
                f.render_widget(text, place.intersection(area));
                let fix = Line::from(vec![span(" r ", t.accent), span(*fix, t.title)]);
                f.render_widget(fix, row(area, start + height));
                top = start + height + if tall { 2 } else { 1 };
            }
        }
        let status_width = if width >= 62 { 22 } else { 0 };
        // A narrow window needs its other line for the status.
        let note = report.notes.first().filter(|_| status_width == 0);
        let foot = if tall { 4 } else { 2 } + u16::from(note.is_some());
        let head = top + 2 + u16::from(under.is_some());
        let [_, list, foot] = Layout::vertical([Length(head), Min(1), Length(foot)]).areas(area);
        f.render_widget(prompt, row(area, top));
        if let Some((text, more)) = under {
            let mut line = Line::from(vec![span(" a ", t.accent), span(text, t.title)]);
            if !more.is_empty() {
                line.push_span(span(format!("  ·  {more}"), t.muted));
            }
            f.render_widget(line, row(area, top + 1));
        }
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
            let finished = !skipped && commits.and_then(|c| c.finished(r)).is_some();
            let narrow_finished = status_width == 0 && finished;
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
        } else if let Some(notice) = &self.notice {
            safe(notice)
        } else if !self.search.is_empty() {
            format!("Filter   {}    esc clears", self.search)
        } else if let Some(path) = &self.project {
            format!("esc all   {}", human_path(path))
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
            } else {
                report.notes.first().cloned().unwrap_or_default()
            }
        } else {
            String::new()
        };
        // Until every worktree has its row, say which one takes so long.
        let info = match &self.now {
            Some(now) if self.notice.is_none() && !self.editing => now.clone(),
            _ => info,
        };
        f.render_widget(span(fit(&info, width), t.muted), row(foot, u16::from(tall)));
        if let Some(note) = note {
            f.render_widget(
                span(fit(note, width), t.wait),
                row(foot, 1 + u16::from(tall)),
            );
        }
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
                    (
                        "a",
                        match self.banner {
                            Banner::Off | Banner::On(_) if !tall => "automatic",
                            _ => "",
                        },
                    ),
                    ("s", "sort"),
                    ("p", "projects"),
                    ("/", "find"),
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
    /// For the screens of automatic cleanup.
    pub world: Option<World>,
}

/// How a visit to the list ended.
pub enum Outcome {
    /// With what is left to say in the terminal.
    Quit(Option<String>),
    /// The person approved these folders, from a list of this time.
    Clean(cleanup::Approved, u64),
    Remove(Vec<Checkout>, u64),
    /// There was no worktree to list.
    Empty(Report),
}

/// What goes for good, and what a person can still bring back.
fn review_notes(width: u16, kept: &str) -> (&'static str, String) {
    let goes = match width {
        61.. => "Deletes builds and everything in node_modules. Branches stay.",
        44.. => "Deletes builds, node_modules. Branches stay.",
        _ => "Deletes builds and node_modules.",
    };
    let stays = if width >= 60 {
        format!("Keeps other local files, such as .env, for {kept}.")
    } else {
        format!("Keeps local files for {kept}.")
    };
    (goes, stays)
}
/// What happens to the packages someone is patching with pnpm or Bun. The rest
/// of `node_modules` goes, so nobody would expect these to come back.
pub(super) fn patches_note(rows: &[&Row], kept: &str) -> Option<String> {
    let patches: Vec<_> = rows.iter().flat_map(|r| &r.patches).collect();
    Some(match patches[..] {
        [] => return None,
        [one] => format!(
            "Keeps your changes to {} for {kept}.",
            safe(&one.display().to_string())
        ),
        _ => format!(
            "Keeps your changes to {} packages for {kept}.",
            patches.len()
        ),
    })
}
/// What someone has to know when a removal can leave out some of their changes in
/// `node_modules`. The whole line has to fit, because nothing brings them back.
pub(super) fn left_out_note(rows: &[&Row], width: u16) -> Option<&'static str> {
    if rows.iter().all(|r| r.left_out.is_empty()) {
        return None;
    }
    let others = rows.iter().any(|r| !r.patches.is_empty());
    Some(match (width, others) {
        (78.., true) => {
            "Your other edits in node_modules may not be copied and would be gone for good."
        }
        (78.., false) => "Your edits in node_modules may not be copied and would be gone for good.",
        (49.., true) => "Other edits in node_modules may be gone for good.",
        (44.., _) => "Edits in node_modules may be gone for good.",
        _ => "Edits in node_modules may be lost.",
    })
}
/// The page that asks before whole worktrees go.
pub(super) struct Removal<'a> {
    pub(super) rows: &'a [(&'a Row, &'a History)],
    /// How long Botmop keeps the local files, such as `30 days`.
    pub(super) kept: &'a str,
    pub(super) notes: &'a [String],
}
impl Removal<'_> {
    /// Returns how far the list can scroll.
    pub(super) fn draw(&self, f: &mut Frame, area: Rect, t: Theme, offset: &mut usize) -> usize {
        let Self { rows, kept, notes } = self;
        let total = Usage::together(rows.iter().map(|(row, _)| &row.usage));
        let noun = if rows.len() == 1 {
            "worktree"
        } else {
            "worktrees"
        };
        let summary = format!("Remove {} {noun} · {}?", rows.len(), bytes(total));
        header(f, area, t, "Remove worktrees", Line::default());
        let (goes, stays) = review_notes(area.width, kept);
        let found: Vec<_> = rows.iter().map(|(row, _)| *row).collect();
        let patches = patches_note(&found, kept).map(|text| (text, t.muted));
        let left_out = left_out_note(&found, area.width).map(|text| (text.into(), t.danger));
        let notes = notes.iter().map(|text| (text.clone(), t.wait));
        let more: Vec<_> = patches.into_iter().chain(left_out).chain(notes).collect();
        let tall = area.height >= 16;
        let [_, intro, content, _] = Layout::vertical([
            Length(if tall { 3 } else { 2 }),
            Length(if tall { 5 } else { 3 } + more.len() as u16),
            Min(1),
            Length(if tall { 2 } else { 1 }),
        ])
        .areas(area);
        f.render_widget(span(summary, t.title), row(intro, 0));
        let note = if tall { 2 } else { 1 };
        f.render_widget(span(goes, t.danger), row(intro, note));
        f.render_widget(span(stays, t.muted), row(intro, note + 1));
        for (at, (text, style)) in (note + 2..).zip(more) {
            let text = fit(&text, area.width.into());
            f.render_widget(span(text, style), row(intro, at));
        }
        let lines = rows
            .iter()
            .map(|(r, h)| {
                // The note above can't say which of them it means. A long path
                // would push this out of the window if it came after that.
                let lost = !r.left_out.is_empty() && rows.len() > 1;
                Line::from(vec![
                    span(if lost { "edits may be lost  ·  " } else { "" }, t.danger),
                    span(human_path(&r.tree.path), Style::default()),
                    span(
                        format!("  ·  {}  ·  {}", safe(&h.base), bytes(r.usage.estimate())),
                        t.muted,
                    ),
                ])
            })
            .collect();
        let last = scroll(f, content, t, lines, offset);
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
        last
    }
}
/// Read the installs that the scan left unread, and add those rows to the ones
/// that were `read`. Whether that got to the end. It can take a while, so the
/// screen shows how far it is.
fn read_installs(
    ui: &mut Ui,
    rows: &[(&Row, &History)],
    read: &mut BTreeMap<String, Row>,
    motion: bool,
) -> Result<bool> {
    let unread = rows.iter().map(|(row, _)| *row);
    let unread = unread.filter(|row| !row.unread.is_empty() && !read.contains_key(&row.id));
    let mut unread: Vec<_> = unread.cloned().collect();
    if unread.is_empty() {
        return Ok(true);
    }
    let items = unread
        .iter()
        .map(|row| work::Item::new(&row.tree, row.usage.estimate(), (&row.usage).into()));
    let progress = &Arc::new(Progress::new(items.collect()));
    let words = super::progress::Words {
        head: "Remove worktrees",
        title: "Looking for your edits in node_modules".into(),
        safe: "Nothing is removed before you confirm.".into(),
    };
    let whole = std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let _shown = work::show(progress);
            // Each one takes several cores already.
            unread.iter_mut().all(|row| {
                let turn = work::turn(&row.tree, None);
                work::step(Step::Compare);
                let read = row.read_installs().is_ok();
                if read {
                    turn.end(State::Checked);
                }
                read
            })
        });
        let shown = super::progress::list(ui, motion, &words, progress, || !reader.is_finished());
        // Whatever ended the screen, the reading ends with it.
        progress.stop.store(true, Relaxed);
        let whole = reader.join().expect("reading the installs panicked");
        shown.map(|()| whole)
    })?;
    let done = unread.into_iter().filter(|row| row.unread.is_empty());
    read.extend(done.map(|row| (row.id.clone(), row)));
    Ok(whole)
}
/// The list is frozen while this screen is open. One confirmation covers the
/// displayed count, even when the paths span more than one page.
fn checkout_review(
    ui: &mut Ui,
    rows: &[(&Row, &History)],
    read: &mut BTreeMap<String, Row>,
    days: u64,
    notes: &[String],
    motion: bool,
) -> Result<form::Decision<Vec<Checkout>>> {
    use form::Decision::{Back, Cancel, Next};
    if !read_installs(ui, rows, read, motion)? {
        return Ok(Back);
    }
    let rows = rows
        .iter()
        .map(|&(row, h)| (read.get(&row.id).unwrap_or(row), h));
    let rows = &rows.collect::<Vec<_>>();
    let kept = &days_label(copies::limit(&journal::location()?)?);
    let page = Removal { rows, kept, notes };
    let mut offset = 0;
    loop {
        let mut last = 0;
        let key = ui.key(|f, area, t| last = page.draw(f, area, t, &mut offset))?;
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

/// Open the list as soon as the worktrees are known, and fill each row in when
/// its check ends. Only completed rows can enter review.
pub fn browse(scan: &dyn Fn() -> Result<Scan>, motion: bool, start: Start) -> Result<Outcome> {
    let dir = journal::location()?;
    let cache = std::sync::Arc::new(Comparisons::load(&dir));
    let result = show(scan, motion, start, cache.clone());
    cache.save(&dir);
    result
}

fn show(
    look: &dyn Fn() -> Result<Scan>,
    motion: bool,
    mut start: Start,
    cache: std::sync::Arc<Comparisons>,
) -> Result<Outcome> {
    let scan = look()?;
    let mut auto = start.world.take().map(Automatic::new).transpose()?;
    let mut ui = Ui::open()?;
    let mut b = Browser {
        when_quiet: start.when_quiet,
        ..Default::default()
    };
    b.commits.cache = cache;
    let mut spin = ThrobberState::default();
    let mut frame = 0;
    let mut quit = false;
    let mut view = Report::new(vec![], vec![], &scan.options);
    let mut listed = false;
    let mut overview = false;
    let mut selected_project: Option<PathBuf> = None;
    let mut scan = Some(scan);
    let mut again = false;
    // The rows whose installs were read for the page that asks.
    let mut read = BTreeMap::new();
    loop {
        if std::mem::take(&mut again) {
            read.clear();
            scan = Some(look()?);
            if let Some(auto) = &mut auto {
                auto.gone.clear();
            }
            listed = false;
            view.rows.clear();
            b.index = 0;
            b.anchor = None;
        }
        if let Some(live) = &mut scan {
            let checked = live.poll()?;
            let tally = &mut live.tally;
            view.notes.clone_from(&tally.notes);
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
            }
            if tally.finished() {
                view = Report {
                    notes: view.notes,
                    ..Report::new(view.rows, tally.warnings(), &live.options)
                };
                scan = None;
                (b.checking, b.now) = (None, None);
                b.commits.limit = 6;
                if view.rows.is_empty() && !auto.as_ref().is_some_and(|a| a.on() || a.active()) {
                    return Ok(Outcome::Empty(view));
                }
            } else {
                b.checking = tally.trees.as_ref().map(|t| (tally.checked, t.len()));
                b.now = crate::live::now(&live.progress);
            }
        }
        if let Some(auto) = &auto {
            view.rows.retain(|r| !auto.gone.contains(&r.id));
        }
        let report = &view;
        if let Some(auto) = auto.as_mut().filter(|a| a.active()) {
            let mut flow = auto.poll()?;
            if flow == Flow::Stay {
                let live = scan.is_some();
                let wait = auto.wait(motion).or(live.then(|| progress::tick(motion)));
                let key = ui.turn(wait, &mut |f, area, t| {
                    auto.draw(f, area, t, &report.rows, live, motion)
                })?;
                if let Some(key) = key {
                    flow = auto.key(key, &report.rows, live)?;
                }
            }
            again = match flow {
                Flow::Quit => break,
                Flow::Stay => false,
                Flow::Scan => true,
                Flow::List => {
                    b.notice = auto.notice.take();
                    std::mem::take(&mut auto.changed)
                }
            };
            continue;
        }
        if let Some(auto) = &mut auto {
            if quit && auto.quits() {
                break;
            }
            quit = false;
            if auto.poll()? == Flow::Quit {
                break;
            }
            // Worktrees that went back meanwhile belong in the list again.
            again = std::mem::take(&mut auto.changed);
            if again || auto.active() {
                continue;
            }
            b.notice = auto.notice.take().or(b.notice);
            b.banner = auto.banner(&report.rows);
        } else if quit {
            break;
        }
        if let Some(live) = scan.as_ref().filter(|_| report.rows.is_empty()) {
            let status = progress::Status::of(&live.tally, &live.progress);
            ui.terminal
                .draw(|f| progress::draw(f, ui.theme, &status, &mut spin, frame, motion))?;
            spin.calc_next();
            frame += 1;
            quit = progress::stopped(progress::tick(motion))?;
            continue;
        }
        let reading = b.commits.poll();
        let wait = (scan.is_some() || reading).then(|| progress::tick(motion));
        let wait = wait.or(auto.as_ref().and_then(|a| a.wait(motion)));
        if overview {
            let projects = projects::Chart::new(&report.rows, &b, selected_project.as_deref());
            let Some(key) = ui.turn(wait, &mut |f, area, t| projects.draw(f, area, t))? else {
                continue;
            };
            match key {
                Key::Null | Key::Char('q') => quit = true,
                Key::Esc | Key::Char('p') => overview = false,
                Key::Enter => {
                    b.project = projects.selected();
                    b.search.clear();
                    b.index = 0;
                    b.anchor = None;
                    overview = false;
                }
                _ => selected_project = projects.step(key),
            }
            continue;
        }
        let rows = b.rows(report);
        if b.details
            && let Some(r) = rows.get(b.index)
        {
            b.commits.want(&r.tree, true);
        }
        let Some(key) = ui.turn(wait, &mut |f, r, t| b.draw(f, r, t, report, &rows))? else {
            continue;
        };
        if key == Key::Null {
            quit = true;
            continue;
        }
        b.notice = None;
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
            b.anchor = None;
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
                b.follow(&rows);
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
                b.follow(&rows);
            }
            continue;
        }
        // Only one of these can move worktrees at a time.
        let working = auto.as_ref().is_some_and(Automatic::working);
        if working && matches!(key, Key::Char('w' | 'c' | 'C')) {
            b.notice =
                Some("Botmop is still moving worktrees. Press a to see how far it is.".into());
            continue;
        }
        match key {
            Key::Char('q') => quit = true,
            Key::Esc if b.details => b.details = false,
            Key::Esc if !b.search.is_empty() => b.search.clear(),
            Key::Esc => b.project = None,
            Key::Char('a') if !b.details => {
                if let Some(auto) = &mut auto {
                    auto.open();
                }
            }
            Key::Char('r') if !b.details => {
                if let Some(auto) = &mut auto {
                    auto.repair();
                }
            }
            Key::Char('p') if !b.details => {
                selected_project = b.project.clone();
                overview = true;
            }
            Key::Enter if rows.get(b.index).is_some_and(|r| !r.is_waiting()) => {
                b.details = !b.details;
                b.expanded = false;
                b.follow(&rows);
                b.offset = 0
            }
            Key::Char('w') => {
                let finished = b.finished(&rows);
                if finished.is_empty() {
                    continue;
                }
                let (days, notes) = (report.days, &report.notes);
                match checkout_review(&mut ui, &finished, &mut read, days, notes, motion)? {
                    form::Decision::Next(plan) => {
                        return Ok(Outcome::Remove(plan, report.scanned_at));
                    }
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
                // Folders keep their checkout, so the screen opens without
                // waiting for Git. The commits of these worktrees come first
                // now, and the review shows each answer when it's there.
                let trees: Vec<_> = included.iter().map(|r| &r.tree).collect();
                b.commits.refresh(&trees);
                let mut commits = || {
                    let reading = b.commits.poll();
                    let note = |r: &&Row| Some((r.tree.id(), b.commits.note(r)?));
                    let notes: BTreeMap<_, _> = included.iter().filter_map(note).collect();
                    (notes, reading)
                };
                let batch = cleanup::Batch {
                    ready: &ready,
                    waiting: &waiting,
                    installs,
                    explicit: start.explicit,
                    saved: start.saved,
                    commits: &mut commits,
                    notes: &report.notes,
                };
                match cleanup::pick(&mut ui, batch, motion)? {
                    form::Decision::Next(batch) => {
                        return Ok(Outcome::Clean(batch, report.scanned_at));
                    }
                    form::Decision::Cancel => break,
                    form::Decision::Back => {}
                }
            }
            Key::Char('/') if !b.details => b.editing = true,
            Key::Char('s') if !b.details => b.cycle_order(),
            Key::Char(' ') if !b.details && !rows.is_empty() => {
                let id = &rows[b.index].id;
                if !b.excluded.remove(id) {
                    b.excluded.insert(id.clone());
                }
                b.follow(&rows);
            }
            _ => {}
        }
    }
    drop(ui);
    Ok(Outcome::Quit(auto.and_then(|a| a.farewell())))
}
