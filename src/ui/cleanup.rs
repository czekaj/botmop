use super::{
    form::{Decision::*, MethodPrompt, review},
    *,
};
use crate::automatic::count;
use botmop::{
    inventory::{Offer, outermost},
    journal::Target,
    progress::{self as work, Progress, State, Step},
};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, atomic::Ordering::Relaxed, mpsc},
};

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
    /// What the review says about each worktree's commits as of now, by the
    /// worktree's ID, and whether Git still reads some. Git goes on with that
    /// while the screen is open, and the screen never waits for it.
    pub commits: &'a mut dyn FnMut() -> (BTreeMap<String, String>, bool),
    /// What the list doesn't know, such as chats Botmop can't read.
    pub notes: &'a [String],
}
pub(super) struct Item {
    pub(super) target: Target,
    /// Waits for an app to quit.
    pub(super) later: bool,
    pub(super) selected: bool,
    /// For an install that joined the list.
    install: Option<Install>,
}
/// Cleaning an install removes the folders inside it too. While it is
/// selected they aren't in the list, and they come back with it unselected.
struct Install {
    offer: Offer,
    /// The rows it took along, as they were.
    inside: Vec<Item>,
    /// Installs inside it that were still on offer, or would be without it.
    offers: Vec<Offer>,
    /// It joined unselected, because it holds a folder the person had
    /// unselected, and they haven't selected it since.
    held_back: bool,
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
                install: None,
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
        self.change(|folders| {
            if let Some(item) = folders.items.get_mut(folders.index) {
                item.selected ^= true;
            }
        });
    }
    /// Select every row, or none.
    pub(super) fn all(&mut self, selected: bool) {
        self.change(|folders| {
            loop {
                for item in &mut folders.items {
                    if !selected || item.target.review.is_none() {
                        item.selected = selected;
                    }
                }
                // The rows an unselected install gives back are to be
                // unselected too.
                if selected || !folders.release() {
                    break;
                }
            }
        });
    }
    /// Make a change to the rows. Then have the unselected installs give back
    /// what they had taken along, and the selected ones take what is inside
    /// them. The row in focus stays in focus.
    fn change(&mut self, change: impl FnOnce(&mut Self)) {
        let focus = self.items.get(self.index).map(|item| item.target.path());
        change(self);
        while self.release() {}
        while self.take() {}
        let same = |item: &Item| Some(item.target.path()) == focus;
        let last = self.items.len().saturating_sub(1);
        let at = self.items.iter().position(same);
        self.index = at.unwrap_or(self.index).min(last);
    }
    /// Put the rows inside each unselected install back below it, with the
    /// selection they had. Whether any came back.
    fn release(&mut self) -> bool {
        let mut any = false;
        for i in (0..self.items.len()).rev() {
            let item = &mut self.items[i];
            let Some(install) = item.install.as_mut().filter(|_| !item.selected) else {
                continue;
            };
            self.installs.append(&mut install.offers);
            let rows = std::mem::take(&mut install.inside);
            any |= !rows.is_empty();
            self.items.splice(i + 1..i + 1, rows);
        }
        any
    }
    /// Have one selected install take the rows inside it out of the list, and
    /// the installs inside it that are still on offer. Whether one did.
    fn take(&mut self) -> bool {
        let takes = |item: &Item| {
            let install = item.install.as_ref().filter(|_| item.selected);
            install.is_some_and(|Install { offer, .. }| {
                self.items.iter().any(|item| offer.holds(&item.target))
                    || self.installs.iter().any(|inner| inner.inside(offer))
            })
        };
        let Some(i) = self.items.iter().position(takes) else {
            return false;
        };
        let mut item = self.items.remove(i);
        let install = item.install.as_mut().unwrap();
        // Rows above it that go make its place move up.
        let holds = |row: &Item| install.offer.holds(&row.target);
        let above = self.items[..i].iter().filter(|row| holds(row)).count();
        let (inside, rest) = std::mem::take(&mut self.items).into_iter().partition(holds);
        self.items = rest;
        let inner = |offer: &Offer| offer.inside(&install.offer);
        let (offers, rest) = std::mem::take(&mut self.installs)
            .into_iter()
            .partition(inner);
        self.installs = rest;
        install.inside.extend::<Vec<_>>(inside);
        install.offers.extend::<Vec<_>>(offers);
        install.held_back = false;
        self.items.insert(i - above, item);
        true
    }
    /// Whether an install is unselected while the list has a folder inside it
    /// that is unselected too. Selecting the install would remove that one.
    fn beside(&self, item: &Item) -> bool {
        let install = item.install.as_ref().filter(|_| !item.selected);
        install.is_some_and(|Install { offer, .. }| {
            let mut rows = self.items.iter();
            rows.any(|row| !row.selected && offer.holds(&row.target))
        })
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
        // it along, so those don't join the list. They are on offer again once
        // it is unselected. One inside an install that failed, or that joins
        // unselected, still stands by itself.
        let taking: Vec<Offer> = offers
            .iter()
            .zip(&answers)
            .filter(|(offer, answer)| matches!(answer, Some(Ok(_))) && whole(offer))
            .map(|(offer, _)| offer.clone())
            .collect();
        let mut new = vec![];
        for (offer, answer) in offers.into_iter().zip(answers) {
            if taking.iter().any(|outer| offer.inside(outer)) {
                self.installs.push(offer);
                continue;
            }
            match answer {
                None => self.installs.push(offer),
                Some(Err(_)) => failed += 1,
                Some(Ok(target)) => {
                    let same = |o: &Offer| o.tree.path == offer.tree.path && o.path == offer.path;
                    let selected = taking.iter().any(same);
                    let (inside, offers) = (vec![], vec![]);
                    new.push(Item {
                        target,
                        later: false,
                        selected,
                        install: Some(Install {
                            offer,
                            inside,
                            offers,
                            held_back: !selected,
                        }),
                    });
                    added += 1;
                }
            }
        }
        let at = self.items.iter().position(|item| item.later);
        let at = at.unwrap_or(self.items.len());
        self.change(|folders| {
            folders.items.splice(at..at, new);
        });
        self.added = Some((added, failed));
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
            let note = vec![
                span(format!("↻ {n} {}", plural(n)), t.offer),
                span(format!("  ·  up to {}", bytes(more)), t.muted),
            ];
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
        let held_back = |item: &&Item| item.install.as_ref().is_some_and(|i| i.held_back);
        let left = self.items.iter().filter(held_back);
        let left = left.filter(|item| self.beside(item));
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
        let large = r.height >= 17;
        let wide = r.width >= 66;
        header(f, r, t, "Clean once", tabs(t, self.steps(), 0));
        let [_, heading, note, _, list, _, info, _] = Layout::vertical([
            Length(if large { 3 } else { 2 }),
            Length(1),
            Length(1),
            Length(u16::from(large)),
            Min(1),
            Length(u16::from(large)),
            Length(if large { 3 } else { 2 }),
            Length(if large { 2 } else { 1 }),
        ])
        .areas(r);
        let mut selected = Line::from(span(format!("{} selected", bytes(total)), t.accent));
        if r.width >= 44 {
            selected.push_span(span(
                format!("   ·   {count} of {} folders", self.items.len()),
                t.muted,
            ));
        }
        pair(
            f,
            heading,
            selected,
            Line::from(span(method.map_or("", Method::label), t.muted)),
        );
        if let Some(line) = self.installs_note(t, r.width as usize) {
            f.render_widget(line, note);
        }
        let multiple = self.items.first().is_some_and(|first| {
            self.items
                .iter()
                .any(|i| i.target.tree.path != first.target.tree.path)
        });
        let entries = self.items.iter().enumerate().map(|(i, item)| {
            let target = &item.target;
            let style = if item.selected { t.accent } else { t.muted };
            let review = target.review.is_some();
            let rel = target.rel.display();
            let title = if wide && multiple {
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
                format!("{rel}   {repo} / {branch}")
            } else if review && !wide {
                format!("Review · {rel}")
            } else {
                rel.to_string()
            };
            let mut line = Line::from(vec![
                span(if self.index == i { "› " } else { "  " }, t.accent),
                span(if item.selected { "✓  " } else { "□  " }, style),
                span(
                    fit_path(&safe(&title), r.width as usize - if wide { 38 } else { 16 }),
                    Style::default(),
                ),
            ]);
            if wide {
                let (kind, tone) = if review {
                    ("Check contents", t.wait)
                } else if item.later {
                    ("After app quits", t.wait)
                } else {
                    (target.kind.label(), t.muted)
                };
                line.push_span(span(format!("  {}", fit(kind, 20)), tone));
            }
            line.push_span(span(format!("{:>10}", bytes(target.bytes)), style));
            line
        });
        choices(f, list, t, self.index, entries);
        let Some(item) = self.items.get(self.index) else {
            // Nothing but installs: none chosen yet, or none that passed.
            let empty = if self.installs.is_empty() {
                "No install passed. Esc goes back."
            } else {
                "Press i to add the installs."
            };
            f.render_widget(span(empty, t.muted), row(list, 0));
            self.keys(f, r, t, count, method);
            return;
        };
        let target = &item.target;
        let noted;
        let hint = if let Some(why) = &target.review {
            why.as_str()
        } else if item.later && target.unsure() {
            "After the app quits. pnpm's store couldn't confirm every file."
        } else if item.later {
            "After the app quits. Approval lasts 24 hours."
        } else if self.beside(item) {
            "□ Holds a folder you unselected. Selecting this removes that folder too."
        } else if let Some(note) = target.note {
            noted = format!("↻ {note}");
            &noted
        } else if target.kind.download() {
            "↻ Reinstalling may require downloads and scripts."
        } else {
            ""
        };
        let w = info.width as usize;
        f.render_widget(
            span(fit_path(&human_path(&target.path()), w), t.muted),
            row(info, 0),
        );
        f.render_widget(
            span(
                fit(hint, w),
                if target.review.is_some() {
                    t.wait
                } else {
                    t.muted
                },
            ),
            row(info, 1),
        );
        let shared = target.copies.waiting();
        if large && shared > 0 {
            f.render_widget(
                span(
                    format!("Shares {} with copies in other folders.", bytes(shared)),
                    t.muted,
                ),
                row(info, 2),
            );
        }
        self.keys(f, r, t, count, method);
    }
    fn keys(&self, f: &mut Frame, r: Rect, t: Theme, count: usize, method: Option<Method>) {
        keys(
            f,
            r,
            t,
            &[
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
                (
                    "i",
                    if self.installs.is_empty() {
                        ""
                    } else {
                        "installs"
                    },
                ),
                ("esc", "back"),
                (
                    "a",
                    if r.width >= 72 && self.items.iter().all(|i| i.target.review.is_none()) {
                        "all"
                    } else {
                        ""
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
    let items = installs.iter();
    let items = items.map(|o| work::Item::folder(&o.tree, &o.path, o.usage.estimate()));
    let progress = &Arc::new(Progress::new(items.collect()));
    let queue = &Mutex::new(installs.iter().enumerate());
    let mut answers: Vec<Option<Result<Target>>> = installs.iter().map(|_| None).collect();
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        for _ in 0..installs.len().min(4) {
            let tx = tx.clone();
            scope.spawn(move || {
                let _shown = work::show(progress);
                // The others can take one as soon as this has.
                let next = || queue.lock().unwrap().next();
                while !progress.stopping()
                    && let Some((i, offer)) = next()
                {
                    let turn = work::turn(&offer.tree, Some(&offer.path));
                    work::step(Step::Compare);
                    let answer = offer.accept();
                    match &answer {
                        Ok(_) => turn.end(State::Checked),
                        Err(e) if e.to_string() == work::STOPPED => break,
                        Err(e) => turn.end(State::stays(e)),
                    }
                    tx.send((i, answer)).ok();
                }
            });
        }
        drop(tx);
        let words = progress::Words {
            head: "Clean folders",
            title: format!("Checking {}", count(installs.len(), "install", "installs")),
            safe: String::new(),
        };
        let works = || {
            loop {
                match rx.try_recv() {
                    Ok((i, answer)) => {
                        answers[i] = Some(answer);
                    }
                    Err(e) => break e == mpsc::TryRecvError::Empty,
                }
            }
        };
        let end = progress::list(ui, motion, &words, progress, works);
        // Whatever ended the screen, the checks end with it.
        progress.stop.store(true, Relaxed);
        end
    })?;
    Ok(answers)
}

/// The word that starts a cleanup.
pub(super) fn phrase(method: Method) -> &'static str {
    match method {
        Method::Trash => "TRASH",
        Method::Permanent => "CLEAN",
    }
}
/// What the review says before it asks for that word.
pub(super) fn outline(
    ready: &[Target],
    waiting: &[Target],
    commits: &BTreeMap<String, String>,
    method: Method,
    remember: bool,
) -> Vec<String> {
    let mut lines = Vec::new();
    // What a person could lose by mistaking this for the removal of a
    // worktree comes before everything else.
    let mut named = std::collections::BTreeSet::new();
    for folder in ready.iter().chain(waiting) {
        let id = folder.tree.id();
        if let Some(line) = commits.get(&id).filter(|_| named.insert(id.clone())) {
            if lines.is_empty() {
                lines.push("Branch checks at review time".to_owned());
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
    let impact = match method {
        Method::Trash => "Space stays in use until Trash is emptied.",
        Method::Permanent => "Any edits inside these folders will be lost. No undo.",
    };
    lines.push(impact.to_owned());
    if remember {
        lines.push(format!("New default  ·  {}", method.label()))
    }
    if ready.iter().chain(waiting).any(|v| v.kind.download()) {
        lines.push("Reinstallation may require downloads and scripts.".into());
    }
    lines.push(crate::console::UNSEEN.into());
    lines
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
        commits,
        notes,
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
                let wait = commits().1.then(|| super::progress::tick(motion));
                let key = ui.turn(wait, &mut |f, r, t| folders.draw(f, r, t, chosen))?;
                let Some(key) = key else {
                    continue;
                };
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
                let phrase = phrase(method);
                let mut body = || {
                    let (commits, reading) = commits();
                    let mut lines = outline(&ready, &waiting, &commits, method, remember);
                    if !notes.is_empty() {
                        lines.splice(0..0, notes.iter().cloned().chain([String::new()]));
                    }
                    (lines, reading.then(|| super::progress::tick(motion)))
                };
                let summary = format!(
                    "{}  ·  {}  ·  {count} {}",
                    method.label(),
                    bytes(total),
                    if count == 1 { "folder" } else { "folders" }
                );
                let steps = Some(folders.steps());
                match review(ui, "Clean once", phrase, &summary, &mut body, steps)? {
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
