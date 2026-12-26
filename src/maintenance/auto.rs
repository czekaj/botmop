//! Automatic cleanup: one setting for the Codex and Claude Code worktrees in
//! the projects a person chose. It finds out by itself how a worktree's work
//! was merged and when someone last used it.
//!
//! A worktree that passes is set aside for an hour like any other. When it
//! fails a check after that, it goes back to its place.
use super::*;
use crate::{
    chats::Records,
    job,
    journal::{Auto, Check, Project},
    progress::{Item, Progress, Why},
    provider,
};
use std::sync::{Arc, Condvar, Mutex, PoisonError, atomic::AtomicUsize, mpsc};

/// After a longer gap someone may have just come back, so the next check
/// decides.
const GAP: u64 = 2 * policy::HOUR;

/// Leaves a worktree for now, with words that say more than the code.
#[derive(Debug)]
struct Hold {
    code: &'static str,
    text: String,
}
impl std::fmt::Display for Hold {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}
impl std::error::Error for Hold {}
fn hold(code: &'static str, text: String) -> anyhow::Error {
    Hold { code, text }.into()
}
fn quiet(latest: u64, now: u64, days: u64) -> anyhow::Error {
    let quiet = now.saturating_sub(latest) / DAY;
    hold("recent", format!("{quiet} of {days} days quiet"))
}
impl Waiting {
    fn new(t: &Tree, e: &anyhow::Error) -> Self {
        let code = e.downcast_ref().map(|h: &Hold| h.code.to_string());
        Self {
            tree: t.clone(),
            code: code.unwrap_or_else(|| policy::code(e)),
            text: policy::reason(e),
        }
    }
    /// One that a person said yes to, before its turn came.
    fn later(t: &Tree) -> Self {
        Self::new(t, &anyhow::anyhow!("not_reached"))
    }
    /// For the list that a person watches.
    fn fate(&self) -> Fate {
        Fate::Stays(Why {
            code: self.code.clone(),
            text: self.text.clone(),
        })
    }
}

/// Whether the agent that made a worktree has records of its chats that
/// Botmop can read. Without them, nothing shows who still uses it.
fn unreadable(chats: &Chats, owner: Owner) -> Option<&'static str> {
    match owner {
        _ if chats.of(owner) == Records::Read => None,
        Owner::Codex => Some("codex_chats"),
        _ => Some("claude_chats"),
    }
}
/// Look once more whether the records can tell who uses this worktree. Its
/// files may be in `at` now.
pub(super) fn known(chats: &Chats, t: &Tree, at: &Path, began: u64) -> Result<()> {
    if let Some(code) = unreadable(chats, t.owner) {
        bail!("{code}")
    }
    if chats.used_moved(&t.path, at).is_none() {
        let trees = git::list(&t.repo)?.collect::<Vec<_>>();
        ensure!(!in_main(chats, &t.repo, &trees, began), "main_chat");
    }
    Ok(())
}
/// Whether a chat in the main checkout could be using one of its worktrees in
/// a check that began at `began`. A worktree that can't be read counts as part
/// of the main checkout.
fn in_main(chats: &Chats, repo: &Path, trees: &[Result<Tree>], began: u64) -> bool {
    let places = trees.iter().flatten().map(|t| t.path.clone());
    chats.active_in_main(repo, &places.collect::<Vec<_>>(), began)
}

/// A merge on this computer counts once it has stayed for a while, and a pull
/// request counts at once.
pub(super) fn either(
    here: Result<Proof>,
    pulled: impl Fn() -> Result<Proof>,
    t: &Tree,
    remote: &provider::Remote,
    now: u64,
) -> Result<Proof> {
    if here.as_ref().is_ok_and(|p| p.waiting(now).is_none()) {
        return here;
    }
    let pulled = match provider::origin(&t.repo) {
        Ok(name) if name == remote.name => pulled(),
        // GitHub couldn't say which repository this is.
        Ok(_) => Err(anyhow::anyhow!(provider::UNREAD)),
        Err(_) => return here,
    };
    // GitHub only knows more about work that isn't in the branch here.
    pulled.or_else(|e| match here {
        Err(own) if own.to_string() == NOT_HERE => Err(e),
        here => here,
    })
}
const NOT_HERE: &str = "not_in_target";
/// Say how much isn't merged, or that nobody could tell.
fn unmerged(t: &Tree, base: &str, e: anyhow::Error) -> anyhow::Error {
    let text = e.to_string();
    if text == provider::UNREAD {
        return anyhow::anyhow!("github_failed");
    }
    if text != NOT_HERE && text != "no exact merged PR" {
        return e;
    }
    // The remote's copy is newer for someone who merges there.
    let ahead = [
        format!("refs/remotes/origin/{base}"),
        format!("refs/heads/{base}"),
    ]
    .iter()
    .find_map(|base| {
        let range = format!("{base}..{}", t.head);
        let n = git::run(&t.repo, &["rev-list", "--count", &range, "--"]).ok()?;
        n.trim().parse::<u64>().ok()
    });
    match ahead {
        None | Some(0) => anyhow::anyhow!("not_merged"),
        Some(1) => hold("not_merged", "1 commit isn't merged".into()),
        Some(n) => hold("not_merged", format!("{n} commits aren't merged")),
    }
}

/// Check one worktree in full. The quick checks come first, because most
/// worktrees wait for the same reason hour after hour.
fn look(j: &State, rule: &Rule, t: &Tree, main_chat: bool, seen: &Seen<'_>) -> Result<Ready> {
    look_through(j, rule, t, main_chat, seen).or_else(|e| {
        // Stopping also cuts off what this waits for, which says nothing about
        // the worktree.
        progress::go_on()?;
        Err(e)
    })
}
fn look_through(
    j: &State,
    rule: &Rule,
    t: &Tree,
    main_chat: bool,
    seen: &Seen<'_>,
) -> Result<Ready> {
    let Seen { a, provider, now } = *seen;
    let Action::Merged {
        base,
        agents: Some(Agents { days, .. }),
        ..
    } = &rule.action
    else {
        bail!("wrong grant")
    };
    ensure!((3..=3650).contains(days), "invalid observation period");
    progress::step(Doing::Changes);
    if let Some(code) = j.held(t) {
        bail!("{code}")
    }
    let back = |r: &Receipt| r.auto() && r.phase == Phase::Restored && r.changed == now;
    let mut receipts = j.receipts.iter().filter(|r| back(r));
    ensure!(!receipts.any(|r| r.tree.id() == t.id()), "put_back");
    if let Some(code) = a.reason(&t.path, t.owner) {
        bail!("{code}")
    }
    if let Some(code) = unreadable(&a.chats, t.owner) {
        bail!("{code}")
    }
    ensure!(t.branch.is_some(), "no_branch");
    ensure!(t.branch.as_deref() != Some(base), "target_branch");
    let chat = a.chats.used(&t.path);
    ensure!(chat.is_some() || !main_chat, "main_chat");
    if let Some(at) = chat
        .max(j.session_end(t))
        .filter(|at| *at + days * DAY > now)
    {
        return Err(quiet(at, now, *days));
    }
    let carried = carried::find(t)?;
    t.check_beside(&carried)?;
    let proof = merge_proof(t, rule, provider, now, None).map_err(|e| unmerged(t, base, e))?;
    if let Some(days) = proof.waiting(now) {
        let all = LOCAL_WAIT / DAY;
        let text = format!("In {base} for {days} of {all} days");
        return Err(hold("just_merged", text));
    }
    for rel in t.ignored_files()? {
        let known = carried.entries.iter().any(|e| e.relative == rel);
        ensure!(known || !carried::holds(t, &rel, true)?, "sensitive_file");
    }
    let options = Options {
        at: now,
        days: *days,
        downloads: true,
        carried: true,
        ..Default::default()
    };
    progress::step(Doing::Count);
    let row = inventory::inspect(t, &options, j, a)?;
    match row.reasons.first() {
        Some(code) if code == "recent" => return Err(quiet(row.usage.latest, now, *days)),
        Some(code) => {
            if code == git::NESTED {
                removable(&row)?;
            }
            bail!("{code}")
        }
        None => {}
    }
    let bytes = Some(row.usage.estimate());
    let latest = chat.max(j.session_end(t)).unwrap_or(0);
    let latest = latest.max(row.usage.latest);
    let size = Size::from(&row.usage);
    let (generated, unsure) = verified(row)?;
    progress::step(Doing::Tracked);
    // Moving it reads every file, and compares with what this saw.
    let seen = read_files(t, t.owner, &generated, rule, Reading::Quick)?.seen();
    Ok(Ready {
        proof,
        seen,
        generated,
        unsure,
        bytes,
        size,
        latest,
    })
}
/// What one look at the computer and GitHub has to go by.
struct Seen<'a> {
    a: &'a Activity,
    provider: &'a dyn Provider,
    now: u64,
}

/// A worktree that the setting would take now.
#[derive(Debug, Clone)]
pub struct Goes {
    pub tree: Tree,
    pub bytes: u64,
    pub size: Size,
    /// When something last used it.
    pub latest: u64,
}
/// What a preview found out so far.
#[derive(Debug)]
pub enum Step {
    /// How many worktrees it checks.
    Total(usize),
    Goes(Goes),
    Waits(Waiting),
    Problem(String),
}
/// Look what the setting would take now, without changing anything. It checks
/// several worktrees at a time and tells `each` as it goes. The setting also
/// learns where its projects are on GitHub.
pub fn preview(
    state: &State,
    auto: &mut Auto,
    host: &dyn Host,
    provider: &(dyn Provider + Sync),
    now: u64,
    stop: &AtomicBool,
    each: &(dyn Fn(Step) + Sync),
) {
    let a = &host.snapshot().without_apps();
    let mut all = vec![];
    for project in &mut auto.projects {
        follow_one(project, provider);
    }
    for project in &auto.projects {
        let rule = auto.rule(project);
        match rule.valid().and_then(|_| git::list(&rule.repo)) {
            Ok(trees) => {
                let trees = trees.collect::<Vec<_>>();
                let main_chat = in_main(&a.chats, &project.repo, &trees, now);
                let covered = trees.into_iter().flatten().filter(|t| rule.covers(t));
                all.extend(covered.map(|t| (rule.clone(), t, main_chat)));
            }
            Err(e) => each(Step::Problem(unlisted(project, &e))),
        }
    }
    each(Step::Total(all.len()));
    progress::list(all.iter().map(|(_, t, _)| Item::tree(t)));
    let shown = progress::share();
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
    std::thread::scope(|scope| {
        for _ in 0..workers.min(8).min(all.len()) {
            scope.spawn(|| {
                let _shown = shown.show();
                let seen = Seen { a, provider, now };
                while let Some((rule, t, main_chat)) = all.get(next.fetch_add(1, Relaxed))
                    && !stop.load(Relaxed)
                {
                    let turn = progress::turn(t, None);
                    let ready = look(state, rule, t, *main_chat, &seen);
                    turn.end(Fate::Checked);
                    each(match ready {
                        Ok(ready) => Step::Goes(Goes {
                            tree: t.clone(),
                            bytes: ready.bytes.unwrap_or(0),
                            size: ready.size,
                            latest: ready.latest,
                        }),
                        Err(e) => Step::Waits(Waiting::new(t, &e)),
                    });
                }
            });
        }
    });
}
fn unlisted(project: &Project, e: &anyhow::Error) -> String {
    format!("Can't check {}. {e:#}", project.repo.display())
}
/// The list that a person said yes to.
#[derive(Default)]
pub struct Looked {
    /// The worktrees that go, in the order of the list, each with its last use
    /// as the list had it.
    goes: Vec<Goes>,
    /// What the preview said about the others, by the worktree's ID.
    waits: BTreeMap<String, Waiting>,
    /// Shows how far each one is, and can stop the rest.
    pub progress: Arc<Progress>,
}
impl Looked {
    pub fn new(goes: Vec<Goes>, waits: BTreeMap<String, Waiting>) -> Self {
        let items = goes.iter().map(|g| Item::new(&g.tree, g.bytes, g.size));
        Self {
            progress: Arc::new(Progress::new(items.collect())),
            goes,
            waits,
        }
    }
}
/// The first check, right after a person said yes. It sets aside only what
/// they saw, and checks each of those again.
pub fn first(
    j: &mut Journal,
    host: &dyn Host,
    provider: &dyn Provider,
    now: u64,
    looked: &Looked,
) -> Result<Run> {
    ensure!(!j.data.paused, "{}", policy::describe("paused"));
    ensure!(
        j.data.last_run.is_none_or(|last| last <= now),
        "clock moved backwards, review held receipts"
    );
    j.settle()?;
    let _shown = progress::show(&looked.progress);
    looked.progress.counts_from(now);
    let host = WithoutApps(host);
    let ctx = Contexts {
        initial: j.apart(|_| host.snapshot())?,
        processes: &host,
        provider,
        now,
        looked: Some(looked),
    };
    let mut out = Run::default();
    j.settle()?;
    follow(j, provider)?;
    run(j, &ctx, &mut out)?;
    // One that stopped early can't stand in for the look that a check owes
    // after a break.
    out.stopped = progress::asked();
    if !out.stopped {
        j.data.last_run = Some(now);
    }
    end(j, now, &mut out)?;
    Ok(out)
}
/// Save what a check found. Someone may have turned the setting off meanwhile.
pub(super) fn end(j: &mut Journal, now: u64, out: &mut Run) -> Result<()> {
    j.save()?;
    if j.off_asked() {
        out.log.extend(turn_off(j, now)?);
        out.waiting.clear();
        out.problems.clear();
    }
    Ok(())
}

/// Follow a project whose repository on GitHub or main branch has a new name.
/// This comes first in a check, so what is in its undo hour goes by the new
/// ones too.
pub(super) fn follow(j: &mut Journal, provider: &dyn Provider) -> Result<()> {
    let Some(auto) = &j.data.auto else {
        return Ok(());
    };
    let mut projects = auto.projects.clone();
    let look = |_: &State| projects.iter_mut().for_each(|p| follow_one(p, provider));
    j.apart(look)?;
    if let Some(auto) = &mut j.data.auto {
        auto.projects = projects;
    }
    j.save()
}
fn follow_one(project: &mut Project, provider: &dyn Provider) {
    if let Ok(name) = provider::origin(&project.repo)
        && project.remote.as_ref().is_none_or(|r| r.name != name)
        && let Ok(remote) = provider.identify(&project.repo)
    {
        project.remote = Some(remote);
    }
    if let Ok(base) = git::main_branch(&project.repo) {
        project.base = base;
    }
}

/// Whether the last check was recent enough to go on from. Someone who turned
/// the setting on went through the list, so the next check goes on with what
/// that yes left. A later change to the setting doesn't count as that. Without
/// the setting there is nothing to wait for.
pub(super) fn steady(j: &State, now: u64) -> bool {
    let recent = |at| now.checked_sub(at).is_some_and(|gap| gap <= GAP);
    let auto = j.auto.as_ref();
    auto.is_none_or(|a| j.last_run.is_some_and(recent) || recent(a.since))
}
/// When worktrees go next, for a check that starts at `at` and every hour after
/// that. After a break, the first one only looks.
pub fn goes_on(j: &State, at: u64) -> u64 {
    match steady(j, at) {
        true => at,
        false => at + policy::HOUR,
    }
}
/// A worktree that a check has to look at.
struct Due {
    rule: Rule,
    tree: Tree,
    main_chat: bool,
}
/// Check every agent worktree of the chosen projects, and set aside the ones
/// that pass.
pub(super) fn run(j: &mut Journal, ctx: &Contexts<'_>, out: &mut Run) -> Result<()> {
    let Some(auto) = j.data.auto.clone() else {
        return Ok(());
    };
    let dir = j.dir.clone();
    let all = j.apart(|_| covered(&auto, &dir, ctx, out))?;
    match ctx.looked {
        Some(looked) => chosen(j, ctx, looked, all, out)?,
        None => {
            let steady = steady(&j.data, ctx.now);
            progress::list(all.iter().map(|due| Item::tree(&due.tree)));
            for (i, due) in all.iter().enumerate() {
                j.make_way()?;
                if j.off_asked() {
                    return Ok(());
                }
                let turn = progress::turn(&due.tree, None);
                let look =
                    |state: &State| look(state, &due.rule, &due.tree, due.main_chat, &ctx.seen());
                let ready = j.apart(look)?;
                let ready = ready.and_then(|ready| {
                    ensure!(steady, "next_check");
                    Ok(ready)
                });
                if !take(j, ctx, due, turn, ready, out) {
                    let rest = all[i..].iter().map(|due| Waiting::later(&due.tree));
                    out.waiting.extend(rest);
                    break;
                }
            }
        }
    }
    for code in ["claude_chats", "codex_chats", "github_failed"] {
        if out.waiting.iter().any(|w| w.code == code) {
            out.problem(code);
        }
    }
    Ok(())
}
/// Every worktree that the setting covers.
fn covered(auto: &Auto, dir: &Path, ctx: &Contexts<'_>, out: &mut Run) -> Vec<Due> {
    let mut all = vec![];
    for project in &auto.projects {
        let rule = auto.rule(project);
        let listed = rule.valid().and_then(|_| git::list(&rule.repo));
        let trees = match listed {
            Ok(listed) => listed.collect::<Vec<_>>(),
            Err(e) => {
                out.problems.push(unlisted(project, &e));
                continue;
            }
        };
        let main_chat = in_main(&ctx.initial.chats, &project.repo, &trees, ctx.now);
        for tree in trees {
            match tree {
                Ok(tree) if rule.covers(&tree) && !tree.path.starts_with(dir) => all.push(Due {
                    rule: rule.clone(),
                    tree,
                    main_chat,
                }),
                Ok(_) => {}
                Err(e) => out.log.push(e.to_string()),
            }
        }
    }
    all
}
impl Contexts<'_> {
    fn seen(&self) -> Seen<'_> {
        Seen {
            a: &self.initial,
            provider: self.provider,
            now: self.now,
        }
    }
}
/// Set one aside when it passed, and say what became of it. False when it is
/// still in its place because a person asked to stop.
fn take(
    j: &mut Journal,
    ctx: &Contexts<'_>,
    due: &Due,
    turn: progress::Turn,
    ready: Result<Ready>,
    out: &mut Run,
) -> bool {
    let (t, taken) = (&due.tree, j.data.receipts.len());
    let staged = ready.and_then(|ready| {
        turn.weighs(ready.bytes.unwrap_or(0));
        // Until it moves, stopping may be all that is behind a failure.
        stage_checkout(j, t, &due.rule, ready, ctx).or_else(|e| {
            progress::go_on()?;
            Err(e)
        })
    });
    let e = match staged {
        Ok(i) => {
            out.log.push(super::staged(&j.data.receipts[i]));
            turn.end(Fate::Aside);
            return true;
        }
        Err(e) => e,
    };
    if e.to_string() == BROUGHT_BACK {
        out.log.push(finish_undo(j, taken, ctx.now));
        out.waiting.push(Waiting::new(t, &anyhow::anyhow!("kept")));
        turn.end(landed(&j.dir, &j.data.receipts[taken], &e));
        return true;
    }
    if j.data.receipts.len() > taken {
        // It was already on its way.
        out.log.push(undo(j, taken, Some(&e), ctx.now));
    } else if e.to_string() == progress::STOPPED {
        return false;
    }
    let waiting = Waiting::new(t, &e);
    turn.end(match j.data.receipts.get(taken) {
        Some(r) => landed(&j.dir, r, &e),
        None => waiting.fate(),
    });
    out.waiting.push(waiting);
    true
}
/// How many worktrees are looked at while the ones before them move, and by
/// how many threads.
const AHEAD: usize = 4;
const LOOKERS: usize = 3;
/// Set aside what a person said yes to, in the order of their list. A look
/// takes a while and changes nothing, so some of them go on at the same time.
/// Only one worktree moves at a time.
fn chosen(
    j: &mut Journal,
    ctx: &Contexts<'_>,
    looked: &Looked,
    all: Vec<Due>,
    out: &mut Run,
) -> Result<()> {
    let place = |due: &Due| {
        let id = due.tree.id();
        looked.goes.iter().position(|g| g.tree.id() == id)
    };
    let (mut list, others): (Vec<_>, Vec<_>) = all
        .into_iter()
        .map(|due| (place(&due), due))
        .partition(|(place, _)| place.is_some());
    list.sort_by_key(|(place, _)| *place);
    let list: Vec<Due> = list.into_iter().map(|(_, due)| due).collect();
    for (_, due) in others {
        // Nobody saw one that is new. One that a person kept says so.
        let known = looked.waits.get(&due.tree.id()).cloned();
        let look = |state: &State| {
            if progress::asked() {
                return Waiting::later(&due.tree);
            }
            let _look = progress::share().unlisted();
            let ready = look(state, &due.rule, &due.tree, due.main_chat, &ctx.seen());
            let e = ready.err().unwrap_or(anyhow::anyhow!("not_listed"));
            match e.to_string() == progress::STOPPED {
                true => Waiting::later(&due.tree),
                false => Waiting::new(&due.tree, &e),
            }
        };
        out.waiting.push(match known {
            Some(known) => known,
            None => j.apart(look)?,
        });
    }
    let rest = |from: usize| list[from..].iter().map(|due| Waiting::later(&due.tree));
    let note = |j: &Journal, out: &Run, from: usize| {
        // The end of the check saves this again and says when it can't.
        let mut waiting = out.waiting.clone();
        waiting.extend(rest(from));
        let run = Run {
            log: out.log.clone(),
            problems: out.problems.clone(),
            waiting,
            ..Run::default()
        };
        if let Ok(_turn) = Check::turn(&j.dir) {
            job::check(&j.dir, ctx.now, &Ok(run)).save(&j.dir).ok();
        }
    };
    note(j, out, 0);

    // A later session or a worktree that someone put back can't slip through.
    // Moving a worktree looks for those in the journal as it is then.
    let state = j.data.clone();
    let line = Line::default();
    let next = AtomicUsize::new(0);
    let (shown, seen) = (progress::share(), ctx.seen());
    let (tx, looks) = mpsc::channel();
    let mut done = 0;
    let mut early = BTreeMap::new();
    let mut result = Ok(());
    std::thread::scope(|scope| {
        // Also ends the other threads when this one panics.
        let over = Over(&line);
        for _ in 0..LOOKERS.min(list.len()) {
            let tx = tx.clone();
            let (list, line, next, state) = (&list, &line, &next, &state);
            let (shown, seen) = (&shown, &seen);
            scope.spawn(move || {
                let _shown = shown.show();
                loop {
                    let i = next.fetch_add(1, Relaxed);
                    let Some(due) = list.get(i).filter(|_| line.reaches(i)) else {
                        break;
                    };
                    let turn = progress::turn(&due.tree, None);
                    let ready = look(state, &due.rule, &due.tree, due.main_chat, seen);
                    // Someone may have used it since, even days ago when the
                    // list was open for that long.
                    let latest = looked.goes.iter().find(|g| g.tree.id() == due.tree.id());
                    let latest = latest.map(|g| g.latest);
                    let ready = ready.and_then(|ready| {
                        ensure!(latest == Some(ready.latest), "not_listed");
                        Ok(ready)
                    });
                    match &ready {
                        Ok(_) => {
                            progress::step(Doing::Next);
                            turn.pass();
                        }
                        Err(e) if e.to_string() == progress::STOPPED => drop(turn),
                        Err(e) => turn.end(Waiting::new(&due.tree, e).fate()),
                    }
                    if tx.send((i, ready)).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        for (i, due) in list.iter().enumerate() {
            if j.off_asked() {
                looked.progress.stop.store(true, Relaxed);
            }
            if progress::asked() {
                break;
            }
            let ready = loop {
                if let Some(ready) = early.remove(&i) {
                    break Some(ready);
                }
                match j.apart(|_| looks.recv()) {
                    Ok(Ok((at, ready))) => drop(early.insert(at, ready)),
                    Ok(Err(_)) => break None,
                    Err(e) => {
                        result = Err(e);
                        looked.progress.stop.store(true, Relaxed);
                        break None;
                    }
                }
            };
            let Some(ready) = ready else { break };
            if !take(j, ctx, due, progress::turn(&due.tree, None), ready, out) {
                break;
            }
            done = i + 1;
            if let Err(e) = j.usable() {
                result = Err(e);
                looked.progress.stop.store(true, Relaxed);
                break;
            }
            line.moved(done);
            note(j, out, done);
        }
        drop(over);
        early.extend(looks);
    });
    for (i, due) in list.iter().enumerate().skip(done) {
        match early.remove(&i) {
            // Its look found why it stays.
            Some(Err(e)) if e.to_string() != progress::STOPPED => {
                out.waiting.push(Waiting::new(&due.tree, &e));
            }
            // One that passed its look still waits for its turn.
            _ => {
                drop(progress::turn(&due.tree, None));
                out.waiting.push(Waiting::later(&due.tree));
            }
        }
    }
    result
}
/// Holds back the looks that are too far ahead of the worktree that moves.
struct Line {
    /// How many have moved or stay, or none when the work is over.
    moved: Mutex<Option<usize>>,
    news: Condvar,
}
impl Default for Line {
    fn default() -> Self {
        Self {
            moved: Mutex::new(Some(0)),
            news: Condvar::new(),
        }
    }
}
impl Line {
    fn reaches(&self, i: usize) -> bool {
        let moved = self.moved.lock().unwrap_or_else(PoisonError::into_inner);
        let far = |moved: &mut Option<usize>| moved.is_some_and(|n| i >= n + AHEAD);
        let moved = self.news.wait_while(moved, far);
        moved.unwrap_or_else(PoisonError::into_inner).is_some()
    }
    fn moved(&self, n: usize) {
        self.set(Some(n))
    }
    fn set(&self, to: Option<usize>) {
        *self.moved.lock().unwrap_or_else(PoisonError::into_inner) = to;
        self.news.notify_all();
    }
}
struct Over<'a>(&'a Line);
impl Drop for Over<'_> {
    fn drop(&mut self) {
        self.0.set(None)
    }
}
/// Whether something failed because the disk or the person's share of it is
/// full.
fn full(e: &anyhow::Error) -> bool {
    e.chain().any(|e| {
        let system = e.downcast_ref::<std::io::Error>();
        let code = system.and_then(std::io::Error::raw_os_error);
        let direct = e.downcast_ref::<rustix::io::Errno>();
        code.or(direct.map(|e| e.raw_os_error()))
            .is_some_and(|code| [libc::ENOSPC, libc::EDQUOT].contains(&code))
    })
}

/// How long a worktree stays aside while Botmop can't make its last check, and
/// how long Botmop goes on with one that it couldn't put back in full.
const PATIENCE: u64 = DAY;
/// Whether a worktree that the setting took came back without all of its local
/// files and its cleanup ended with that, as when a person asked for it. While
/// one stays open, every check goes on with it. Nothing is left to do once
/// someone deleted the worktree or closed the cleanup. After a day the copy stays
/// for `botmop restore`.
pub(super) fn unfinished(j: &Journal, r: &Receipt, now: u64) -> bool {
    r.auto()
        && !r.closed
        && r.phase == Phase::Restored
        && now.saturating_sub(r.created) < PATIENCE
        && !disk::vacant(&r.tree.path)
        && matches!(copies::of(&j.dir, r), Ok(Some(saved)) if saved.handed())
}
/// What to do with a worktree that was set aside and failed its last check.
pub(super) fn failed(
    j: &mut Journal,
    i: usize,
    e: &anyhow::Error,
    now: u64,
    out: &mut Run,
) -> Result<()> {
    let r = &j.data.receipts[i];
    // These say nothing about the worktree, and may be over by the next check.
    let code = match e.to_string() {
        text if text == provider::UNREAD => "github_failed".into(),
        _ if full(e) => "disk_full".into(),
        text => text,
    };
    let problems = ["github_failed", "claude_chats", "codex_chats", "disk_full"];
    let problem = problems.contains(&code.as_str());
    if problem {
        out.problem(&code);
    }
    let passing = problem || ["app_open", "activity_unavailable"].contains(&code.as_str());
    if r.phase == Phase::Staged && passing && now.saturating_sub(r.created) < PATIENCE {
        let why = policy::describe(&code);
        out.log.push(format!("{}  Waiting · {why}", r.id));
        return Ok(());
    }
    if r.phase == Phase::Staged {
        j.mark(i, Phase::Held, now)?;
    }
    out.log.push(undo(j, i, Some(e), now));
    Ok(())
}
/// What a line says about a worktree that went back without some of its builds
/// or packages.
pub const BEGUN: &str = "The removal had begun to delete";
/// Put it back and say so, with the build folders that a removal had begun to
/// delete. One that can't go back stays aside, and this says what to do.
pub(super) fn undo(j: &mut Journal, i: usize, why: Option<&anyhow::Error>, now: u64) -> String {
    let r = j.data.receipts[i].clone();
    let (id, path) = (&r.id, r.tree.path.display());
    let why = why.map_or(String::new(), |e| format!(" · {}", policy::reason(e)));
    let result = put_back(j, i, now);
    let phase = &j.data.receipts[i].phase;
    let mut packages = vec![];
    let mut said = match result {
        Ok(back) => {
            packages = back;
            format!("{id}  Put back {path}{why}")
        }
        Err(e) => {
            // Nothing had gone from one that is held.
            let word = match phase {
                Phase::Removing => "Stopped partway",
                _ => "Held",
            };
            let e = with_restore(id, format!("{e:#}"));
            format!("{id}  {word}{why} · {e}")
        }
    };
    if *phase == Phase::Restored {
        let (gone, caches) = lost(&r);
        if let Some(folders) = begun(&gone, caches) {
            said += &format!(" · {BEGUN} {folders}, so install and build again");
        }
        said += &told(&packages, &j.data.receipts[i]);
    }
    said
}
/// Put a worktree that the setting took back in its place. Someone who brings
/// one back also keeps it from then on. This doesn't, so the setting or its rule
/// can take it again later. Returns the packages that came from its copy.
fn put_back(j: &mut Journal, i: usize, now: u64) -> Result<Vec<PathBuf>> {
    let tree = j.data.receipts[i].tree.id();
    let kept = j.data.pins.contains(&tree);
    let result = put_in_place(j, i, now);
    // Without all of its local files it stays open, and the next check goes on.
    let back = j.data.receipts[i].phase == Phase::Restored;
    if back && !kept && j.data.pins.remove(&tree) {
        j.save()?;
    }
    result.map(Came::packages)
}
/// Put back what older rules had taken, before the setting stands in for them.
/// It decides about those worktrees from then on. Returns what couldn't go
/// back, or not with everything. Without its rule, nothing deletes that any
/// more.
pub fn hand_over(j: &mut Journal, rules: &BTreeSet<String>, now: u64) -> Result<Vec<String>> {
    let mut held = vec![];
    for i in 0..j.data.receipts.len() {
        j.make_way()?;
        let r = &j.data.receipts[i];
        let grant = r.retirement.as_ref().and_then(|r| r.grant.as_ref());
        if r.pending() && grant.is_some_and(|id| rules.contains(id)) {
            let line = undo(j, i, None, now);
            let r = &j.data.receipts[i];
            if r.pending() || copies::unfinished(&j.dir, r) || line.contains(BEGUN) {
                held.push(line);
            }
        }
    }
    Ok(held)
}
/// Whether turning the setting off puts something back for this one.
pub fn left(dir: &Path, r: &Receipt) -> bool {
    r.auto() && (r.pending() || !r.closed && copies::unfinished(dir, r))
}
/// Turn the setting off and put back whatever is in its undo hour.
pub fn turn_off(j: &mut Journal, now: u64) -> Result<Vec<String>> {
    let mut log = vec![];
    let all = j.data.receipts.iter().filter(|r| left(&j.dir, r));
    progress::list(all.map(|r| Item::new(&r.tree, r.bytes.unwrap_or(0), Size::default())));
    for i in 0..j.data.receipts.len() {
        j.make_way()?;
        let r = &j.data.receipts[i];
        if left(&j.dir, r) {
            // One that can't go back stays aside for `botmop restore`.
            if r.phase == Phase::Staged {
                j.mark(i, Phase::Held, now)?;
            }
            log.push(undo(j, i, None, now));
        }
    }
    if j.data.auto.is_some() {
        j.set_auto(None)?;
        log.push("Automatic cleanup is off.".into());
    }
    j.off_done()?;
    Ok(log)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_full_disk_is_told_apart_from_other_errors() {
        let system = |code| anyhow::Error::from(std::io::Error::from_raw_os_error(code));
        assert!(full(&system(libc::ENOSPC).context("cannot copy")));
        assert!(full(&system(libc::EDQUOT)));
        assert!(full(&rustix::io::Errno::NOSPC.into()));
        assert!(!full(&system(libc::EACCES)) && !full(&anyhow::anyhow!("merge changed")));
    }
}
