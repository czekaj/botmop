//! Automatic cleanup: one setting for the Codex and Claude Code worktrees in
//! the projects a person chose. It finds out by itself how a worktree's work
//! was merged and when someone last used it.
//!
//! A worktree that passes is set aside for an hour like any other. When it
//! fails a check after that, it goes back to its place.
use super::*;
use crate::{
    chats::Records,
    journal::{Auto, Project},
    provider,
};
use std::sync::atomic::AtomicUsize;

/// After a longer gap someone may have just come back, so the next check
/// decides.
const GAP: u64 = 2 * policy::HOUR;
/// Someone who turns the setting on has just looked at the list.
const JUST_ON: u64 = policy::HOUR / 4;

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
    let Seen {
        a,
        provider,
        now,
        reading,
    } = *seen;
    let Action::Merged {
        base,
        agents: Some(Agents { days, .. }),
        ..
    } = &rule.action
    else {
        bail!("wrong grant")
    };
    ensure!((3..=3650).contains(days), "invalid observation period");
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
    let row = inventory::inspect(t, &options, j, a)?;
    match row.reasons.first() {
        Some(code) if code == "recent" => return Err(quiet(row.usage.latest, now, *days)),
        Some(code) => bail!("{code}"),
        None => {}
    }
    removable(&row)?;
    let bytes = Some(row.usage.estimate());
    let latest = chat.max(j.session_end(t)).unwrap_or(0);
    let latest = latest.max(row.usage.latest);
    let generated = verified(row);
    let (digest, _) = read_files(t, t.owner, &generated, rule, reading)?;
    Ok(Ready {
        proof,
        digest,
        generated,
        bytes,
        latest,
    })
}
/// What one look at the computer and GitHub has to go by.
struct Seen<'a> {
    a: &'a Activity,
    provider: &'a dyn Provider,
    now: u64,
    reading: Reading,
}

/// A worktree that the setting would take now.
#[derive(Debug, Clone)]
pub struct Goes {
    pub tree: Tree,
    pub bytes: u64,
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
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get());
    std::thread::scope(|scope| {
        for _ in 0..workers.min(8).min(all.len()) {
            scope.spawn(|| {
                let seen = Seen {
                    a,
                    provider,
                    now,
                    // After the yes, each one is read in full.
                    reading: Reading::Quick,
                };
                while let Some((rule, t, main_chat)) = all.get(next.fetch_add(1, Relaxed))
                    && !stop.load(Relaxed)
                {
                    each(match look(state, rule, t, *main_chat, &seen) {
                        Ok(ready) => Step::Goes(Goes {
                            tree: t.clone(),
                            bytes: ready.bytes.unwrap_or(0),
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
    /// The worktrees that go, each with its last use as the list had it.
    pub goes: BTreeMap<String, u64>,
    /// What the preview said about the others, by the worktree's ID.
    pub waits: BTreeMap<String, Waiting>,
    /// Set it to end after the worktree that is being moved.
    pub stop: AtomicBool,
    /// How many of those that go were set aside or stayed after all.
    pub done: AtomicUsize,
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
    let host = WithoutApps(host);
    let ctx = Contexts {
        initial: host.snapshot(),
        processes: &host,
        provider,
        now,
        looked: Some(looked),
    };
    let mut out = Run::default();
    follow(j, provider)?;
    run(j, &ctx, &mut out)?;
    end(j, now, &mut out)?;
    Ok(out)
}
/// Note that a check ran. Someone may have turned the setting off meanwhile.
pub(super) fn end(j: &mut Journal, now: u64, out: &mut Run) -> Result<()> {
    j.data.last_run = Some(now);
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
    let Some(auto) = &mut j.data.auto else {
        return Ok(());
    };
    for project in &mut auto.projects {
        follow_one(project, provider);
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

/// Whether the last check was recent enough to go on from. Without the setting
/// there is nothing to wait for.
pub(super) fn steady(j: &State, now: u64) -> bool {
    let last = j.last_run.and_then(|last| now.checked_sub(last));
    let recent = last.is_some_and(|gap| gap <= GAP);
    let auto = j.auto.as_ref();
    auto.is_none_or(|a| recent || now.saturating_sub(a.since) <= JUST_ON)
}
/// Check every agent worktree of the chosen projects, and set aside the ones
/// that pass.
pub(super) fn run(j: &mut Journal, ctx: &Contexts<'_>, out: &mut Run) -> Result<()> {
    let now = ctx.now;
    let Some(auto) = j.data.auto.clone() else {
        return Ok(());
    };
    let steady = steady(&j.data, now);
    let seen = Seen {
        a: &ctx.initial,
        provider: ctx.provider,
        now,
        reading: Reading::Full,
    };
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
        let main_chat = in_main(&ctx.initial.chats, &project.repo, &trees, now);
        for t in trees {
            let t = match t {
                Ok(t) => t,
                Err(e) => {
                    out.log.push(e.to_string());
                    continue;
                }
            };
            if !rule.covers(&t) || t.path.starts_with(&j.dir) {
                continue;
            }
            if j.off_asked() || ctx.looked.is_some_and(|l| l.stop.load(Relaxed)) {
                return Ok(());
            }
            if let Some(known) = ctx.looked.and_then(|l| l.waits.get(&t.id())) {
                out.waiting.push(known.clone());
                continue;
            }
            let ready = look(&j.data, &rule, &t, main_chat, &seen).and_then(|ready| {
                match ctx.looked {
                    // Someone may have used it since, even days ago when the
                    // list was open for that long.
                    Some(looked) => ensure!(
                        looked.goes.get(&t.id()) == Some(&ready.latest),
                        "not_listed"
                    ),
                    None => ensure!(steady, "next_check"),
                }
                Ok(ready)
            });
            let taken = j.data.receipts.len();
            match ready.and_then(|ready| stage_checkout(j, &t, &rule, ready, ctx)) {
                Ok(id) => out.log.push(format!(
                    "{id}  Staged {} · undo with botmop restore {id}",
                    t.path.display()
                )),
                Err(e) => {
                    if j.data.receipts.len() > taken {
                        // It was already on its way.
                        out.log.push(undo(j, taken, Some(&e), now));
                    }
                    out.waiting.push(Waiting::new(&t, &e));
                }
            }
            if let Some(looked) = ctx.looked
                && looked.goes.contains_key(&t.id())
            {
                looked.done.fetch_add(1, Relaxed);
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
/// files. Nothing is left to do once someone deleted it. After a day the copy
/// stays for `botmop restore`.
pub(super) fn unfinished(j: &Journal, r: &Receipt, now: u64) -> bool {
    r.auto()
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
/// Put it back and say so.
pub(super) fn undo(j: &mut Journal, i: usize, why: Option<&anyhow::Error>, now: u64) -> String {
    let r = &j.data.receipts[i];
    let (id, path) = (r.id.clone(), r.tree.path.display().to_string());
    let why = why.map_or(String::new(), |e| format!(" · {}", policy::reason(e)));
    match put_back(j, i, now) {
        Ok(()) => format!("{id}  Put back {path}{why}"),
        Err(e) => format!("{id}  Held{why} · {e:#}"),
    }
}
/// Put a worktree that the setting took back in its place. Someone who brings
/// one back also keeps it from then on. This doesn't, so the setting can take
/// it again later.
pub fn put_back(j: &mut Journal, i: usize, now: u64) -> Result<()> {
    let r = &j.data.receipts[i];
    let (id, tree) = (r.id.clone(), r.tree.id());
    let kept = j.data.pins.contains(&tree);
    let result = restore(j, &id, now);
    // It can be back without all of its local files. The next check goes on.
    let back = j.data.receipts[i].phase == Phase::Restored;
    if back && !kept && j.data.pins.remove(&tree) {
        j.save()?;
    }
    result.map(drop)
}
/// Take away older rules that the setting stands in for. What they had set
/// aside goes back first, and the setting decides about it from now on.
/// Returns why something couldn't go back.
pub fn replace(j: &mut Journal, rules: &BTreeSet<String>, now: u64) -> Result<Vec<String>> {
    let mut held = vec![];
    for i in 0..j.data.receipts.len() {
        let r = &j.data.receipts[i];
        let grant = r.retirement.as_ref().and_then(|r| r.grant.as_ref());
        if r.phase == Phase::Staged && grant.is_some_and(|id| rules.contains(id)) {
            let line = undo(j, i, None, now);
            if j.data.receipts[i].pending() {
                held.push(line);
            }
        }
    }
    j.data.rules.retain(|r| !rules.contains(&r.id));
    let own = |key: &String| rules.iter().any(|id| key.starts_with(id));
    j.data.watches.retain(|key, _| !own(key));
    j.save()?;
    Ok(held)
}
/// Turn the setting off and put back whatever is in its undo hour.
pub fn turn_off(j: &mut Journal, now: u64) -> Result<Vec<String>> {
    let mut log = vec![];
    for i in 0..j.data.receipts.len() {
        let r = &j.data.receipts[i];
        if r.auto() && (r.pending() || copies::unfinished(&j.dir, r)) {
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
