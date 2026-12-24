//! What Botmop is doing at this moment, for whoever waits for it.
//!
//! The work says where it is as it goes, and a screen or a line in the
//! terminal shows that. A person can also ask it to stop. Nothing else here
//! changes what the work does.
use crate::{disk::Usage, git::Tree, policy, signals};
use anyhow::{Result, ensure};
use rustix::process::{Pid, Signal, kill_process_group};
use std::{
    cell::RefCell,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        mpsc::{self, RecvTimeoutError},
    },
    time::{Duration, Instant},
};

/// What happens to a worktree right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Changes,
    Merge,
    GitHub,
    Count,
    Tracked,
    Compare,
    /// It passed, and the ones before it move first.
    Next,
    Unused,
    Move,
    Again,
    Copy,
    Delete,
    Remake,
    Back,
}
impl Step {
    pub fn text(self) -> &'static str {
        match self {
            Self::Changes => "Looking for local changes",
            Self::Merge => "Looking for its merge",
            Self::GitHub => "Asking GitHub about a merge",
            Self::Count => "Counting files",
            Self::Tracked => "Comparing with Git",
            Self::Compare => "Comparing files",
            Self::Next => "Checked, up next",
            Self::Unused => "Making sure nothing uses it",
            Self::Move => "Moving it aside",
            Self::Again => "Comparing again",
            Self::Copy => "Copying local files",
            Self::Delete => "Deleting",
            Self::Remake => "Making it from its branch",
            Self::Back => "Putting it back",
        }
    }
}
/// How far a step is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Far {
    Unknown,
    /// So many files, of all when that is known.
    Files(u64, Option<u64>),
    Bytes(u64, u64),
}

/// One worktree or folder that is being worked on.
#[derive(Debug)]
pub struct Work {
    began: Instant,
    now: Mutex<(Step, Instant)>,
    done: AtomicU64,
    total: AtomicU64,
    /// Whether that total covers the whole step.
    known: AtomicBool,
    /// Whether the step counts files, and not what they hold.
    counts: AtomicBool,
    /// What an earlier look found out about its files.
    size: Size,
    /// It's on its way, so it has to arrive before anything can stop.
    moving: AtomicBool,
    stop: Arc<AtomicBool>,
}
impl Work {
    fn new(size: Size, all: &Progress) -> Self {
        Self {
            began: Instant::now(),
            now: Mutex::new((Step::Changes, Instant::now())),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            known: AtomicBool::new(false),
            counts: AtomicBool::new(false),
            size,
            moving: AtomicBool::new(false),
            stop: all.stop.clone(),
        }
    }
    pub fn step(&self) -> Step {
        held(&self.now).0
    }
    /// How long the step has taken.
    pub fn since(&self) -> Duration {
        held(&self.now).1.elapsed()
    }
    pub fn far(&self) -> Far {
        let (done, total) = (self.done.load(Relaxed), self.total.load(Relaxed));
        match self.step() {
            Step::Count if done > 0 => Far::Files(done, (total > 0).then_some(total.max(done))),
            Step::Tracked | Step::Compare | Step::Again | Step::Copy | Step::Delete
                if total > 0 =>
            {
                Far::Bytes(done.min(total), total)
            }
            _ => Far::Unknown,
        }
    }
    /// The part of all its work that is over, for a bar.
    fn share(&self) -> f64 {
        let (done, total) = (self.done.load(Relaxed), self.total.load(Relaxed));
        let part = (done as f64 / total.max(1) as f64).min(1.);
        match self.step() {
            Step::Changes | Step::Merge | Step::GitHub => 0.,
            Step::Count => 0.1 * part,
            Step::Tracked | Step::Next => 0.1,
            Step::Compare | Step::Copy | Step::Remake => 0.1 + 0.4 * part,
            Step::Unused | Step::Move | Step::Back => 0.5,
            Step::Again | Step::Delete => 0.5 + 0.5 * part,
        }
    }
}
/// What there is to read in a worktree or folder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Size {
    pub files: u64,
    /// What the files hold, which can be more than the disk space they take.
    pub length: u64,
}
impl From<&Usage> for Size {
    fn from(u: &Usage) -> Self {
        Self {
            files: u.files,
            length: u.length,
        }
    }
}

/// What became of one, or will.
#[derive(Clone, Debug)]
pub enum State {
    /// Its turn comes.
    Left,
    Works(Arc<Work>),
    /// It was only looked at.
    Checked,
    Aside,
    Removed,
    Trashed,
    Back,
    /// It stays where it is, with the reason.
    Stays(Why),
    /// It moved, a check failed after that, and it couldn't go back.
    Held,
}
impl State {
    /// It stays because of this.
    pub fn stays(e: &anyhow::Error) -> Self {
        Self::Stays(Why {
            code: policy::code(e),
            text: policy::reason(e),
        })
    }
}
/// Why one stays, as the journal's list of what waits has it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Why {
    pub code: String,
    pub text: String,
}
impl State {
    pub fn over(&self) -> bool {
        !matches!(self, Self::Left | Self::Works(_))
    }
}
#[derive(Clone, Debug)]
pub struct Item {
    pub tree: Tree,
    /// A folder in it, when the work isn't about the whole worktree.
    pub rel: Option<PathBuf>,
    /// The space that it frees.
    pub bytes: u64,
    pub size: Size,
    pub state: State,
}
impl Item {
    pub fn new(tree: &Tree, bytes: u64, size: Size) -> Self {
        Self {
            tree: tree.clone(),
            rel: None,
            bytes,
            size,
            state: State::Left,
        }
    }
    /// One folder in a worktree.
    pub fn folder(tree: &Tree, rel: &Path, bytes: u64) -> Self {
        Self {
            rel: Some(rel.into()),
            ..Self::new(tree, bytes, Size::default())
        }
    }
    /// A worktree that no earlier look measured.
    pub(crate) fn tree(tree: &Tree) -> Self {
        Self::new(tree, 0, Size::default())
    }
    fn same(&self, tree: &Tree, rel: Option<&Path>) -> bool {
        self.tree.admin_id == tree.admin_id && self.rel.as_deref() == rel
    }
    /// About how much there is to do, in the bytes that take as long.
    fn cost(&self) -> f64 {
        self.size.length as f64 + self.size.files as f64 * FILE
    }
}
/// Opening a file takes about as long as reading this much of it.
const FILE: f64 = 64. * 1024.;
/// And everything else that a worktree needs, about as long as this. It only
/// shapes the bar. The estimate goes by the time that others took.
const REST: f64 = 512. * 1024. * 1024.;

/// A list of worktrees or folders and how far each is.
#[derive(Debug)]
pub struct Progress {
    items: Mutex<Vec<Item>>,
    /// When the work began and when each of them was over, with its cost.
    began: Instant,
    ends: Mutex<Vec<(Instant, f64)>>,
    /// The time that the work writes down, once it is known.
    at: AtomicU64,
    /// Set it to stop at the next safe moment.
    pub stop: Arc<AtomicBool>,
}
impl Default for Progress {
    fn default() -> Self {
        Self::new(vec![])
    }
}
fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
impl Progress {
    pub fn new(items: Vec<Item>) -> Self {
        Self {
            items: Mutex::new(items),
            began: Instant::now(),
            ends: Mutex::default(),
            at: AtomicU64::new(0),
            stop: Arc::default(),
        }
    }
    /// Someone brought this one back, though it was set aside before.
    pub fn came_back(&self, tree: &Tree) {
        self.all_back(|t| t.admin_id == tree.admin_id)
    }
    fn all_back(&self, is_back: impl Fn(&Tree) -> bool) {
        for item in held(&self.items).iter_mut() {
            let aside = item.rel.is_none() && matches!(item.state, State::Aside | State::Held);
            if aside && is_back(&item.tree) {
                item.state = State::Back;
            }
        }
    }
    pub fn items(&self) -> Vec<Item> {
        held(&self.items).clone()
    }
    /// How many are over, and how many there are.
    pub fn count(&self) -> (usize, usize) {
        let items = held(&self.items);
        (items.iter().filter(|i| i.state.over()).count(), items.len())
    }
    pub fn began(&self) -> Instant {
        self.began
    }
    /// The undo hour of what is set aside goes from this time.
    pub fn at(&self) -> Option<u64> {
        Some(self.at.load(Relaxed)).filter(|at| *at > 0)
    }
    pub(crate) fn counts_from(&self, now: u64) {
        self.at.store(now, Relaxed)
    }
    /// Whether a person asked it to stop, or closes Botmop.
    pub fn stopping(&self) -> bool {
        self.stop.load(Relaxed) || signals::asked()
    }
    /// The one that has been at work for longest.
    pub fn now(&self) -> Option<(Item, Arc<Work>)> {
        let items = held(&self.items);
        let works = items.iter().filter_map(|i| match &i.state {
            State::Works(work) => Some((i, work)),
            _ => None,
        });
        let (item, work) = works.min_by_key(|(_, work)| work.began)?;
        Some((item.clone(), work.clone()))
    }
    /// The part of everything that is over, for a bar.
    pub fn ratio(&self) -> f64 {
        let (mut over, mut all) = (0., 0.);
        for item in held(&self.items).iter() {
            let cost = item.cost() + REST;
            all += cost;
            over += cost
                * match &item.state {
                    State::Left => 0.,
                    State::Works(work) => work.share(),
                    _ => 1.,
                };
        }
        if all > 0. { over / all } else { 0. }
    }
    /// About how long the rest takes, once enough of them are over to tell.
    pub fn left(&self) -> Option<Duration> {
        let items = held(&self.items);
        let mut from = self.began;
        let mut took = vec![];
        for &(at, cost) in held(&self.ends).iter() {
            took.push((cost, (at - from).as_secs_f64()));
            from = at;
        }
        let rest = items.iter().filter(|i| !i.state.over()).map(Item::cost);
        let rest = estimate(&took, &rest.collect::<Vec<_>>())?;
        // The time that the one at work has had counts too.
        Some(Duration::from_secs_f64(
            (rest - from.elapsed().as_secs_f64()).max(0.),
        ))
    }

    fn find(&self, tree: &Tree, rel: Option<&Path>) -> usize {
        let mut items = held(&self.items);
        items
            .iter()
            .position(|i| i.same(tree, rel))
            .unwrap_or_else(|| {
                let mut item = Item::new(tree, 0, Size::default());
                item.rel = rel.map(Path::to_owned);
                items.push(item);
                items.len() - 1
            })
    }
}
/// How long worktrees with these costs take, going by the cost and the time of
/// others. Each takes some time whatever its size, and more for its files. When
/// that doesn't describe the others well, nobody can tell.
fn estimate(took: &[(f64, f64)], rest: &[f64]) -> Option<f64> {
    if took.len() < 3 || rest.is_empty() {
        return None;
    }
    let n = took.len() as f64;
    let (x, y) = took.iter().fold((0., 0.), |(x, y), t| (x + t.0, y + t.1));
    let (x, y) = (x / n, y / n);
    let over: f64 = took.iter().map(|t| (t.0 - x) * (t.1 - y)).sum();
    let under: f64 = took.iter().map(|t| (t.0 - x) * (t.0 - x)).sum();
    // More files never make it faster, and no worktree takes less than nothing.
    let slope = if under > 0. {
        (over / under).max(0.)
    } else {
        0.
    };
    let slope = if x > 0. { slope.min(y / x) } else { slope };
    let base = y - slope * x;
    let off: f64 = took.iter().map(|t| (t.1 - base - slope * t.0).abs()).sum();
    let largest = took.iter().map(|t| t.0).fold(0., f64::max);
    let known = rest.iter().all(|cost| *cost <= 2. * largest.max(FILE));
    (off <= 0.35 * y * n && known).then(|| rest.iter().map(|cost| base + slope * cost).sum())
}

/// Where this thread's work shows.
#[derive(Clone)]
struct Here {
    all: Arc<Progress>,
    work: Option<Arc<Work>>,
}
thread_local! {
    static HERE: RefCell<Option<Here>> = const { RefCell::new(None) };
}
/// Say what this thread's work is about before it begins. One that had a turn
/// before keeps its line.
pub fn list(items: impl IntoIterator<Item = Item>) {
    if let Some(here) = here() {
        let mut all = held(&here.all.items);
        for new in items {
            if !all.iter().any(|i| i.same(&new.tree, new.rel.as_deref())) {
                all.push(new);
            }
        }
    }
}
/// Work on this thread shows somewhere until this goes.
pub struct Shown(Option<Here>);
impl Drop for Shown {
    fn drop(&mut self) {
        let before = self.0.take();
        HERE.with(|here| *here.borrow_mut() = before);
    }
}
fn set(new: Option<Here>) -> Shown {
    Shown(HERE.with(|here| here.replace(new)))
}
fn here() -> Option<Here> {
    HERE.with(|here| here.borrow().clone())
}
fn work() -> Option<Arc<Work>> {
    HERE.with(|here| here.borrow().as_ref()?.work.clone())
}
/// Show what this thread does in `all`.
pub fn show(all: &Arc<Progress>) -> Shown {
    set(Some(Here {
        all: all.clone(),
        work: None,
    }))
}
/// What another thread needs, so that what it does for this one shows too.
#[derive(Clone)]
pub struct Share(Option<Here>);
pub fn share() -> Share {
    Share(here())
}
impl Share {
    pub fn show(&self) -> Shown {
        set(self.0.clone())
    }
    /// The same for work that isn't on the list. It ends too when a person asks
    /// to stop.
    pub(crate) fn unlisted(&self) -> Shown {
        set(self.0.clone().map(|here| Here {
            work: Some(Arc::new(Work::new(Size::default(), &here.all))),
            ..here
        }))
    }
}

/// A worktree's turn. It goes back to waiting for one when nobody says how it
/// ended.
pub struct Turn {
    at: Option<(Arc<Progress>, usize)>,
    _shown: Shown,
}
/// Begin with a worktree, or go on with one that another thread began.
pub fn turn(tree: &Tree, rel: Option<&Path>) -> Turn {
    let Some(Here { all, .. }) = here() else {
        return Turn {
            at: None,
            _shown: Shown(None),
        };
    };
    let i = all.find(tree, rel);
    let work = {
        let mut items = held(&all.items);
        let item = &mut items[i];
        match &item.state {
            State::Works(work) => work.clone(),
            _ => {
                let work = Arc::new(Work::new(item.size, &all));
                item.state = State::Works(work.clone());
                work
            }
        }
    };
    let shown = set(Some(Here {
        all: all.clone(),
        work: Some(work),
    }));
    Turn {
        at: Some((all, i)),
        _shown: shown,
    }
}
impl Turn {
    /// Learn what it frees, for one that wasn't on the list before.
    pub fn weighs(&self, bytes: u64) {
        if let Some((all, i)) = &self.at {
            held(&all.items)[*i].bytes = bytes;
        }
    }
    /// Let another thread go on with it.
    pub fn pass(mut self) {
        self.at = None;
    }
    pub fn end(mut self, state: State) {
        let Some((all, i)) = self.at.take() else {
            return;
        };
        let mut items = held(&all.items);
        let item = &mut items[i];
        // One that stays can be over long before its turn, which says nothing
        // about how long the others take.
        let stays = matches!(state, State::Stays(_));
        if matches!(item.state, State::Works(_)) && !stays {
            held(&all.ends).push((Instant::now(), item.cost()));
        }
        item.state = state;
    }
}
impl Drop for Turn {
    fn drop(&mut self) {
        if let Some((all, i)) = self.at.take() {
            held(&all.items)[i].state = State::Left;
        }
    }
}

/// Say which ones someone brought back, of those that were set aside before.
pub(crate) fn back(is_back: impl Fn(&Tree) -> bool) {
    if let Some(here) = here() {
        here.all.all_back(is_back);
    }
}

/// Say what comes next for this thread's worktree.
pub fn step(step: Step) {
    let Some(work) = work() else { return };
    let known = match step {
        Step::Count => work.size.files,
        Step::Compare | Step::Again => work.size.length,
        _ => 0,
    };
    let mut now = held(&work.now);
    // Two parts of one step count as one.
    if now.0 != step {
        work.done.store(0, Relaxed);
        work.total.store(known, Relaxed);
        work.known.store(known > 0, Relaxed);
        work.counts.store(step == Step::Count, Relaxed);
        *now = (step, Instant::now());
    }
}
/// This step will go through so many bytes more. An earlier look may have
/// found out about all of them.
pub fn expect(bytes: u64) {
    if let Some(work) = work().filter(|w| !w.known.load(Relaxed)) {
        work.total.fetch_add(bytes, Relaxed);
    }
}
/// This many bytes of files were read.
pub fn read(n: u64) {
    add(n, false)
}
/// One more file was counted.
pub fn file() {
    add(1, true)
}
fn add(n: u64, file: bool) {
    HERE.with(|here| {
        if let Some(work) = here.borrow().as_ref().and_then(|h| h.work.as_ref())
            && work.counts.load(Relaxed) == file
        {
            work.done.fetch_add(n, Relaxed);
        }
    });
}
/// End here when a person asked to stop. Call it only where the worktree is
/// still as it was. Once it's on its way, this lets it arrive.
pub fn go_on() -> Result<()> {
    let stop = HERE.with(|here| {
        let here = here.borrow();
        let work = here.as_ref().and_then(|h| h.work.as_ref());
        work.is_some_and(|w| !w.moving.load(Relaxed) && (w.stop.load(Relaxed) || signals::asked()))
    });
    ensure!(!stop, STOPPED);
    Ok(())
}
pub const STOPPED: &str = "stopped";
/// The same between two worktrees, where only a look can end. Whatever moves
/// something has to say so with `moving`, in a turn or as `unlisted` work.
/// Its last looks are cut off otherwise.
pub fn look_on() -> Result<()> {
    let moving = work().is_some_and(|w| w.moving.load(Relaxed));
    ensure!(moving || !asked(), STOPPED);
    Ok(())
}
/// Run a program that only looks at something, and wait for its answer. It ends
/// at once when a person asks to stop and `look_on` allows that.
pub(crate) fn answer(c: &mut Command) -> Result<Output> {
    fn all(from: Option<impl Read>, _open: mpsc::Sender<()>) -> std::io::Result<Vec<u8>> {
        let mut all = vec![];
        from.map_or(Ok(0), |mut from| from.read_to_end(&mut all))?;
        Ok(all)
    }
    let c = signals::apart(c).stdin(Stdio::null());
    let mut child = c.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let (out, err) = (child.stdout.take(), child.stderr.take());
    // Closes once the program has said everything.
    let (tx, open) = mpsc::channel();
    let also = tx.clone();
    std::thread::scope(|scope| {
        let out = scope.spawn(move || all(out, tx));
        let err = scope.spawn(move || all(err, also));
        let mut stopped = Ok(());
        while open.recv_timeout(Duration::from_millis(100)) == Err(RecvTimeoutError::Timeout) {
            stopped = look_on();
            if stopped.is_err() {
                kill_process_group(Pid::from_child(&child), Signal::KILL).ok();
                break;
            }
        }
        let [stdout, stderr] = [out, err].map(|part| part.join().expect("a reader panicked"));
        let status = child.wait()?;
        stopped?;
        Ok(Output {
            status,
            stdout: stdout?,
            stderr: stderr?,
        })
    })
}
/// From here on it has to arrive.
pub fn moving() {
    if let Some(work) = work() {
        work.moving.store(true, Relaxed);
    }
}
/// Whether a person asked this thread's work to stop.
pub fn asked() -> bool {
    HERE.with(|here| here.borrow().as_ref().is_some_and(|h| h.all.stopping()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stopping_ends_a_program_that_only_looks_but_never_a_move() {
        let sh = |text: &str| answer(Command::new("sh").args(["-c", text]));
        let said = sh("echo out; echo err >&2; exit 3").unwrap();
        assert_eq!(
            (&*said.stdout, &*said.stderr),
            (&b"out\n"[..], &b"err\n"[..])
        );
        assert_eq!(said.status.code(), Some(3));

        let all: Arc<Progress> = Arc::default();
        let _all = show(&all);
        all.stop.store(true, Relaxed);
        // Its own child has the output open for as long.
        let ends = || {
            let from = Instant::now();
            let error = sh("sleep 60 & sleep 60").unwrap_err();
            assert_eq!(error.to_string(), STOPPED);
            assert!(from.elapsed() < Duration::from_secs(30));
        };
        // Before the first worktree has its turn, and in a turn.
        ends();
        let _work = share().unlisted();
        ends();
        moving();
        assert!(sh("sleep 0.3").unwrap().status.success());
    }
}
