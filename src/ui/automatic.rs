//! Automatic cleanup: choose the projects, say yes to one list, and see later
//! what it did. The work happens on other threads, so the screen keeps up.
use super::*;
use crate::console::{days as days_label, name, project};
use anyhow::{Context, ensure};
use botmop::{
    clock, copies,
    disk::Usage,
    git::Owner,
    inventory::Row,
    job::{self, Job, Kind, Scheduler},
    journal::{self, Auto, Check, Journal, Phase, Project, Receipt, State, Waiting},
    maintenance::{self, Goes, Host, Looked, Step},
    policy::{self, DAY},
    projects,
    provider::Provider,
    report,
};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{self, TryRecvError},
    },
    time::{Instant, SystemTime},
};
use throbber_widgets_tui::ThrobberState;
use unicode_width::UnicodeWidthStr;

/// What these screens use of the computer. Tests bring their own.
pub struct World {
    pub dir: PathBuf,
    pub host: Box<dyn Host + Send + Sync>,
    pub provider: Box<dyn Provider + Send + Sync>,
    pub system: Scheduler,
    /// The program that the background job starts, if its place lasts.
    pub program: Box<dyn Fn() -> Result<PathBuf> + Send + Sync>,
    pub now: Box<dyn Fn() -> u64 + Send + Sync>,
    /// The coding agent that opened Botmop. Only a person can turn this on.
    pub agent: Option<&'static str>,
}

/// What Botmop has written down about automatic cleanup.
struct Facts {
    state: State,
    last: Option<Check>,
    job: Option<Job>,
    trouble: Option<String>,
    /// Until when Botmop keeps the local files of a removed worktree.
    until: BTreeMap<String, u64>,
    now: u64,
    stamp: Stamp,
    read: Instant,
}
type Stamp = [Option<SystemTime>; 2];
fn stamp(dir: &Path) -> Stamp {
    ["journal.json", "last-check.json"]
        .map(|file| dir.join(file).metadata().and_then(|m| m.modified()).ok())
}
impl Facts {
    fn read(w: &World) -> Result<Self> {
        let stamp = stamp(&w.dir);
        let state = journal::load(&w.dir)?;
        let now = (w.now)();
        let days = copies::limit(&w.dir)?;
        let kept = copies::list(&w.dir)?.kept.into_iter();
        let mut last = Check::load(&w.dir);
        if let Some(last) = &mut last {
            // The ones that can go soonest come first.
            let all = &mut last.waiting;
            all.sort_by_cached_key(|w| {
                let why = waits(w).1;
                let at = ORDER.iter().position(|one| *one == why);
                (at.unwrap_or(ORDER.len()), Reverse(w.text.clone()))
            });
        }
        Ok(Self {
            trouble: w.system.health(&state, &w.dir, now),
            state,
            last,
            job: Job::load(&w.dir),
            until: kept.map(|(id, c)| (id, c.at + days * DAY)).collect(),
            now,
            stamp,
            read: Instant::now(),
        })
    }
    fn auto(&self) -> Option<&Auto> {
        self.state.auto.as_ref()
    }
    /// Whether the background job doesn't start Botmop. Without a run, the job
    /// is what's wrong.
    fn stopped(&self) -> bool {
        let trouble = self.trouble.as_ref();
        trouble.is_some_and(|text| text.contains("hasn't run"))
    }
    /// The worktrees that are in their undo hour, newest first.
    fn aside(&self) -> Vec<&Receipt> {
        let all = self.state.receipts.iter().rev();
        all.filter(|r| r.auto() && r.pending()).collect()
    }
    /// The ones that automatic cleanup removed, newest first.
    fn removed(&self) -> Vec<&Receipt> {
        let all = self.state.receipts.iter().rev();
        all.filter(|r| r.auto() && r.phase == Phase::Removed)
            .collect()
    }
    /// When a worktree that was set aside is deleted.
    fn deletion(&self, r: &Receipt) -> Option<u64> {
        let at = clock::next(self.job.as_ref()?.minute, r.due() - job::SPARE - 1);
        (r.phase == Phase::Staged && at > self.now && !self.stopped()).then_some(at)
    }
}

/// The line about automatic cleanup above the list of worktrees.
#[derive(Default)]
pub(super) enum Banner {
    #[default]
    Hidden,
    Off,
    /// It is on, with something worth knowing about it.
    On(String),
    /// Something is wrong, with what `r` does about it.
    Trouble(String, &'static str),
}

/// What happens after a key or a finished piece of work.
#[derive(PartialEq, Debug)]
pub(super) enum Flow {
    Stay,
    /// Back to the list.
    List,
    /// Look for worktrees again and stay here.
    Scan,
    Quit,
}

pub(super) struct Automatic {
    world: Arc<World>,
    facts: Facts,
    view: View,
    /// Worktrees went or came back, so the list is out of date.
    pub(super) changed: bool,
    /// What to tell above the list after leaving.
    pub(super) notice: Option<String>,
    looked: Instant,
}
enum View {
    /// Nothing of this is open.
    List,
    Projects(Projects),
    Review(Review),
    Busy(Busy),
    On(On),
    Off,
    Message(Vec<String>),
}
#[derive(Default)]
struct Projects {
    left_out: BTreeSet<PathBuf>,
    index: usize,
    /// The folder that someone is typing.
    typing: Option<String>,
    added: Option<PathBuf>,
    error: Option<String>,
}
/// One project with worktrees that Codex or Claude Code made.
struct Item {
    repo: PathBuf,
    trees: usize,
    bytes: u64,
    /// Someone has turned automatic cleanup on and not seen this one.
    new: bool,
}
struct Review {
    auto: Auto,
    /// The setting that this list goes on from.
    before: Box<Option<Auto>>,
    /// When the look began. The list stays as it was then, so that time alone
    /// can't add a worktree that nobody saw.
    at: u64,
    /// The names of the projects that this adds to a setting that is on.
    adds: Vec<String>,
    steps: mpsc::Receiver<Found>,
    stop: Arc<AtomicBool>,
    total: Option<usize>,
    checked: usize,
    goes: Vec<Goes>,
    waits: BTreeMap<String, Waiting>,
    problems: Vec<String>,
    kept: BTreeSet<String>,
    done: bool,
    index: usize,
    /// Whether the window shows all of what a person says yes to. It has to
    /// show the list again after each change.
    fits: bool,
}
enum Found {
    Step(Step),
    /// The end, with what the check learned about the projects.
    End(Auto),
}
impl Drop for Review {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed)
    }
}
struct Busy {
    text: String,
    after: mpsc::Receiver<Result<After>>,
    looked: Option<Arc<Looked>>,
    quit: bool,
    /// The list and line that someone was on.
    from: On,
}
/// Where to go when the work is done.
enum After {
    Show(Option<String>),
    Leave(String),
    Tell(Vec<String>),
}
#[derive(Default)]
struct On {
    index: usize,
    /// Show what waits, though something was removed too.
    waiting: bool,
    message: Option<String>,
}

fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}
fn worktrees(n: usize) -> String {
    count(n, "worktree", "worktrees")
}
fn agent(row: &Row) -> bool {
    matches!(row.tree.owner, Owner::Codex | Owner::Claude)
}
const ORDER: [&str; 6] = [
    "Next check",
    "Recently used",
    "In use",
    "Not merged",
    "Not checked",
    "Local changes",
];
/// Why a worktree waits, in a few words for its line and in one or two for a
/// count of all that wait.
fn waits(w: &Waiting) -> (String, &'static str) {
    let said = || w.text.clone();
    match w.code.as_str() {
        "recent" => (said(), "Recently used"),
        "local_changes" => ("Local changes".into(), "Local changes"),
        "chat_open" | "session_open" => ("A chat is open".into(), "In use"),
        "in_use" => ("A program is using it".into(), "In use"),
        "app_open" => ("An agent may be using it".into(), "In use"),
        "main_chat" => ("A chat in the main folder may use it".into(), "In use"),
        "not_merged" => (said(), "Not merged"),
        "pull_request_open" => ("Its pull request is open".into(), "Not merged"),
        "just_merged" => (said(), "Not merged"),
        "github_failed" => ("GitHub couldn't be read".into(), "Not checked"),
        "claude_chats" | "codex_chats" => (said(), "Not checked"),
        "activity_unavailable" => (said(), "Not checked"),
        "next_check" | "not_listed" | "put_back" => ("The next check decides".into(), "Next check"),
        "kept" => ("Kept by you".into(), "Kept"),
        "locked" => (said(), "Kept"),
        "sensitive_file" => ("Has a .env file, a key or a database".into(), "Local data"),
        _ => (said(), "Other"),
    }
}
/// A list with one line each, and a bar beside it when there are more.
fn table(f: &mut Frame, area: Rect, t: Theme, index: Option<usize>, lines: Vec<Line>) {
    let page = area.height as usize;
    let start = index.unwrap_or(0).saturating_sub(page / 2);
    let start = start.min(lines.len().saturating_sub(page));
    if lines.len() > page && area.right() < f.area().right() {
        let rail = Rect::new(area.right(), area.top(), 1, area.height);
        scrollbar(f, rail, t, start, lines.len() - page);
    }
    for (y, (i, line)) in lines.into_iter().enumerate().skip(start).enumerate() {
        let focus = index == Some(i);
        f.render_widget(
            if focus { line.style(t.focus) } else { line },
            row(area, y as u16),
        );
    }
}
fn cursor(focus: bool, t: Theme) -> Span<'static> {
    span(if focus { "› " } else { "  " }, t.accent)
}
fn wrapped(text: impl Into<String>, style: Style, width: u16) -> (Paragraph<'static>, u16) {
    let text = Paragraph::new(span(text, style)).wrap(Wrap { trim: true });
    let height = text.line_count(width) as u16;
    (text, height)
}

impl Automatic {
    pub(super) fn new(world: World) -> Result<Self> {
        Ok(Self {
            facts: Facts::read(&world)?,
            world: Arc::new(world),
            view: View::List,
            changed: false,
            notice: None,
            looked: Instant::now(),
        })
    }
    pub(super) fn active(&self) -> bool {
        !matches!(self.view, View::List)
    }
    pub(super) fn on(&self) -> bool {
        self.facts.auto().is_some()
    }
    /// Go to the screen for `a`, or for the repair of `r`.
    pub(super) fn open(&mut self) {
        self.notice = None;
        self.view = if self.on() {
            View::On(On::default())
        } else {
            self.projects()
        };
    }
    pub(super) fn repair(&mut self) {
        if self.facts.trouble.is_none() {
            return;
        }
        self.notice = None;
        self.work("Starting automatic cleanup again", None, repair);
    }
    pub(super) fn banner(&self, rows: &[Row]) -> Banner {
        if !self.on() {
            return Banner::Off;
        }
        if let Some(text) = &self.facts.trouble {
            let fix = if self.facts.stopped() {
                "Repair"
            } else {
                "Check again"
            };
            return Banner::Trouble(text.clone(), fix);
        }
        let new: Vec<_> = self.items(rows).into_iter().filter(|p| p.new).collect();
        let more = match &new[..] {
            [] => match self.facts.aside().len() {
                0 => String::new(),
                n => format!("{} set aside", worktrees(n)),
            },
            [one] => format!("{} isn't in it yet", project(&one.repo)),
            many => format!("{} projects aren't in it yet", many.len()),
        };
        Banner::On(if self.facts.state.paused {
            "Paused".into()
        } else {
            more
        })
    }

    /// The projects of the list, and those that the setting covers already.
    fn items(&self, rows: &[Row]) -> Vec<Item> {
        let mut all: BTreeMap<&Path, Vec<&Usage>> = BTreeMap::new();
        for row in rows.iter().filter(|r| agent(r)) {
            all.entry(&row.tree.repo).or_default().push(&row.usage);
        }
        let auto = self.facts.auto();
        let covered: BTreeSet<_> = auto
            .iter()
            .flat_map(|a| &a.projects)
            .map(|p| &p.repo)
            .collect();
        for repo in &covered {
            all.entry(repo).or_default();
        }
        let known = |repo: &Path| {
            auto.is_none_or(|a| {
                covered.iter().any(|p| *p == repo) || a.left_out.iter().any(|p| p == repo)
            })
        };
        let mut items: Vec<_> = all
            .into_iter()
            .map(|(repo, usage)| Item {
                repo: repo.into(),
                trees: usage.len(),
                bytes: Usage::together(usage),
                new: !known(repo),
            })
            .collect();
        items.sort_by_key(|p| (!p.new, Reverse(p.trees), project(&p.repo)));
        items
    }
    fn projects(&self) -> View {
        let left_out = self
            .facts
            .auto()
            .map(|a| a.left_out.iter().cloned().collect());
        View::Projects(Projects {
            left_out: left_out.unwrap_or_default(),
            error: (self.world.program)().err().map(|e| format!("{e:#}")),
            ..Projects::default()
        })
    }
    /// Do something that takes a while on another thread.
    fn work(
        &mut self,
        text: impl Into<String>,
        looked: Option<Arc<Looked>>,
        work: impl FnOnce(&World) -> Result<After> + Send + 'static,
    ) {
        let (tx, after) = mpsc::channel();
        let world = self.world.clone();
        std::thread::spawn(move || {
            let result = work(&world).map_err(|e| {
                if report::busy(&e) {
                    anyhow::anyhow!("Another Botmop command is running. Try again when it ends.")
                } else {
                    e
                }
            });
            tx.send(result).ok();
        });
        let from = match &self.view {
            View::On(on) => On {
                message: None,
                ..*on
            },
            _ => On::default(),
        };
        self.view = View::Busy(Busy {
            text: text.into(),
            after,
            looked,
            quit: false,
            from,
        });
    }

    /// Take in what the other threads found or finished.
    pub(super) fn poll(&mut self) -> Result<Flow> {
        match &mut self.view {
            View::Review(review) => review.poll(),
            View::Busy(busy) => {
                let result = match busy.after.try_recv() {
                    Ok(result) => result,
                    Err(TryRecvError::Empty) => return Ok(Flow::Stay),
                    Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!(
                        "Botmop stopped partway. Open it again to see where things stand."
                    )),
                };
                let quit = busy.quit;
                let from = std::mem::take(&mut busy.from);
                self.changed = true;
                self.facts = Facts::read(&self.world)?;
                self.view = match result {
                    Ok(After::Show(message)) => View::On(On { message, ..from }),
                    Ok(After::Leave(notice)) => {
                        self.notice = Some(notice);
                        View::List
                    }
                    Ok(After::Tell(lines)) => View::Message(lines),
                    Err(e) => View::Message(vec![format!("{e:#}")]),
                };
                let left = matches!(self.view, View::List);
                return Ok(match (quit, left) {
                    (true, _) => Flow::Quit,
                    (_, true) => Flow::List,
                    _ => Flow::Stay,
                });
            }
            // The background job may have run meanwhile, or stopped working.
            View::On(_) | View::List if self.looked.elapsed() > Duration::from_secs(3) => {
                self.looked = Instant::now();
                let old = self.facts.read.elapsed() > Duration::from_secs(30);
                if old || stamp(&self.world.dir) != self.facts.stamp {
                    self.facts = Facts::read(&self.world)?;
                }
            }
            _ => {}
        }
        Ok(Flow::Stay)
    }
    /// How long to wait for a key before looking again.
    pub(super) fn wait(&self, motion: bool) -> Option<Duration> {
        match &self.view {
            View::Busy(_) => Some(progress::tick(motion)),
            View::Review(r) if !r.done => Some(progress::tick(motion)),
            View::On(_) => Some(Duration::from_secs(4)),
            // The line above the list says when something is wrong.
            View::List if self.on() => Some(Duration::from_secs(30)),
            _ => None,
        }
    }

    pub(super) fn key(&mut self, key: Key, rows: &[Row], scanning: bool) -> Result<Flow> {
        let quit = matches!(key, Key::Null | Key::Char('q'));
        let items = self.items(rows);
        match &mut self.view {
            View::List => {}
            View::Busy(busy) => {
                if quit {
                    // What is being moved now has to arrive first.
                    busy.quit = true;
                    if let Some(looked) = &busy.looked {
                        looked.stop.store(true, Relaxed);
                    }
                }
            }
            View::Projects(p) if p.typing.is_some() => {
                if key == Key::Null {
                    return Ok(Flow::Quit);
                }
                if p.type_key(key, &self.world.dir) {
                    return Ok(Flow::Scan);
                }
            }
            _ if quit => return Ok(Flow::Quit),
            View::Projects(p) => match key {
                Key::Esc if self.facts.auto().is_some() => self.view = View::On(On::default()),
                Key::Esc => return Ok(self.leave()),
                Key::Char('f') => {
                    p.typing = Some(String::new());
                    p.error = None;
                }
                Key::Char(' ') => {
                    if let Some(item) = items.get(p.index)
                        && !p.left_out.remove(&item.repo)
                    {
                        p.left_out.insert(item.repo.clone());
                    }
                }
                Key::Enter => self.choose(&items, scanning),
                _ => {
                    move_by(key, &mut p.index, items.len(), 8);
                }
            },
            View::Review(review) => match key {
                Key::Esc => {
                    let left_out = review.auto.left_out.iter().cloned().collect();
                    self.view = View::Projects(Projects {
                        left_out,
                        ..Projects::default()
                    });
                }
                Key::Char('y') if review.done && review.fits => {
                    if self.world.agent.is_none() {
                        self.say_yes()
                    }
                }
                _ => review.key(key),
            },
            View::On(on) => match key {
                Key::Esc => return Ok(self.leave()),
                Key::Char('p') => self.view = self.projects(),
                Key::Char('x') => self.view = View::Off,
                Key::Char('u') => self.undo(),
                Key::Char('r') if self.facts.trouble.is_some() => self.repair(),
                Key::Tab | Key::BackTab => {
                    on.waiting = !on.waiting;
                    on.index = 0;
                }
                Key::Char(' ') => self.toggle(),
                _ => {
                    let len = match self.facts.history(on.waiting) {
                        true => self.facts.aside().len() + self.facts.removed().len(),
                        false => self.facts.last.as_ref().map_or(0, |c| c.waiting.len()),
                    };
                    move_by(key, &mut on.index, len, 8);
                }
            },
            View::Off => match key {
                Key::Esc | Key::Char('n') => self.view = View::On(On::default()),
                Key::Char('y') => self.work("Turning off automatic cleanup", None, turn_off),
                _ => {}
            },
            View::Message(_) => match key {
                Key::Esc | Key::Enter if self.facts.auto().is_some() => {
                    self.view = View::On(On::default())
                }
                Key::Esc | Key::Enter => return Ok(self.leave()),
                _ => {}
            },
        }
        Ok(Flow::Stay)
    }
    fn leave(&mut self) -> Flow {
        self.view = View::List;
        Flow::List
    }
    /// Go on with the chosen projects. Only new ones need another yes.
    fn choose(&mut self, items: &[Item], scanning: bool) {
        let View::Projects(p) = &mut self.view else {
            return;
        };
        if scanning && items.is_empty() {
            return;
        }
        p.error = None;
        let auto = self.facts.state.auto.clone();
        let mut chosen = vec![];
        let mut adds = vec![];
        for item in items.iter().filter(|i| !p.left_out.contains(&i.repo)) {
            let old = auto.iter().flat_map(|a| &a.projects);
            if let Some(old) = old.clone().find(|old| old.repo == item.repo) {
                chosen.push(old.clone());
                continue;
            }
            match Project::find(&item.repo) {
                Ok(new) => {
                    adds.push(new.repo.clone());
                    chosen.push(new);
                }
                Err(e) => {
                    let (name, why) = (project(&item.repo), policy::reason(&e));
                    p.error = Some(format!("{name}: {why}. Leave it out with space."));
                    return;
                }
            }
        }
        if chosen.is_empty() {
            let off = auto
                .is_some()
                .then_some(" x on the screen before turns it off.");
            p.error = Some(format!("Choose a project.{}", off.unwrap_or_default()));
            return;
        }
        if let Err(e) = (self.world.program)() {
            p.error = Some(format!("{e:#}"));
            return;
        }
        let new = Auto {
            since: auto.as_ref().map_or((self.world.now)(), |a| a.since),
            days: auto.as_ref().map_or(3, |a| a.days),
            projects: chosen,
            left_out: p.left_out.iter().cloned().collect(),
        };
        if auto.is_some() && adds.is_empty() {
            self.work("Saving your projects", None, move |w| {
                let mut j = open(w)?;
                ensure!(choice(&j.data.auto) == choice(&auto), CHANGED);
                j.set_auto(Some(new))?;
                Ok(After::Show(Some("Saved your projects.".into())))
            });
            return;
        }
        let adds = if auto.is_some() { adds } else { vec![] };
        self.view = View::Review(self.review(new, &adds));
    }
    fn review(&self, auto: Auto, adds: &[PathBuf]) -> Review {
        let stop = Arc::new(AtomicBool::new(false));
        let at = (self.world.now)();
        let (tx, steps) = mpsc::channel();
        let (world, flag, state) = (self.world.clone(), stop.clone(), self.facts.state.clone());
        let mut look = auto.clone();
        // The screen can ask for more days without another look.
        look.days = 3;
        let old: Vec<_> = if adds.is_empty() {
            vec![]
        } else {
            let (new, old) = look
                .projects
                .into_iter()
                .partition(|p| adds.contains(&p.repo));
            look.projects = new;
            old
        };
        std::thread::spawn(move || {
            let each = |step| drop(tx.send(Found::Step(step)));
            let (host, provider) = (&*world.host, &*world.provider);
            maintenance::preview(&state, &mut look, host, provider, at, &flag, &each);
            look.projects.extend(old);
            tx.send(Found::End(look)).ok();
        });
        // The others aren't checked again, so what waited there still does.
        let last = self.facts.last.iter().flat_map(|c| &c.waiting);
        let waits = last.filter(|w| !adds.is_empty() && !adds.contains(&w.tree.repo));
        Review {
            auto,
            before: Box::new(self.facts.state.auto.clone()),
            at,
            adds: adds.iter().map(|p| project(p)).collect(),
            steps,
            stop,
            total: None,
            checked: 0,
            goes: vec![],
            waits: waits.map(|w| (w.tree.id(), w.clone())).collect(),
            problems: vec![],
            kept: BTreeSet::new(),
            done: false,
            index: 0,
            fits: false,
        }
    }
    fn say_yes(&mut self) {
        let View::Review(review) = &mut self.view else {
            return;
        };
        let shown = review.shown().into_iter().map(|g| (g.tree.id(), g.latest));
        let goes: BTreeMap<_, _> = shown.filter(|(id, _)| !review.kept.contains(id)).collect();
        // One that got hidden by more days stays kept as well.
        let kept = std::mem::take(&mut review.kept);
        let text = match goes.len() {
            0 => "Turning on automatic cleanup".to_string(),
            n => format!("Checking {} once more and setting aside", worktrees(n)),
        };
        let looked = Arc::new(Looked {
            goes,
            waits: std::mem::take(&mut review.waits),
            ..Looked::default()
        });
        let (auto, before) = (review.auto.clone(), review.before.take());
        let list = looked.clone();
        self.work(text, Some(looked), move |w| {
            turn_on(w, auto, &before, kept, &list)
        });
    }
    /// Bring back the selected worktree, or all that were just set aside.
    fn undo(&mut self) {
        let View::On(on) = &self.view else { return };
        let aside = self.facts.aside();
        let removed = self.facts.removed();
        let chosen: Vec<_> = if removed.is_empty() {
            aside
        } else if self.facts.history(on.waiting) {
            let all = aside.into_iter().chain(removed);
            all.skip(on.index).take(1).collect()
        } else {
            vec![]
        };
        let chosen: Vec<_> = chosen
            .iter()
            .map(|r| (r.id.clone(), name(&r.tree)))
            .collect();
        let text = match &chosen[..] {
            [] => return,
            [(_, one)] => format!("Bringing back {one}"),
            many => format!("Bringing back {}", worktrees(many.len())),
        };
        self.work(text, None, move |w| bring_back(w, &chosen));
    }
    /// Keep the selected worktree that waits, or let it go again.
    fn toggle(&mut self) {
        let View::On(on) = &self.view else { return };
        if self.facts.history(on.waiting) {
            return;
        }
        let waiting = self.facts.last.iter().flat_map(|c| &c.waiting);
        let Some(tree) = waiting.map(|w| w.tree.clone()).nth(on.index) else {
            return;
        };
        self.work("Saving your choice", None, move |w| {
            let mut j = open(w)?;
            let id = tree.id();
            let name = name(&tree);
            let message = if j.data.pins.remove(&id) {
                format!("{name} can go once it's ready.")
            } else {
                j.data.pins.insert(id);
                format!("Botmop keeps {name}.")
            };
            j.save()?;
            Ok(After::Show(Some(message)))
        });
    }
}
impl Facts {
    /// Whether the screen lists what was removed, and not what waits.
    fn history(&self, waiting: bool) -> bool {
        !waiting && !self.removed().is_empty()
    }
}

/// How long a key press waits for another Botmop command to end.
const PATIENCE: Duration = Duration::from_millis(if cfg!(test) { 500 } else { 3000 });
fn open(w: &World) -> Result<Journal> {
    let from = Instant::now();
    loop {
        match Journal::open(w.dir.clone()) {
            Err(e) if report::busy(&e) && from.elapsed() < PATIENCE => {
                std::thread::sleep(PATIENCE / 20)
            }
            j => return j,
        }
    }
}
/// What a person chose, without what Botmop finds out about each project.
fn choice(auto: &Option<Auto>) -> impl PartialEq {
    auto.as_ref().map(|a| {
        let projects = a.projects.iter().map(|p| (p.repo.clone(), p.days));
        let left_out = a.left_out.clone();
        (a.since, a.days, projects.collect::<Vec<_>>(), left_out)
    })
}
const CHANGED: &str =
    "Automatic cleanup changed in another window meanwhile. Look at your projects again.";
fn turn_on(
    w: &World,
    auto: Auto,
    before: &Option<Auto>,
    kept: BTreeSet<String>,
    looked: &Looked,
) -> Result<After> {
    let program = (w.program)()?;
    let mut j = open(w)?;
    ensure!(
        !j.data.paused,
        "Cleanup is paused. Run botmop resume, then turn this on."
    );
    ensure!(choice(&j.data.auto) == choice(before), CHANGED);
    j.data.pins.extend(kept);
    job::turn_on(&mut j, auto, program, &w.system)?;
    let now = (w.now)();
    let result = maintenance::first(&mut j, &*w.host, &*w.provider, now, looked);
    record(w, now, &result)?;
    let failed = |e| format!("Automatic cleanup is on, but its first check failed. {e:#}");
    Ok(After::Show(result.err().map(failed)))
}
/// Save what a check from this screen did, like one from the job.
fn record(w: &World, now: u64, result: &Result<maintenance::Run>) -> Result<()> {
    let _turn = Check::turn(&w.dir);
    let mut check = job::check(&w.dir, now, result);
    // The person sees the result here, so it needs no notice.
    job::finish(&w.dir, &mut check, |_| false).ok();
    check.save(&w.dir)
}
fn repair(w: &World) -> Result<After> {
    let program = (w.program)()?;
    let mut j = open(w)?;
    let auto = j.data.auto.clone();
    let auto = auto.context("Automatic cleanup was turned off")?;
    ensure!(
        !j.data.paused,
        "Cleanup is paused. Run botmop resume, then repair this."
    );
    job::turn_on(&mut j, auto, program, &w.system)?;
    let now = (w.now)();
    let result = maintenance::check(&mut j, &*w.host, &*w.provider, now);
    record(w, now, &result)?;
    result?;
    let text = match w.system.kind {
        // Nobody but the person can repair that line.
        Kind::Cron => "Checked just now. Cron goes on if your crontab has its line.",
        _ => "Automatic cleanup runs again.",
    };
    Ok(After::Show(Some(text.into())))
}
fn turn_off(w: &World) -> Result<After> {
    let mut asked = false;
    let mut j = loop {
        match Journal::open(w.dir.clone()) {
            // The check that runs now stops before its next worktree.
            Err(e) if report::busy(&e) => {
                if !asked {
                    journal::ask_off(&w.dir)?;
                    asked = true;
                }
                std::thread::sleep(Duration::from_millis(200));
            }
            j => break j?,
        }
    };
    let aside = |j: &Journal| {
        let all = j.data.receipts.iter();
        all.filter(|r| r.auto() && r.pending()).count()
    };
    let before = aside(&j);
    let cron = Job::load(&w.dir).filter(|job| job.kind == Kind::Cron);
    let log = job::turn_off(&mut j, (w.now)(), &w.system)?;
    // A worktree can also be back without all of its local files.
    let held = log.into_iter().filter(|line| line.contains("  Held"));
    let held = held.collect::<Vec<_>>();
    let cron = cron.filter(|_| job::idle(&j.data)).map(|job| {
        let text = "Delete this line with crontab -e:";
        [text.to_string(), job.cron()]
    });
    if aside(&j) > 0 || !held.is_empty() {
        let mut lines = vec!["Automatic cleanup is off, but not everything went back.".into()];
        lines.extend(held);
        lines.push("See botmop history.".into());
        lines.extend(cron.into_iter().flatten());
        return Ok(After::Tell(lines));
    }
    let back = match before {
        0 => String::new(),
        n => format!(" {} went back.", worktrees(n)),
    };
    let text = format!("Automatic cleanup is off.{back}");
    Ok(match cron {
        Some([first, line]) => After::Tell(vec![text, first, line]),
        None => After::Leave(text),
    })
}
fn bring_back(w: &World, chosen: &[(String, String)]) -> Result<After> {
    let mut j = open(w)?;
    let mut failed = vec![];
    for (id, name) in chosen {
        if let Err(e) = maintenance::restore(&mut j, id, (w.now)()) {
            failed.push(format!("{name}: {e:#}"));
        }
    }
    if !failed.is_empty() {
        return Ok(After::Tell(failed));
    }
    Ok(After::Show(Some(match chosen {
        [(_, name)] => format!("Brought back {name}. Botmop keeps it from now on."),
        all => format!(
            "Brought back {}. Botmop keeps them from now on.",
            worktrees(all.len())
        ),
    })))
}

impl Projects {
    /// Take a key for the folder's name. Returns whether there is a new one.
    fn type_key(&mut self, key: Key, dir: &Path) -> bool {
        let Some(text) = &mut self.typing else {
            return false;
        };
        match key {
            Key::Char(c) if !c.is_control() => text.push(c),
            Key::Backspace => {
                text.pop();
            }
            Key::Esc => {
                self.typing = None;
                self.error = None;
            }
            Key::Enter if text.trim().is_empty() => self.typing = None,
            Key::Enter => {
                let text = text.trim();
                let path = match (text.strip_prefix('~'), std::env::home_dir()) {
                    (Some(rest), Some(home)) => home.join(rest.trim_start_matches('/')),
                    _ => PathBuf::from(text),
                };
                let saved = projects::choose(&path).and_then(|folder| {
                    let mut all = projects::saved(dir)?.unwrap_or_default();
                    all.insert(folder.clone());
                    projects::save(dir, &all)?;
                    Ok(folder)
                });
                match saved {
                    Ok(folder) => {
                        *self = Self {
                            left_out: std::mem::take(&mut self.left_out),
                            added: Some(folder),
                            ..Self::default()
                        };
                        return true;
                    }
                    Err(e) => self.error = Some(format!("{e:#}")),
                }
            }
            _ => {}
        }
        false
    }
}
impl Review {
    fn poll(&mut self) {
        while let Ok(found) = self.steps.try_recv() {
            match found {
                Found::Step(Step::Total(n)) => self.total = Some(n),
                Found::Step(Step::Goes(goes)) => {
                    self.checked += 1;
                    let at = self.goes.partition_point(|g| g.bytes >= goes.bytes);
                    self.goes.insert(at, goes);
                }
                Found::Step(Step::Waits(w)) => {
                    self.checked += 1;
                    self.waits.insert(w.tree.id(), w);
                }
                Found::Step(Step::Problem(text)) => self.problems.push(text),
                Found::End(auto) => {
                    let days = self.auto.days;
                    self.auto = Auto { days, ..auto };
                    (self.done, self.fits) = (true, false);
                }
            }
        }
    }
    /// The worktrees that are quiet for as long as the person asks.
    fn shown(&self) -> Vec<&Goes> {
        let quiet = |g: &&Goes| self.at.saturating_sub(g.latest) >= self.auto.days * DAY;
        self.goes.iter().filter(quiet).collect()
    }
    fn key(&mut self, key: Key) {
        match key {
            Key::Char(c @ ('+' | '=' | '-')) => {
                let days = self.auto.days;
                self.auto.days = if c == '-' { days - 1 } else { days + 1 }.clamp(3, 90);
                self.fits = false;
            }
            Key::Char(' ') => {
                let id = self.shown().get(self.index).map(|g| g.tree.id());
                if let Some(id) = id
                    && !self.kept.remove(&id)
                {
                    self.kept.insert(id);
                }
            }
            _ => {
                let len = self.shown().len();
                move_by(key, &mut self.index, len, 8);
            }
        }
    }
}

/// Drawing. Each screen has its own part.
impl Automatic {
    pub(super) fn draw(
        &mut self,
        f: &mut Frame,
        area: Rect,
        t: Theme,
        rows: &[Row],
        scanning: bool,
        spin: &mut ThrobberState,
    ) {
        let items = self.items(rows);
        let (facts, world) = (&self.facts, &self.world);
        match &mut self.view {
            View::List => {}
            View::Projects(p) => p.draw(f, area, t, facts, &items, scanning),
            View::Review(r) => r.draw(f, area, t, world),
            View::Busy(busy) => busy.draw(f, area, t, spin),
            View::On(on) => on.draw(f, area, t, facts),
            View::Off => off(f, area, t, facts),
            View::Message(lines) => {
                header(f, area, t, TITLE, Line::default());
                let text = lines
                    .iter()
                    .map(|l| Line::from(safe(l)))
                    .collect::<Vec<_>>();
                let body = Paragraph::new(text).wrap(Wrap { trim: true });
                f.render_widget(body, inside(area, 2, 2));
                keys(f, area, t, &[("esc", "back"), ("q", "quit")]);
            }
        }
    }
}
const TITLE: &str = "Automatic cleanup";
/// The rows between the first `top` and the last `bottom` ones.
fn inside(area: Rect, top: u16, bottom: u16) -> Rect {
    let [_, body, _] = Layout::vertical([Length(top), Min(0), Length(bottom)]).areas(area);
    body
}
impl Projects {
    fn draw(
        &mut self,
        f: &mut Frame,
        area: Rect,
        t: Theme,
        facts: &Facts,
        items: &[Item],
        scanning: bool,
    ) {
        let on = facts.auto().is_some();
        let step = if on { "" } else { "1 of 2" };
        header(f, area, t, TITLE, Line::from(span(step, t.muted)));
        let (gap, wide) = (u16::from(area.height >= 14), area.width >= 62);
        let title = "Clean up these projects automatically";
        f.render_widget(span(title, t.title), row(area, 1 + gap));
        let width = area.width as usize;
        self.index = self.index.min(items.len().saturating_sub(1));
        let names = items.iter().map(|p| project(&p.repo).width()).max();
        let names = names.unwrap_or(0).min(if wide { 20 } else { width / 2 });
        let lines = items.iter().enumerate().map(|(i, p)| {
            let out = self.left_out.contains(&p.repo);
            let style = if out { t.muted } else { Style::default() };
            let size = match p.bytes {
                0 if scanning => "…".into(),
                n => bytes(n),
            };
            let trees = count(p.trees, "agent worktree", "agent worktrees");
            let mut line = vec![
                cursor(i == self.index, t),
                span(
                    if out { "− " } else { "✓ " },
                    if out { t.muted } else { t.accent },
                ),
                span(fit(&project(&p.repo), names + 2), style),
            ];
            if wide {
                let path = width.saturating_sub(4 + names + 2 + 23 + 9);
                let new = if p.new { "new  " } else { "" };
                line.push(span(new, t.wait));
                let path = path.saturating_sub(new.len());
                line.push(span(fit_path(&human_path(&p.repo), path), t.muted));
                line.push(span(format!("  {trees:<19}"), style));
                line.push(span(format!("{size:>11}"), style));
            } else {
                line.push(span(format!("{size:>9}"), style));
            }
            Line::from(line)
        });
        let lines = lines.collect::<Vec<_>>();
        let notes = self.notes(items, scanning);
        let (note, height) = wrapped(notes.unwrap_or_default(), t.wait, area.width);
        let body = inside(area, 2 + 2 * gap, 1 + gap);
        let room = (items.len() as u16)
            .max(1)
            .min(body.height.saturating_sub(height + gap));
        let [list, _, below] = Layout::vertical([Length(room), Length(gap), Min(0)]).areas(body);
        if items.is_empty() {
            let text = match scanning {
                true => "Looking for worktrees…",
                false => {
                    "No Codex or Claude Code worktrees found. Add the folder with your projects."
                }
            };
            let (text, _) = wrapped(text, t.muted, area.width);
            f.render_widget(text, body);
        } else {
            table(f, list, t, Some(self.index), lines);
        }
        if let Some(text) = &self.typing {
            let ask = format!("Folder with your projects   {text}▏");
            let [first, rest] = Layout::vertical([Length(1), Min(0)]).areas(below);
            f.render_widget(span(ask, t.accent), first);
            f.render_widget(note, rest);
            keys(f, area, t, &[("↵", "add"), ("esc", "back")]);
            return;
        }
        f.render_widget(note, below);
        let chosen = items
            .get(self.index)
            .map(|p| self.left_out.contains(&p.repo));
        keys(
            f,
            area,
            t,
            &[
                ("↵", if on { "save" } else { "next" }),
                (
                    "space",
                    match chosen {
                        Some(true) => "add",
                        Some(false) => "leave out",
                        None => "",
                    },
                ),
                ("f", "add a folder"),
                ("esc", "back"),
            ],
        );
    }
    fn notes(&self, items: &[Item], scanning: bool) -> Option<String> {
        let nothing = self
            .added
            .as_ref()
            .filter(|folder| !scanning && !items.iter().any(|p| p.repo.starts_with(folder)));
        let nothing = nothing.map(|folder| {
            let folder = human_path(folder);
            format!("No Codex or Claude Code worktrees in {folder} yet.")
        });
        self.error.as_deref().map(safe).or(nothing)
    }
}
impl Review {
    fn draw(&mut self, f: &mut Frame, area: Rect, t: Theme, world: &World) {
        header(f, area, t, TITLE, Line::from(span("2 of 2", t.muted)));
        let width = area.width as usize;
        let (gap, wide) = (u16::from(area.height >= 19), area.width >= 62);
        let title = match (&self.adds[..], &self.auto.projects[..]) {
            ([one], _) => format!("Add {one} to automatic cleanup?"),
            ([], [one]) => format!("Turn on automatic cleanup for {}?", project(&one.repo)),
            ([], all) => format!("Turn on automatic cleanup for {} projects?", all.len()),
            (many, _) => format!("Add {} projects to automatic cleanup?", many.len()),
        };
        let copies = days_label(copies::limit(&world.dir).unwrap_or(30));
        let days = self.auto.days;
        let mut texts = vec![
            (
                format!(
                    "After that, every hour: Claude Code and Codex worktrees that are merged, unused and quiet for {days} days."
                ),
                t.title,
            ),
            (
                format!(
                    "Branches stay. Test reports and other extra files are copied for {copies}. A worktree with a .env file or a database waits for you."
                ),
                t.muted,
            ),
        ];
        if world.system.kind == Kind::Cron {
            let text = "This system starts jobs with cron, so the next screen has one line for you to add.";
            texts.push((text.into(), t.wait));
        }
        if let Some(agent) = world.agent {
            let text = format!(
                "{agent} opened this Botmop, and only you can say yes. Run botmop in your own terminal and press a."
            );
            texts.insert(0, (text, t.wait));
        }
        let mut unread: Vec<String> = self.problems.iter().map(|p| safe(p)).collect();
        for code in ["claude_chats", "codex_chats", "github_failed"] {
            let n = self.waits.values().filter(|w| w.code == code).count();
            if n > 0 {
                let wait = if n == 1 { "waits" } else { "wait" };
                let why = policy::describe(code);
                unread.push(format!("{} {wait}. {why}.", worktrees(n)));
            }
        }
        if !unread.is_empty() && self.done {
            texts.insert(0, (unread.join(" "), t.wait));
        }
        let texts = texts
            .into_iter()
            .map(|(text, style)| wrapped(text, style, area.width))
            .collect::<Vec<_>>();
        let foot = texts.iter().map(|(_, h)| h + gap).sum::<u16>();
        let head = 3 + 2 * gap;
        // A yes needs the whole text and at least two rows of the list.
        self.fits = area.height > head + 2 + foot;
        if !self.fits {
            let text = "Make this window larger to see what automatic cleanup does.";
            let (text, _) = wrapped(text, t.wait, area.width);
            f.render_widget(text, inside(area, 2, 1));
            keys(f, area, t, &[("esc", "back"), ("q", "quit")]);
            return;
        }
        f.render_widget(span(title, t.title), row(area, 1 + gap));
        self.index = self.index.min(self.shown().len().saturating_sub(1));
        let shown = self.shown();
        let kept = |g: &Goes| self.kept.contains(&g.tree.id());
        let goes: Vec<_> = shown.iter().filter(|g| !kept(g)).collect();
        let size: u64 = goes.iter().map(|g| g.bytes).sum();
        let later = self.checked - shown.len().min(self.checked);
        let summary = match (self.done, self.total) {
            (false, None) => "Looking at your worktrees…".into(),
            (false, Some(all)) => format!("Checking {} of {all}…", self.checked),
            (true, _) if goes.is_empty() && later > 0 => {
                format!("Goes now: nothing  ·  {} waiting", worktrees(later))
            }
            (true, _) if goes.is_empty() => "Goes now: nothing".into(),
            _ => format!("Goes now: {} · {}", worktrees(goes.len()), bytes(size)),
        };
        f.render_widget(span(summary, t.accent), row(area, 2 + 2 * gap));
        let lines = shown.iter().enumerate().map(|(i, g)| {
            let out = kept(g);
            let style = if out { t.muted } else { Style::default() };
            let quiet = self.at.saturating_sub(g.latest) / DAY;
            let more = match (out, wide) {
                (true, true) => "   kept".into(),
                (false, true) => format!("   merged   quiet {}", days_label(quiet)),
                _ => String::new(),
            };
            let names = width.saturating_sub(4 + 10 + if wide { 26 } else { 0 });
            Line::from(vec![
                cursor(i == self.index, t),
                span(
                    if out { "− " } else { "✓ " },
                    if out { t.muted } else { t.accent },
                ),
                span(fit_path(&name(&g.tree), names), style),
                span(format!("{:>10}", bytes(g.bytes)), style),
                span(more, t.muted),
            ])
        });
        let lines = lines.collect::<Vec<_>>();
        let list = inside(area, head, foot + 1);
        let room = (lines.len() as u16).min(list.height);
        table(
            f,
            Rect {
                height: room,
                ..list
            },
            t,
            Some(self.index),
            lines,
        );
        let mut y = list.y - area.y + room;
        for (text, height) in texts {
            y += gap;
            let place = Rect {
                height,
                ..row(area, y)
            };
            f.render_widget(text, place);
            y += height;
        }
        let selected = shown.get(self.index).map(|g| kept(g));
        keys(
            f,
            area,
            t,
            &[
                (
                    "y",
                    match (self.done, self.adds.is_empty()) {
                        _ if world.agent.is_some() => "",
                        (false, _) => "",
                        (_, true) => "turn on",
                        _ => "add",
                    },
                ),
                (
                    "space",
                    match selected {
                        Some(true) => "let it go",
                        Some(false) => "keep this one",
                        None => "",
                    },
                ),
                ("+ -", "days"),
                ("esc", "back"),
            ],
        );
    }
}
impl Busy {
    fn draw(&self, f: &mut Frame, area: Rect, t: Theme, spin: &mut ThrobberState) {
        header(f, area, t, TITLE, Line::default());
        let mark = throbber_widgets_tui::Throbber::default()
            .throbber_style(t.accent)
            .throbber_set(throbber_widgets_tui::BRAILLE_EIGHT)
            .use_type(throbber_widgets_tui::WhichUse::Spin);
        let line = row(area, 2);
        f.render_stateful_widget(mark, Rect { width: 1, ..line }, spin);
        let [_, text] = Layout::horizontal([Length(2), Min(0)]).areas(line);
        f.render_widget(span(format!("{}…", self.text), t.title), text);
        if self.quit {
            let text = "Stopping after the worktree that is being moved.";
            f.render_widget(span(text, t.muted), row(area, 4));
            return;
        }
        if let Some(looked) = self.looked.as_ref().filter(|l| !l.goes.is_empty()) {
            let text = format!(
                "{} of {} done",
                looked.done.load(Relaxed),
                looked.goes.len()
            );
            f.render_widget(span(text, t.muted), row(area, 4));
        }
        keys(f, area, t, &[("q", "stop and quit")]);
    }
}
impl On {
    fn draw(&mut self, f: &mut Frame, area: Rect, t: Theme, facts: &Facts) {
        let state = match (&facts.trouble, facts.state.paused) {
            (_, true) => span("Ⅱ Paused", t.wait),
            (Some(_), _) => span("! Needs a look", t.wait),
            _ => span("● On", t.accent),
        };
        header(f, area, t, TITLE, Line::from(state));
        let (aside, removed) = (facts.aside(), facts.removed());
        let gap = u16::from(area.height >= 16);
        let mut y = 1 + gap;
        let say = |f: &mut Frame, y: &mut u16, text: String, style: Style| {
            let (text, height) = wrapped(text, style, area.width);
            let place = Rect {
                height: height.min(area.height.saturating_sub(*y + 1)),
                ..row(area, *y)
            };
            f.render_widget(text, place);
            *y += height + gap;
        };
        if let Some(text) = &facts.trouble {
            say(f, &mut y, safe(text), t.wait);
        }
        if let Some(text) = &self.message {
            say(f, &mut y, safe(text), t.accent);
        } else if !aside.is_empty() {
            say(
                f,
                &mut y,
                set_aside(facts, &aside, removed.is_empty()),
                t.title,
            );
        } else if facts
            .last
            .as_ref()
            .is_some_and(|c| c.at <= facts.since() + 60)
            && removed.is_empty()
        {
            let text = "Automatic cleanup is on. Nothing to remove right now.";
            say(f, &mut y, text.into(), t.title);
        }
        for (name, value) in self.numbers(facts, &removed) {
            let line = Line::from(vec![
                span(format!("{name:<13}"), t.muted),
                span(
                    fit(&value, usize::from(area.width).saturating_sub(13)),
                    Style::default(),
                ),
            ]);
            f.render_widget(line, row(area, y));
            y += 1;
        }
        y += gap;
        if let Some(line) = facts.cron() {
            let text = "Add this line with crontab -e, because this system starts jobs with cron:";
            say(f, &mut y, text.into(), t.wait);
            say(f, &mut y, line, Style::default());
        }

        let waiting = facts.last.as_ref().map_or(&[][..], |c| &c.waiting);
        let history = facts.history(self.waiting);
        let foot = if history { 3 + gap } else { 1 + gap };
        let body = inside(area, y, foot);
        let title = if history { "Removed" } else { "Waiting" };
        let len = match history {
            true => aside.len() + removed.len(),
            false => waiting.len(),
        };
        self.index = self.index.min(len.saturating_sub(1));
        if len > 0 {
            f.render_widget(span(title, t.title), row(body, 0));
            let lines = match history {
                true => gone(facts, &aside, &removed, self.index, area.width, t),
                false => held(facts, waiting, self.index, area.width, t),
            };
            table(f, inside(body, 1, 0), t, Some(self.index), lines);
        }
        if history {
            let text = summary(waiting);
            let y = area.height.saturating_sub(2 + gap);
            f.render_widget(span(fit(&text, area.width.into()), t.muted), row(area, y));
        } else if let Some(w) = waiting.get(self.index)
            && gap > 0
        {
            // The line of the list may not have room for all of it.
            let (_, why) = columns(waiting, area.width);
            if waits(w).0.width() > why {
                let text = span(fit(&safe(&waits(w).0), area.width.into()), t.muted);
                f.render_widget(text, row(area, area.height - 2));
            }
        }
        let pinned = waiting
            .get(self.index)
            .map(|w| facts.state.pins.contains(&w.tree.id()));
        let undo = match (history, removed.is_empty() && !aside.is_empty()) {
            (true, _) => "bring back",
            (_, true) => "undo",
            _ => "",
        };
        let other = match (removed.is_empty(), history) {
            (true, _) => "",
            (_, true) => "waiting",
            _ => "removed",
        };
        let keep = match (history, pinned) {
            (false, Some(true)) => "let it go",
            (false, Some(false)) => "keep",
            _ => "",
        };
        let fix = if facts.trouble.is_some() {
            "repair"
        } else {
            ""
        };
        keys(
            f,
            area,
            t,
            &[
                ("r", fix),
                ("u", undo),
                ("tab", other),
                ("space", keep),
                ("p", "projects"),
                ("x", "turn off"),
                ("esc", "back"),
                ("q", "quit"),
            ],
        );
    }
    fn numbers(&self, facts: &Facts, removed: &[&Receipt]) -> Vec<(&'static str, String)> {
        let now = facts.now;
        let last = match &facts.last {
            Some(c) => format!("{}   {}", clock::when(c.at, now), did(c)),
            None => "Not yet".into(),
        };
        let next = match &facts.job {
            _ if facts.stopped() => "Once it's repaired".into(),
            Some(job) => clock::when(clock::next(job.minute, now), now),
            None => "Unknown".into(),
        };
        let all = match removed {
            [] => {
                let all = facts.state.auto.iter().flat_map(|a| &a.projects);
                let all: BTreeSet<_> = all.map(|p| project(&p.repo)).collect();
                let all = all.into_iter().collect::<Vec<_>>().join(", ");
                ("Projects", all)
            }
            some => {
                let size: u64 = some.iter().filter_map(|r| r.bytes).sum();
                let first = some.iter().map(|r| r.changed).min().unwrap_or(now);
                let since = clock::local(first).date();
                let text = format!("{} · {} since {since}", worktrees(some.len()), bytes(size));
                ("Removed", text)
            }
        };
        vec![("Last run", last), ("Next run", next), all]
    }
}
impl Facts {
    fn since(&self) -> u64 {
        self.auto().map_or(0, |a| a.since)
    }
    /// The line for cron, until the first run that cron started.
    fn cron(&self) -> Option<String> {
        let job = self.job.as_ref().filter(|j| j.kind == Kind::Cron)?;
        (!self.last.as_ref().is_some_and(|c| c.job)).then(|| job.cron())
    }
}
/// What the last check did, in a few words.
fn did(c: &Check) -> String {
    if c.failure.is_some() {
        return "Failed".into();
    }
    let count = |what: &str| c.events.iter().filter(|e| e.contains(what)).count();
    let all = [
        (count("  Staged "), "set aside"),
        (count("  Removed checkout"), "removed"),
        (count("  Put back "), "put back"),
    ];
    let some = all.iter().filter(|(n, _)| *n > 0);
    let text = some
        .map(|(n, what)| format!("{n} {what}"))
        .collect::<Vec<_>>();
    if text.is_empty() {
        "Nothing to remove".into()
    } else {
        text.join(", ")
    }
}
fn set_aside(facts: &Facts, aside: &[&Receipt], alone: bool) -> String {
    let size: u64 = aside.iter().filter_map(|r| r.bytes).sum();
    let they = if aside.len() == 1 { "It's" } else { "They're" };
    let at = aside.iter().filter_map(|r| facts.deletion(r)).max();
    let when = match at {
        Some(at) => format!("at {}", clock::local(at).time()),
        None => "at the next run".into(),
    };
    let undo = if alone { " Press u to undo." } else { "" };
    format!(
        "Set aside {} · {}. {they} deleted {when}.{undo}",
        worktrees(aside.len()),
        bytes(size)
    )
}
/// The lines for what was removed, after what is in its undo hour.
fn gone(
    facts: &Facts,
    aside: &[&Receipt],
    removed: &[&Receipt],
    index: usize,
    width: u16,
    t: Theme,
) -> Vec<Line<'static>> {
    let wide = width >= 62;
    let names = (width as usize).saturating_sub(16 + 9 + if wide { 20 } else { 0 });
    let all = aside.iter().chain(removed).enumerate();
    let line = |(i, r): (usize, &&Receipt)| {
        let more = match (facts.deletion(r), facts.until.get(&r.id)) {
            _ if !wide => String::new(),
            (Some(at), _) => format!("  goes at {}", clock::local(at).time()),
            (None, _) if r.pending() => "  goes at next run".into(),
            (_, Some(until)) => format!("  files until {}", clock::local(*until).date()),
            _ => String::new(),
        };
        Line::from(vec![
            cursor(i == index, t),
            span(
                format!("{:<14}", clock::when(r.changed, facts.now)),
                t.muted,
            ),
            span(fit_path(&name(&r.tree), names), Style::default()),
            span(
                format!("{:>9}", bytes(r.bytes.unwrap_or(0))),
                Style::default(),
            ),
            span(more, t.muted),
        ])
    };
    all.map(line).collect()
}
/// How wide the names and the reasons in the list of what waits are.
fn columns(waiting: &[Waiting], width: u16) -> (usize, usize) {
    let width = (width as usize).saturating_sub(2);
    let longest = waiting.iter().map(|w| name(&w.tree).width()).max();
    let names = (longest.unwrap_or(0) + 2).min(width / 2);
    (names, width.saturating_sub(names + 1))
}
/// The lines for what waits, each with its reason.
fn held(
    facts: &Facts,
    waiting: &[Waiting],
    index: usize,
    width: u16,
    t: Theme,
) -> Vec<Line<'static>> {
    let (names, whys) = columns(waiting, width);
    let line = |(i, w): (usize, &Waiting)| {
        let why = match facts.state.pins.contains(&w.tree.id()) {
            true => "Kept by you".into(),
            false => waits(w).0,
        };
        Line::from(vec![
            cursor(i == index, t),
            span(fit_path(&name(&w.tree), names), Style::default()),
            span(format!(" {}", fit(&safe(&why), whys)), t.muted),
        ])
    };
    waiting.iter().enumerate().map(line).collect()
}
/// How many wait for which reason, most first.
fn summary(waiting: &[Waiting]) -> String {
    let mut all: BTreeMap<&str, usize> = BTreeMap::new();
    for w in waiting {
        *all.entry(waits(w).1).or_default() += 1;
    }
    let mut all: Vec<_> = all.into_iter().collect();
    all.sort_by_key(|(_, n)| Reverse(*n));
    let all = all.iter().map(|(why, n)| format!("{why} {n}"));
    let all = all.collect::<Vec<_>>().join(" · ");
    match waiting.len() {
        0 => "Nothing waits".into(),
        n => format!("Waiting {n}   {all}"),
    }
}
fn off(f: &mut Frame, area: Rect, t: Theme, facts: &Facts) {
    header(f, area, t, TITLE, Line::from(span("● On", t.accent)));
    f.render_widget(span("Turn off automatic cleanup?", t.title), row(area, 2));
    let rest = facts.state.rules.is_empty() && facts.state.queue.is_empty();
    let cron = facts.job.as_ref().is_some_and(|j| j.kind == Kind::Cron);
    let mut text = match (rest, cron) {
        (true, false) => "Removes the background job.".to_string(),
        (true, true) => "The next screen has one line for you to delete.".into(),
        _ => "The background job stays for the rules you approved before.".into(),
    };
    match facts.aside().len() {
        0 => {}
        1 => text += " 1 worktree set aside goes back.",
        n => text += &format!(" {n} worktrees set aside go back."),
    }
    let (text, height) = wrapped(text, Style::default(), area.width);
    let body = inside(area, 4, 2);
    f.render_widget(text, body);
    let stay = "Your history and the copies of local files stay.";
    let (stay, _) = wrapped(stay, t.muted, area.width);
    f.render_widget(stay, inside(body, height, 0));
    keys(f, area, t, &[("y", "turn off"), ("esc", "back")]);
}
#[cfg(test)]
mod tests;
