//! Automatic cleanup: choose the projects, say yes to one list, and see later
//! what it did. The work happens on other threads, so the screen keeps up.
use super::*;
use crate::automatic::{
    self, CHANGED, Done, Facts, Older, World, choice, count, did, open, set_aside, stamp, summary,
    waits, worktrees,
};
use crate::console::{days as days_label, name, project};
use crate::live;
use anyhow::{Context, ensure};
use botmop::{
    clock, copies,
    disk::Usage,
    git::{Owner, Tree},
    inventory::Row,
    job::{Job, Kind},
    journal::{self, Auto, Journal, Phase, Project, Receipt, Waiting},
    maintenance::{self, Back, Goes, Looked, Step},
    policy::{self, DAY},
    progress::{self as work, Progress, Size, State},
    projects, report, signals,
};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::Ordering::Relaxed,
        mpsc::{self, TryRecvError},
    },
    thread::JoinHandle,
    time::Instant,
};
use unicode_width::UnicodeWidthStr;
use working::{Place, Screen};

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
    /// Work goes on behind the list, or ended there.
    Work(String, String),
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
    /// What goes on, whatever screen is open.
    work: Option<Work>,
    /// Brings one back while that goes on.
    undoing: Option<Undoing>,
    /// What the last of those came to.
    said: Option<String>,
    /// What the last list came to, until someone goes on from it.
    ended: Option<Ended>,
    /// Worktrees came back or changed, so the list is out of date.
    pub(super) changed: bool,
    /// The ones that went, which the list can leave out.
    pub(super) gone: BTreeSet<String>,
    /// What to tell above the list after leaving.
    pub(super) notice: Option<String>,
    looked: Instant,
}
enum View {
    /// Nothing of this is open.
    List,
    Projects(Projects),
    Review(Box<Review>),
    Work(Place),
    Ended(Place),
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
    /// Which ones are being checked now.
    progress: Arc<Progress>,
    total: Option<usize>,
    checked: usize,
    goes: Vec<Goes>,
    waits: BTreeMap<String, Waiting>,
    problems: Vec<String>,
    kept: BTreeSet<String>,
    /// The older setup that the yes takes over.
    older: Older,
    done: bool,
    index: usize,
    /// Whether the window shows all of what a person says yes to. It has to
    /// show the list again after each change.
    fits: bool,
}
enum Found {
    Step(Step),
    /// The end, with what the check learned about the projects.
    End(Auto, Older),
}
impl Drop for Review {
    fn drop(&mut self) {
        self.progress.stop.store(true, Relaxed)
    }
}
/// Something that takes a while on another thread.
struct Work {
    kind: Doing,
    title: String,
    progress: Arc<Progress>,
    after: mpsc::Receiver<Result<After>>,
    thread: Option<JoinHandle<()>>,
    /// Botmop ends as soon as this has.
    quit: bool,
    /// The list and line that someone was on.
    from: On,
    /// The background job, which goes on with what is left.
    job: Option<Job>,
    looked: Instant,
}
/// Someone undoes one that was just set aside, while the others have their turn.
struct Undoing {
    name: String,
    after: mpsc::Receiver<String>,
    thread: Option<JoinHandle<()>>,
}
impl Drop for Undoing {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}
/// What someone can count on when they leave.
#[derive(Clone, Copy, PartialEq)]
enum Doing {
    /// Sets worktrees aside. The rest can wait for the next run.
    Aside,
    /// Checks like the background job does.
    Check,
    /// Puts worktrees back, which ends only when all of them are.
    Back,
    /// Over in a moment.
    Save,
}
impl Drop for Work {
    fn drop(&mut self) {
        // What is on its way has to arrive before Botmop can end.
        self.progress.stop.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.join().ok();
        }
    }
}
/// What became of the worktrees that someone said yes to.
struct Ended {
    progress: Arc<Progress>,
    /// It's on, but its first check failed.
    failed: Option<String>,
    /// What turning it on left for the person to do.
    note: Option<String>,
}
/// Where to go when the work is done.
enum After {
    Show(Option<String>),
    /// It was just turned on.
    Done(Done),
    Leave(String),
    Tell(Vec<String>),
}
#[derive(Default)]
struct On {
    index: usize,
    /// Show what waits, though something was removed too.
    waiting: bool,
    message: Option<String>,
    /// What turning it on left for the person to do.
    note: Option<String>,
}

fn agent(row: &Row) -> bool {
    matches!(row.tree.owner, Owner::Codex | Owner::Claude)
}
impl Automatic {
    pub(super) fn new(world: World) -> Result<Self> {
        Ok(Self {
            facts: Facts::read(&world)?,
            world: Arc::new(world),
            view: View::List,
            work: None,
            undoing: None,
            said: None,
            ended: None,
            changed: false,
            gone: BTreeSet::new(),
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
        self.view = if self.work.is_some() {
            View::Work(Place::default())
        } else if self.ended.is_some() {
            View::Ended(Place::default())
        } else if self.on() {
            View::On(On::default())
        } else {
            self.projects()
        };
    }
    pub(super) fn repair(&mut self) {
        if self.facts.trouble.is_none() || self.working() {
            return;
        }
        self.notice = None;
        let title = "Starting automatic cleanup again";
        self.work(Doing::Check, title, Arc::default(), |w| {
            Ok(After::Show(Some(automatic::repair(w)?.into())))
        });
    }
    /// Whether something moves worktrees now.
    pub(super) fn working(&self) -> bool {
        self.work.is_some()
    }
    /// Whether Botmop can quit now. Otherwise it does by itself once what is
    /// on its way has arrived, and shows that.
    pub(super) fn quits(&mut self) -> bool {
        let Some(work) = &mut self.work else {
            return true;
        };
        work.quit = true;
        work.progress.stop.store(true, Relaxed);
        if !matches!(self.view, View::Work(_)) {
            self.view = View::Work(Place::default());
        }
        false
    }
    /// What to say in the terminal after someone quit without going on from
    /// the result.
    pub(super) fn farewell(&self) -> Option<String> {
        let ended = self.ended.as_ref()?;
        let mut lines = vec![live::result(&ended.progress.items())];
        lines.extend(self.fate(ended));
        lines.extend(ended.failed.iter().chain(&ended.note).cloned());
        lines.extend(self.cron());
        if self.on() {
            lines.push("botmop status shows each one.".into());
        }
        Some(lines.join("\n"))
    }
    /// What happens to the worktrees of that list from now on.
    fn fate(&self, ended: &Ended) -> Vec<String> {
        let mut lines = vec![];
        let aside = self.aside(ended);
        if !aside.is_empty() {
            lines.push(automatic::deletion(&self.facts, &aside));
        }
        let items = ended.progress.items();
        let left = items.iter().filter(|i| matches!(i.state, State::Left));
        lines.extend(automatic::rest(&self.facts, left.count()));
        lines
    }
    /// What that list set aside and is still there.
    fn aside(&self, ended: &Ended) -> Vec<&Receipt> {
        let items = ended.progress.items();
        let went = |s: &State| matches!(s, State::Aside | State::Held);
        let went = items.iter().filter(|i| went(&i.state));
        let went: BTreeSet<_> = went.map(|i| i.tree.id()).collect();
        // A later run may have set aside the same worktree again.
        let at = ended.progress.at();
        let mut all = self.facts.aside();
        all.retain(|r| Some(r.created) == at && went.contains(&r.tree.id()));
        all
    }
    fn cron(&self) -> Vec<String> {
        let line = self.facts.cron().into_iter();
        line.flat_map(|line| [CRON.to_string(), line]).collect()
    }
    pub(super) fn banner(&self, rows: &[Row]) -> Banner {
        if let Some(work) = &self.work {
            let more = match work.progress.count().1 {
                0 => String::new(),
                _ => live::overall(&work.progress),
            };
            return Banner::Work(work.title.clone(), more);
        }
        if let Some(ended) = &self.ended {
            return Banner::Work(live::result(&ended.progress.items()), String::new());
        }
        if !self.on() {
            return Banner::Off;
        }
        if let (Some(text), Some(fix)) = (&self.facts.trouble, self.facts.fix()) {
            return Banner::Trouble(text.clone(), fix);
        }
        let new: Vec<_> = self.items(rows).into_iter().filter(|p| p.new).collect();
        let more = match &new[..] {
            [] => match (self.facts.aside().len(), self.facts.partly_back().len()) {
                (0, 0) => String::new(),
                (0, 1) => "1 worktree misses local files".into(),
                (0, n) => format!("{n} worktrees miss local files"),
                (n, _) => format!("{} set aside", worktrees(n)),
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
    /// Do something that takes a while on another thread, and show it.
    fn work(
        &mut self,
        kind: Doing,
        title: impl Into<String>,
        progress: Arc<Progress>,
        task: impl FnOnce(&World) -> Result<After> + Send + 'static,
    ) {
        let (tx, after) = mpsc::channel();
        let (world, shown) = (self.world.clone(), progress.clone());
        let hold = signals::hold();
        let thread = std::thread::spawn(move || {
            let _hold = hold;
            let _shown = work::show(&shown);
            tx.send(task(&world).map_err(plain)).ok();
        });
        let from = match &self.view {
            View::On(on) => On {
                message: None,
                note: None,
                ..*on
            },
            _ => On::default(),
        };
        self.ended = None;
        self.said = None;
        self.work = Some(Work {
            kind,
            title: title.into(),
            progress,
            after,
            thread: Some(thread),
            quit: false,
            from,
            job: self.facts.job.clone(),
            looked: Instant::now(),
        });
        self.view = View::Work(Place::default());
    }

    /// Go on once the work is over.
    fn finish(&mut self) -> Result<Flow> {
        let Some(work) = &mut self.work else {
            return Ok(Flow::Stay);
        };
        let result = match work.after.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => {
                if work.looked.elapsed() > Duration::from_secs(1) {
                    work.looked = Instant::now();
                    work.job = Job::load(&self.world.dir);
                }
                return Ok(Flow::Stay);
            }
            Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!(
                "Botmop stopped partway. Open it again to see where things stand."
            )),
        };
        let (quit, from) = (work.quit, std::mem::take(&mut work.from));
        let (kind, progress) = (work.kind, work.progress.clone());
        self.work = None;
        self.changed |= kind != Doing::Aside;
        let items = progress.items();
        let went = |s: &State| matches!(s, State::Aside | State::Held | State::Removed);
        let went = items.iter().filter(|i| went(&i.state));
        self.gone.extend(went.map(|i| i.tree.id()));
        self.facts = Facts::read(&self.world)?;
        let watched = matches!(self.view, View::Work(_));
        let list = |notice: &mut Option<String>, text| {
            *notice = Some(text);
            View::List
        };
        self.view = match result {
            Ok(After::Done(done)) => {
                let note = (!done.notes.is_empty()).then(|| done.notes.join(" "));
                if items.is_empty() {
                    let message = done.failed;
                    View::On(On {
                        message,
                        note,
                        ..from
                    })
                } else {
                    self.ended = Some(Ended {
                        progress,
                        failed: done.failed,
                        note,
                    });
                    match watched {
                        true => View::Ended(Place::default()),
                        false => View::List,
                    }
                }
            }
            Ok(After::Show(Some(text))) if !watched => list(&mut self.notice, text),
            Ok(After::Show(message)) => View::On(On { message, ..from }),
            Ok(After::Leave(text)) => list(&mut self.notice, text),
            Ok(After::Tell(lines)) => View::Message(lines),
            Err(e) => View::Message(vec![format!("{e:#}")]),
        };
        // Someone may not have read this yet, and its screen is over.
        if !matches!(self.view, View::Ended(_)) {
            let said = self.said.take();
            self.tell(said);
        }
        Ok(match (quit, &self.view) {
            (true, _) => Flow::Quit,
            (_, View::List) if watched => Flow::List,
            _ => Flow::Stay,
        })
    }
    /// Take in what the other threads found or finished.
    pub(super) fn poll(&mut self) -> Result<Flow> {
        if let Some(undoing) = &self.undoing {
            match undoing.after.try_recv() {
                Err(TryRecvError::Empty) => {}
                said => {
                    self.tell(said.ok());
                    self.undoing = None;
                    self.changed = true;
                    if self.work.is_none() {
                        self.facts = Facts::read(&self.world)?;
                    }
                }
            }
        }
        if self.work.is_some() {
            return self.finish();
        }
        match &mut self.view {
            View::Review(review) => review.poll(),
            // The background job may have run meanwhile, or stopped working.
            View::On(_) | View::Ended(_) | View::List
                if self.looked.elapsed() > Duration::from_secs(3) =>
            {
                self.looked = Instant::now();
                let old = self.facts.read.elapsed() > Duration::from_secs(30);
                // What can be deleted now depends on another command.
                let busy = self.on() && journal::busy(&self.world.dir);
                let other = busy != self.facts.running;
                if old || other || stamp(&self.world.dir) != self.facts.stamp {
                    self.facts = Facts::read(&self.world)?;
                }
            }
            _ => {}
        }
        Ok(Flow::Stay)
    }
    /// Say what bringing one back came to, on whatever is on the screen now.
    fn tell(&mut self, said: Option<String>) {
        let place = match &mut self.view {
            View::Work(_) | View::Ended(_) => return self.said = said,
            View::Message(lines) => return lines.extend(said),
            View::On(on) => &mut on.message,
            // The list, or something that ends there.
            _ => &mut self.notice,
        };
        let all: Vec<_> = said.into_iter().chain(place.take()).collect();
        *place = (!all.is_empty()).then(|| all.join(" "));
    }
    /// How long to wait for a key before looking again.
    pub(super) fn wait(&self, motion: bool) -> Option<Duration> {
        match &self.view {
            _ if self.work.is_some() || self.undoing.is_some() => Some(progress::tick(motion)),
            View::Review(r) if !r.done => Some(progress::tick(motion)),
            View::On(_) | View::Ended(_) => Some(Duration::from_secs(4)),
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
            View::Work(place) => {
                if quit {
                    self.quits();
                } else if key == Key::Esc {
                    // It goes on behind the list.
                    return Ok(self.leave());
                } else if key == Key::Char('u') {
                    self.undo_one();
                } else if let Some(work) = &self.work {
                    place.key(key, &work.progress);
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
                    if self.world.barred().is_none() {
                        self.say_yes()
                    }
                }
                _ => review.key(key),
            },
            View::Ended(place) => match key {
                Key::Esc => {
                    self.ended = None;
                    return Ok(self.leave());
                }
                Key::Enter => {
                    let ended = self.ended.take();
                    let (message, note) = ended.map_or((None, None), |e| (e.failed, e.note));
                    self.view = View::On(On {
                        message,
                        note,
                        ..On::default()
                    });
                }
                Key::Char('u') => self.undo(),
                _ => {
                    if let Some(ended) = &self.ended {
                        place.key(key, &ended.progress);
                    }
                }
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
                Key::Char('y') => {
                    let title = "Turning off automatic cleanup";
                    self.work(Doing::Back, title, Arc::default(), |w| {
                        let mut lines = automatic::turn_off(w)?.lines();
                        // What is left for the person to do stays on the screen.
                        Ok(match lines.len() {
                            1 => After::Leave(lines.remove(0)),
                            _ => After::Tell(lines),
                        })
                    })
                }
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
            by: match &auto {
                Some(old) => old.by.clone(),
                None => self.world.agent.map(String::from),
            },
        };
        if auto.is_some() && adds.is_empty() {
            let title = "Saving your projects";
            self.work(Doing::Save, title, Arc::default(), move |w| {
                let mut j = open(w)?;
                ensure!(choice(&j.data.auto) == choice(&auto), CHANGED);
                j.set_auto(Some(new))?;
                Ok(After::Show(Some("Saved your projects.".into())))
            });
            return;
        }
        let adds = if auto.is_some() { adds } else { vec![] };
        self.view = View::Review(Box::new(self.review(new, &adds)));
    }
    fn review(&self, auto: Auto, adds: &[PathBuf]) -> Review {
        let progress = Arc::new(Progress::default());
        let at = (self.world.now)();
        let (tx, steps) = mpsc::channel();
        let (world, state) = (self.world.clone(), self.facts.state.clone());
        let shown = progress.clone();
        // The screen can ask for more days without another look.
        let look = Auto {
            days: 3,
            ..auto.clone()
        };
        let new = adds.to_vec();
        std::thread::spawn(move || {
            let _shown = work::show(&shown);
            let each = |step| drop(tx.send(Found::Step(step)));
            let stop = &shown.stop;
            let look = automatic::look(&world, &state, &look, &new, at, stop, &each);
            let (seen, older) = look;
            tx.send(Found::End(seen, older)).ok();
        });
        Review {
            auto,
            before: Box::new(self.facts.state.auto.clone()),
            at,
            adds: adds.iter().map(|p| project(p)).collect(),
            steps,
            progress,
            total: None,
            checked: 0,
            goes: vec![],
            waits: automatic::others(&self.facts, adds),
            problems: vec![],
            kept: BTreeSet::new(),
            older: Older::default(),
            done: false,
            index: 0,
            fits: false,
        }
    }
    fn say_yes(&mut self) {
        let View::Review(review) = &mut self.view else {
            return;
        };
        let mut goes: Vec<Goes> = review.shown().into_iter().cloned().collect();
        goes.retain(|g| !review.kept.contains(&g.tree.id()));
        // One that got hidden by more days stays kept as well.
        let kept = std::mem::take(&mut review.kept);
        let title = match goes.len() {
            0 => "Turning on automatic cleanup".to_string(),
            n => format!("Setting aside {}", worktrees(n)),
        };
        let looked = Looked::new(goes, std::mem::take(&mut review.waits));
        let (auto, before) = (review.auto.clone(), review.before.take());
        let older = review.older.clone();
        // The list doesn't say yet that Botmop keeps these.
        self.changed |= !kept.is_empty();
        self.work(Doing::Aside, title, looked.progress.clone(), move |w| {
            let person = w.agent.is_none();
            let done = automatic::turn_on(w, auto, &before, kept, &looked, &older, person)?;
            Ok(After::Done(done))
        });
    }
    /// Bring back the selected worktree, or all that were just set aside.
    fn undo(&mut self) {
        let (aside, removed) = (self.facts.aside(), self.facts.removed());
        let on = match &self.view {
            View::On(on) => Some(on),
            _ => None,
        };
        let chosen: Vec<_> = if let Some(ended) = &self.ended {
            self.aside(ended)
        } else if removed.is_empty() {
            aside
        } else if let Some(on) = on.filter(|on| self.facts.history(on.waiting)) {
            let all = aside.into_iter().chain(removed);
            all.skip(on.index).take(1).collect()
        } else {
            vec![]
        };
        let size = |r: &Receipt| r.bytes.unwrap_or(0);
        let items = chosen.iter();
        let items = items.map(|r| work::Item::new(&r.tree, size(r), Size::default()));
        let progress = Arc::new(Progress::new(items.collect()));
        let chosen: Vec<_> = chosen
            .iter()
            .map(|r| Asked {
                id: r.id.clone(),
                name: name(&r.tree),
                aside: r.pending(),
            })
            .collect();
        let text = match &chosen[..] {
            [] => return,
            [one] => format!("Bringing back {}", one.name),
            many => format!("Bringing back {}", worktrees(many.len())),
        };
        self.work(Doing::Back, text, progress, move |w| bring_back(w, &chosen));
    }
    /// Bring back the chosen one of those that were just set aside, while the
    /// others still have their turn.
    fn undo_one(&mut self) {
        let (View::Work(place), Some(work)) = (&self.view, &self.work) else {
            return;
        };
        let Some(item) = work.undoes(place).filter(|_| self.undoing.is_none()) else {
            return;
        };
        let (tx, after) = mpsc::channel();
        let (world, name) = (self.world.clone(), name(&item.tree));
        let (hold, one) = (signals::hold(), name.clone());
        let progress = work.progress.clone();
        let thread = std::thread::spawn(move || {
            let _hold = hold;
            let said = bring_one_back(&world, &item.tree, &one);
            // Its line says so at once. The work finds out a little later.
            if said.is_ok() {
                progress.came_back(&item.tree);
            }
            let said = said.unwrap_or_else(|e| format!("{one}: {:#}", plain(e)));
            tx.send(said).ok();
        });
        self.said = None;
        self.undoing = Some(Undoing {
            name,
            after,
            thread: Some(thread),
        });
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
        let title = "Saving your choice";
        self.work(Doing::Save, title, Arc::default(), move |w| {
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

/// Say it in the words of the screen when another command is in the way.
fn plain(e: anyhow::Error) -> anyhow::Error {
    if report::busy(&e) {
        anyhow::anyhow!("Another Botmop command is running. Try again when it ends.")
    } else {
        e
    }
}
/// Bring back one that a cleanup in this window has set aside.
fn bring_one_back(w: &World, tree: &Tree, name: &str) -> Result<String> {
    let mut j = Journal::open_to_undo(w.dir.clone())?;
    let mut all = j.data.receipts.iter().rev();
    let id = all.find(|r| r.auto() && r.tree.admin_id == tree.admin_id);
    let id = id.context("It isn't set aside")?.id.clone();
    let back = maintenance::restore(&mut j, &id, (w.now)())?;
    Ok(automatic::came_back(name, &back, true))
}
/// A worktree that someone wants back.
struct Asked {
    id: String,
    name: String,
    /// It was still set aside then.
    aside: bool,
}
fn bring_back(w: &World, chosen: &[Asked]) -> Result<After> {
    let mut j = Journal::open_to_undo(w.dir.clone())?;
    let (mut lines, mut failed) = (vec![], false);
    let mut whole = 0;
    for one in chosen {
        match maintenance::restore(&mut j, &one.id, (w.now)()) {
            Ok(back)
                if back
                    == (Back {
                        files: back.files,
                        remade: back.remade,
                        ..Back::default()
                    }) =>
            {
                whole += 1
            }
            Ok(back) => lines.push(automatic::came_back(&one.name, &back, one.aside)),
            Err(e) => {
                failed = true;
                lines.push(format!("{}: {e:#}", one.name));
            }
        }
    }
    let all = match (whole, chosen) {
        (0, _) => None,
        (1, [one]) => Some(format!(
            "Brought back {}. Botmop keeps it from now on.",
            one.name
        )),
        (n, _) => Some(format!(
            "Brought back {}. Botmop keeps them from now on.",
            worktrees(n)
        )),
    };
    lines.splice(0..0, all);
    Ok(match lines.len() {
        1 if !failed => After::Show(lines.pop()),
        _ => After::Tell(lines),
    })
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
                Found::End(auto, older) => {
                    let days = self.auto.days;
                    self.auto = Auto { days, ..auto };
                    self.older = older;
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
        motion: bool,
    ) {
        let items = self.items(rows);
        let (facts, world) = (&self.facts, &self.world);
        match &mut self.view {
            View::List => {}
            View::Projects(p) => p.draw(f, area, t, facts, &items, scanning),
            View::Review(r) => r.draw(f, area, t, world),
            View::Work(place) => {
                if let Some(work) = &self.work {
                    let undo = match (&self.undoing, &self.said) {
                        (Some(undoing), _) => Some(format!("Bringing back {}", undoing.name)),
                        (_, said) => said.clone(),
                    };
                    work.draw(f, area, t, place, (&self.facts.state, undo), motion)
                }
            }
            View::Ended(_) => self.draw_ended(f, area, t),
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
        if let Some(agent) = world.barred() {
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
        let older = self.older.texts(&self.auto);
        let older = older.iter().map(|text| safe(text));
        let older = older.collect::<Vec<_>>().join("\n");
        if !older.is_empty() {
            texts.push((older, Style::default()));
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
            (false, Some(all)) => {
                let now = live::now(&self.progress).map(|now| format!("  ·  {now}"));
                let text = format!("Checking {} of {all}", self.checked);
                fit(&(text + &now.unwrap_or_default()), width)
            }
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
                        _ if world.barred().is_some() => "",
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
impl Work {
    /// The chosen one, when this has set it aside and `u` brings it back.
    fn undoes(&self, place: &Place) -> Option<work::Item> {
        let runs = matches!(self.kind, Doing::Aside | Doing::Check);
        let item = place.chosen(&self.progress).filter(|_| runs)?;
        matches!(item.state, State::Aside | State::Held).then_some(item)
    }
    /// `before` is what Botmop had written down when this began, and `undo` says
    /// how bringing one back goes.
    fn draw(
        &self,
        f: &mut Frame,
        area: Rect,
        t: Theme,
        place: &mut Place,
        (before, undo): (&journal::State, Option<String>),
        motion: bool,
    ) {
        // Without the line for cron, nothing starts the job.
        let job = self.job.as_ref().filter(|j| j.kind != Kind::Cron);
        let next = job.map(|j| clock::next(j.minute, botmop::now()));
        let next = next.map(|at| clock::local(maintenance::goes_on(before, at)).time());
        let next = match next {
            Some(at) => format!("The rest goes on at {at}."),
            None => "The rest goes on at the next run.".into(),
        };
        let any = self.progress.count().1 > 0;
        let undoes = self.undoes(place).is_some();
        let undo = undo.map(|text| (safe(&text), t.accent));
        let mut notes: Vec<_> = undo.into_iter().collect();
        if self.kind == Doing::Aside && any {
            let until = job.zip(self.progress.at());
            let until = until.map(|(job, at)| clock::local(automatic::deleted(job, at)).time());
            let until = match until {
                Some(at) => format!("until {at}"),
                None => "for at least an hour".into(),
            };
            let mut safe = format!("Nothing is deleted yet. Everything can come back {until}.");
            let items = self.progress.items();
            if !undoes && items.iter().any(|i| matches!(i.state, State::Aside)) {
                safe += " Choose one with ↑ ↓ to undo it.";
            }
            notes.push((safe, t.accent));
        }
        let leave = match (self.kind, self.quit) {
            (Doing::Save, _) => String::new(),
            (Doing::Back, false) => "Quit any time. Everything goes back first.".into(),
            (Doing::Back, true) => "Quitting once everything is back.".into(),
            (_, false) => format!("Quit any time. {next}"),
            (_, true) => format!("Stopping after this one. {next}"),
        };
        if !leave.is_empty() {
            notes.push((leave, if self.quit { t.wait } else { t.muted }));
        }
        let screen = Screen {
            head: TITLE,
            title: self.title.clone(),
            progress: &self.progress,
            over: None,
            notes,
            keys: match self.quit {
                true => &[],
                false => &[
                    ("u", if undoes { "undo" } else { "" }),
                    ("esc", "back"),
                    ("q", "stop and quit"),
                ],
            },
            motion,
        };
        screen.draw(f, area, t, place);
    }
}
impl Automatic {
    fn draw_ended(&mut self, f: &mut Frame, area: Rect, t: Theme) {
        let Some(ended) = &self.ended else { return };
        let aside = self.aside(ended);
        let mut over = self.fate(ended).join(" ");
        if !aside.is_empty() {
            over += automatic::UNDO;
        }
        let undo = !aside.is_empty();
        let asks = ended.failed.iter().chain(&ended.note).chain(&self.said);
        let mut notes: Vec<_> = asks.map(|text| (safe(text), t.wait)).collect();
        notes.extend(self.cron().into_iter().map(|text| (text, t.wait)));
        let screen = Screen {
            head: TITLE,
            title: live::result(&ended.progress.items()),
            progress: &ended.progress,
            over: Some(over),
            notes,
            keys: &[
                ("↵", "done"),
                ("u", if undo { "undo" } else { "" }),
                ("q", "quit"),
            ],
            motion: false,
        };
        if let View::Ended(place) = &mut self.view {
            screen.draw(f, area, t, place);
        }
    }
}
const CRON: &str = "Add this line with crontab -e, because this system starts jobs with cron:";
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
            let undo = match removed.is_empty() {
                true => automatic::UNDO,
                false => "",
            };
            let text = set_aside(facts, &aside) + undo;
            say(f, &mut y, text, t.title);
        } else if facts
            .last
            .as_ref()
            .is_some_and(|c| c.at <= facts.since() + 60)
            && removed.is_empty()
        {
            let text = "Automatic cleanup is on. Nothing to remove right now.";
            say(f, &mut y, text.into(), t.title);
        }
        if let Some(text) = automatic::incomplete(&facts.partly_back()) {
            let text = text + " botmop status names the commands.";
            say(f, &mut y, text, t.wait);
        }
        if let Some(text) = &self.note {
            say(f, &mut y, safe(text), t.wait);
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
            say(f, &mut y, CRON.into(), t.wait);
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
            let chosen = aside.iter().chain(&removed).nth(self.index);
            let unsure = chosen.and_then(|r| match r.phase {
                Phase::Removed => maintenance::missing(&r.unsure, true),
                _ => maintenance::unconfirmed(&r.unsure),
            });
            let (text, style) = match unsure {
                Some(text) => (safe(&text), t.wait),
                None => (summary(waiting), t.muted),
            };
            let y = area.height.saturating_sub(2 + gap);
            f.render_widget(span(fit(&text, area.width.into()), style), row(area, y));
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
        let next = facts.next_run();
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
            (_, Some(Some(until))) => format!("  files until {}", clock::local(*until).date()),
            // Nobody has decided about these.
            (_, Some(None)) => "  files stay".into(),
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
    if let Some(more) = automatic::incomplete(&facts.partly_back()) {
        text += &format!(" {more} Botmop tries once more to put them back.");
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
