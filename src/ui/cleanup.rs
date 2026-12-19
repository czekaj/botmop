use super::{
    form::{Decision::*, MethodPrompt, review},
    *,
};
use botmop::{
    inventory::{Offer, outermost},
    journal::Target,
};
use std::{
    collections::BTreeMap,
    sync::{Mutex, mpsc},
};
use throbber_widgets_tui::ThrobberState;

pub struct Approved {
    pub ready: Vec<Target>,
    pub waiting: Vec<Target>,
    pub method: Method,
    pub remember: bool,
}
/// What a cleanup is chosen from.
pub(super) struct Batch<'a> {
    pub ready: &'a [Target],
    pub waiting: &'a [Target],
    /// Installs the scan measured and didn't check. They join the list when
    /// the person asks for them.
    pub installs: Vec<Offer>,
    pub explicit: Option<Method>,
    pub saved: Option<Method>,
    /// The worktrees whose commits the main branch lacks, by ID, each with
    /// the line that says so.
    pub unmerged: &'a BTreeMap<String, String>,
}
pub(super) struct Item {
    pub(super) target: Target,
    /// Waits for an app to quit.
    pub(super) later: bool,
    pub(super) selected: bool,
    /// An install that joined beside the folders inside it, because the
    /// person had unselected one of them. Selecting it takes them along.
    pub(super) beside: Option<Offer>,
}
pub(super) struct Folders {
    pub(super) items: Vec<Item>,
    /// Installs that aren't in the list yet.
    installs: Vec<Offer>,
    /// How many installs joined the list and how many Botmop couldn't
    /// verify, once the person asked for them.
    added: Option<(usize, usize)>,
    method_locked: bool,
    pub(super) index: usize,
}
impl Folders {
    pub(super) fn new(
        ready: &[Target],
        waiting: &[Target],
        installs: Vec<Offer>,
        method_locked: bool,
    ) -> Self {
        let item = |later: bool| {
            move |target: &Target| Item {
                target: target.clone(),
                later,
                selected: target.review.is_none(),
                beside: None,
            }
        };
        let items = ready.iter().map(item(false));
        Self {
            items: items.chain(waiting.iter().map(item(true))).collect(),
            installs,
            added: None,
            method_locked,
            index: 0,
        }
    }
    /// Select the row in focus, or take it out of the selection.
    pub(super) fn toggle(&mut self) {
        if let Some(item) = self.items.get_mut(self.index) {
            item.selected ^= true;
        }
        self.absorb();
    }
    /// Select every row, or none.
    pub(super) fn all(&mut self, selected: bool) {
        for item in &mut self.items {
            if !selected || item.target.review.is_none() {
                item.selected = selected;
            }
        }
        self.absorb();
    }
    /// A selected install takes the folders inside it along: cleaning it
    /// removes them, so they leave the list. The row in focus stays in focus.
    fn absorb(&mut self) {
        let chosen = self.items.iter_mut().filter(|item| item.selected);
        let taken: Vec<Offer> = chosen.filter_map(|item| item.beside.take()).collect();
        if taken.is_empty() {
            return;
        }
        let focus = self.items.get(self.index).map(|item| item.target.path());
        self.items
            .retain(|item| !taken.iter().any(|install| install.holds(&item.target)));
        // An install inside it that is still on offer goes with it too.
        self.installs
            .retain(|offer| !taken.iter().any(|install| offer.inside(install)));
        let same = |item: &Item| Some(item.target.path()) == focus;
        let last = self.items.len().saturating_sub(1);
        self.index = self
            .items
            .iter()
            .position(same)
            .unwrap_or(self.index)
            .min(last);
    }
    /// The space of everything in the list. An unselected install stands
    /// beside the folders inside it, and its own figure counts them, so they
    /// count once.
    pub(super) fn listed(&self) -> u64 {
        let installs = || self.items.iter().filter_map(|item| item.beside.as_ref());
        let outer = |item: &&Item| !installs().any(|install| install.holds(&item.target));
        Target::together(self.items.iter().filter(outer).map(|item| &item.target))
    }
    fn chosen(&self) -> impl Iterator<Item = &Item> + Clone {
        self.items.iter().filter(|item| item.selected)
    }
    fn total(&self) -> (usize, u64) {
        let chosen = self.chosen().map(|item| &item.target);
        (chosen.clone().count(), Target::together(chosen))
    }
    /// Where one method is all there is, no step asks for it.
    fn steps(&self) -> &'static [&'static str] {
        if self.method_locked {
            &FIXED_STEPS
        } else {
            &STEPS
        }
    }
    /// Take the answers to a check of the installs. Those that passed join
    /// the list in place of the caches inside them. Those that weren't
    /// checked stay on offer.
    ///
    /// An install joins selected, unless the person had unselected a folder
    /// inside it. Cleaning the install would remove that folder after all. So
    /// their choices stay as they are: the install joins unselected, beside
    /// the folders inside it, and the screen says why.
    pub(super) fn add(&mut self, answers: Vec<Option<Result<Target>>>) {
        let offers = std::mem::take(&mut self.installs);
        let (mut added, mut failed) = self.added.unwrap_or_default();
        // Whether every folder inside an install is selected, as the list is
        // before any install joins it.
        let whole = |offer: &Offer| {
            let inside = |item: &&Item| offer.holds(&item.target);
            self.items.iter().filter(inside).all(|item| item.selected)
        };
        // An install that passed and joins selected takes the installs inside
        // it along, so those neither join the list nor stay on offer. One
        // inside an install that failed, or that joins unselected, still
        // stands by itself.
        let taking: Vec<Offer> = offers
            .iter()
            .zip(&answers)
            .filter(|(offer, answer)| matches!(answer, Some(Ok(_))) && whole(offer))
            .map(|(offer, _)| offer.clone())
            .collect();
        let mut new = vec![];
        for (offer, answer) in offers.into_iter().zip(answers) {
            if taking.iter().any(|outer| offer.inside(outer)) {
                continue;
            }
            match answer {
                None => self.installs.push(offer),
                Some(Err(_)) => failed += 1,
                Some(Ok(target)) => {
                    let same = |o: &Offer| o.tree.path == offer.tree.path && o.path == offer.path;
                    let selected = taking.iter().any(same);
                    if selected {
                        self.items.retain(|item| !offer.holds(&item.target));
                    }
                    new.push(Item {
                        target,
                        later: false,
                        selected,
                        beside: (!selected).then_some(offer),
                    });
                    added += 1;
                }
            }
        }
        let at = self.items.iter().position(|item| item.later);
        let at = at.unwrap_or(self.items.len());
        self.items.splice(at..at, new);
        self.added = Some((added, failed));
        self.index = self.index.min(self.items.len().saturating_sub(1));
    }
    /// What the screen says about installs, when there is something to say.
    fn installs_note(&self, t: Theme, width: usize) -> Option<Line<'static>> {
        let plural = |n: usize| if n == 1 { "install" } else { "installs" };
        // An install inside another one is neither a second install to count
        // nor more space.
        let outer = outermost(&self.installs);
        let n = outer.len();
        if n > 0 {
            let more = botmop::disk::Usage::together(outer.iter().map(|o| &o.usage));
            let mut note = vec![
                span(format!("↻ {n} {}", plural(n)), t.offer),
                span(format!("  ·  up to {}  ·  ", bytes(more)), t.muted),
                span("i", t.accent),
                span(" adds them", t.muted),
            ];
            if width >= 76 {
                note.push(span("  ·  each needs installing again", t.muted));
            }
            return Some(Line::from(note));
        }
        let (added, failed) = self.added?;
        let mut note = match (added, failed) {
            (0, 0) => return None,
            (0, _) => format!("↻ {failed} {} failed a check", plural(failed)),
            (_, 0) => format!("↻ {added} {} added", plural(added)),
            _ => format!(
                "↻ {added} {} added  ·  {failed} failed a check",
                plural(added)
            ),
        };
        // An install takes the folders inside it along, also one the person
        // had unselected. The install is then theirs to select.
        let left = self.items.iter().filter(|item| item.beside.is_some());
        match left.count() {
            0 => {}
            1 => note += "  ·  1 not selected: it holds a folder you unselected",
            left => note += &format!("  ·  {left} not selected: they hold folders you unselected"),
        }
        Some(Line::from(span(
            fit(&note, width).trim_end().to_owned(),
            t.offer,
        )))
    }
    pub(super) fn draw(&self, f: &mut Frame, r: Rect, t: Theme, method: Option<Method>) {
        let (count, total) = self.total();
        let all = self.listed();
        let large = r.height >= 18;
        let wide = r.width >= 66;
        header(f, r, t, "Clean once", tabs(t, self.steps(), 0));
        let y = if large { 3 } else { 2 };
        let [_, heading, bar, note, list, info, _] = Layout::vertical([
            Length(y),
            Length(1),
            Length(1),
            Length(1),
            Min(1),
            Length(if large { 5 } else { 3 }),
            Length(2),
        ])
        .areas(r);
        pair(
            f,
            heading,
            Line::from(vec![
                span(bytes(total), t.accent),
                span(
                    format!(" selected   ·   {count} of {} folders", self.items.len()),
                    t.title,
                ),
            ]),
            Line::from(span(
                method.map_or("Choose method next", Method::label),
                t.muted,
            )),
        );
        let ratio = if all == 0 {
            0.
        } else {
            total as f64 / all as f64
        };
        f.render_widget(gauge(ratio, bar.width, t), bar);
        if let Some(line) = self.installs_note(t, r.width as usize) {
            f.render_widget(line, note);
        }
        let entries = self.items.iter().enumerate().map(|(i, item)| {
            let (target, selected) = (&item.target, item.selected);
            let repo = target
                .tree
                .repo
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            let branch = target
                .tree
                .branch
                .as_deref()
                .unwrap_or(&target.tree.head[..8]);
            let style = if !selected {
                t.muted
            } else if i == self.index {
                t.title
            } else {
                Style::default()
            };
            let title = if !wide && target.review.is_some() {
                format!("Review · {}", target.rel.display())
            } else if wide && target.review.is_none() {
                format!("{repo} / {branch}")
            } else {
                target.rel.display().to_string()
            };
            let mut parts = vec![
                span(
                    if selected { " ✓  " } else { " □  " },
                    if selected { t.accent } else { t.muted },
                ),
                span(
                    fit(&safe(&title), r.width as usize - if wide { 36 } else { 16 }),
                    style,
                ),
            ];
            if wide {
                let (kind, tone) = if target.review.is_some() {
                    ("Check contents", t.wait)
                } else if item.later {
                    ("◷ After app quits", t.wait)
                } else if target.kind.download() {
                    (target.kind.label(), t.offer)
                } else {
                    (target.kind.label(), t.muted)
                };
                parts.push(span(fit(kind, 20), tone));
            }
            parts.push(span(format!("{:>10}", bytes(target.bytes)), style));
            ListItem::new(Line::from(parts))
        });
        let mut state = ListState::default().with_selected(Some(self.index));
        f.render_stateful_widget(
            List::new(entries)
                .highlight_style(t.focus)
                .highlight_symbol("▌"),
            list,
            &mut state,
        );
        let Some(item) = self.items.get(self.index) else {
            // Nothing but installs: none chosen yet, or none that passed.
            let empty = if self.installs.is_empty() {
                "No install passed the check. Esc goes back."
            } else {
                "Nothing is in the list yet. Press i to add the installs."
            };
            f.render_widget(span(empty, t.muted), row(list, 0));
            self.keys(f, r, t, count, method);
            return;
        };
        let target = &item.target;
        if !large && let Some(reason) = &target.review {
            f.render_widget(span(fit(reason, note.width as usize), t.wait), note);
        }
        f.render_widget(
            panel(t, false).title(span(format!(" {} ", target.kind.label()), t.accent)),
            info,
        );
        let inside = inner(info);
        let mut lines = vec![Line::from(span(human_path(&target.path()), t.title))];
        if large {
            let hint = if let Some(why) = &target.review {
                why.as_str()
            } else if item.later {
                "◷ After the app quits  ·  Approval expires in 24 hours."
            } else if item.beside.is_some() {
                "□ Holds a folder you unselected. Selecting this removes that folder too."
            } else if target.kind.download() {
                "↻ Reinstalling may require downloads and scripts."
            } else {
                "✓ Generated files only. The worktree and branch stay."
            };
            lines.push(Line::from(span(hint, t.muted)));
            let shared = target.copies.waiting();
            if shared > 0 {
                lines.push(Line::from(span(
                    format!("Shares {} with copies in other folders.", bytes(shared)),
                    t.muted,
                )))
            }
        }
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inside);
        self.keys(f, r, t, count, method);
    }
    fn keys(&self, f: &mut Frame, r: Rect, t: Theme, count: usize, method: Option<Method>) {
        keys(
            f,
            r,
            t,
            &[
                ("↑↓", "move"),
                ("space", "toggle"),
                (
                    "↵",
                    if count == 0 {
                        ""
                    } else if method.is_some() {
                        "review"
                    } else {
                        "next"
                    },
                ),
                ("q", "quit"),
                (
                    "a",
                    if self.items.iter().any(|i| i.target.review.is_some()) {
                        "verified"
                    } else {
                        "all"
                    },
                ),
                (
                    "i",
                    if self.installs.is_empty() {
                        ""
                    } else {
                        "installs"
                    },
                ),
                (
                    "m",
                    if self.method_locked || count == 0 {
                        ""
                    } else {
                        "method"
                    },
                ),
            ],
        )
    }
}

/// Check the installs someone asked for, a few at a time, and show how far
/// the check is. One it didn't reach has no answer and stays on offer.
fn check(ui: &mut Ui, installs: &[Offer], motion: bool) -> Result<Vec<Option<Result<Target>>>> {
    // The next install to check, or nothing once the person stopped. Taking
    // one and stopping go through the same lock, so no check starts after
    // the screen says it is stopping.
    let next = Mutex::new(Some(0));
    let take = || {
        let mut next = next.lock().unwrap();
        let i = (*next)?;
        *next = Some(i + 1);
        Some((i, installs.get(i)?))
    };
    let stop = || *next.lock().unwrap() = None;
    let mut answers: Vec<Option<Result<Target>>> = installs.iter().map(|_| None).collect();
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        for _ in 0..installs.len().min(4) {
            let (tx, take) = (tx.clone(), &take);
            scope.spawn(move || {
                while let Some((i, offer)) = take() {
                    let _ = tx.send((i, offer.accept()));
                }
            });
        }
        drop(tx);
        let mut spin = ThrobberState::default();
        let (mut frame, mut done) = (0, 0);
        let mut stopping = false;
        let mut latest = String::new();
        let mut watch = || -> Result<()> {
            loop {
                loop {
                    match rx.try_recv() {
                        Ok((i, answer)) => {
                            let offer: &Offer = &installs[i];
                            latest = human_path(&offer.tree.path.join(&offer.path));
                            answers[i] = Some(answer);
                            done += 1;
                        }
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
                    }
                }
                let status = progress::Status {
                    title: "Checking installs".into(),
                    count: Some(format!("{done} of {}", installs.len())),
                    gauge: Some((done as f64 / installs.len() as f64, latest.clone())),
                    key: (!stopping).then_some("stop"),
                    note: stopping.then_some("Stopping after these"),
                };
                ui.terminal
                    .draw(|f| progress::draw(f, ui.theme, &status, &mut spin, frame, motion))?;
                spin.calc_next();
                frame += 1;
                if progress::stopped(progress::tick(motion))? {
                    stop();
                    stopping = true;
                }
            }
        };
        let end = watch();
        // Whatever ended the screen, the checks end with it.
        stop();
        end
    })?;
    Ok(answers)
}

/// What the review says before it asks for the word that starts a cleanup,
/// and that word.
pub(super) fn outline(
    ready: &[Target],
    waiting: &[Target],
    unmerged: &BTreeMap<String, String>,
    method: Method,
    remember: bool,
) -> (&'static str, Vec<String>) {
    let mut lines = Vec::new();
    // What a person could lose by mistaking this for the removal of a
    // worktree comes before everything else.
    let mut named = std::collections::BTreeSet::new();
    for folder in ready.iter().chain(waiting) {
        let id = folder.tree.id();
        if let Some(line) = unmerged.get(&id).filter(|_| named.insert(id.clone())) {
            if lines.is_empty() {
                lines.push("Commits not in the main branch at scan time".to_owned());
            }
            lines.push(format!("  {line}"));
        }
    }
    if !lines.is_empty() {
        lines.push(crate::console::STAYS.into());
        lines.push(String::new());
    }
    for (title, group) in [
        ("Can clean now", ready),
        (
            "Queue for up to 24 hours. Run botmop run after quitting apps.",
            waiting,
        ),
    ] {
        if group.is_empty() {
            continue;
        }
        lines.push(title.to_string());
        for v in group {
            lines.push(format!(
                "  {:>9}  {}",
                bytes(v.bytes),
                human_path(&v.path())
            ));
            if let Some(why) = &v.review {
                lines.push(format!("  Includes all files · {why}"));
            }
        }
        lines.push(String::new());
    }
    let shared = Target::shared(ready.iter().chain(waiting));
    if shared > 0 {
        lines.push(format!("  {:>9}  {}", bytes(shared), SHARED));
        lines.push(String::new());
    }
    let (phrase, impact) = match method {
        Method::Trash => ("TRASH", "Space stays in use until Trash is emptied."),
        Method::Permanent => (
            "CLEAN",
            "Any edits inside these folders will be lost. No undo.",
        ),
    };
    lines.push(impact.to_owned());
    if remember {
        lines.push(format!("New default  ·  {}", method.label()))
    }
    if ready.iter().chain(waiting).any(|v| v.kind.download()) {
        lines.push("Reinstallation may require downloads and scripts.".into());
    }
    lines.push(crate::console::UNSEEN.into());
    (phrase, lines)
}

#[derive(Clone, Copy)]
enum Stage {
    Folders,
    Method,
    Review,
}

pub(super) fn pick(ui: &mut Ui, batch: Batch, motion: bool) -> Result<form::Decision<Approved>> {
    let Batch {
        ready,
        waiting,
        installs,
        explicit,
        saved,
        unmerged,
    } = batch;
    let locked = explicit.is_some() || !cfg!(target_os = "macos");
    let mut folders = Folders::new(ready, waiting, installs, locked);
    let mut stage = Stage::Folders;
    let mut chosen = explicit.or(saved);
    if let Some(method) = chosen {
        method.supported()?;
    }
    if !cfg!(target_os = "macos") {
        chosen = Some(Method::Permanent)
    }
    let mut remember = false;
    let mut picked = false;
    loop {
        let (count, total) = folders.total();
        match stage {
            Stage::Folders => {
                let key = ui.key(|f, r, t| folders.draw(f, r, t, chosen))?;
                if move_by(key, &mut folders.index, folders.items.len(), 7) {
                    continue;
                }
                match key {
                    Key::Null | Key::Char('q') => return Ok(Cancel),
                    Key::Esc => return Ok(Back),
                    Key::Char(' ') => folders.toggle(),
                    Key::Char('a') => folders.all(
                        folders
                            .items
                            .iter()
                            .any(|i| !i.selected && i.target.review.is_none()),
                    ),
                    Key::Char('i' | 'I') if !folders.installs.is_empty() => {
                        let answers = check(ui, &folders.installs, motion)?;
                        folders.add(answers)
                    }
                    Key::Char('m' | 'M') if count > 0 && !folders.method_locked => {
                        stage = Stage::Method
                    }
                    Key::Enter if count > 0 => {
                        stage = if chosen.is_none() {
                            Stage::Method
                        } else {
                            Stage::Review
                        }
                    }
                    _ => {}
                }
            }
            Stage::Method => {
                let names = folders
                    .chosen()
                    .map(|item| item.target.rel.display().to_string())
                    .collect::<Vec<_>>();
                let scope = format!(
                    "{count} {}  ·  {}",
                    if count == 1 { "folder" } else { "folders" },
                    names.join("   +   ")
                );
                let mut prompt = MethodPrompt {
                    title: "Clean once",
                    scope: &scope,
                    total: Some(total),
                    saved,
                    current: chosen.unwrap_or(Method::Trash),
                    remember: if picked { remember } else { saved.is_none() },
                    can_save: true,
                };
                match prompt.run(ui)? {
                    Back => stage = Stage::Folders,
                    Cancel => return Ok(Cancel),
                    Next((method, save)) => {
                        chosen = Some(method);
                        remember = save;
                        picked = true;
                        stage = Stage::Review
                    }
                }
            }
            Stage::Review => {
                let method = chosen.expect("method selected before review");
                let group = |later: bool| -> Vec<Target> {
                    let chosen = folders.chosen().filter(|item| item.later == later);
                    chosen.map(|item| item.target.clone()).collect()
                };
                let (ready, waiting) = (group(false), group(true));
                let (phrase, lines) = outline(&ready, &waiting, unmerged, method, remember);
                let summary = format!(
                    "{}  ·  {}  ·  {count} {}",
                    method.label(),
                    bytes(total),
                    if count == 1 { "folder" } else { "folders" }
                );
                let steps = Some(folders.steps());
                match review(ui, "Clean once", phrase, &summary, &lines, steps)? {
                    Back => {
                        stage = if picked {
                            Stage::Method
                        } else {
                            Stage::Folders
                        }
                    }
                    Cancel => return Ok(Cancel),
                    Next(()) => {
                        return Ok(Next(Approved {
                            ready,
                            waiting,
                            method,
                            remember,
                        }));
                    }
                }
            }
        }
    }
}
