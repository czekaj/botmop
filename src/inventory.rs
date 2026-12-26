use crate::{
    activity::Activity,
    artifact::{self, Kind, Review, edited},
    carried, copies,
    disk::{self, Copies, Entry, Manifest, Usage},
    git::{self, History, Tree},
    journal::{State, Target},
    policy::{self, DAY},
    progress::{self, Progress, Step},
};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::{
    collections::BTreeMap,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
};

#[derive(Clone, Debug)]
pub struct Options {
    pub days: u64,
    pub unattended: bool,
    pub downloads: bool,
    /// Read every file of an install that is checked, instead of taking some by
    /// their dates. That takes a moment for each, so only a list that someone
    /// can clean from right away needs it.
    pub reading: bool,
    pub kinds: Vec<Kind>,
    pub paths: Vec<PathBuf>,
    /// Look past what an agent tool copied from the main checkout. Only for a
    /// rule that was approved to remove it along with the worktree.
    pub carried: bool,
    pub at: u64,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            days: 3,
            unattended: false,
            downloads: false,
            reading: false,
            kinds: vec![],
            paths: vec![],
            carried: false,
            at: crate::now(),
        }
    }
}
#[derive(Clone, Debug, Serialize)]
pub struct Output {
    pub path: PathBuf,
    pub kind: Kind,
    pub usage: Usage,
    pub reason: String,
    #[serde(skip)]
    pub target: Option<Target>,
    /// A separate choice on the interactive screen only.
    #[serde(skip)]
    pub review: Option<Target>,
    /// For an install on offer, the space of the folders inside it that a
    /// filter left out of this list. Cleaning the install removes them too.
    #[serde(skip)]
    pub hidden: Option<Usage>,
}
#[derive(Clone, Debug, Serialize)]
pub struct Row {
    pub id: String,
    pub tree: Tree,
    pub usage: Usage,
    pub reasons: Vec<String>,
    /// Metadata observed during the size scan, for a whole-checkout review.
    /// None where the worktree can't be removed whole: it holds a file of
    /// another owner, or a build folder with a repository that didn't pass.
    #[serde(skip)]
    pub stamp: Option<String>,
    pub outputs: Vec<Output>,
    /// The space outside the folders Botmop cleans: the project's own files
    /// and any folder of a kind it doesn't know. A cleanup leaves it alone.
    pub other_bytes: u64,
    /// The largest folders in that space, largest first.
    pub other_folders: Vec<Folder>,
    /// How many folders Botmop cleans are here but not listed, because
    /// `--kind` or `--path` left them out.
    #[serde(skip)]
    pub filtered: usize,
    /// The packages that someone is patching with pnpm, such as `vue@3.5.22`,
    /// and what they changed or added in any other install, such as `vue`. Those
    /// are in `node_modules`, where nobody would look for them before removing
    /// the worktree.
    #[serde(skip)]
    pub patches: Vec<PathBuf>,
    /// Where each of those is. A removal has to copy them all.
    #[serde(skip)]
    pub promised: Vec<PathBuf>,
    /// The installs that can hold something else of theirs, which a removal
    /// deletes without a copy. Like the two above, only for a worktree that a
    /// person can remove.
    #[serde(skip)]
    pub left_out: Vec<PathBuf>,
    /// The installs with files that the scan took by their dates. The page that
    /// asks to confirm a removal reads them first, with `read_installs`.
    #[serde(skip)]
    pub unread: Vec<PathBuf>,
    /// Its commits, compared with the main branch. A scan leaves this out:
    /// `Report::read_commits` fills it in for a report that names them.
    #[serde(rename = "commits", skip_serializing_if = "Option::is_none")]
    pub history: Option<History>,
}
/// A folder a cleanup leaves in place, with the space under it that is
/// outside the folders Botmop cleans.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Folder {
    pub path: PathBuf,
    pub bytes: u64,
    /// Whether Git ignores it, as it does what a tool generated. The
    /// project's own folders are tracked.
    pub ignored: bool,
}
/// How many of those folders a row names.
const NAMED: usize = 3;
/// A folder with less than this isn't worth naming.
const NOTABLE: u64 = 1_000_000;
/// The largest folders at the top of a worktree, by the space under each
/// that is outside the folders Botmop cleans.
fn largest(sizes: BTreeMap<PathBuf, u64>) -> Vec<Folder> {
    let mut found: Vec<_> = sizes
        .into_iter()
        // Git's own folder is nothing a person would look for here.
        .filter(|(path, bytes)| path != Path::new(".git") && *bytes >= NOTABLE)
        .map(|(path, bytes)| Folder {
            path,
            bytes,
            ignored: false,
        })
        .collect();
    found.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    found.truncate(NAMED);
    found
}
/// An install that a scan measured and left out, because nobody asked for
/// installs. Cleaning it means installing again.
#[derive(Clone, Debug)]
pub struct Offer {
    pub tree: Tree,
    pub path: PathBuf,
    pub kind: Kind,
    /// Its space, with the caches inside it.
    pub usage: Usage,
}
impl Offer {
    /// Check the install as a scan that was asked for installs would have.
    pub fn accept(&self) -> Result<Target> {
        let plan = verify(&self.tree, &self.path, self.kind, self.usage.estimate())?;
        Ok(Target {
            copies: self.usage.copies.clone(),
            ..plan
        })
    }
    /// Whether cleaning this install removes that folder with it.
    pub fn holds(&self, other: &Target) -> bool {
        other.tree.path == self.tree.path
            && other.rel != self.path
            && other.rel.starts_with(&self.path)
    }
    /// Whether cleaning that install removes this one with it, as
    /// `node_modules` does the Playwright browsers inside it.
    pub fn inside(&self, outer: &Offer) -> bool {
        self.tree.path == outer.tree.path
            && self.path != outer.path
            && self.path.starts_with(&outer.path)
    }
}
/// The installs that no other install on offer holds. Their space is all the
/// space on offer: an install's own figure counts the ones inside it.
pub fn outermost(offers: &[Offer]) -> Vec<&Offer> {
    let alone = |o: &&Offer| !offers.iter().any(|outer| o.inside(outer));
    offers.iter().filter(alone).collect()
}
/// The reason on a folder that only waits to be asked for.
pub const OFFERED: &str = "downloads_off";
/// The reason on a row that stands in for a worktree until its check ends.
pub const CHECKING: &str = "checking";
impl Row {
    pub fn finished(&self, history: &History) -> bool {
        self.reasons.is_empty() && self.stamp.is_some() && history.integrated()
    }
    pub fn bytes(&self, code: &str) -> u64 {
        freed([self], &[code])
    }
    /// Stands in for a worktree in a list until its check ends.
    pub fn waiting(tree: &Tree) -> Self {
        Self {
            id: tree.id(),
            tree: tree.clone(),
            usage: Usage::default(),
            reasons: vec![CHECKING.into()],
            stamp: None,
            outputs: vec![],
            other_bytes: 0,
            other_folders: vec![],
            filtered: 0,
            patches: vec![],
            promised: vec![],
            left_out: vec![],
            unread: vec![],
            history: None,
        }
    }
    /// The installs here that only wait to be asked for.
    pub fn offers(&self) -> Vec<Offer> {
        let offered = self.outputs.iter().filter(|o| o.reason == OFFERED);
        offered
            .filter(|o| {
                self.reasons.is_empty()
                    && !self.outputs.iter().any(|inner| {
                        inner.path != o.path
                            && inner.path.starts_with(&o.path)
                            && !matches!(inner.reason.as_str(), "ready" | OFFERED)
                    })
            })
            .map(|o| {
                // Its own files, the folders inside it that are listed apart
                // and the ones a filter left out. No file is in two of them,
                // and all of them count their shared space the way every
                // other folder of the report does.
                let mut usage = o.usage.clone();
                let inside = |i: &&Output| i.path != o.path && i.path.starts_with(&o.path);
                for inner in self.outputs.iter().filter(inside) {
                    usage.merge(&inner.usage);
                }
                if let Some(hidden) = &o.hidden {
                    usage.merge(hidden);
                }
                Offer {
                    tree: self.tree.clone(),
                    path: o.path.clone(),
                    kind: o.kind,
                    usage,
                }
            })
            .collect()
    }
    /// Why a folder here stays, in a sentence. An install is on offer on the
    /// cleanup screen only in a worktree that nothing else holds back.
    pub fn why(&self, o: &Output) -> &'static str {
        if o.reason == OFFERED && !self.reasons.is_empty() {
            "An install. Add --downloads to clean it with this worktree’s other folders"
        } else {
            policy::describe(&o.reason)
        }
    }
    pub fn is_waiting(&self) -> bool {
        self.reasons.first().is_some_and(|r| r == CHECKING)
    }
}
/// The space that cleaning every folder with one of these reasons frees.
pub fn freed<'a>(rows: impl IntoIterator<Item = &'a Row>, codes: &[&str]) -> u64 {
    Usage::together(
        rows.into_iter()
            .flat_map(|r| &r.outputs)
            .filter(|o| codes.contains(&o.reason.as_str()))
            .map(|o| &o.usage),
    )
}
/// Unchecked choices are separate from both ready space and installs.
pub fn reviewable<'a>(rows: impl IntoIterator<Item = &'a Row>) -> u64 {
    Usage::together(
        rows.into_iter()
            .flat_map(|r| &r.outputs)
            .filter(|o| o.review.is_some())
            .map(|o| &o.usage),
    )
}
pub fn offered(rows: &[&Row]) -> u64 {
    optional_space(rows).0
}

/// Additional space from installs, then from manual review. Each step
/// counts blocks that are freed only when their last copy is selected.
pub fn optional_space(rows: &[&Row]) -> (u64, u64) {
    let offers: Vec<Offer> = rows.iter().flat_map(|r| r.offers()).collect();
    let mut without = vec![];
    let mut with = vec![];
    for row in rows {
        let cleanable = |o: &&Output| matches!(o.reason.as_str(), "ready" | "app_open");
        for o in row.outputs.iter().filter(cleanable) {
            without.push(&o.usage);
            // An install takes the caches inside it along.
            let inside = |f: &Offer| {
                f.tree.path == row.tree.path && o.path != f.path && o.path.starts_with(&f.path)
            };
            if !offers.iter().any(inside) {
                with.push(&o.usage);
            }
        }
    }
    with.extend(outermost(&offers).into_iter().map(|o| &o.usage));
    let installs = Usage::together(with.iter().copied());
    let reviewed = rows
        .iter()
        .flat_map(|r| &r.outputs)
        .filter(|o| o.review.is_some())
        .map(|o| &o.usage);
    let all = Usage::together(with.into_iter().chain(reviewed));
    (
        installs.saturating_sub(Usage::together(without)),
        all.saturating_sub(installs),
    )
}
#[derive(Debug, Serialize)]
pub struct Report {
    pub schema: u32,
    pub scanned_at: u64,
    pub days: u64,
    pub rows: Vec<Row>,
    /// What couldn't be checked, which stops a cleanup without a person.
    pub warnings: Vec<String>,
    /// What a person should look at themselves.
    pub notes: Vec<String>,
    pub ready_bytes: u64,
    pub waiting_bytes: u64,
    /// What the installs that only wait to be asked for would add.
    pub offered_bytes: u64,
    pub allocated_bytes: u64,
    pub estimated_bytes: u64,
    pub unknown_bytes: u64,
}
impl Report {
    pub fn new(mut rows: Vec<Row>, warnings: Vec<String>, options: &Options) -> Self {
        let mut whole: Vec<_> = rows.iter_mut().map(|r| &mut r.usage.copies).collect();
        Copies::compact(&mut whole);
        // An install on offer brings the folders inside it that a filter
        // left out. They are counted with the listed folders, so that space
        // an install shares with a folder that is ready counts once when
        // both are cleaned.
        let mut folders = vec![];
        for o in rows.iter_mut().flat_map(|r| &mut r.outputs) {
            folders.push(&mut o.usage.copies);
            folders.extend(o.hidden.as_mut().map(|hidden| &mut hidden.copies));
        }
        Copies::compact(&mut folders);
        for o in rows.iter_mut().flat_map(|r| &mut r.outputs) {
            if let Some(target) = o.target.as_mut().or(o.review.as_mut()) {
                target.copies = o.usage.copies.clone();
            }
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.usage.estimate()));
        let ready = freed(&rows, &["ready"]);
        let approved = freed(&rows, &["ready", "app_open"]);
        let offered = offered(&rows.iter().collect::<Vec<_>>());
        Self {
            schema: 1,
            scanned_at: options.at,
            days: options.days,
            ready_bytes: ready,
            // Includes what those folders share with the ones ready now.
            waiting_bytes: approved.saturating_sub(ready),
            offered_bytes: offered,
            allocated_bytes: rows.iter().map(|r| r.usage.allocated).sum(),
            estimated_bytes: Usage::together(rows.iter().map(|r| &r.usage)),
            unknown_bytes: rows.iter().map(|r| r.usage.unknown).sum(),
            rows,
            warnings,
            notes: vec![],
        }
    }
    pub fn targets(&self, reason: &str) -> Vec<Target> {
        let mut list: Vec<_> = self
            .rows
            .iter()
            .flat_map(|r| &r.outputs)
            .filter(|o| o.reason == reason)
            .filter_map(|o| o.target.clone())
            .collect();
        list.sort_by_key(|t| std::cmp::Reverse(t.bytes));
        list
    }
    /// Read every worktree's commits, a few at a time. A scan doesn't, so
    /// that it stays quick: a report that names unmerged work asks for this.
    pub fn read_commits(&mut self) {
        let next = AtomicUsize::new(0);
        let trees: Vec<&Tree> = self.rows.iter().map(|r| &r.tree).collect();
        let workers = trees.len().min(8);
        let comparisons = git::Comparisons::default();
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|scope| {
            for _ in 0..workers {
                let (tx, next, trees, comparisons) = (tx.clone(), &next, &trees, &comparisons);
                scope.spawn(move || {
                    loop {
                        let i = next.fetch_add(1, Relaxed);
                        let Some(tree) = trees.get(i) else { break };
                        let _ = tx.send((i, comparisons.history(tree).ok().flatten()));
                    }
                });
            }
        });
        drop(tx);
        for (i, history) in rx {
            self.rows[i].history = history;
        }
    }
    /// The worktrees among these folders whose commits the main branch lacks.
    pub fn unmerged<'a>(&'a self, folders: &[Target]) -> Vec<&'a Row> {
        let holds = |r: &&Row| folders.iter().any(|t| t.tree.path == r.tree.path);
        let unmerged = |r: &&Row| r.history.as_ref().is_some_and(History::unmerged);
        self.rows.iter().filter(holds).filter(unmerged).collect()
    }
    pub fn find(&self, query: &str) -> Result<&Row> {
        let mut rows = self.rows.iter().filter(|r| r.id.starts_with(query));
        let row = rows
            .next()
            .ok_or_else(|| anyhow::anyhow!("worktree not found, run botmop scan"))?;
        ensure!(
            rows.next().is_none(),
            "ambiguous worktree ID, enter more characters"
        );
        Ok(row)
    }
}
/// What a scan reports while it works.
pub enum Event {
    /// What a person should look at themselves.
    Note(String),
    /// How many repositories it has found so far.
    Repos(usize),
    /// How many worktrees it has found so far.
    Listed(usize),
    /// Every worktree, before any of them is checked.
    Trees(Vec<Tree>),
    /// One finished check, by the worktree's place in that list.
    Checked(usize, Box<Result<Row>>),
    /// The end, with what couldn't be read along the way.
    Finished(Result<Vec<String>>),
}

/// Find worktrees and check them, telling the caller about each step. `find`
/// reports how many repositories it has so far.
pub fn stream(
    find: impl FnOnce(&mut dyn FnMut(usize)) -> Result<crate::projects::Found>,
    options: &Options,
    state: &State,
    stop: &AtomicBool,
    tell: &mut dyn FnMut(Event),
) -> Result<Vec<String>> {
    // Look at what is running before Botmop starts Git in each worktree, or
    // it would find its own helpers there and call those worktrees in use.
    let mut activity = Activity::observe();
    if !options.unattended {
        activity = activity.without_apps();
    }
    if let Some(note) = activity.chats.note() {
        tell(Event::Note(note));
    }
    ensure!(!stop.load(Relaxed), "stopped");
    let found = find(&mut |n| tell(Event::Repos(n)))?;
    let mut warnings = vec![];
    if activity.unavailable {
        warnings.push(
            if cfg!(target_os = "macos") {
                "Process inspection incomplete. Run from a local shell with ps and lsof available."
            } else {
                "Process inspection incomplete. Run from a local shell that can read /proc."
            }
            .into(),
        );
    }
    let mut trees = vec![];
    for repo in &found.repos {
        let listed = match git::list(repo) {
            Ok(listed) => listed,
            Err(e) => {
                warnings.push(format!("{} · {e}", repo.display()));
                continue;
            }
        };
        for result in listed {
            ensure!(!stop.load(Relaxed), "stopped");
            match result {
                Ok(tree) if !tree.path.starts_with(crate::journal::location()?) => {
                    trees.push(tree);
                    tell(Event::Listed(trees.len()));
                }
                Ok(_) => {}
                Err(e) => warnings.push(e.to_string()),
            }
        }
    }
    tell(Event::Trees(trees.clone()));
    check(&trees, options, state, &activity, stop, |i, row| {
        tell(Event::Checked(i, Box::new(row)))
    });
    // A stop leaves worktrees unchecked, so what was found isn't a report.
    ensure!(!stop.load(Relaxed), "stopped");
    warnings.extend(found.warnings);
    Ok(warnings)
}

/// Check several worktrees at a time. Each result arrives when it is ready,
/// with the worktree's place in the list.
pub fn check(
    trees: &[Tree],
    options: &Options,
    state: &State,
    activity: &Activity,
    stop: &AtomicBool,
    mut each: impl FnMut(usize, Result<Row>),
) {
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .min(8)
        .min(trees.len());
    progress::list(trees.iter().map(progress::Item::tree));
    let shown = progress::share();
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let (tx, next, shown) = (tx.clone(), &next, &shown);
            scope.spawn(move || {
                let _shown = shown.show();
                loop {
                    let i = next.fetch_add(1, Relaxed);
                    if i >= trees.len() || stop.load(Relaxed) {
                        break;
                    }
                    let turn = progress::turn(&trees[i], None);
                    progress::step(Step::Count);
                    let row = examine(&trees[i], options, state, activity, stop);
                    turn.end(progress::State::Checked);
                    if tx.send((i, row)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        for (i, row) in rx {
            each(i, row)
        }
    });
}

/// Puts a scan's events back together, whatever order the checks end in.
#[derive(Default)]
pub struct Tally {
    pub notes: Vec<String>,
    pub repos: usize,
    pub listed: usize,
    /// Empty until every worktree is found.
    pub trees: Option<Vec<Tree>>,
    rows: Vec<Option<Row>>,
    failed: BTreeMap<usize, String>,
    pub checked: usize,
    /// The worktree whose check ended last.
    pub latest: Option<usize>,
    finished: Option<Vec<String>>,
}
impl Tally {
    /// Returns the place of a worktree whose check just ended.
    pub fn accept(&mut self, event: Event) -> Result<Option<usize>> {
        match event {
            Event::Note(note) => self.notes.push(note),
            Event::Repos(n) => self.repos = n,
            Event::Listed(n) => self.listed = n,
            Event::Trees(trees) => {
                self.listed = trees.len();
                self.rows = trees.iter().map(|_| None).collect();
                self.trees = Some(trees);
            }
            Event::Checked(i, row) => {
                let Some(tree) = self.trees.as_ref().and_then(|t| t.get(i)) else {
                    return Ok(None);
                };
                match *row {
                    Ok(row) => self.rows[i] = Some(row),
                    Err(e) => {
                        self.failed
                            .insert(i, format!("{} · {e}", tree.path.display()));
                    }
                }
                self.checked += 1;
                self.latest = Some(i);
                return Ok(Some(i));
            }
            Event::Finished(warnings) => self.finished = Some(warnings?),
        }
        Ok(None)
    }
    pub fn finished(&self) -> bool {
        self.finished.is_some()
    }
    /// A live browser takes ownership as checks finish. A batch report
    /// instead collects all the results when the scan ends.
    pub fn take_row(&mut self, i: usize) -> Option<Row> {
        self.rows.get_mut(i)?.take()
    }
    /// What couldn't be read so far.
    pub fn warnings(&self) -> Vec<String> {
        let mut all = self.finished.clone().unwrap_or_default();
        all.extend(self.failed.values().cloned());
        all
    }
    pub fn report(self, options: &Options) -> Report {
        let warnings = self.warnings();
        Report {
            notes: self.notes,
            ..Report::new(self.rows.into_iter().flatten().collect(), warnings, options)
        }
    }
}

/// A scan that runs on its own while the caller stays free to draw and to
/// read keys. Dropping it tells the checks to stop.
pub struct Scan {
    events: mpsc::Receiver<Event>,
    stop: Arc<AtomicBool>,
    pub tally: Tally,
    pub options: Options,
    /// Which worktrees are being checked now.
    pub progress: Arc<Progress>,
}
impl Scan {
    pub fn start(
        find: impl FnOnce(&mut dyn FnMut(usize)) -> Result<crate::projects::Found> + Send + 'static,
        options: Options,
        state: State,
    ) -> Self {
        let (tx, events) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (flag, scope) = (stop.clone(), options.clone());
        let progress = Arc::new(Progress::default());
        let shown = progress.clone();
        // Nothing here writes, so the program can end while this still runs.
        std::thread::spawn(move || {
            let _shown = progress::show(&shown);
            let end = stream(find, &scope, &state, &flag, &mut |e| {
                let _ = tx.send(e);
            });
            let _ = tx.send(Event::Finished(end));
        });
        Self {
            events,
            stop,
            tally: Tally::default(),
            options,
            progress,
        }
    }
    /// Take in what has arrived. Returns the places of the worktrees whose
    /// checks ended.
    pub fn poll(&mut self) -> Result<Vec<usize>> {
        let mut checked = vec![];
        loop {
            match self.events.try_recv() {
                Ok(event) => checked.extend(self.tally.accept(event)?),
                Err(mpsc::TryRecvError::Empty) => break,
                // Nothing more will arrive, so waiting would never end.
                Err(mpsc::TryRecvError::Disconnected) => {
                    ensure!(self.tally.finished(), "the scan stopped early");
                    break;
                }
            }
        }
        Ok(checked)
    }
    /// Wait for the end.
    pub fn wait(mut self) -> Result<Report> {
        while !self.tally.finished() {
            let event = self.events.recv().context("the scan stopped early")?;
            self.tally.accept(event)?;
        }
        Ok(self.report())
    }
    pub fn report(mut self) -> Report {
        std::mem::take(&mut self.tally).report(&self.options)
    }
}
impl Drop for Scan {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed)
    }
}

pub fn inspect(t: &Tree, options: &Options, state: &State, activity: &Activity) -> Result<Row> {
    examine(t, options, state, activity, &AtomicBool::new(false))
}
/// Whole-checkout eligibility only depends on Git, activity and age.
/// The folder scan counts sizes during this same walk.
///
/// A worktree with a repository inside it gets a stamp only where every one
/// is part of a build folder that passes as its tool's. The stamp then covers
/// each entry of those repositories too, so a later look only has to compare.
pub(crate) fn worktree(
    t: &Tree,
    options: &Options,
    state: &State,
    activity: &Activity,
    stop: &AtomicBool,
    mut visit: impl FnMut(&Path, &Path, &std::fs::Metadata, u64),
) -> Result<(Vec<String>, u64, Option<String>, Checked)> {
    let mut latest = 0;
    let mut reasons = vec![];
    if let Some(r) = state.held(t) {
        reasons.push(r.into())
    }
    let checked = if options.carried {
        carried::find(t).and_then(|found| t.check_beside(&found))
    } else {
        t.check()
    };
    if let Err(e) = checked {
        reasons.push(policy::code(&e));
    }
    let mut stamp = disk::CheckoutStamp::default();
    let uid = disk::uid();
    let mut owned = true;
    // The folders Botmop cleans that the walk is inside, and those of them
    // that hold a repository their build tool keeps there.
    let mut stack: Vec<(PathBuf, Kind)> = vec![];
    let mut lenders: BTreeMap<PathBuf, Kind> = BTreeMap::new();
    let mut walk = walkdir::WalkDir::new(&t.path)
        .sort_by_file_name()
        .follow_root_links(false)
        .into_iter();
    while let Some(item) = walk.next() {
        ensure!(!stop.load(Relaxed), progress::STOPPED);
        progress::go_on()?;
        let e = item?;
        let p = e.path();
        let rel = p.strip_prefix(&t.path)?;
        let m = e.metadata()?;
        if m.is_file() {
            progress::file();
        }
        enter(&mut stack, rel, m.is_dir());
        if m.dev() != t.root_id.dev || !disk::valid_path(rel) {
            reasons.push("incomplete".to_string());
            if m.is_dir() {
                walk.skip_current_dir()
            }
            continue;
        }
        // A repository inside the worktree holds work that Botmop can't see,
        // unless a build tool keeps it in a folder that is checked as a
        // whole, as SwiftPM does with a dependency. Whether the folder passes
        // that check is settled below. The worktree's own `.git` comes first.
        if rel != Path::new(".git") && git::repository(p) {
            let kept = |(dir, kind): &&(PathBuf, Kind)| {
                let below = rel.strip_prefix(dir);
                below.is_ok_and(|below| kind.repository(below))
            };
            if let Some(folder) = stack.last().filter(kept) {
                lenders.extend([folder.clone()]);
            } else {
                reasons.push(git::NESTED.into());
                if rel.ends_with(".git") {
                    if m.is_dir() {
                        walk.skip_current_dir()
                    }
                    continue;
                }
            }
        }
        let changed = if m.is_dir() {
            state.changed(&m)
        } else if disk::stored(rel, &m) {
            m.mtime().max(0) as u64
        } else {
            disk::latest(&m)
        };
        latest = latest.max(changed);
        owned &= m.uid() == uid;
        stamp.add(rel, &m);
        visit(p, rel, &m, changed);
    }
    let (stamp, changed) = stamp.end();
    latest = latest.max(changed);
    // Where the walk's own reasons end, among the worktree's.
    let walked = reasons.len();
    for name in ["HEAD", "index", "logs/HEAD", "gitdir"] {
        let path = t.admin.join(name);
        if !disk::vacant(&path) {
            latest = latest.max(path.symlink_metadata()?.mtime().max(0) as u64);
        }
    }
    latest = latest.max(state.release_time(t).unwrap_or(0));
    latest = latest.max(activity.chats.used(&t.path).unwrap_or(0));
    if latest == 0 || latest > options.at || options.at.saturating_sub(latest) < options.days * DAY
    {
        reasons.push("recent".into());
    }
    if activity.using(&t.admin) {
        reasons.push("in_use".into());
    }
    if let Some(code) = activity.reason(&t.path, t.owner) {
        reasons.push(code.into());
    }
    // A repository counted as part of its folder during the walk. That holds
    // only for a folder that passes as its build tool's, whether or not a
    // filter leaves it out of a list. In any other folder it is a repository
    // Botmop can't see into, which holds the whole worktree back as it would
    // anywhere else. One that wasn't checked doesn't pass either.
    let mut whole = owned && lenders.is_empty();
    let mut checked = Checked::new();
    if matches!(reasons.first().map(String::as_str), None | Some("app_open")) {
        for (path, kind) in lenders {
            let found = artifact::assess(t, &path, kind, options.reading);
            checked.insert(path, found.map_err(|e| policy::code(&e)));
        }
        if checked.values().all(|found| matches!(found, Ok((_, None)))) {
            whole = owned;
        } else {
            reasons.insert(walked, git::NESTED.into());
        }
    }
    reasons.dedup();
    Ok((reasons, latest, whole.then_some(stamp), checked))
}
/// What the walk already found out about the folders it had to check, so a
/// scan doesn't check them a second time.
pub(crate) type Checked = BTreeMap<PathBuf, Result<(Manifest, Option<Review>), String>>;
/// Follow a walk into and out of the folders Botmop cleans. One starts at
/// the top of the worktree, or straight inside `node_modules`. Returns the
/// kind of the folder that starts at this entry.
fn enter(stack: &mut Vec<(PathBuf, Kind)>, rel: &Path, directory: bool) -> Option<Kind> {
    while stack.last().is_some_and(|(dir, _)| !rel.starts_with(dir)) {
        stack.pop();
    }
    let open = stack.is_empty() || (stack.len() == 1 && stack[0].0.ends_with("node_modules"));
    let kind = Kind::at(rel).filter(|_| directory && open)?;
    stack.push((rel.into(), kind));
    Some(kind)
}

fn examine(
    t: &Tree,
    options: &Options,
    state: &State,
    activity: &Activity,
    stop: &AtomicBool,
) -> Result<Row> {
    let mut usage = Usage::default();
    let mut other_bytes = 0;
    let mut sizes: BTreeMap<PathBuf, u64> = BTreeMap::new();
    let mut groups: BTreeMap<PathBuf, (Kind, Usage)> = BTreeMap::new();
    let mut stack: Vec<(PathBuf, Kind)> = vec![];
    let mut own = Own::default();
    // What is in each install, and whether that is all.
    let mut installs: Vec<(PathBuf, Vec<Entry>, bool)> = vec![];
    let (reasons, latest, stamp, mut checked) =
        worktree(t, options, state, activity, stop, |p, rel, m, changed| {
            if m.is_dir() && copies::install(rel) {
                installs.push((rel.into(), vec![], true));
            }
            if m.is_dir() && copies::patch(rel).is_some() {
                own.promised.push(rel.to_owned());
            }
            if let Some(kind) = enter(&mut stack, rel, m.is_dir()) {
                groups.insert(rel.into(), (kind, Usage::default()));
            }
            if (m.is_file() || m.is_symlink())
                && let Some((install, found, whole)) = installs.last_mut()
                && let Ok(below) = rel.strip_prefix(install)
            {
                match Entry::at(p, below, m) {
                    Ok(e) => found.push(e),
                    Err(_) => *whole = false,
                }
            }
            let space = if m.is_file() && m.nlink() == 1 {
                disk::space(p)
            } else {
                None
            };
            let before = usage.exclusive + usage.unknown;
            usage.add(m, space, changed);
            match stack.last() {
                Some((parent, _)) => groups.get_mut(parent).unwrap().1.add(m, space, changed),
                // Outside every folder Botmop cleans. What deleting this file
                // alone would free is its part of the space that stays.
                None => {
                    let own = usage.exclusive + usage.unknown - before;
                    other_bytes += own;
                    // A file at the top is in no folder to name.
                    let mut parts = rel.components();
                    if let (Some(top), Some(_)) = (parts.next(), parts.next()) {
                        let top = Path::new(top.as_os_str());
                        match sizes.get_mut(top) {
                            Some(bytes) => *bytes += own,
                            None => drop(sizes.insert(top.into(), own)),
                        }
                    }
                }
            }
        })?;
    // Only a worktree without a reason to stay can go, and this takes a moment.
    let removable = reasons.is_empty() && stamp.is_some();
    let untracked = match removable && !installs.is_empty() {
        true => Some(copies::Untracked::of(t)?),
        false => None,
    };
    own.promised
        .retain(|patch| untracked.as_ref().is_some_and(|u| u.has(patch)));
    let patches = own.promised.iter().filter_map(|rel| copies::patch(rel));
    own.patches.extend(patches);
    let mut unread = vec![];
    let installs = installs.into_iter().filter(|_| untracked.is_some());
    for (install, mut found, whole) in installs {
        let takes = untracked
            .as_ref()
            .is_some_and(|u| u.takes(&install, &mut found));
        let found = artifact::own(t, &install, &found, false);
        if found.unread {
            unread.push(install);
        } else {
            own.note(install, found, takes, whole);
        }
    }
    usage.latest = latest;
    let mut outputs = vec![];
    // A node_modules folder comes before the caches inside it.
    let all = groups.clone();
    let mut whole: Vec<PathBuf> = vec![];
    let mut filtered = 0;
    for (path, (kind, mut u)) in groups {
        if whole.iter().any(|p| path.starts_with(p)) {
            continue;
        }
        if (!options.kinds.is_empty() && !options.kinds.contains(&kind))
            || (!options.paths.is_empty() && !options.paths.contains(&path))
        {
            filtered += 1;
            continue;
        }
        let mut reason = reasons.first().cloned().unwrap_or("ready".into());
        // The folder with every folder inside it, listed or not.
        let entire = |own: &Usage| {
            let mut total = own.clone();
            for (p, (_, nested)) in &all {
                if p != &path && p.starts_with(&path) {
                    total.merge(nested);
                }
            }
            total
        };
        // An install is cleaned only when someone asks for it. Whatever else
        // holds the worktree back comes first.
        if kind.download() && !options.downloads && matches!(reason.as_str(), "ready" | "app_open")
        {
            // One with no files of its own is nothing to offer: its caches
            // are listed apart from it.
            reason = if u.files == 0 { "empty" } else { OFFERED }.into();
        }
        let mut target = None;
        let mut review = None;
        let known = checked.remove(&path);
        // What keeps a folder the walk checked says more than what that
        // does to the worktree.
        let own = match &known {
            Some(Err(code)) => Some(code.clone()),
            Some(Ok((_, Some(review)))) => Some(review.code.to_string()),
            _ => None,
        };
        if let Some(own) = own {
            reason = own;
        } else if matches!(reason.as_str(), "ready" | "app_open") {
            let total = entire(&u);
            let found = match known {
                Some(Ok(found)) => Ok(found),
                _ => artifact::assess(t, &path, kind, options.reading),
            };
            match found.and_then(|found| assessed(t, &path, kind, total.estimate(), found)) {
                Ok((mut plan, Some(code))) => {
                    if reason == "ready" {
                        plan.copies = total.copies.clone();
                        review = Some(plan);
                    }
                    reason = code.into();
                }
                Ok((plan, None)) => {
                    target = Some(Target {
                        copies: total.copies.clone(),
                        ..plan
                    });
                    u = total;
                    whole.push(path.clone());
                }
                Err(e) => reason = policy::code(&e),
            }
        }
        outputs.push(Output {
            path,
            kind,
            usage: u,
            reason,
            target,
            review,
            hidden: None,
        });
    }
    // What an install on offer holds besides its own files and the folders
    // listed above: the folders inside it that a filter left out.
    let listed: Vec<PathBuf> = outputs.iter().map(|o| o.path.clone()).collect();
    for o in outputs.iter_mut().filter(|o| o.reason == OFFERED) {
        let mut hidden = Usage::default();
        for (path, (_, nested)) in &all {
            if path != &o.path && path.starts_with(&o.path) && !listed.contains(path) {
                hidden.merge(nested);
            }
        }
        o.hidden = (hidden.files > 0).then_some(hidden);
    }
    outputs.sort_by_key(|o| std::cmp::Reverse(o.usage.estimate()));
    let mut other_folders = largest(sizes);
    // One question to Git for the few folders a row names.
    let named: Vec<&Path> = other_folders.iter().map(|f| f.path.as_path()).collect();
    let ignored = t.ignores(&named);
    for (folder, ignored) in other_folders.iter_mut().zip(ignored) {
        folder.ignored = ignored;
    }
    Ok(Row {
        id: t.id(),
        tree: t.clone(),
        usage,
        reasons,
        stamp,
        outputs,
        other_bytes,
        other_folders,
        filtered,
        patches: own.patches,
        promised: own.promised,
        left_out: own.left_out,
        unread,
        history: None,
    })
}
/// What someone has of their own in the installs of a worktree, as its row names
/// it.
#[derive(Default)]
struct Own {
    patches: Vec<PathBuf>,
    promised: Vec<PathBuf>,
    left_out: Vec<PathBuf>,
}
impl Own {
    /// Add what was `found` in an install. A removal `takes` some of it without
    /// a copy, and `whole` says that the look saw all of it.
    fn note(&mut self, install: PathBuf, found: edited::Found, takes: bool, whole: bool) {
        if takes && (found.unsure || !whole) {
            self.left_out.push(install);
        }
        // A guess is copied, but isn't news.
        for own in found.own.into_iter().filter(|own| own.sure) {
            self.patches.push(own.name());
            self.promised.push(own.place);
        }
    }
}
impl Row {
    /// Read the installs that the scan left unread, so that a page can say what a
    /// removal would delete before anyone agrees to it. The removal goes by the
    /// same rule. Fails only when someone stops it, and then the row is as it was.
    pub fn read_installs(&mut self) -> Result<()> {
        let mut own = Own::default();
        for install in &self.unread {
            let look = || -> Result<(edited::Found, bool)> {
                let mut found = copies::listed(&self.tree.path.join(install))?;
                let takes = copies::Untracked::of(&self.tree)?.takes(install, &mut found);
                Ok((artifact::own(&self.tree, install, &found, true), takes))
            };
            let looked = look();
            progress::go_on()?;
            match looked {
                Ok((found, takes)) => own.note(install.clone(), found, takes, true),
                // Nobody can tell what is in this one.
                Err(_) => own.left_out.push(install.clone()),
            }
        }
        self.unread.clear();
        self.patches.append(&mut own.patches);
        self.promised.append(&mut own.promised);
        self.left_out.append(&mut own.left_out);
        Ok(())
    }
}
pub fn verify(t: &Tree, rel: &Path, kind: Kind, bytes: u64) -> Result<Target> {
    let (plan, review) = assess(t, rel, kind, bytes)?;
    if let Some(code) = review {
        anyhow::bail!(code)
    }
    Ok(plan)
}
/// Check a folder right before it goes, or before a page asks about it.
pub(crate) fn assess(
    t: &Tree,
    rel: &Path,
    kind: Kind,
    bytes: u64,
) -> Result<(Target, Option<&'static str>)> {
    assessed(t, rel, kind, bytes, artifact::assess(t, rel, kind, true)?)
}
/// The plan for a folder from what its check found.
fn assessed(
    t: &Tree,
    rel: &Path,
    kind: Kind,
    bytes: u64,
    (m, review): (Manifest, Option<Review>),
) -> Result<(Target, Option<&'static str>)> {
    let root = t.path.join(rel);
    let code = review.as_ref().map(|r| r.code);
    Ok((
        Target {
            review: review.map(|r| r.detail),
            tree: t.clone(),
            rel: rel.to_owned(),
            kind,
            note: m.note,
            digest: m.outline,
            parent_id: disk::identity(root.parent().unwrap())?.numbers(),
            root_id: disk::identity(&root)?,
            bytes,
            copies: Copies::default(),
        },
        code,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::Owner;

    #[test]
    fn the_largest_folders_leave_out_small_ones_and_gits_own() {
        let sizes = [
            (".git", 9_000_000),
            ("build", 2_000_000),
            ("target", 3_000_000),
            ("docs", 999_999),
            ("assets", 2_000_000),
            ("vendor", 1_500_000),
        ];
        let named = largest(sizes.into_iter().map(|(p, n)| (p.into(), n)).collect());
        let named: Vec<_> = named.iter().map(|f| f.path.to_str().unwrap()).collect();
        assert_eq!(named, ["target", "assets", "build"]);
    }

    fn tree(name: &str) -> Tree {
        Tree {
            repo: "/dev/app".into(),
            path: format!("/trees/{name}").into(),
            branch: Some(name.into()),
            head: "0123456789abcdef".into(),
            admin: format!("/dev/app/.git/worktrees/{name}").into(),
            root_id: Default::default(),
            admin_id: Default::default(),
            repo_id: Default::default(),
            locked: false,
            owner: Owner::Git,
        }
    }
    fn row(t: &Tree, bytes: u64) -> Row {
        Row {
            usage: Usage {
                exclusive: bytes,
                ..Default::default()
            },
            reasons: vec![],
            ..Row::waiting(t)
        }
    }
    #[test]
    fn an_early_install_counts_the_space_it_shares_with_a_cache_inside_it() {
        use crate::disk::Copies;
        let t = tree("a");
        // Each folder holds one of the two copies of a file of 5 bytes.
        let folder = |path: &str, kind, reason: &str, bytes, copy| Output {
            path: path.into(),
            kind,
            usage: Usage {
                exclusive: bytes,
                files: 2,
                copies: Copies::one(7, copy, 2, 5),
                ..Default::default()
            },
            reason: reason.into(),
            target: None,
            review: None,
            hidden: None,
        };
        let mut r = row(&t, 17);
        r.outputs = vec![
            folder("node_modules", Kind::Npm, OFFERED, 10, 1),
            folder("node_modules/.vite", Kind::Vite, "ready", 2, 2),
        ];
        // Neither frees the shared file alone. The install takes the cache
        // along, and both copies go.
        let sizes: Vec<_> = r.outputs.iter().map(|o| o.usage.estimate()).collect();
        assert_eq!(sizes, [10, 2]);
        assert_eq!(r.offers()[0].usage.estimate(), 17);
        // Finalizing the report preserves those same estimates.
        let ready = Report::new(vec![r], vec![], &Options::default());
        assert_eq!((ready.ready_bytes, ready.offered_bytes), (2, 15));

        let mut r = row(&t, 17);
        let mut review = folder("dist", Kind::Build, "unknown_build", 10, 1);
        review.review = Some(Target {
            tree: t.clone(),
            rel: "dist".into(),
            kind: Kind::Build,
            bytes: 10,
            digest: String::new(),
            review: Some("Extra file".into()),
            note: None,
            root_id: Default::default(),
            parent_id: Default::default(),
            copies: review.usage.copies.clone(),
        });
        r.outputs = vec![review, folder("dist-test", Kind::Build, "ready", 2, 2)];
        assert_eq!(optional_space(&[&r]), (0, 15));
    }
    #[test]
    fn checks_can_end_in_any_order() {
        let trees = [tree("a"), tree("b"), tree("c")];
        let mut tally = Tally::default();
        let mut accept = |event| tally.accept(event).unwrap();
        // Nothing is listed yet, so this check belongs to no worktree.
        assert_eq!(
            accept(Event::Checked(0, Box::new(Ok(row(&trees[0], 1))))),
            None
        );
        assert_eq!(accept(Event::Trees(trees.to_vec())), None);
        assert_eq!(
            accept(Event::Checked(2, Box::new(Ok(row(&trees[2], 5))))),
            Some(2)
        );
        let failed = Event::Checked(1, Box::new(Err(anyhow::anyhow!("unreadable"))));
        assert_eq!(accept(failed), Some(1));
        assert_eq!(
            accept(Event::Checked(0, Box::new(Ok(row(&trees[0], 9))))),
            Some(0)
        );
        assert_eq!(
            accept(Event::Checked(7, Box::new(Ok(row(&trees[0], 9))))),
            None
        );
        assert!(tally.take_row(1).is_none() && !tally.finished());
        assert_eq!((tally.checked, tally.latest), (3, Some(0)));
        tally
            .accept(Event::Finished(Ok(vec!["first".into()])))
            .unwrap();
        assert!(tally.finished());
        let report = tally.report(&Options::default());
        assert_eq!(report.warnings, ["first", "/trees/b · unreadable"]);
        let sizes: Vec<_> = report.rows.iter().map(|r| r.usage.estimate()).collect();
        assert_eq!(sizes, [9, 5]);
    }
    #[test]
    fn a_scan_that_dies_is_an_error_and_not_an_endless_wait() {
        let (tx, events) = mpsc::channel();
        let mut scan = Scan {
            events,
            stop: Default::default(),
            tally: Tally::default(),
            options: Options::default(),
            progress: Default::default(),
        };
        tx.send(Event::Listed(3)).unwrap();
        assert!(scan.poll().unwrap().is_empty());
        assert_eq!(scan.tally.listed, 3);
        drop(tx);
        let error = scan.poll().unwrap_err();
        assert_eq!(error.to_string(), "the scan stopped early");
    }
    #[test]
    fn a_scan_that_fails_says_why() {
        let failed = Event::Finished(Err(anyhow::anyhow!("no home directory")));
        let error = Tally::default().accept(failed).unwrap_err();
        assert_eq!(error.to_string(), "no home directory");
    }
}
