//! Journal-backed execution. A preview is never accepted as CLI input.
mod auto;
use crate::removal::Method;
use crate::{
    activity::Activity,
    arrival::Arrival,
    artifact::{self, Kind},
    carried,
    chats::Chats,
    clock::Awake,
    copies,
    disk::{self, Manifest, Reading},
    git::{self, Owner, Tree},
    inventory::{self, Options},
    journal::{
        Action, Agents, BROUGHT_BACK, Evidence, Journal, Left, Pending, Phase, Receipt, Retirement,
        Rule, State, Target, Waiting,
    },
    policy::{self, DAY, LOCAL_WAIT, MERGE_WAIT, OUTPUT_WAIT, Watch},
    progress::{self, Size, State as Fate, Step as Doing},
    provider::Provider,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
pub use auto::{BEGUN, Goes, Looked, Step, first, goes_on, hand_over, left, preview, turn_off};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::Metadata,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering::Relaxed},
};

/// How a caller follows a cleanup and ends it early.
pub struct Control<'a> {
    /// Set it to end the cleanup. A folder that has already moved is finished
    /// first. One that hasn't is left as it was, like every folder after it.
    pub stop: &'a AtomicBool,
    /// Hears the place of each folder, counted from 0, when its turn comes.
    pub each: &'a mut dyn FnMut(usize, &Target),
}

pub trait Host {
    fn snapshot(&self) -> Activity;
    /// The agents' records alone, without a look at what runs.
    fn chats(&self) -> Chats {
        self.snapshot().chats
    }
    fn trash(&self, _: &Path) -> Result<std::path::PathBuf> {
        bail!("Trash unavailable")
    }
    /// The time now, in a check that began at `began`. Tests choose it.
    fn now(&self, began: u64) -> u64 {
        began
    }
    /// How long the computer has been awake at `now`. In a test it never
    /// sleeps, unless the test says so.
    fn awake(&self, now: u64) -> Awake {
        Awake {
            seconds: now,
            ..Awake::default()
        }
    }
}
pub struct System;
impl Host for System {
    fn trash(&self, path: &Path) -> Result<std::path::PathBuf> {
        crate::removal::trash(path)
    }
    fn snapshot(&self) -> Activity {
        Activity::observe()
    }
    fn chats(&self) -> Chats {
        Chats::read(&BTreeSet::new())
    }
    fn now(&self, began: u64) -> u64 {
        crate::now().max(began)
    }
    fn awake(&self, _: u64) -> Awake {
        Awake::now()
    }
}

/// Looks past agent apps that are merely open: a person just reviewed these
/// folders, or every session recorded in the worktree has ended. Each check
/// still looks for programs using the worktree. The queue doesn't use this:
/// its folders were approved to wait until the apps quit.
pub struct WithoutApps<'a>(pub &'a dyn Host);
impl Host for WithoutApps<'_> {
    fn trash(&self, path: &Path) -> Result<std::path::PathBuf> {
        self.0.trash(path)
    }
    fn snapshot(&self) -> Activity {
        self.0.snapshot().without_apps()
    }
    fn chats(&self) -> Chats {
        self.0.chats()
    }
    fn now(&self, began: u64) -> u64 {
        self.0.now(began)
    }
    fn awake(&self, now: u64) -> Awake {
        self.0.awake(now)
    }
}

/// Sessions can start while Botmop works, so look for new ones each time.
fn check_idle(j: &mut Journal, p: &dyn Host, t: &Tree, additional: &Path) -> Result<Activity> {
    j.receive()?;
    let a = j.apart(|_| p.snapshot())?;
    // It sees nothing when a person stops it.
    progress::go_on()?;
    // Also catch sessions that ran during the process snapshot.
    j.receive()?;
    ensure!(
        !j.data.active(t) && !j.data.active_at(additional, t),
        "session_open"
    );
    if let Some(code) = a.reason(&t.path, t.owner) {
        bail!("{code}")
    }
    ensure!(!a.using(additional) && !a.using(&t.admin), "in_use");
    ensure!(!a.chats.open_moved(additional, &t.path), "chat_open");
    Ok(a)
}
/// A chat that was used since the work began counts even if it has ended. The
/// folder's files are at `at` now.
fn no_chat_since(chats: &Chats, path: &Path, at: &Path, began: u64) -> Result<()> {
    let used = chats.used_moved(path, at);
    ensure!(used.is_none_or(|used| used < began), "session_ran");
    Ok(())
}
fn commit_delta(j: &mut Journal, i: usize, before: u64, now: u64) -> Result<()> {
    j.data.receipts[i].observed_delta = disk::settled(&j.dir)
        .ok()
        .map(|after| after as i64 - before as i64);
    j.mark(i, Phase::Removed, now)
}
/// Returns the target as this look found it.
fn check_target(j: &mut Journal, target: &Target, p: &dyn Host, now: u64) -> Result<Target> {
    let t = &target.tree;
    ensure!(j.data.held(t).is_none(), "paused or protected");
    ensure!(t.refresh()? == *t, "worktree changed");
    ensure!(
        !j.dir.starts_with(&t.path) && !t.path.starts_with(&j.dir),
        "overlapping state"
    );
    t.check()?;
    let found = j.apart(|_| inventory::assess(t, &target.rel, target.kind, target.bytes))?;
    let (found, _) = found?;
    ensure!(found == *target, "target changed");
    target.informed(&found)?;
    let a = check_idle(j, p, t, &target.path())?;
    no_chat_since(&a.chats, &t.path, &t.path, now)?;
    Ok(found)
}
fn clean_one(
    j: &mut Journal,
    target: &Target,
    method: Method,
    p: &dyn Host,
    now: u64,
    stopping: &dyn Fn() -> bool,
) -> Result<Option<String>> {
    let found = check_target(j, target, p, now)?;
    let t = &target.tree;
    let original = target.path();
    // Read every file while the folder is still in place. One that can't be
    // read stops the cleanup here, before anything moves.
    progress::step(Doing::Compare);
    let reviewed = j.apart(|_| disk::manifest(&original))??;
    ensure!(reviewed.matches(&target.digest), "target changed");
    // Someone may have brought back another folder of this worktree meanwhile.
    ensure!(j.data.held(t).is_none(), "paused or protected");
    // The last moment to stop. Nothing has moved, so the folder is as it was.
    if stopping() {
        return Ok(None);
    }
    progress::moving();
    progress::step(Doing::Move);
    let parent = original.parent().unwrap();
    let id = j.new_id();
    let staged = j.stage(&id);
    let stage_parent = disk::identity(&j.dir)?;
    ensure!(
        stage_parent.dev == target.root_id.dev,
        "staging requires the same volume"
    );
    let i = j.intent(Receipt {
        id: id.clone(),
        tree: t.clone(),
        output: Some(target.clone()),
        retirement: None,
        phase: Phase::Intent,
        created: now,
        changed: now,
        observed_delta: None,
        trash_path: None,
        remade: None,
        awake: None,
        wanted: false,
        closed: false,
        version: None,
        left: None,
        bytes: None,
        unsure: found.unsure().then_some(found.rel).into_iter().collect(),
    })?;
    let [before, after] = disk::move_unique(
        &original,
        &staged,
        &target.root_id,
        &target.parent_id,
        &stage_parent,
    )?;
    j.data.receipts[i].left = Some(Left {
        changed: j.data.changed(&before),
        stamp: (&after).into(),
    });
    // Until every post-move check succeeds the only permitted next action
    // on an interrupted output is a manual restore.
    j.mark(i, Phase::Held, now)?;
    progress::step(Doing::Again);
    let frozen = j.apart(|_| disk::manifest(&staged))??;
    ensure!(
        frozen.matches(&target.digest) && frozen.digest == reviewed.digest && t.refresh()? == *t,
        "contents or Git registration changed"
    );
    t.check()?;
    // This can take a while, so it comes before the last look.
    let before = match method {
        Method::Trash => 0,
        Method::Permanent => disk::settled(&j.dir)?,
    };
    let a = check_idle(j, p, t, &staged)?;
    no_chat_since(&a.chats, &t.path, &t.path, now)?;
    no_chat_since(&a.chats, &original, &staged, now)?;
    // Whoever brings back another folder of this worktree keeps all of it, so
    // this one goes no further either. A person decides about what is left.
    let tree = t.id();
    let wanted = |j: &Journal| -> Result<()> {
        ensure!(!j.data.pins.contains(&tree), "kept");
        Ok(())
    };
    wanted(j)?;
    ensure!(
        disk::identity(parent)? == target.parent_id && disk::vacant(&original),
        "output recreated"
    );
    if method == Method::Trash {
        let destination = p.trash(&staged)?;
        ensure!(
            destination.is_absolute() && disk::valid_path(&destination) && disk::vacant(&staged),
            "Trash move incomplete"
        );
        j.data.receipts[i].trash_path = Some(destination);
        j.mark(i, Phase::Trashed, now)?;
        return Ok(Some(id));
    }
    j.mark(i, Phase::Removing, now)?;
    progress::step(Doing::Delete);
    progress::expect(frozen.length);
    disk::discard(&staged, &frozen, &mut || {
        j.make_way()?;
        wanted(j)
    })?;
    commit_delta(j, i, before, now)?;
    Ok(Some(id))
}

/// A second inventory is taken per checkout before the first move. Later
/// actions in that checkout recheck their own exact manifest, Git state and
/// consumers.
pub fn clean(
    j: &mut Journal,
    targets: &[Target],
    method: Method,
    days: u64,
    p: &dyn Host,
    now: u64,
) -> Result<Vec<String>> {
    let control = Control {
        stop: &AtomicBool::new(false),
        each: &mut |_, _| {},
    };
    clean_with(j, targets, method, days, p, now, control)
}

/// As `clean`, for a caller that shows where the cleanup is or may stop it.
pub fn clean_with(
    j: &mut Journal,
    targets: &[Target],
    method: Method,
    days: u64,
    p: &dyn Host,
    now: u64,
    control: Control,
) -> Result<Vec<String>> {
    let (mut messages, left) = clean_all(j, targets, method, days, p, now, control)?;
    match left {
        0 => {}
        1 => messages.push("Stopped · 1 folder left as it was. Run botmop to clean it.".into()),
        left => messages.push(format!(
            "Stopped · {left} folders left as they were. Run botmop to clean them."
        )),
    }
    Ok(messages)
}
/// Also returns how many had no turn.
fn clean_all(
    j: &mut Journal,
    targets: &[Target],
    method: Method,
    days: u64,
    p: &dyn Host,
    now: u64,
    control: Control,
) -> Result<(Vec<String>, usize)> {
    ensure!(!j.data.paused, "cleanup paused");
    j.settle()?;
    let mut messages = Vec::new();
    let mut groups = BTreeMap::new();
    for target in targets {
        groups
            .entry(target.tree.path.clone())
            .or_insert_with(Vec::new)
            .push(target);
    }
    let folders = groups.values().flatten();
    progress::list(folders.map(|t| progress::Item::folder(&t.tree, &t.rel, t.bytes)));
    let stopping = || control.stop.load(Relaxed) || progress::asked();
    // How many folders have had their turn.
    let mut reached = 0;
    'all: for (_, mut batch) in groups {
        // A pnpm project's install links into its workspace's, and its check
        // reads the workspace's record. So the installs deeper in the
        // worktree take the turns that installs have, before the workspace's.
        let slots: Vec<usize> = (0..batch.len())
            .filter(|i| batch[*i].kind == Kind::Npm)
            .collect();
        let mut installs: Vec<&Target> = slots.iter().map(|i| batch[*i]).collect();
        installs.sort_by_key(|t| std::cmp::Reverse(t.rel.components().count()));
        for (i, t) in slots.into_iter().zip(installs) {
            batch[i] = t;
        }
        let mut checked = None;
        for t in batch.iter().copied() {
            if stopping() {
                break 'all;
            }
            (control.each)(reached, t);
            reached += 1;
            let turn = progress::turn(&t.tree, Some(&t.rel));
            turn.weighs(t.bytes);
            progress::step(Doing::Count);
            // One fresh look at the worktree covers all of its folders.
            if checked.is_none() {
                let options = Options {
                    at: now,
                    days,
                    downloads: true,
                    paths: batch.iter().map(|t| t.rel.clone()).collect(),
                    ..Default::default()
                };
                let look =
                    |state: &State| inventory::inspect(&t.tree, &options, state, &p.snapshot());
                match j.apart(look) {
                    Ok(row) => checked = Some(row),
                    // What went before this still counts.
                    Err(e) => {
                        messages.push(e.to_string());
                        reached -= 1;
                        break 'all;
                    }
                }
            }
            if !checked.as_ref().is_some_and(|row| {
                let Ok(row) = row else { return false };
                row.outputs.iter().any(|o| {
                    (o.reason == "ready" && o.target.as_ref() == Some(t))
                        || o.review.as_ref() == Some(t)
                })
            }) {
                if progress::asked() {
                    // The look may have ended early for that.
                    reached -= 1;
                    break 'all;
                }
                messages.push(format!(
                    "Skipped {} · activity or inventory changed",
                    t.path().display()
                ));
                turn.end(Fate::stays(&anyhow::anyhow!("changed_since")));
                continue;
            }
            let mut result = j.on(None, |j| clean_one(j, t, method, p, now, &stopping));
            // Whoever brought it back may have been stopped before that was
            // noted, so this finishes it.
            let i = j.data.receipts.len().saturating_sub(1);
            if matches!(&result, Err(e) if e.to_string() == BROUGHT_BACK)
                && j.data.receipts[i].pending()
                && let Err(e) = put_in_place(j, i, now)
            {
                result = Err(e);
            }
            match result {
                Ok(Some(id)) => {
                    let (what, fate) = if method == Method::Trash {
                        ("Moved to Trash", Fate::Trashed)
                    } else {
                        ("Removed", Fate::Removed)
                    };
                    // The Trash still has all of its files.
                    let gone = j
                        .data
                        .receipts
                        .last()
                        .filter(|_| method == Method::Permanent);
                    let unsure = gone.and_then(|r| unconfirmed(&r.unsure));
                    let unsure = unsure.map_or(String::new(), |text| format!(" · {text}"));
                    messages.push(format!("{id}  {what} {}{unsure}", t.path().display()));
                    turn.end(fate);
                }
                // Stopped before this folder moved, so it counts as left.
                Ok(None) => {
                    reached -= 1;
                    break 'all;
                }
                Err(e) if e.to_string() == progress::STOPPED => {
                    reached -= 1;
                    break 'all;
                }
                Err(e) if e.to_string() == BROUGHT_BACK => {
                    messages.push(format!("Brought back {}", t.path().display()));
                    turn.end(Fate::Back);
                }
                Err(e) => {
                    turn.end(Fate::stays(&e));
                    let reason = policy::reason(&e);
                    messages.push(format!("Held {} · {reason}", t.path().display()));
                    if j.data
                        .receipts
                        .last()
                        .is_some_and(|r| r.pending() && r.source() == t.path())
                    {
                        messages.push("Check botmop history before continuing.".into());
                        break 'all;
                    }
                    if j.usable().is_err() {
                        break 'all;
                    }
                }
            }
        }
    }
    Ok((messages, targets.len() - reached))
}

pub fn queue(
    j: &mut Journal,
    targets: Vec<Target>,
    method: Method,
    days: u64,
    now: u64,
) -> Result<()> {
    ensure!(!j.data.paused, "cleanup paused");
    ensure!(
        targets.iter().all(|t| t.review.is_none()),
        "Manual choices cannot be queued"
    );
    for target in targets {
        if let Some(code) = j.data.held(&target.tree) {
            bail!("{}", policy::describe(code));
        }
        j.data.queue.retain(|x| x.target.path() != target.path());
        j.data.queue.push(Pending {
            method,
            unsure: target.unsure(),
            target,
            days,
            created: now,
            version: Some(crate::journal::VERSION.into()),
        });
    }
    j.save()
}
fn queued(j: &mut Journal, p: &dyn Host, now: u64, out: &mut Run) -> Result<()> {
    let log = &mut out.log;
    let mut ready: BTreeMap<(u64, Method), Vec<Pending>> = BTreeMap::new();
    let mut again = vec![];
    for mut item in j.data.queue.clone() {
        item.target.note = item.unsure.then_some(crate::artifact::pnpm::UNSURE);
        let t = &item.target;
        let path = t.path();
        let waits = (item.created..item.created + DAY).contains(&now);
        if waits && item.known().is_err() {
            again.push(item);
            continue;
        }
        let check = |state: &State| -> Result<String> {
            ensure!(now >= item.created && now - item.created < DAY, "expired");
            ensure!(t.tree.refresh()? == t.tree, "worktree changed");
            // Another folder of this worktree waits for someone to look at it,
            // or the worktree isn't back in full.
            if let Some(code @ ("staged" | "partly_back")) = state.held(&t.tree) {
                return Ok(code.into());
            }
            let opts = Options {
                days: item.days,
                at: now,
                downloads: true,
                paths: vec![t.rel.clone()],
                ..Default::default()
            };
            let row = inventory::inspect(&t.tree, &opts, state, &p.snapshot())?;
            let output = row
                .outputs
                .iter()
                .find(|o| o.target.as_ref() == Some(t))
                .context("folder changed since approval")?;
            output.target.iter().try_for_each(|now| t.informed(now))?;
            Ok(output.reason.clone())
        };
        let found = j.apart(check)?;
        if progress::asked() {
            // Stopping may be all that is behind this, so it's still approved.
            again.push(item);
            continue;
        }
        match found {
            Ok(reason) if ["app_open", "staged", "partly_back"].contains(&reason.as_str()) => {
                again.push(item)
            }
            Ok(reason) if reason == "ready" => ready
                .entry((item.days, item.method))
                .or_default()
                .push(item),
            other => {
                let reason = match &other {
                    Ok(code) => policy::describe(code).into(),
                    Err(e) => policy::reason(e),
                };
                log.push(format!("Cancelled {} · {reason}", path.display()));
            }
        }
    }
    // A session that started meanwhile may have dropped some.
    let queue = std::mem::take(&mut j.data.queue);
    again.retain(|item| queue.iter().any(|p| p.target == item.target));
    j.data.queue = again;
    j.save()?;
    for ((days, method), items) in ready {
        let before = j.data.receipts.len();
        let targets: Vec<_> = items.iter().map(|item| item.target.clone()).collect();
        let mut turns = vec![];
        let control = Control {
            stop: &AtomicBool::new(false),
            each: &mut |_, target| turns.push(target.path()),
        };
        log.extend(clean_all(j, &targets, method, days, p, now, control)?.0);
        // The ones that had no turn are still approved. After a stop, that is
        // also one that hadn't moved yet.
        let went = &j.data.receipts[before..];
        let moved = |t: &Target| went.iter().any(|r| r.output.as_ref() == Some(t));
        let left = |item: &Pending| {
            let turn = turns.contains(&item.target.path());
            !turn || (progress::asked() && !moved(&item.target))
        };
        let left: Vec<_> = items.into_iter().filter(left).collect();
        match left.len() {
            0 => continue,
            1 => log.push("1 folder stays queued for a later run.".into()),
            n => log.push(format!("{n} folders stay queued for a later run.")),
        }
        j.data.queue.extend(left);
        j.save()?;
    }
    Ok(())
}

/// Whether a merged rule is about this branch. Only a rule for agent worktrees
/// can be about every one.
fn takes(agents: Option<&Agents>, prefix: &str, branch: &str) -> bool {
    match agents {
        Some(a) => branch.starts_with(&a.prefix),
        None => !prefix.is_empty() && branch.starts_with(prefix),
    }
}
/// What shows that a worktree's work was merged, and since when.
#[derive(PartialEq)]
struct Proof {
    evidence: Evidence,
    merged: u64,
    /// Where a branch on this computer was. It can't move during a check.
    tip: Option<String>,
}
impl Proof {
    /// Whole days so far of the wait for work merged on this computer, or
    /// nothing when that is over. A PR stays merged, so it has no wait.
    fn waiting(&self, now: u64) -> Option<u64> {
        let held = now.saturating_sub(self.merged);
        (self.tip.is_some() && held < LOCAL_WAIT).then_some(held / DAY)
    }
}
/// `known` is what a check found before, so that a later one looks for the same.
fn merge_proof(
    t: &Tree,
    rule: &Rule,
    provider: &dyn Provider,
    now: u64,
    known: Option<&Evidence>,
) -> Result<Proof> {
    rule.valid()?;
    ensure!(rule.auto || !rule.incomplete(), "incomplete_rule");
    let Action::Merged {
        remote,
        base,
        prefix,
        existing,
        agents,
        local,
        ..
    } = &rule.action
    else {
        bail!("wrong grant")
    };
    let branch = t.branch.as_ref().context("detached checkout")?;
    ensure!(
        takes(agents.as_ref(), prefix, branch) && branch != base,
        "outside rule"
    );
    let here = || -> Result<Proof> {
        progress::step(Doing::Merge);
        let arrival = Arrival::find(t, base)?;
        Ok(Proof {
            merged: arrival.at,
            tip: Some(arrival.tip),
            evidence: Evidence::Integrated {
                base: base.clone(),
                tip: arrival.commit,
                days: agents.as_ref().map_or(MERGE_WAIT / DAY, |a| a.days),
            },
        })
    };
    let pulled = || -> Result<Proof> {
        progress::step(Doing::GitHub);
        let merge = provider.check(t, remote, base)?;
        Ok(Proof {
            merged: merge.merged,
            tip: None,
            evidence: Evidence::PullRequest(merge),
        })
    };
    let proof = match known {
        _ if !rule.auto && *local => here()?,
        _ if !rule.auto => pulled()?,
        Some(Evidence::Integrated { .. }) => here()?,
        Some(Evidence::PullRequest(_)) => pulled()?,
        None => auto::either(here(), pulled, t, remote, now)?,
    };
    ensure!(
        now >= proof.merged && (*existing || proof.merged > rule.created),
        "merge outside rule"
    );
    if rule.covers(t) {
        let created = t
            .admin
            .join("gitdir")
            .metadata()?
            .created()?
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        ensure!(created <= proof.merged, "checkout created after merge");
    }
    let log = git::run(
        &t.path,
        &[
            "reflog",
            "show",
            "-1",
            "--format=%gD",
            "--date=unix",
            &format!("refs/heads/{branch}"),
        ],
    )?;
    let changed: u64 = log
        .trim()
        .rsplit_once("@{")
        .context("missing branch history")?
        .1
        .trim_end_matches('}')
        .parse()?;
    ensure!(changed <= proof.merged, "branch reused since merge");
    Ok(proof)
}
fn reference(t: &Tree, name: &str) -> Result<()> {
    ensure!(
        git::run(&t.repo, &["rev-parse", "--verify", name])?.trim() == t.head,
        "recovery reference changed"
    );
    Ok(())
}
/// A move changes the path, and leaving .claude or .codex drops the owner.
fn moved_matches(a: &Tree, b: &Tree) -> bool {
    let mut copy = a.clone();
    copy.path.clone_from(&b.path);
    if b.owner == Owner::Git {
        copy.owner = Owner::Git;
    }
    &copy == b
}
/// What a checkout that a rule removes whole may hold besides the work and
/// the `generated` folders.
#[derive(Default)]
struct Extras {
    /// What an agent's tool copied from the main checkout.
    carried: Manifest,
    /// What Finder left, and for a rule that copies them first, the other
    /// ignored files.
    ignored: Manifest,
}
/// What a check of every file in such a checkout found.
struct Files {
    /// Every name, identity, size and time.
    outline: String,
    /// What the files hold. Empty after a quick reading.
    digest: String,
    extras: Extras,
}
impl Files {
    /// Whether these are the files that an earlier check saw. A quick one
    /// recorded only the outline.
    fn matches(&self, seen: &str) -> bool {
        !seen.is_empty() && (seen == self.outline || seen == self.digest)
    }
    /// What the next check compares with.
    fn seen(self) -> String {
        if self.digest.is_empty() {
            self.outline
        } else {
            self.digest
        }
    }
}
/// Read every file of a checkout that a rule removes whole.
fn read_files(
    t: &Tree,
    owner: Owner,
    generated: &BTreeMap<PathBuf, String>,
    rule: &Rule,
    reading: Reading,
) -> Result<Files> {
    let mut extras = Extras::default();
    if owner != Owner::Git {
        extras.carried = carried::find(t)?;
    }
    if rule.copies_ignored() {
        extras.ignored = carried::ignored(t, generated, &extras.carried, rule.auto, reading)?;
    }
    // A rule approved in 0.1.0 takes nothing that Git ignores.
    if matches!(
        rule.action,
        Action::Merged {
            generated: true,
            ..
        }
    ) {
        extras.ignored = carried::finder(t, generated, &extras.carried, extras.ignored)?;
    }
    let files = t.files_beside(generated, &extras.carried, &extras.ignored, reading)?;
    let (mut outline, mut digest) = (files.outline, files.digest);
    let (carried, ignored) = (&extras.carried, &extras.ignored);
    for (all, parts) in [
        (&mut outline, [&carried.digest, &ignored.outline]),
        (&mut digest, [&carried.digest, &ignored.digest]),
    ] {
        for part in parts.into_iter().filter(|part| !part.is_empty()) {
            all.push('-');
            all.push_str(part);
        }
    }
    if reading == Reading::Quick {
        digest.clear();
    }
    Ok(Files {
        outline,
        digest,
        extras,
    })
}
struct Contexts<'a> {
    initial: Activity,
    processes: &'a dyn Host,
    provider: &'a dyn Provider,
    now: u64,
    looked: Option<&'a Looked>,
}

/// Whether this worktree is still in the quiet period that just passed. Any
/// session since then drops the record of it, even one that has ended. A chat
/// leaves a later date in the agent's own records. The files are at `at` now.
/// The automatic setting has no such record, so it goes by the dates.
fn still_quiet(j: &mut Journal, rule: &Rule, t: &Tree, at: &Tree, ctx: &Contexts) -> Result<()> {
    let a = check_idle(j, ctx.processes, at, &t.path)?;
    ensure!(
        if rule.auto {
            j.data.session_end(t).is_none_or(|end| end < ctx.now)
        } else {
            j.data.watches.contains_key(&watch_key(rule, t))
        },
        "session_ran"
    );
    if rule.auto {
        auto::known(&a.chats, t, &at.path, ctx.now)?;
    }
    no_chat_since(&a.chats, &t.path, &at.path, ctx.now)
}
/// A worktree that passed every check and can be set aside.
struct Ready {
    proof: Proof,
    /// What the check saw of its files, to compare with the next look.
    seen: String,
    generated: BTreeMap<PathBuf, String>,
    bytes: Option<u64>,
    size: Size,
    /// When something last used it.
    latest: u64,
}
fn stage_checkout(
    j: &mut Journal,
    t: &Tree,
    rule: &Rule,
    ready: Ready,
    ctx: &Contexts<'_>,
) -> Result<usize> {
    j.on(None, |j| stage_this(j, t, rule, ready, ctx))
}
/// The look at the installs went by the dates of some packages. Check them once
/// more and read those too, before anything moves. Returns the installs that can
/// hold someone's own file in a package. One that does hold one stays.
fn confirmed(t: &Tree, generated: &BTreeMap<PathBuf, String>) -> Result<Vec<PathBuf>> {
    let mut unsure = vec![];
    for (rel, digest) in generated {
        if Kind::at(rel) == Some(Kind::Npm) {
            let found = inventory::verify(t, rel, Kind::Npm, 0)?;
            ensure!(found.digest == *digest, "merge or files changed");
            if found.unsure() {
                unsure.push(rel.clone());
            }
        }
    }
    Ok(unsure)
}
/// Read every file in full and look for the merge. Both take a while, and
/// neither changes what the other finds. Nothing may go on before both are done.
fn read_and_ask(
    t: &Tree,
    owner: Owner,
    generated: &BTreeMap<PathBuf, String>,
    rule: &Rule,
    ctx: &Contexts<'_>,
    known: Option<&Evidence>,
) -> (Result<Files>, Result<Proof>) {
    let shown = progress::share();
    let (provider, now) = (ctx.provider, ctx.now);
    std::thread::scope(|scope| {
        let merged = scope.spawn(|| {
            let _shown = shown.unlisted();
            merge_proof(t, rule, provider, now, known)
        });
        let files = read_files(t, owner, generated, rule, Reading::Full);
        if !merged.is_finished() {
            progress::step(Doing::GitHub);
        }
        let merged = merged.join().expect("the look at the merge panicked");
        (files, merged)
    })
}
fn stage_this(
    j: &mut Journal,
    t: &Tree,
    rule: &Rule,
    ready: Ready,
    ctx: &Contexts<'_>,
) -> Result<usize> {
    let now = ctx.now;
    let Ready {
        proof,
        seen,
        generated,
        bytes,
        ..
    } = ready;
    progress::step(Doing::Compare);
    let known = Some(&proof.evidence);
    let free = |j: &Journal| j.data.held(t).is_none();
    ensure!(
        free(j) && rule.covers(t) && t.refresh()? == *t,
        "worktree changed"
    );
    ensure!(
        disk::identity(&j.dir)?.dev == t.root_id.dev && !j.dir.starts_with(&t.path),
        "cannot stage on this volume"
    );
    let (files, merged) = j.apart(|_| read_and_ask(t, t.owner, &generated, rule, ctx, known))?;
    progress::go_on()?;
    ensure!(merged? == proof, "merge or files changed");
    let files = files?;
    ensure!(files.matches(&seen), "merge or files changed");
    let unsure = j.apart(|_| confirmed(t, &generated))??;
    let Files {
        outline, digest, ..
    } = files;
    progress::step(Doing::Unused);
    still_quiet(j, rule, t, t, ctx)?;
    // A merge on this computer can be undone while that looks.
    if proof.tip.is_some() {
        ensure!(
            merge_proof(t, rule, ctx.provider, now, known)? == proof,
            "merge changed"
        );
    }
    // The last moment to stop. Nothing has moved yet. All of this took a while,
    // and someone may have brought back something in this worktree meanwhile.
    progress::go_on()?;
    ensure!(free(j), "worktree changed");
    progress::moving();
    progress::step(Doing::Move);
    let i = move_checkout(
        j,
        t,
        Retirement {
            grant: Some(rule.id.clone()),
            evidence: proof.evidence.clone(),
            digest: digest.clone(),
            generated: generated.clone(),
            caches: false,
            recovery_ref: String::new(),
        },
        now,
    )?;
    j.data.receipts[i].bytes = bytes;
    j.data.receipts[i].unsure = unsure;
    j.save()?;
    let id = j.data.receipts[i].id.clone();
    let current = git::lookup(&t.repo, &j.stage(&id))?;
    progress::step(Doing::Again);
    ensure!(moved_matches(t, &current), "staged checkout changed");
    let again = |_: &State| read_files(&current, t.owner, &generated, rule, Reading::Full);
    let again = j.apart(again)??;
    ensure!(
        again.digest == digest && again.outline == outline && disk::vacant(&t.path),
        "staged checkout changed"
    );
    progress::step(Doing::Unused);
    still_quiet(j, rule, t, &current, ctx)?;
    // And after this look too. If it changed, the worktree waits aside for
    // botmop restore, as after any check here.
    if proof.tip.is_some() {
        let again = merge_proof(&current, rule, ctx.provider, now, known)?;
        ensure!(
            again.evidence == proof.evidence && again.waiting(now).is_none(),
            "merge changed"
        );
    }
    // The undo hour starts here. The check may have begun long before.
    let at = ctx.processes.now(now);
    j.data.receipts[i].awake = Some(ctx.processes.awake(at));
    j.mark(i, Phase::Staged, at)?;
    Ok(i)
}

/// An interactive removal never enters the scheduled queue. If interrupted,
/// the receipt is recoverable, but a later scheduled run cannot complete it.
#[derive(Debug, PartialEq)]
pub struct Checkout {
    tree: Tree,
    base: String,
    tip: String,
    days: u64,
    digest: String,
    bytes: u64,
    size: Size,
    /// What the page that asked said would be copied.
    promised: Vec<PathBuf>,
    /// The installs it warned about, because something else in them may not be.
    warned: Vec<PathBuf>,
}
impl Checkout {
    /// Freeze the files and base already displayed. Opening the confirmation
    /// needs no second scan, even for a large batch. It only reads the installs
    /// that the scan left unread, and nobody can agree to one before that.
    pub fn review(row: &inventory::Row, history: &git::History, days: u64) -> Option<Self> {
        if !row.finished(history) || !row.unread.is_empty() {
            return None;
        }
        Some(Self {
            tree: row.tree.clone(),
            base: history.base.clone(),
            tip: history.tip.clone(),
            days,
            digest: row.stamp.clone()?,
            bytes: row.usage.estimate(),
            size: Size::from(&row.usage),
            promised: row.promised.clone(),
            warned: row.left_out.clone(),
        })
    }
    /// For the list that a person watches.
    pub fn item(&self) -> progress::Item {
        progress::Item::new(&self.tree, self.bytes, self.size)
    }

    pub fn path(&self) -> &Path {
        &self.tree.path
    }
    pub fn base(&self) -> &str {
        &self.base
    }
}

fn check_quiet(j: &Journal, tree: &Tree, days: u64, now: u64) -> Result<()> {
    ensure!(
        j.data
            .release_time(tree)
            .is_none_or(|end| now.saturating_sub(end) >= days * DAY),
        "A session recently ended"
    );
    Ok(())
}

pub fn remove_checkout(
    j: &mut Journal,
    plan: Checkout,
    host: &dyn Host,
    now: u64,
) -> Result<String> {
    j.settle()?;
    let turn = progress::turn(&plan.tree, None);
    let before = j.data.receipts.len();
    let result = j.on(None, |j| remove_reviewed(j, plan, host, now));
    match (&result, j.data.receipts.get(before)) {
        (Ok(_), _) => turn.end(Fate::Removed),
        (Err(e), Some(r)) => turn.end(landed(&j.dir, r, e)),
        // It goes back to waiting for its turn.
        (Err(e), None) if e.to_string() == progress::STOPPED => {}
        (Err(e), None) => turn.end(Fate::stays(e)),
    }
    result
}
/// What became of one that moved before a check failed.
fn landed(dir: &Path, r: &Receipt, e: &anyhow::Error) -> Fate {
    let asked = e.to_string() == BROUGHT_BACK;
    match r.phase {
        Phase::Staged => Fate::Aside,
        _ if copies::partly_back(dir, r) => Fate::stays(e),
        _ if r.pending() => Fate::Held,
        // Someone wanted it back, but not all of its local files are there.
        _ if asked && copies::unfinished(dir, r) => Fate::Held,
        _ if asked => Fate::Back,
        _ => Fate::stays(e),
    }
}
fn remove_reviewed(j: &mut Journal, plan: Checkout, host: &dyn Host, now: u64) -> Result<String> {
    let t = &plan.tree;
    j.receive()?;
    ensure!(
        !j.dir.starts_with(&t.path)
            && !t.path.starts_with(&j.dir)
            && disk::identity(&j.dir)?.dev == t.root_id.dev,
        "Cannot stage this worktree"
    );
    ensure!(
        (1..=3650).contains(&plan.days) && t.refresh()? == *t,
        "Worktree changed since review"
    );
    let options = Options {
        days: plan.days,
        at: now,
        ..Default::default()
    };
    progress::step(Doing::Count);
    let look = |state: &State| {
        let seen = host.snapshot();
        progress::go_on()?;
        let stop = AtomicBool::new(false);
        let note = |_: &Path, _: &Path, _: &Metadata, _| {};
        let (reasons, _, stamp, _) = inventory::worktree(t, &options, state, &seen, &stop, note)?;
        if let Some(reason) = reasons.first() {
            bail!("{}", policy::describe(reason))
        }
        ensure!(
            stamp.as_ref() == Some(&plan.digest),
            "Files changed since review"
        );
        Ok(())
    };
    j.apart(look)??;
    progress::step(Doing::Merge);
    let history = t.history()?.context("No base branch available")?;
    ensure!(
        history.integrated() && history.base == plan.base && history.tip == plan.tip,
        "Worktree or base changed since review"
    );
    progress::step(Doing::Unused);
    let a = check_idle(j, host, t, &t.path)?;
    no_chat_since(&a.chats, &t.path, &t.path, now)?;
    check_quiet(j, t, plan.days, now)?;
    // The last moment to stop. Nothing has changed yet.
    progress::go_on()?;
    progress::moving();
    progress::step(Doing::Copy);
    // A change after this still stops the removal, because every file has to
    // match the review once more at the end.
    let (dir, id) = (j.dir.clone(), j.new_id());
    let rebuilt = |rel: &Path| copies::rebuilt(t, rel);
    let copied = copies::save(&dir, &id, t, &rebuilt, now, &mut || j.make_way())
        .context("Nothing was removed, because Botmop couldn't copy the files Git doesn't have")?;
    // Nothing brings back what the copy leaves out. Whoever agreed counts on what
    // the page named, and has to have known about the rest, for each install. What
    // the page compared them with can be gone by now, such as a download in a cache.
    let new = copied
        .unsure
        .iter()
        .filter(|rel| !plan.warned.contains(rel));
    let new: Vec<_> = new.cloned().collect();
    let stop = match copies::lacking(copied.saved.as_ref(), t, &plan.promised) {
        Err(e) => {
            Some(e.context("Nothing was removed, because Botmop couldn't check its copy of your files"))
        }
        Ok(Some(place)) => Some(anyhow!(
            "Nothing was removed, because Botmop can't copy your changes to {} any more. Copy them somewhere else, then start Botmop again",
            place.display()
        )),
        Ok(None) => unconfirmed(&new).map(|text| anyhow!(
            "{text}, so nothing was removed. Start Botmop again to see what can be lost before you confirm"
        )),
    };
    if let Some(e) = stop {
        copies::remove(&dir, &id).ok();
        return Err(e);
    }
    if let Some(code) = j.data.held(t) {
        bail!("{}", policy::describe(code))
    }
    progress::step(Doing::Move);
    let i = move_checkout(
        j,
        t,
        Retirement {
            grant: None,
            evidence: Evidence::Integrated {
                base: plan.base,
                tip: plan.tip,
                days: plan.days,
            },
            digest: plan.digest,
            generated: BTreeMap::new(),
            caches: false,
            recovery_ref: String::new(),
        },
        now,
    )?;
    j.data.receipts[i].unsure = copied.unsure;
    let id = j.data.receipts[i].id.clone();
    j.mark(i, Phase::Held, now)?;
    let staged = j.stage(&id);
    let current = git::lookup(&t.repo, &staged)?;
    // Moving out of .claude or .codex can change only the owner label.
    let mut expected = t.clone();
    expected.owner = current.owner;
    ensure!(
        moved_matches(&expected, &current) && disk::vacant(&t.path),
        "Staged worktree changed"
    );
    current.check()?;
    reference(t, &format!("refs/botmop/recovery/{id}"))?;
    let before = disk::settled(&j.dir)?;
    let ended = j.data.session_end(t);
    progress::step(Doing::Delete);
    j.mark(i, Phase::Removing, now)?;
    let checks = Final {
        host,
        merged: &|| Ok(()),
    };
    finish_checkout(j, i, &current, &checks, (before, ended), now)?;
    Ok(id)
}
/// Whether a worktree that was moved aside is as unused as it was then.
///
/// A session that starts once the files have begun to go can't hold the
/// receipt any more. When it ends, the time its last session ended moves. A
/// chat leaves a later date in the agent's own records.
fn check_unused(
    j: &mut Journal,
    p: &dyn Host,
    r: &Receipt,
    current: &Tree,
    ended: Option<u64>,
    now: u64,
) -> Result<()> {
    let path = &r.tree.path;
    let a = check_idle(j, p, current, path)?;
    if r.auto() {
        auto::known(&a.chats, &r.tree, &current.path, now)?;
    }
    ensure!(j.data.session_end(&r.tree) == ended, "session_ran");
    no_chat_since(&a.chats, path, &current.path, r.created)
}

fn move_checkout(j: &mut Journal, t: &Tree, mut retirement: Retirement, now: u64) -> Result<usize> {
    let id = j.new_id();
    let staged = j.stage(&id);
    ensure!(disk::vacant(&staged), "staging path occupied");
    let name = format!("refs/botmop/recovery/{id}");
    retirement.recovery_ref.clone_from(&name);
    let i = j.intent(Receipt {
        id: id.clone(),
        tree: t.clone(),
        output: None,
        retirement: Some(retirement),
        phase: Phase::Intent,
        created: now,
        changed: now,
        observed_delta: None,
        trash_path: None,
        remade: None,
        awake: None,
        wanted: false,
        closed: false,
        version: None,
        left: None,
        bytes: None,
        unsure: vec![],
    })?;
    git::run(&t.repo, &["update-ref", &name, &t.head, ""])?;
    reference(t, &name)?;
    git::run(
        &t.repo,
        &[
            "worktree",
            "move",
            "--",
            t.path.to_str().unwrap(),
            staged.to_str().unwrap(),
        ],
    )?;
    Ok(i)
}
fn purge(j: &mut Journal, i: usize, ctx: &Contexts<'_>) -> Result<()> {
    j.on(Some(i), |j| purge_this(j, i, ctx))
}
fn purge_this(j: &mut Journal, i: usize, ctx: &Contexts<'_>) -> Result<()> {
    let r = j.data.receipts[i].clone();
    let t = &r.tree;
    let retire = r.retirement.clone().context("missing evidence")?;
    let grant = retire.grant.as_ref();
    let rule = grant.and_then(|id| j.data.rule(id));
    let rule = rule.context("rule revoked")?;
    let known = Some(&retire.evidence);
    ensure!(
        !j.data.paused
            && !j.data.pins.contains(&t.id())
            && rule.covers(t)
            && ctx.now >= r.due(ctx.now, &ctx.processes.awake(ctx.now))
            && r.phase == Phase::Staged,
        "paused, pinned or outside its rule"
    );
    let staged = j.stage(&r.id);
    let current = git::lookup(&t.repo, &staged)?;
    let look = |_: &State| -> Result<(Proof, Extras)> {
        progress::step(Doing::Compare);
        ensure!(moved_matches(t, &current), "staged checkout changed");
        let (files, proof) = read_and_ask(&current, t.owner, &retire.generated, &rule, ctx, known);
        ensure!(files?.digest == retire.digest, "staged checkout changed");
        let proof = proof?;
        ensure!(
            proof.evidence == retire.evidence && proof.waiting(ctx.now).is_none(),
            "merge changed"
        );
        reference(&current, &retire.recovery_ref)?;
        progress::step(Doing::Again);
        let files = read_files(&current, t.owner, &retire.generated, &rule, Reading::Full)?;
        ensure!(
            current.refresh()? == current && files.digest == retire.digest,
            "checkout changed"
        );
        Ok((proof, files.extras))
    };
    let (proof, extras) = j.apart(look)??;
    progress::step(Doing::Unused);
    let ended = j.data.session_end(t);
    check_unused(j, ctx.processes, &r, &current, ended, ctx.now)?;
    // Anyone can move a branch on this computer at any moment, up to the last
    // look before Git removes the worktree. Work that left the branch and came
    // back waits again. A merged PR stays merged.
    let merged = || -> Result<()> {
        if proof.tip.is_some() {
            let again = merge_proof(&current, &rule, ctx.provider, ctx.now, known)?;
            ensure!(
                again.evidence == retire.evidence && again.waiting(ctx.now).is_none(),
                "merge changed"
            );
        }
        Ok(())
    };
    merged()?;
    ensure!(
        j.data.receipts[i].phase == Phase::Staged && disk::vacant(&t.path),
        "original path reused"
    );
    j.apart(|_| {
        let mut installs = retire.generated.keys();
        installs.try_for_each(|rel| artifact::still_confirmed(&staged.join(rel)))
    })??;
    // The main checkout has some of these files too, but may not have them for
    // long. Nothing else has the other ignored ones.
    let caches = copies::caches(&current, &extras.ignored);
    let rebuilt = |rel: &Path| retire.generated.contains_key(rel) || caches.contains(rel);
    progress::step(Doing::Copy);
    let dir = j.dir.clone();
    let way = &mut || j.make_way();
    let copied = copies::save(&dir, &r.id, &current, &rebuilt, ctx.now, way)?;
    copies::complete(copied.saved.as_ref(), &extras.ignored, &caches)?;
    // The copy also has the packages that Botmop wasn't sure of, where it could
    // tell which ones those are.
    let left = |rel: &PathBuf| copied.unsure.contains(rel);
    j.data.receipts[i].unsure.retain(left);
    // Scheduled removal covers only the generated folders in the rule.
    let before = disk::settled(&j.dir)?;
    progress::step(Doing::Delete);
    if let Some(retire) = &mut j.data.receipts[i].retirement {
        retire.caches = !caches.is_empty();
    }
    j.mark(i, Phase::Removing, ctx.now)?;
    for (rel, digest) in &retire.generated {
        let folder = staged.join(rel);
        let frozen = j.apart(|_| disk::manifest(&folder))??;
        ensure!(frozen.matches(digest), "generated_files_changed");
        // Copying and deleting the rest took a while, and only the download can
        // bring Electron's program back.
        j.apart(|_| artifact::still_confirmed(&folder))??;
        check_unused(j, ctx.processes, &r, &current, ended, ctx.now)?;
        merged()?;
        disk::discard(&folder, &frozen, &mut || j.make_way())?;
    }
    let Extras { carried, ignored } = extras;
    if !carried.entries.is_empty() || !ignored.entries.is_empty() {
        check_unused(j, ctx.processes, &r, &current, ended, ctx.now)?;
        merged()?;
        // Deleting the folders above took a while. The main checkout must
        // still have each of the carried ones, because it keeps the only
        // other one.
        ensure!(
            carried.entries.is_empty() || carried::find(&current)?.digest == carried.digest,
            "copy_changed"
        );
        // The copy has all of these too, and the last look comes after they
        // went. A file that changed since it was read stops the deletion.
        copies::unchanged(&j.dir, &r.id, &staged)
            .with_context(|| format!("Recover with botmop restore {}", r.id))?;
        // An ignored folder can hold a carried file, so the folder goes last.
        for extra in [&carried, &ignored] {
            if !extra.entries.is_empty() {
                disk::discard(&staged, extra, &mut || j.make_way())?;
            }
        }
    }
    let checks = Final {
        host: ctx.processes,
        merged: &merged,
    };
    finish_checkout(j, i, &current, &checks, (before, ended), ctx.now)
}
/// What the last look before Git removes a worktree checks again.
struct Final<'a> {
    host: &'a dyn Host,
    merged: &'a dyn Fn() -> Result<()>,
}

/// It gets the free space and the end of the last session from just before
/// the files began to go.
fn finish_checkout(
    j: &mut Journal,
    i: usize,
    current: &Tree,
    checks: &Final<'_>,
    (before, ended): (u64, Option<u64>),
    now: u64,
) -> Result<()> {
    let r = j.data.receipts[i].clone();
    let t = &r.tree;
    let staged = j.stage(&r.id);
    let retire = r.retirement.clone().context("missing evidence")?;
    ensure!(
        current.refresh()? == *current && disk::vacant(&t.path),
        "checkout changed"
    );
    check_unused(j, checks.host, &r, current, ended, now)?;
    let remove = [
        "worktree",
        "remove",
        "--",
        staged.to_str().context("invalid worktree path")?,
    ];
    copies::unchanged(&j.dir, &r.id, &staged)
        .with_context(|| format!("Recover with botmop restore {}", r.id))?;
    // Comparing the files takes a while, and a chat can start meanwhile.
    // Another full look would take long enough for a file to change unseen, so
    // this reads only the agents' records.
    let no_chat_now = || -> Result<()> {
        let chats = checks.host.chats();
        ensure!(!chats.open_moved(&t.path, &current.path), "chat_open");
        if r.auto() {
            auto::known(&chats, t, &current.path, now)?;
        }
        no_chat_since(&chats, &t.path, &current.path, r.created)
    };
    match retire.evidence {
        // A person chose this one. A rule has shown the merge again already.
        Evidence::Integrated { base, tip, days } if retire.grant.is_none() => {
            check_quiet(j, t, days, now)?;
            ensure!(
                disk::checkout_stamp(&current.path)? == retire.digest
                    && current.base(&git::tips(&t.repo)?) == Some((base, tip)),
                "Staged worktree or base changed. Recover with botmop restore {}",
                r.id
            );
            no_chat_now()?;
            (checks.merged)()?;
            git::with_ignores(&t.repo, &staged, &remove)?;
        }
        _ => {
            current.pristine(&BTreeMap::new())?;
            no_chat_now()?;
            // A branch can move at any moment, so this is the last look.
            (checks.merged)()?;
            git::run(&t.repo, &remove)?;
        }
    }
    ensure!(disk::vacant(&staged), "removal incomplete");
    reference(t, &retire.recovery_ref)
        .and_then(|_| commit_delta(j, i, before, now))
        .with_context(|| {
            format!(
                "Removed worktree, but could not finalize receipt {}. Check botmop history",
                r.id
            )
        })
}
fn observe(
    watches: &mut BTreeMap<String, Watch>,
    key: String,
    proof: &str,
    now: u64,
    wait: u64,
) -> bool {
    watches
        .entry(key)
        .or_insert_with(|| Watch::new(proof.into(), now))
        .observe(proof, now, wait)
}
fn watch_key(rule: &Rule, t: &Tree) -> String {
    format!("{}-{}", rule.id, t.id())
}
/// A Swift build folder can hold repositories, and goes with its worktree only
/// when it passes. Otherwise this says what is wrong with the folder. Any
/// other repository keeps the worktree.
fn removable(row: &inventory::Row) -> Result<()> {
    let mut outputs = row.outputs.iter();
    let failed = outputs.find(|o| o.kind == Kind::Swift && o.reason != "ready");
    match failed.filter(|_| row.stamp.is_none()) {
        Some(output) => bail!("{}", output.reason),
        None => ensure!(!row.reasons.iter().any(|r| r == git::NESTED), git::NESTED),
    }
    Ok(())
}
/// The build and package folders here that passed their check. An install with
/// someone's own file in a package keeps the worktree, and this says so.
fn verified(row: inventory::Row) -> Result<BTreeMap<PathBuf, String>> {
    use artifact::{
        CHANGED,
        electron::MISSING,
        pnpm::{UNCONFIRMED, UNSAVED},
    };
    for reason in [CHANGED, MISSING, UNSAVED, UNCONFIRMED] {
        ensure!(!row.outputs.iter().any(|o| o.reason == reason), reason);
    }
    let ready = row.outputs.into_iter().filter(|o| o.reason == "ready");
    let targets = ready.filter_map(|o| o.target);
    Ok(targets.map(|t| (t.rel, t.digest)).collect())
}
/// The line for a worktree that is in its undo hour from now on.
fn staged(r: &Receipt) -> String {
    let (id, path) = (&r.id, r.tree.path.display());
    let unsure = unconfirmed(&r.unsure).map_or(String::new(), |text| format!(" · {text}"));
    format!("{id}  Staged {path}{unsure} · undo with botmop restore {id}")
}
fn run_rule(
    j: &mut Journal,
    rule: &Rule,
    t: &Tree,
    ctx: &Contexts<'_>,
    log: &mut Vec<String>,
) -> Result<()> {
    if !rule.covers(t) {
        return Ok(());
    }
    let key = watch_key(rule, t);
    let now = ctx.now;
    let opts = Options {
        at: now,
        days: 0,
        ..Default::default()
    };
    let mut keys = BTreeSet::new();
    if let Some(code) = j.data.held(t) {
        bail!("{code}")
    }
    let recorded = j.data.release_time(t).is_some_and(|s| s >= rule.created);
    let finished = WithoutApps(ctx.processes);
    let (host, activity): (&dyn Host, _) = if recorded {
        (&finished, ctx.initial.clone().without_apps())
    } else {
        (ctx.processes, ctx.initial.clone())
    };
    match activity.reason(&t.path, t.owner) {
        // Neither one shows that this worktree changed, so keep the time
        // already counted and look again later.
        Some(code @ ("app_open" | "activity_unavailable")) => {
            log.push(format!("{}  Waiting · {}", t.id(), policy::describe(code)));
            return Ok(());
        }
        Some(code) => bail!("{code}"),
        None => {}
    }
    match &rule.action {
        Action::Outputs {
            paths,
            downloads,
            method,
            days,
        } => {
            ensure!((3..=3650).contains(days), "invalid observation period");
            let wait = (*days * DAY).max(OUTPUT_WAIT);
            ensure!(t.owner == Owner::Git || recorded, "no recorded session end");
            let opts = Options {
                paths: paths.clone(),
                downloads: *downloads,
                ..opts
            };
            let row = j.apart(|state| inventory::inspect(t, &opts, state, &activity))??;
            if let Some(code) = row.reasons.first() {
                bail!("{code}")
            }
            let mut ready = vec![];
            for item in row.outputs {
                if let Some(target) = item.target {
                    let path_key = format!(
                        "{key}-{}",
                        crate::id(item.path.as_os_str().as_encoded_bytes())
                    );
                    let noted = target.numbered();
                    let noted = serde_json::to_vec(&(noted.approved(), row.usage.latest))?;
                    let fingerprint = crate::id(&noted);
                    keys.insert(path_key.clone());
                    if observe(&mut j.data.watches, path_key, &fingerprint, now, wait)
                        && row.usage.latest <= now.saturating_sub(wait)
                    {
                        ready.push(target);
                    }
                }
            }
            if !ready.is_empty() {
                j.settle()?;
                log.extend(clean(j, &ready, *method, *days, host, now)?);
            }
        }
        Action::Merged {
            prefix,
            base,
            generated: allowed,
            agents,
            ..
        } => {
            ensure!(!rule.incomplete(), "incomplete_rule");
            let branch = t.branch.as_deref();
            ensure!(agents.is_none() || branch.is_some(), "no_branch");
            if !takes(agents.as_ref(), prefix, branch.unwrap_or_default()) {
                return Ok(());
            }
            ensure!(branch != Some(base), "target_branch");
            let wait = match agents {
                None => {
                    ensure!(t.owner == Owner::Git, "owner_or_branch");
                    MERGE_WAIT
                }
                Some(Agents { days, .. }) => {
                    ensure!((3..=3650).contains(days), "invalid observation period");
                    // A label can be missing, such as without CODEX_HOME.
                    ensure!(
                        matches!(t.owner, Owner::Codex | Owner::Claude),
                        "other_owner"
                    );
                    ensure!(recorded, "no recorded session end");
                    days * DAY
                }
            };
            let mut generated = BTreeMap::new();
            let mut bytes = None;
            let mut size = Size::default();
            let mut latest = 0;
            if *allowed {
                let opts = Options {
                    downloads: true,
                    carried: agents.is_some(),
                    ..opts
                };
                let row = j.apart(|state| inventory::inspect(t, &opts, state, &activity))??;
                removable(&row)?;
                if agents.is_some() {
                    if let Some(code) = row.reasons.first() {
                        bail!("{code}")
                    }
                    latest = row.usage.latest;
                }
                bytes = Some(row.usage.estimate());
                size = Size::from(&row.usage);
                generated = verified(row)?;
            }
            let look = |_: &State| -> Result<(String, Proof)> {
                let digest = read_files(t, t.owner, &generated, rule, Reading::Full)?.digest;
                Ok((digest, merge_proof(t, rule, ctx.provider, now, None)?))
            };
            let (digest, proof) = j.apart(look)??;
            let noted = (t.numbered(), &proof.evidence, &digest, &generated);
            let mut seen = serde_json::to_vec(&noted)?;
            if let Some(at) = activity.chats.used(&t.path) {
                seen.extend(at.to_le_bytes());
            }
            if agents.is_some() {
                // Also notice a change that leaves every file as it was.
                seen.extend(latest.to_le_bytes());
            }
            keys.insert(key.clone());
            let due = observe(
                &mut j.data.watches,
                key.clone(),
                &crate::id(&seen),
                now,
                wait,
            );
            if let Some(Agents { days, .. }) = agents
                && !(due && latest <= now.saturating_sub(wait))
            {
                let since = j.data.watches[&key].first.max(latest);
                let quiet = now.saturating_sub(since) / DAY;
                let progress = if quiet < *days {
                    format!("Quiet for {quiet} of {days} days")
                } else {
                    "Quiet long enough. The next check decides".into()
                };
                log.push(format!("{}  Waiting · {progress}", t.id()));
            } else if due && let Some(days) = proof.waiting(now) {
                let (id, all) = (t.id(), LOCAL_WAIT / DAY);
                log.push(format!(
                    "{id}  Waiting · In {base} for {days} of {all} days"
                ));
            } else if due {
                let ready = Ready {
                    proof,
                    seen: digest,
                    generated,
                    bytes,
                    size,
                    latest,
                };
                j.settle()?;
                let i = stage_checkout(j, t, rule, ready, ctx)?;
                log.push(staged(&j.data.receipts[i]));
            }
        }
    }
    j.data
        .watches
        .retain(|k, _| !k.starts_with(&key) || keys.contains(k));
    Ok(())
}
/// Delete the references that Botmop keeps in each project to bring removed
/// worktrees back, and return what stays. One that alone holds a commit gets a
/// name that a new history can't use again. Fails when Git refuses, so that
/// the history stays for another try.
pub fn forget(state: &State) -> Result<Vec<String>> {
    let mut log = vec![];
    for r in state.receipts.iter().filter(|r| r.phase == Phase::Removed) {
        let (t, Some(retire)) = (&r.tree, &r.retirement) else {
            continue;
        };
        let (repo, name) = (t.repo.display(), &retire.recovery_ref);
        match disk::identity(&t.repo.join(".git")) {
            Ok(id) if id == t.repo_id => {}
            // It was deleted, replaced or is on a disk that isn't there.
            _ => {
                log.push(format!("{repo} isn't there now, so {name} may stay in it"));
                continue;
            }
        }
        let format = "--format=%(objectname)";
        let at = git::run(&t.repo, &["for-each-ref", format, name])?;
        if at.is_empty() {
            continue;
        }
        if at.trim() != t.head {
            log.push(format!("Left {name} in {repo}, because it changed"));
        } else if held(t)? {
            git::run(&t.repo, &["update-ref", "-d", name, &t.head])?;
        } else {
            let kept = format!("refs/botmop/kept/{}", t.head);
            git::run(&t.repo, &["update-ref", &kept, &t.head])?;
            git::run(&t.repo, &["update-ref", "-d", name, &t.head])?;
            log.push(format!(
                "Kept a commit in {repo} that no branch has, as {kept}"
            ));
        }
    }
    Ok(log)
}
/// Whether a local branch has the commit of a removed worktree.
fn held(t: &Tree) -> Result<bool> {
    let ask = ["for-each-ref", "--contains", &t.head, "--format=%(refname)"];
    let heads = git::run(&t.repo, &[&ask[..], &["refs/heads/"]].concat())?;
    Ok(!heads.is_empty())
}
fn expire_reference(r: &Receipt, now: u64) -> Result<()> {
    if now.saturating_sub(r.changed) < 30 * DAY {
        return Ok(());
    }
    drop_reference(r)
}
fn drop_reference(r: &Receipt) -> Result<()> {
    if r.phase != Phase::Removed {
        return Ok(());
    }
    let Some(retire) = &r.retirement else {
        return Ok(());
    };
    let t = &r.tree;
    ensure!(
        disk::identity(&t.repo.join(".git"))? == t.repo_id,
        "repository replaced"
    );
    let name = &retire.recovery_ref;
    ensure!(
        name == &format!("refs/botmop/recovery/{}", r.id),
        "unexpected recovery ref"
    );
    if git::run(&t.repo, &["for-each-ref", "--format=%(refname)", name])?.is_empty() {
        return Ok(());
    }
    reference(t, name)?;
    ensure!(
        held(t)?,
        "recovery reference kept, no local branch contains the commit"
    );
    git::run(&t.repo, &["update-ref", "-d", name, &t.head])?;
    Ok(())
}
/// What a scheduled check did, and what automatic cleanup left for now.
#[derive(Debug, Default)]
pub struct Run {
    pub log: Vec<String>,
    pub waiting: Vec<Waiting>,
    /// What keeps the setting from checking everything it covers.
    pub problems: Vec<String>,
    /// A person or the system asked it to stop, so some had no turn.
    pub stopped: bool,
}
/// Why a check ended early.
pub const CUT_SHORT: &str =
    "Stopped before everything had its turn. The next run goes on with the rest";
impl Run {
    fn problem(&mut self, code: &str) {
        let text = policy::describe(code).to_string();
        if !self.problems.contains(&text) {
            self.problems.push(text);
        }
    }
}
pub fn run(
    j: &mut Journal,
    p: &dyn Host,
    provider: &dyn Provider,
    now: u64,
) -> Result<Vec<String>> {
    Ok(check(j, p, provider, now)?.log)
}
pub fn check(j: &mut Journal, p: &dyn Host, provider: &dyn Provider, now: u64) -> Result<Run> {
    let mut run = Run::default();
    j.settle()?;
    if j.off_asked() {
        run.log.extend(turn_off(j, now)?);
    }
    if j.data.paused {
        run.log.push("Cleanup is paused.".into());
        return Ok(run);
    }
    let initial = j.apart(|_| p.snapshot())?;
    if !j.data.rules.is_empty() || !j.data.queue.is_empty() {
        // Automatic cleanup says so itself, because it waits then.
        run.log.extend(initial.chats.note());
    }
    let ctx = Contexts {
        initial,
        processes: p,
        provider,
        now,
        looked: None,
    };
    // A merged rule takes an agent's worktree only after every session in it
    // has ended, so an app that is only open doesn't hold it.
    let past_apps = Contexts {
        initial: ctx.initial.clone().without_apps(),
        processes: &WithoutApps(p),
        provider,
        now,
        looked: None,
    };
    if j.data.last_run.is_some_and(|last| now < last) {
        j.data.freeze(None);
        if j.data.auto.is_some() {
            // The next check puts back what this holds, and goes on from here.
            j.data.last_run = Some(now);
        }
        j.save()?;
        bail!("clock moved backwards, review held receipts")
    }
    match copies::limit(&j.dir).and_then(|days| Ok((days, copies::ids(&j.dir)?))) {
        Ok((days, ids)) => {
            for id in ids {
                j.make_way()?;
                let said = copies::expire_one(&j.dir, &id, days, &j.data.receipts, now);
                run.log.extend(said);
            }
        }
        Err(e) => run
            .log
            .push(format!("Cannot check the copies of local files. {e}")),
    }
    auto::follow(j, provider)?;
    let steady = auto::steady(&j.data, now);
    for i in 0..j.data.receipts.len() {
        j.make_way()?;
        let r = &j.data.receipts[i];
        if r.known().is_err() {
            continue;
        }
        // Restoring a copy needs the commit too.
        if disk::vacant(&copies::folder(&j.dir, &r.id))
            && let Err(e) = expire_reference(r, now)
        {
            run.log.push(format!("{}  {e}", r.id));
        }
        if r.auto() && j.off_asked() {
            continue;
        }
        if r.wanted && r.pending() {
            // Whoever wanted it back was stopped before it was. One that can't
            // come back now waits for botmop restore.
            run.log.push(finish_undo(j, i, now));
            j.usable()?;
            j.data.receipts[i].wanted = false;
            j.save()?;
            continue;
        }
        if r.auto() && r.pending() && r.phase != Phase::Staged {
            // Someone held it, or an earlier check stopped partway.
            run.log.push(auto::undo(j, i, None, now));
            continue;
        }
        if partway(&j.dir, r) {
            run.log.push(give_back(j, i, None, now)?);
            continue;
        }
        if auto::unfinished(j, r, now) {
            // The setting leaves it alone in this check.
            j.mark(i, Phase::Restored, now)?;
            run.log.push(auto::undo(j, i, None, now));
            continue;
        }
        if r.phase == Phase::Staged && now >= r.due(now, &p.awake(now)) {
            if progress::asked() {
                continue;
            }
            let id = r.id.clone();
            if r.auto() && !steady {
                // Its undo hour may have passed while the computer slept.
                let why = policy::describe("next_check");
                run.log.push(format!("{id}  Waiting · {why}"));
                continue;
            }
            // As before staging, not seeing what runs makes an agent's
            // worktree wait. It stays restorable meanwhile.
            let waiting = past_apps.initial.reason(&j.stage(&id), r.tree.owner);
            if r.tree.owner != Owner::Git
                && !r.auto()
                && let Some(code @ ("app_open" | "activity_unavailable")) = waiting
            {
                let why = policy::describe(code);
                run.log.push(format!("{id}  Waiting · {why}"));
                continue;
            }
            let r = &j.data.receipts[i];
            let turn = progress::turn(&r.tree, None);
            turn.weighs(r.bytes.unwrap_or(0));
            progress::moving();
            if let Err(e) = purge(j, i, &past_apps) {
                if e.to_string() == BROUGHT_BACK {
                    run.log.push(finish_undo(j, i, now));
                } else if j.usable().is_err() {
                    // It stays as it is, and the next run goes on with it.
                    turn.end(landed(&j.dir, &j.data.receipts[i], &e));
                    return Err(e);
                } else if j.data.receipts[i].auto() {
                    auto::failed(j, i, &e, now, &mut run)?;
                } else if partway(&j.dir, &j.data.receipts[i]) {
                    run.log.push(give_back(j, i, Some(&e), now)?);
                } else {
                    if j.data.receipts[i].phase == Phase::Staged {
                        j.mark(i, Phase::Held, now)?
                    }
                    let why = with_restore(&id, policy::reason(&e));
                    run.log.push(format!("{id}  Held · {why}"));
                }
                turn.end(landed(&j.dir, &j.data.receipts[i], &e));
            } else {
                turn.end(Fate::Removed);
                run.log
                    .push(format!("{id}  Removed checkout · branch kept"))
            }
        }
    }
    queued(j, p, now, &mut run)?;
    auto::run(j, &past_apps, &mut run)?;
    let log = &mut run.log;
    for rule in j.data.rules.clone() {
        let ctx = match rule.action {
            Action::Merged { .. } => &past_apps,
            Action::Outputs { .. } => &ctx,
        };
        let trees = match rule.valid().and_then(|_| git::list(&rule.repo)) {
            Ok(t) => t,
            Err(e) => {
                j.data.watches.retain(|k, _| !k.starts_with(&rule.id));
                log.push(format!("{}  {e}", rule.id));
                continue;
            }
        };
        let mut live = vec![];
        if progress::asked() {
            break;
        }
        for item in trees {
            j.settle()?;
            j.make_way()?;
            let t = match item {
                Ok(t) => t,
                Err(e) => {
                    log.push(e.to_string());
                    continue;
                }
            };
            if !rule.covers(&t) || t.path.starts_with(&j.dir) {
                continue;
            }
            let key = watch_key(&rule, &t);
            live.push(key.clone());
            if progress::asked() {
                continue;
            }
            let before = j.data.receipts.len();
            // It isn't on the list, but once it moves, stopping has to wait.
            let _work = progress::share().unlisted();
            if let Err(e) = run_rule(j, &rule, &t, ctx, log) {
                j.usable()?;
                if e.to_string() == BROUGHT_BACK {
                    log.push(finish_undo(j, before, now));
                    continue;
                }
                if progress::asked() && j.data.receipts.len() == before {
                    // Stopping may be all that is behind this, so the time it
                    // was quiet still counts.
                    continue;
                }
                j.data.watches.retain(|k, _| !k.starts_with(&key));
                log.push(format!("{}  Skipped · {}", t.id(), policy::reason(&e)));
            }
        }
        j.data
            .watches
            .retain(|k, _| !k.starts_with(&rule.id) || live.iter().any(|a| k.starts_with(a)));
    }
    // The next check can't go on from one that didn't see everything.
    run.stopped = progress::asked();
    if !run.stopped {
        j.data.last_run = Some(now);
    }
    auto::end(j, now, &mut run)?;
    Ok(run)
}

/// Whether a rule had begun to delete a worktree and stopped. Only builds,
/// packages and files with a copy can be gone, so it can go back. It can also
/// be back in its place already, if Botmop stopped before it noted that.
fn partway(dir: &Path, r: &Receipt) -> bool {
    let grant = r.retirement.as_ref().and_then(|r| r.grant.as_ref());
    let back = || r.tree.refresh().is_ok_and(|t| t.same(&r.tree));
    let there = || !disk::vacant(&dir.join(&r.id)) || back();
    r.phase == Phase::Removing && grant.is_some() && there()
}
/// Whether Botmop puts this back by itself. Nobody asked for that, so nobody
/// chose to keep the worktree from then on.
fn unasked(r: &Receipt) -> bool {
    let grant = r.retirement.as_ref().and_then(|r| r.grant.as_ref());
    r.pending() && !r.wanted && grant.is_some()
}
/// From when the time limit of its copy counts. While Botmop puts a worktree
/// back by itself, nobody has decided about the local files.
fn counts_from(r: &Receipt, now: u64) -> u64 {
    match unasked(r) {
        true => copies::UNDECIDED,
        false => now,
    }
}
/// Put such a worktree back and say so. Its rule counts the quiet days from the
/// start again. The cleanup stays open until its local files are all back.
fn give_back(j: &mut Journal, i: usize, why: Option<&anyhow::Error>, now: u64) -> Result<String> {
    let said = auto::undo(j, i, why, now);
    j.usable()?;
    if !j.data.receipts[i].pending() {
        let tree = j.data.receipts[i].tree.id();
        j.data.watches.retain(|key, _| !key.contains(&tree));
        j.save()?;
    }
    Ok(said)
}
/// Say what brings back a worktree that stays aside, unless the text does.
fn with_restore(id: &str, why: String) -> String {
    let command = format!("botmop restore {id}");
    if why.contains(&command) {
        why
    } else {
        format!("{why} · Put it back with {command}")
    }
}

/// Whether an unfinished cleanup left a folder that can be deleted. A whole
/// worktree may hold someone's work, so only Git should remove it.
pub fn leftover(dir: &Path, r: &Receipt) -> Result<bool> {
    let id = &r.id;
    ensure!(r.pending(), "{id} is already finished");
    if disk::vacant(&dir.join(id)) {
        return Ok(false);
    }
    ensure!(
        r.output.is_some(),
        "{id} is a whole worktree. Run botmop restore {id}, then remove it with git worktree remove"
    );
    Ok(true)
}
/// Whether discarding this still does what the person saw when they agreed. A
/// cleanup may have gone on while they decided. `left` is what `leftover` said.
pub fn agreed(dir: &Path, shown: &Receipt, left: bool, now: &Receipt) -> Result<bool> {
    let seen = |r: &Receipt| (r.phase.clone(), r.wanted, r.created);
    let same = seen(now) == seen(shown) && now.tree == shown.tree && now.output == shown.output;
    Ok(same && leftover(dir, now)? == left)
}
/// Nothing was moved, so the copy of the local files can go while the worktree
/// still has them all. If someone deleted or changed one since, the copy stays,
/// and restore can put back what is missing.
fn unneeded_copy(dir: &Path, r: &Receipt, now: u64) {
    let Ok(Some(saved)) = copies::of(dir, r) else {
        return;
    };
    // One that can't go now goes when it's too old.
    if saved.all_in(&r.tree.path) {
        copies::remove(dir, &r.id).ok();
    } else {
        copies::hand_to(dir, &r.id, &r.tree, &r.tree, now).ok();
    }
}
/// Finish a cleanup that stopped partway. The person agreed to lose what is
/// left, so it doesn't have to match what they approved at first.
pub fn discard(j: &mut Journal, id: &str, p: &dyn Host, now: u64) -> Result<()> {
    let i = position(j, id)?;
    // This is the person's latest word, also after an undo that was stopped.
    let asked = std::mem::take(&mut j.data.receipts[i].wanted);
    let r = &j.data.receipts[i];
    if !leftover(&j.dir, r)? {
        if r.phase == Phase::Intent && r.in_place() {
            unneeded_copy(&j.dir, r, now);
        } else if let Ok(Some(_)) = copies::of(&j.dir, r) {
            // Until now, the copy had no time limit. It gets the full time, and
            // a worktree that is back can still get the files.
            match r.in_place() {
                true => copies::hand_to(&j.dir, id, &r.tree, &r.tree, now)?,
                false => copies::renew(&j.dir, id, now)?,
            }
        }
        // Another worktree in that place isn't the one that this was about.
        let there = r.in_place() || (r.output.is_some() && r.untouched(&j.dir));
        j.data.receipts[i].closed = there;
        return match there {
            true => returned(j, i, now),
            false => j.mark(i, Phase::Removed, now),
        };
    }
    if asked {
        j.save()?;
    }
    let r = &j.data.receipts[i];
    let turn = progress::turn(&r.tree, r.output.as_ref().map(|t| t.rel.as_path()));
    turn.weighs(r.output.as_ref().map_or(0, |t| t.bytes));
    // A person just confirmed this one, so it goes in one piece.
    progress::moving();
    let result = j.on(Some(i), |j| discard_left(j, i, p, now));
    if matches!(&result, Err(e) if e.to_string() == BROUGHT_BACK) {
        // Whoever brought it back may have been stopped before it was.
        if j.data.receipts[i].pending()
            && let Err(e) = put_in_place(j, i, now)
        {
            turn.end(Fate::stays(&e));
            return Err(e);
        }
        turn.end(Fate::Back);
        bail!("{id} came back, because someone ran botmop restore {id} meanwhile")
    }
    turn.end(result.as_ref().map_or_else(Fate::stays, |()| Fate::Removed));
    result
}
fn discard_left(j: &mut Journal, i: usize, p: &dyn Host, now: u64) -> Result<()> {
    let r = &j.data.receipts[i];
    let id = &r.id;
    let staged = j.stage(id);
    let target = r.output.as_ref().context("missing folder record")?;
    ensure!(
        disk::identity(&staged)? == target.root_id,
        "folder was replaced"
    );
    if let Some(code) = p.snapshot().reason(&staged, Owner::Git) {
        bail!("{}", policy::describe(code))
    }
    let refused = || {
        format!(
            "{} holds something Botmop won't delete. Remove the folder yourself, then run botmop discard {id} again",
            staged.display()
        )
    };
    progress::step(Doing::Compare);
    let rest = disk::manifest(&staged).with_context(refused)?;
    // Only a pnpm install holds links that leave it, and files that its store
    // has too. Its check said where each one went when the folder was chosen.
    let inside = |e: &disk::Entry| {
        let to = e.link.as_ref();
        to.is_none_or(|to| disk::resolve(&e.relative, to).is_some())
    };
    if target.kind != Kind::Npm && !(rest.whole() && rest.entries.iter().all(inside)) {
        bail!(refused())
    }
    let before = disk::settled(&j.dir)?;
    j.mark(i, Phase::Removing, now)?;
    progress::step(Doing::Delete);
    progress::expect(rest.length);
    disk::discard(&staged, &rest, &mut || j.make_way())?;
    commit_delta(j, i, before, now)
}
/// Find what a person asks to bring back or to finish.
fn position(j: &Journal, id: &str) -> Result<usize> {
    let mut receipts = j.data.receipts.iter();
    let i = receipts.position(|r| r.id == id);
    let i = i.context("receipt not found")?;
    j.data.receipts[i].known()?;
    Ok(i)
}
/// What came back, and what couldn't.
#[derive(Debug, Default, PartialEq)]
pub struct Back {
    /// How many local files came from the copy.
    pub files: usize,
    /// The ones in an install, by their packages. The next install can undo what
    /// someone changed there.
    pub packages: Vec<PathBuf>,
    /// It was back already.
    pub before: bool,
    /// The branch that it's on, when it had to be made again from its commit.
    pub branch: Option<String>,
    /// It had to be made again, so what no copy has is gone.
    pub remade: bool,
    /// The build and package folders that had begun to go.
    pub lost: Vec<PathBuf>,
    /// Other caches may have begun to go too.
    pub caches: bool,
    /// The installs that went, or had begun to, that can have held someone's
    /// own file in a package.
    pub unsure: Vec<PathBuf>,
}
/// Put something back where it was, because a person asks for it. Botmop keeps
/// it from then on. A whole worktree gets the local files that Botmop copied
/// before it removed them.
pub fn restore(j: &mut Journal, id: &str, now: u64) -> Result<Back> {
    let i = position(j, id)?;
    let r = j.data.receipts[i].clone();
    // Note that before anything moves. If this stops halfway, a run finishes it.
    if r.pending() {
        j.data.receipts[i].wanted = true;
        if r.output.is_none() {
            j.data.pins.insert(r.tree.id());
        }
        j.save()?;
    }
    if r.closed {
        j.data.receipts[i].closed = false;
        j.save()?;
    }
    let came = put_in_place(j, i, now);
    if came.is_err() && j.data.receipts[i].pending() {
        // The person hears why, so nothing tries it again by itself.
        j.data.receipts[i].wanted = false;
        j.save()?;
    }
    let (files, packages) = match came? {
        Came::Now(files, packages) => (files, packages),
        // A check may have put it back just now, without a pin.
        Came::Before(there) => {
            if j.data.pins.insert(there.id()) {
                j.save()?;
            }
            return Ok(Back {
                before: true,
                ..Back::default()
            });
        }
    };
    let mut back = Back {
        files,
        packages,
        ..Back::default()
    };
    if r.phase == Phase::Removed {
        let made = git::lookup(&r.tree.repo, &r.tree.path)?;
        back.branch = made.branch.filter(|name| *name == recovered(id));
    }
    if back.branch.is_none() {
        (back.lost, back.caches) = lost(&r);
    }
    let r = &j.data.receipts[i];
    back.remade = r.remade.is_some();
    back.unsure.clone_from(&r.unsure);
    Ok(back)
}
/// The build and package folders that a cleanup had begun to delete, once what
/// it was on is back, and whether other caches may have begun to go too. `r` is
/// the receipt from before that.
fn lost(r: &Receipt) -> (Vec<PathBuf>, bool) {
    if !matches!(r.phase, Phase::Removing | Phase::Removed) {
        return (vec![], false);
    }
    let folders = match (&r.output, &r.retirement) {
        (Some(target), _) => vec![(&target.rel, &target.digest)],
        (None, Some(retire)) => retire.generated.iter().collect(),
        (None, None) => vec![],
    };
    let whole = |rel: &Path, digest: &str| {
        disk::outline(&r.tree.path.join(rel)).is_ok_and(|found| found.matches(digest))
    };
    let lost = folders.into_iter().filter(|(rel, was)| !whole(rel, was));
    let lost: Vec<_> = lost.map(|(rel, _)| rel.clone()).collect();
    // The caches go only after all of these folders.
    let retire = r.retirement.as_ref();
    let caches = retire.is_some_and(|r| r.caches && lost.len() == r.generated.len());
    (lost, caches)
}
/// Name the build and package folders that a cleanup had begun to delete, if
/// there are any.
pub fn begun(lost: &[PathBuf], caches: bool) -> Option<String> {
    let mut lost: Vec<_> = lost.iter().map(|p| p.display().to_string()).collect();
    if lost.len() > 3 {
        let more = lost.len() - 2;
        lost.truncate(2);
        lost.push(format!("{more} more folders"));
    }
    if caches {
        lost.push("its caches".into());
    }
    (!lost.is_empty()).then(|| policy::list(&lost))
}
/// Say which installs can hold a file that npm or pnpm didn't put there, if
/// there are any. Such a file may be someone's own.
pub fn unconfirmed(installs: &[PathBuf]) -> Option<String> {
    let all = begun(installs, false)?;
    Some(format!("Botmop couldn't confirm every file in {all}"))
}
/// The same once they went, or had begun to. When what no copy has is `gone`, it
/// doesn't come back. In a worktree that went back as it was, nobody knows
/// whether the removal had come to such a file.
pub fn missing(installs: &[PathBuf], gone: bool) -> Option<String> {
    let text = unconfirmed(installs)?;
    let end = match gone {
        true => "don't come back unless Botmop copied them",
        false => "may be gone",
    };
    Some(format!("{text}, so files you added or changed there {end}"))
}
/// Say which packages came back that the next install can put back as they were.
pub fn undone(packages: &[PathBuf]) -> Option<String> {
    let all = begun(packages, false)?;
    Some(format!(
        "Save any changes in {all} first, because an install can undo them"
    ))
}
/// The branch of a worktree that Botmop makes again.
fn recovered(id: &str) -> String {
    format!("botmop/recover-{id}")
}
/// Go on after someone brought back the worktree that a run was on. Usually it's
/// back by now. If whoever did that was stopped halfway, this puts it back.
fn finish_undo(j: &mut Journal, i: usize, now: u64) -> String {
    let r = &j.data.receipts[i];
    let (id, path) = (r.id.clone(), r.source().display().to_string());
    if r.phase == Phase::Restored && !copies::unfinished(&j.dir, r) {
        return format!("{id}  Brought back {path}");
    }
    let packages = match put_in_place(j, i, now) {
        Ok(came) => came.packages(),
        Err(e) => return format!("{id}  Held · {e:#}"),
    };
    let told = told(&packages, &j.data.receipts[i]);
    format!("{id}  Brought back {path}{told}")
}
/// What a line in the log says about the packages that came back, and about the
/// installs that may have held more.
fn told(packages: &[PathBuf], r: &Receipt) -> String {
    let missing = missing(&r.unsure, r.remade.is_some());
    let told = [undone(packages), missing].into_iter().flatten();
    told.map(|text| format!(" · {text}")).collect()
}
/// How something came to be in its place.
enum Came {
    /// With so many local files from the copy, and the packages that the copy has.
    Now(usize, Vec<PathBuf>),
    /// It was there already, in this worktree.
    Before(Box<Tree>),
}
impl Came {
    /// The packages that came from the copy.
    fn packages(self) -> Vec<PathBuf> {
        match self {
            Self::Now(_, packages) => packages,
            Self::Before(_) => vec![],
        }
    }
}
fn put_in_place(j: &mut Journal, i: usize, now: u64) -> Result<Came> {
    j.usable()?;
    let r = j.data.receipts[i].clone();
    let turn = progress::turn(&r.tree, r.output.as_ref().map(|t| t.rel.as_path()));
    let bytes = r.bytes.or(r.output.as_ref().map(|t| t.bytes));
    turn.weighs(bytes.unwrap_or(0));
    // Whoever asks to stop now still wants this one back.
    progress::moving();
    progress::step(Doing::Back);
    let result = recover(j, i, &r, now);
    turn.end(match &result {
        Ok(_) => Fate::Back,
        Err(e) => Fate::stays(e),
    });
    result
}
/// Note that something is back in its place.
fn returned(j: &mut Journal, i: usize, now: u64) -> Result<()> {
    let r = &mut j.data.receipts[i];
    if !r.unsure.is_empty() {
        // Only an install that went is still worth a note. A removal by hand
        // didn't note what was in them, so one that began to delete may have
        // taken a file from any of them.
        let by_hand = r.retirement.as_ref().is_some_and(|r| r.grant.is_none());
        let any = r.remade.is_some() || by_hand && r.phase == Phase::Removing;
        let gone = lost(r).0;
        r.unsure.retain(|rel| any || gone.contains(rel));
    }
    j.mark(i, Phase::Restored, now)
}
fn recover(j: &mut Journal, i: usize, r: &Receipt, now: u64) -> Result<Came> {
    let id = &r.id;
    // Another worktree's copy can have this number after the journal was
    // deleted and started again.
    let read = || {
        copies::of(&j.dir, r).with_context(|| {
            format!(
                "Cannot read the copy of its local files in {}. Nothing changed",
                copies::folder(&j.dir, id).display()
            )
        })
    };
    // The copy goes once everything is back.
    let copy = if r.output.is_none() { read()? } else { None };
    let packages = copy.as_ref().map_or(vec![], |copy| copy.packages());
    let kept = copy.is_some();
    let from = counts_from(r, now);
    if kept && matches!(r.phase, Phase::Removed | Phase::Removing | Phase::Restored) {
        // A restore that stops partway still leaves the copy its full time. This
        // comes before anything moves, so it holds wherever the worktree goes.
        copies::renew(&j.dir, id, from)?;
    }
    if r.phase == Phase::Restored && kept {
        // The worktree came back before, but not all of its local files.
        return local_files(j, id, &r.tree, from).map(|files| Came::Now(files, packages));
    }
    if r.phase == Phase::Restored {
        return still_back(r).map(|there| Came::Before(there.into()));
    }
    bring_back(j, i, now)?;
    if !kept {
        return Ok(Came::Now(0, vec![]));
    }
    if r.phase == Phase::Intent {
        // People went on using this worktree, so a file can be gone since. The
        // copy names the worktree that gets it, which is the same one.
        copies::hand_to(&j.dir, id, &r.tree, &r.tree, now)?;
    } else if !matches!(r.phase, Phase::Removed | Phase::Removing) {
        // Nothing was deleted, so the worktree has the files themselves. A
        // copy that can't go now goes when it's too old.
        copies::remove(&j.dir, id).ok();
        return Ok(Came::Now(0, vec![]));
    }
    let files = local_files(j, id, &r.tree, from)?;
    if from != now && copies::of(&j.dir, r)?.is_some() {
        // Every file is back, so nobody has anything left to decide. The disk
        // couldn't confirm it, so the copy still gets its usual time.
        copies::renew(&j.dir, id, now)?;
    }
    if j.data.receipts[i].pending() {
        returned(j, i, now)?;
    }
    // A worktree that people went on using has its own packages.
    let ours = r.phase != Phase::Intent || files > 0;
    let packages = packages.into_iter().filter(|_| ours).collect();
    Ok(Came::Now(files, packages))
}
/// Make sure that what came back before is still what is there. Someone may have
/// made another worktree in its place since, or built the folder again.
fn still_back(r: &Receipt) -> Result<Tree> {
    let place = r.source();
    let at = place.display();
    ensure!(
        !disk::vacant(&place),
        "{at} came back before, and isn't there now"
    );
    let own = |t: &Tree| {
        let is = |root: &disk::Identity, admin: &disk::Identity| {
            t.root_id == *root && t.admin_id == *admin
        };
        is(&r.tree.root_id, &r.tree.admin_id)
            || match &r.remade {
                Some((root, admin)) => is(root, admin),
                // Up to 0.3.16, Botmop didn't note which one it had made.
                None => t.branch == Some(recovered(&r.id)),
            }
    };
    let there = git::lookup(&r.tree.repo, &r.tree.path).ok().filter(own);
    if let Some(folder) = &r.output {
        ensure!(
            disk::identity(&place).is_ok_and(|id| id == folder.root_id),
            "It came back before, and {at} is another folder now"
        );
    }
    there.with_context(|| {
        let tree = r.tree.path.display();
        format!("It came back before, and {tree} may be another worktree now")
    })
}
/// Put the local files back into the worktree that restore made, and only that.
fn local_files(j: &Journal, id: &str, removed: &Tree, now: u64) -> Result<usize> {
    let root = &removed.path;
    let made = git::lookup(&removed.repo, root).context("The restored worktree isn't there")?;
    // Botmop names the worktree that gets them before the receipt says it's
    // back. A copy without that name is of files the worktree kept, or it came
    // back some other way, such as with an earlier Botmop. The worktree there
    // now may be someone else's.
    let named = copies::load(&j.dir, id)?.is_some_and(|saved| saved.handed());
    ensure!(
        named,
        "Botmop can't tell whether {} is the worktree it restored, so it didn't put back its local files. They are in {}",
        root.display(),
        copies::folder(&j.dir, id).display()
    );
    copies::hand_to(&j.dir, id, removed, &made, now)?;
    progress::step(Doing::Copy);
    // Only into the worktree just named, also if another takes its place.
    copies::put_back_into(&j.dir, id, root, &made.root_id).with_context(|| {
        format!(
            "Restored the worktree, but not all of its local files. Their copy is in {}. Run botmop restore {id} again to finish",
            copies::folder(&j.dir, id).display()
        )
    })
}
fn bring_back(j: &mut Journal, i: usize, now: u64) -> Result<()> {
    let r = j.data.receipts[i].clone();
    let id = r.id.as_str();
    let original = r.source();
    let staged = j.stage(id);
    let files_gone = r.output.is_none() && matches!(r.phase, Phase::Removed | Phase::Removing);
    // Botmop may have stopped right after a folder moved back, too. One that was
    // deleted for good can't be back, whatever is in its place now.
    let moved = r.pending() || (r.phase == Phase::Trashed && r.in_place());
    let stopped = r.phase == Phase::Intent || (r.output.is_some() && moved);
    if stopped && disk::vacant(&staged) && !disk::vacant(&original) {
        ensure!(
            r.tree.refresh()?.same(&r.tree),
            "{} is another worktree now, and Botmop has nothing to put back. Close this with botmop discard {id}",
            r.tree.path.display()
        );
        if let Some(ref target) = r.output {
            ensure!(
                disk::identity(&original)? == target.root_id,
                "{} is another folder now, and Botmop has nothing to put back. Close this with botmop discard {id}",
                original.display()
            );
        }
        if !unasked(&r) {
            j.data.pins.insert(r.tree.id());
        }
        return returned(j, i, now);
    }
    // Git may have made the worktree again before Botmop could note that.
    if r.output.is_none()
        && r.phase != Phase::Restored
        && !disk::vacant(&original)
        && let Ok(t) = git::lookup(&r.tree.repo, &original)
        && remade(&r, &t, &staged)
    {
        return back(j, i, &r.tree, &t, files_gone, now);
    }
    ensure!(
        disk::vacant(&original),
        "Something else is at {} now. Move that away, then run botmop restore {id}",
        original.display()
    );
    ensure!(
        disk::identity(&r.tree.repo.join(".git"))? == r.tree.repo_id,
        "repository changed"
    );
    if let Some(output) = r.output {
        ensure!(
            r.phase != Phase::Removed,
            "permanently discarded output must be rebuilt"
        );
        // The folder goes back to its worktree, whatever is checked out now.
        ensure!(r.tree.refresh()?.same(&r.tree), "checkout changed");
        // Finder may already have put the item back in Botmop staging.
        let source = if r.phase == Phase::Trashed && disk::vacant(&staged) {
            r.trash_path
                .as_deref()
                .context("no Trash location recorded")?
        } else {
            &staged
        };
        let parent = source.parent().context("missing source parent")?;
        let mut move_back = || {
            let parent_id = disk::identity(parent)?;
            ensure!(
                disk::identity(source)? == output.root_id,
                "folder was replaced"
            );
            // Note that it's wanted before it moves, as for a whole worktree.
            if j.data.pins.insert(r.tree.id()) {
                j.save()?;
            }
            disk::move_unique(
                source,
                &original,
                &output.root_id,
                &parent_id,
                &output.parent_id,
            )
            .map(drop)
        };
        if source == staged {
            move_back().context("Cannot restore the staged folder")?;
        } else {
            move_back().with_context(|| format!(
                "Could not restore {}. Check Trash in Finder. If the original item is there, use Put Back or move it to {} and retry botmop restore {id}",
                source.display(), staged.display()
            ))?;
        }
    } else {
        let retirement = r.retirement.context("missing recovery record")?;
        let parent = original.parent().unwrap();
        disk::identity(parent)?;
        if r.phase == Phase::Removed {
            reference(&r.tree, &retirement.recovery_ref)?;
            let config = git::run(&r.tree.repo, &["config", "--name-only", "--list", "-z"])?;
            ensure!(
                !config
                    .split('\0')
                    .any(|s| s.starts_with("filter.") || s.starts_with("include")),
                "custom Git configuration"
            );
            // Git makes the worktree where only Botmop works, so the copy
            // names it before anyone can put another one in its place.
            let branch = recovered(id);
            if disk::vacant(&staged) {
                let to = staged.to_str().unwrap();
                // Git keeps the branch when it stops before the worktree is
                // ready. One that is still at the saved commit is used again.
                let full = format!("refs/heads/{branch}");
                let refs = ["for-each-ref", "--format=%(objectname) %(refname)", &full];
                let refs = git::run(&r.tree.repo, &refs)?;
                let left = refs
                    .lines()
                    .find_map(|l| l.strip_suffix(full.as_str())?.strip_suffix(' '));
                let add = match left {
                    None => vec![
                        "worktree",
                        "add",
                        "-b",
                        &branch,
                        "--",
                        to,
                        &retirement.recovery_ref,
                    ],
                    Some(tip) => {
                        ensure!(
                            tip == r.tree.head,
                            "Branch {branch} is at another commit. Rename or delete it, then run botmop restore {id} again"
                        );
                        vec!["worktree", "add", "--", to, &branch]
                    }
                };
                progress::step(Doing::Remake);
                git::run(&r.tree.repo, &add)?;
                progress::step(Doing::Back);
            }
            let made = git::lookup(&r.tree.repo, &staged)?;
            ensure!(
                made.branch.as_deref() == Some(branch.as_str())
                    && made.head == r.tree.head
                    && made.repo_id == r.tree.repo_id,
                "staging changed"
            );
            // Git that was stopped hard leaves a worktree without all of its
            // files, which no later restore could put right.
            made.check().with_context(|| {
                let at = staged.display();
                // Quoted for a shell, so it can be pasted as it is.
                let quoted = at.to_string().replace('\'', r"'\''");
                format!("Git didn't finish the worktree in {at}. Remove it with git worktree remove --force --force '{quoted}', then run botmop restore {id} again")
            })?;
            if files_gone && copies::of(&j.dir, &j.data.receipts[i])?.is_some() {
                copies::hand_to_new(&j.dir, id, &r.tree, &made, now)?;
            }
            // Its keep mark comes first here too, and goes with it.
            if j.data.pins.insert(made.id()) {
                j.save()?;
            }
            git::run(
                &r.tree.repo,
                &[
                    "worktree",
                    "move",
                    "--",
                    staged.to_str().unwrap(),
                    original.to_str().unwrap(),
                ],
            )?;
        } else {
            let current = git::lookup(&r.tree.repo, &staged)?;
            ensure!(
                current.root_id == r.tree.root_id && current.admin_id == r.tree.admin_id,
                "staging changed"
            );
            git::run(
                &r.tree.repo,
                &[
                    "worktree",
                    "move",
                    "--",
                    staged.to_str().unwrap(),
                    original.to_str().unwrap(),
                ],
            )?;
        }
    }
    let t = git::lookup(&r.tree.repo, &r.tree.path)?;
    back(j, i, &r.tree, &t, files_gone, now)
}
/// Whether this is the worktree that a restore was making when Botmop stopped.
fn remade(r: &Receipt, t: &Tree, staged: &Path) -> bool {
    // Git moved the same worktree back. The journal reads a cleanup whose
    // staging is empty as finished, so this can also be a Removed receipt.
    let moved =
        t.root_id == r.tree.root_id && t.admin_id == r.tree.admin_id && disk::vacant(staged);
    // Or Git made it from the recovery branch.
    let branch = recovered(&r.id);
    let added = r.phase == Phase::Removed
        && t.branch.as_deref() == Some(branch.as_str())
        && t.head == r.tree.head;
    (moved || added) && t.repo_id == r.tree.repo_id
}
/// Note that the worktree is back.
fn back(
    j: &mut Journal,
    i: usize,
    removed: &Tree,
    t: &Tree,
    files_gone: bool,
    now: u64,
) -> Result<()> {
    let id = j.data.receipts[i].id.clone();
    let kept = match files_gone {
        true => copies::of(&j.dir, &j.data.receipts[i])?,
        false => None,
    };
    if let Some(saved) = &kept {
        // Botmop names a worktree it makes before the worktree leaves staging.
        // One that got to the path another way may be someone else's.
        let same = t.root_id == removed.root_id && t.admin_id == removed.admin_id;
        ensure!(
            same || saved.handed(),
            "Botmop can't tell whether {} is the worktree it restored, so it didn't put back its local files. They are in {}",
            t.path.display(),
            copies::folder(&j.dir, &id).display()
        );
        // Another worktree in its place gets no pin either.
        copies::recipient(&j.dir, &id, removed, t)?;
    }
    let alone = unasked(&j.data.receipts[i]);
    if !alone {
        j.data.pins.insert(t.id());
    }
    if kept.is_some() {
        // Name the worktree that gets the local files before the receipt says
        // it's back. If that fails, the receipt stays as it was, and the next
        // restore checks the worktree again. The pin, or the open cleanup,
        // keeps the schedule away from the worktree meanwhile.
        j.save()?;
        let from = counts_from(&j.data.receipts[i], now);
        copies::hand_to(&j.dir, &id, removed, t, from)?;
    }
    let same = t.root_id == removed.root_id && t.admin_id == removed.admin_id;
    j.data.receipts[i].remade = (!same).then(|| (t.root_id.clone(), t.admin_id.clone()));
    if alone && kept.is_some() {
        // Nobody knows about this one yet, and only this worktree may get the
        // files. An open cleanup keeps both the worktree and the copy, however
        // long it takes until all of them are back or a person decides.
        return j.save();
    }
    returned(j, i, now)
}
