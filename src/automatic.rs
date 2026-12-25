//! Automatic cleanup, as the screens and the commands both use it: what is
//! written down about it, the list before a yes, and turning it on and off.
use crate::commands::{ALLOW, scripts_allowed};
use crate::console::{bytes, days, human_path, name, project};
use anyhow::{Context, Result, ensure};
use botmop::{
    caller,
    clock::{self, Awake},
    copies,
    hooks::{self, Hooks, Settings},
    job::{self, Job, Kind, Scheduler},
    journal::{self, Auto, Check, Journal, Phase, Receipt, Rule, State, Waiting},
    maintenance::{self, Back, Host, Looked, Step, System},
    policy::{self, DAY, list},
    provider::{Github, Provider},
    report,
};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::{Duration, Instant, SystemTime},
};

/// What this uses of the computer. Tests bring their own.
pub struct World {
    pub dir: PathBuf,
    pub host: Box<dyn Host + Send + Sync>,
    pub provider: Box<dyn Provider + Send + Sync>,
    pub system: Scheduler,
    /// Where the agents have their settings.
    pub agents: Settings,
    /// The program that the background job starts, if its place lasts.
    pub program: Box<dyn Fn() -> Result<PathBuf> + Send + Sync>,
    pub now: Box<dyn Fn() -> u64 + Send + Sync>,
    /// The coding agent that started Botmop.
    pub agent: Option<&'static str>,
}
impl World {
    /// This computer.
    pub fn here(dir: PathBuf) -> Result<Self> {
        Ok(Self {
            host: Box::new(System),
            provider: Box::new(Github),
            system: Scheduler::here()?,
            agents: Settings::here(),
            program: Box::new(job::program),
            now: Box::new(botmop::now),
            agent: caller::agent(),
            dir,
        })
    }
    /// Whether a person lets agents and scripts turn this on. They can take
    /// that back at any time, so this always reads it again.
    pub fn allowed(&self) -> bool {
        scripts_allowed(&self.dir).is_some()
    }
    /// The agent that has to leave a yes to the person.
    pub fn barred(&self) -> Option<&'static str> {
        self.agent.filter(|_| !self.allowed())
    }
}

/// What Botmop has written down about automatic cleanup.
pub struct Facts {
    pub state: State,
    pub last: Option<Check>,
    pub job: Option<Job>,
    pub trouble: Option<String>,
    /// Until when Botmop keeps the local files of a removed worktree. Without
    /// a time, it keeps them until a person decides.
    pub until: BTreeMap<String, Option<u64>>,
    /// The cleanups whose worktree is back without all of its local files.
    pub partly: BTreeSet<String>,
    pub now: u64,
    pub awake: Awake,
    /// Another Botmop command is at work.
    pub running: bool,
    pub stamp: Stamp,
    pub read: Instant,
}

pub type Stamp = [Option<SystemTime>; 2];

pub fn stamp(dir: &Path) -> Stamp {
    ["journal.json", "last-check.json"]
        .map(|file| dir.join(file).metadata().and_then(|m| m.modified()).ok())
}

impl Facts {
    pub fn read(w: &World) -> Result<Self> {
        let stamp = stamp(&w.dir);
        let state = journal::load(&w.dir)?;
        let now = (w.now)();
        let days = copies::limit(&w.dir)?;
        // A copy that can't be read says so in `botmop status`.
        let kept = copies::list(&w.dir).unwrap_or_default().kept.into_iter();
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
        let job = Job::load(&w.dir);
        let until = |c: &copies::Saved| (!c.undecided()).then_some(c.at + days * DAY);
        let partly = state.receipts.iter();
        let partly = partly.filter(|r| copies::partly_back(&w.dir, r));
        Ok(Self {
            trouble: w.system.health(&state, &w.dir, now),
            running: state.auto.is_some() && journal::busy(&w.dir),
            until: kept.map(|(id, c)| (id, until(&c))).collect(),
            partly: partly.map(|r| r.id.clone()).collect(),
            state,
            last,
            job,
            now,
            awake: w.host.awake(now),
            stamp,
            read: Instant::now(),
        })
    }
    pub fn auto(&self) -> Option<&Auto> {
        self.state.auto.as_ref()
    }
    /// The worktrees that are in their undo hour, newest first.
    pub fn aside(&self) -> Vec<&Receipt> {
        let all = self.state.receipts.iter().rev();
        let back = |r: &Receipt| self.partly.contains(&r.id);
        all.filter(|r| r.auto() && r.pending() && !back(r))
            .collect()
    }
    /// The ones that are back in their folder without all of their local files,
    /// newest first.
    pub fn partly_back(&self) -> Vec<&Receipt> {
        let all = self.state.receipts.iter().rev();
        all.filter(|r| r.auto() && self.partly.contains(&r.id))
            .collect()
    }
    /// The ones that automatic cleanup removed, newest first.
    pub fn removed(&self) -> Vec<&Receipt> {
        let all = self.state.receipts.iter().rev();
        all.filter(|r| r.auto() && r.phase == Phase::Removed)
            .collect()
    }
    /// When a worktree that was set aside is deleted.
    pub fn deletion(&self, r: &Receipt) -> Option<u64> {
        let due = r.due(self.now, &self.awake);
        let at = deleted(self.job.as_ref()?, due - policy::UNDO);
        (r.phase == Phase::Staged && at > self.now && !self.stopped()).then_some(at)
    }
    /// Whether the background job doesn't start Botmop. Without a run, the job
    /// is what's wrong.
    fn stopped(&self) -> bool {
        let trouble = self.trouble.as_ref();
        trouble.is_some_and(|text| text.contains("hasn't run"))
    }
    /// What to do about the trouble.
    pub fn fix(&self) -> Option<&'static str> {
        self.trouble.as_ref()?;
        Some(if self.stopped() {
            "Repair"
        } else {
            "Check again"
        })
    }
    /// When the background job runs next, if it does.
    pub fn next(&self) -> Option<u64> {
        let job = self.job.as_ref().filter(|_| !self.stopped())?;
        Some(clock::next(job.minute, self.now))
    }
    pub fn next_run(&self) -> String {
        match self.next() {
            Some(at) => clock::when(at, self.now),
            None if self.stopped() => "Once it's repaired".into(),
            None => "Unknown".into(),
        }
    }
    pub fn since(&self) -> u64 {
        self.auto().map_or(0, |a| a.since)
    }
    /// The line for cron, until the first run that cron started.
    pub fn cron(&self) -> Option<String> {
        let job = self.job.as_ref().filter(|j| j.kind == Kind::Cron)?;
        (!self.last.as_ref().is_some_and(|c| c.job)).then(|| job.cron())
    }
}

/// When the background job deletes what was set aside at `at`.
pub fn deleted(job: &Job, at: u64) -> u64 {
    clock::next(job.minute, at + policy::UNDO - job::SPARE - 1)
}

pub fn count(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

pub fn worktrees(n: usize) -> String {
    count(n, "worktree", "worktrees")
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
pub fn waits(w: &Waiting) -> (String, &'static str) {
    brief(&w.code, &w.text)
}
/// The same for a reason with this code and these words.
pub fn brief(code: &str, text: &str) -> (String, &'static str) {
    let said = || text.to_string();
    match code {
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
        "not_reached" => ("Its turn comes at the next run".into(), "Next check"),
        "changed_since" => ("Changed or in use again".into(), "In use"),
        "kept" => ("Kept by you".into(), "Kept"),
        "locked" => (said(), "Kept"),
        "sensitive_file" => ("Has a .env file, a key or a database".into(), "Local data"),
        "partly_back" => (said(), "Files missing"),
        _ => (said(), "Other"),
    }
}

/// Look at every worktree that a new or wider setting would take, without
/// changing anything. `adds` names the projects that are new to a setting
/// that is on, and the others aren't checked again. `at` is when the look began.
pub fn look(
    w: &World,
    state: &State,
    auto: &Auto,
    adds: &[PathBuf],
    at: u64,
    stop: &AtomicBool,
    each: &(dyn Fn(Step) + Sync),
) -> (Auto, Older) {
    let older = Older::find(w, state, auto);
    let mut state = state.clone();
    if older.forgets() {
        state.sessions.clear();
    }
    let mut look = auto.clone();
    look.keep_waits(&state.rules);
    let all = std::mem::take(&mut look.projects);
    let (new, old) = all
        .into_iter()
        .partition(|p| adds.is_empty() || adds.contains(&p.repo));
    look.projects = new;
    maintenance::preview(&state, &mut look, &*w.host, &*w.provider, at, stop, each);
    look.projects.extend::<Vec<_>>(old);
    (look, older)
}
/// What the last check said about the worktrees that `look` leaves out.
pub fn others(facts: &Facts, adds: &[PathBuf]) -> BTreeMap<String, Waiting> {
    let last = facts.last.iter().flat_map(|c| &c.waiting);
    let old = last.filter(|w| !adds.is_empty() && !adds.contains(&w.tree.repo));
    old.map(|w| (w.tree.id(), w.clone())).collect()
}
/// How many wait for which reason, most first.
pub fn summary(waiting: &[Waiting]) -> String {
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

/// How long a key press waits for another Botmop command to end.
const PATIENCE: Duration = Duration::from_millis(if cfg!(test) { 500 } else { 3000 });

pub fn open(w: &World) -> Result<Journal> {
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
pub fn choice(auto: &Option<Auto>) -> impl PartialEq {
    auto.as_ref().map(|a| {
        let projects = a.projects.iter().map(|p| (p.repo.clone(), p.days));
        let left_out = a.left_out.clone();
        (a.since, a.days, projects.collect::<Vec<_>>(), left_out)
    })
}
pub const CHANGED: &str =
    "Automatic cleanup changed in another window meanwhile. Look at your projects again.";

/// The rules and session hooks of an earlier setup that the setting makes
/// needless.
#[derive(Debug, Clone, Default)]
pub struct Older {
    pub rules: Vec<Rule>,
    /// Botmop's hooks, unless another rule still needs them.
    pub hooks: Vec<Hooks>,
    /// Another rule goes by the sessions that hooks report.
    needed: bool,
}
impl Older {
    pub fn find(w: &World, state: &State, auto: &Auto) -> Self {
        let (rules, stay): (Vec<_>, Vec<_>) =
            state.rules.iter().cloned().partition(|r| auto.replaces(r));
        let needed = stay.iter().any(Rule::needs_hooks);
        Self {
            rules,
            hooks: if needed { vec![] } else { w.agents.find() },
            needed,
        }
    }
    /// Whether the sessions that hooks reported say nothing any more. Without
    /// the hooks nobody would hear of their end, and the agents' own records
    /// show which chats are open.
    fn forgets(&self) -> bool {
        !self.needed && self.hooks.iter().all(|h| h.edit.is_ok())
    }
    /// What a yes does about them.
    pub fn texts(&self, auto: &Auto) -> Vec<String> {
        let mut all = vec![];
        let names: BTreeSet<_> = self.rules.iter().map(|r| project(&r.repo)).collect();
        let names: Vec<_> = names.into_iter().collect();
        let mut text = match (self.rules.len(), names.len()) {
            (0, _) => String::new(),
            (1, _) => format!("Replaces your rule for {}.", names[0]),
            (n, 4..) => format!("Replaces {n} of your older rules."),
            _ => format!("Replaces your rules for {}.", list(&names)),
        };
        let own = |p: &&journal::Project| self.rules.iter().any(|r| r.repo == p.repo);
        let longer = auto.projects.iter().filter(own);
        let longer = longer.filter_map(|p| Some((p, p.days.filter(|d| *d > auto.days)?)));
        let longer: Vec<_> = longer.collect();
        match longer[..] {
            [] => {}
            [(_, n)] if self.rules.len() == 1 => {
                text = format!(
                    "Replaces your rule for {} and keeps its {}.",
                    names[0],
                    days(n)
                );
            }
            [(p, n)] => text += &format!(" {} still waits {}.", project(&p.repo), days(n)),
            _ => text += &format!(" {} projects keep their longer wait.", longer.len()),
        }
        if !text.is_empty() {
            all.push(text);
        }
        if let Some(agents) = self.agents(|h| h.edit.is_ok()) {
            all.push(format!("Removes Botmop's old hooks from {agents}."));
        }
        let stuck = self.hooks.iter();
        all.extend(stuck.filter_map(|h| Some(by_hand(h, h.edit.as_ref().err()?))));
        all
    }
    /// The names of the agents with such hooks.
    fn agents(&self, test: impl Fn(&Hooks) -> bool) -> Option<String> {
        let names = self.hooks.iter().filter(|h| test(h)).map(|h| h.agent);
        let mut names: Vec<String> = names.map(String::from).collect();
        names.dedup();
        (!names.is_empty()).then(|| list(&names))
    }
    /// Remove the hooks. Returns what is left for the person to do.
    fn remove_hooks(&self, j: &mut Journal) -> Vec<String> {
        // Someone may have approved another rule since.
        if j.data.rules.iter().any(Rule::needs_hooks) {
            let stay = "Botmop's old hooks stay, because a rule needs them.";
            return match self.hooks.is_empty() {
                true => vec![],
                false => vec![stay.into()],
            };
        }
        let mut notes = vec![];
        let mut gone = true;
        for found in &self.hooks {
            let why = match found.remove(j) {
                Ok(None) => continue,
                Ok(Some(repo)) => {
                    notes.push(format!(
                        "{} has a change to commit, without Botmop's old hooks.",
                        human_path(&repo)
                    ));
                    continue;
                }
                Err(e) => format!("{e:#}"),
            };
            // The lines may have moved, or the agent took them out itself.
            if let Some(now) = found.again() {
                gone = false;
                notes.push(by_hand(&now, &why));
            } else if why != hooks::CHANGED {
                notes.push(format!("Look at {}: {why}", human_path(&found.path)));
            }
        }
        if gone && !j.data.sessions.is_empty() {
            j.data.sessions.clear();
            if let Err(e) = j.save() {
                notes.push(format!("{e:#}"));
            }
        }
        notes
    }
}
/// How someone removes hooks that Botmop leaves alone.
fn by_hand(hooks: &Hooks, why: &str) -> String {
    let path = human_path(&hooks.path);
    let line = |(from, to): &(usize, usize)| match from == to {
        true => from.to_string(),
        false => format!("{from}–{to}"),
    };
    let lines: Vec<_> = hooks.lines.iter().map(line).collect();
    match lines.len() {
        0 => format!(
            "Botmop's old hooks may still be in {path}, because {why}. Look for botmop hook there."
        ),
        n => format!(
            "Botmop's old hooks stay in {path}, because {why}. Delete the {} in line{} {} yourself.",
            if n == 1 { "entry" } else { "entries" },
            if n == 1 { "" } else { "s" },
            list(&lines)
        ),
    }
}

/// What turning it on leaves to say.
#[derive(Debug, Default)]
pub struct Done {
    /// It's on, but its first check failed.
    pub failed: Option<String>,
    /// What is left for the person to do.
    pub notes: Vec<String>,
}
/// Turn it on in place of an older setup, and set aside what was listed.
/// `before` is the setting that the list went on from, and `person` says whether a
/// person gave the yes.
pub fn turn_on(
    w: &World,
    auto: Auto,
    before: &Option<Auto>,
    kept: BTreeSet<String>,
    looked: &Looked,
    older: &Older,
    person: bool,
) -> Result<Done> {
    let program = (w.program)()?;
    let mut j = open(w)?;
    // Taking the permission back needs the journal too, so it can't change now.
    ensure!(person || w.allowed(), ALLOW);
    ensure!(
        !j.data.paused,
        "Cleanup is paused. Run botmop resume, then turn this on."
    );
    ensure!(choice(&j.data.auto) == choice(before), CHANGED);
    j.data.pins.extend(kept);
    // Someone can bring a worktree back from here on, which reads this again.
    j.settle()?;
    let now = (w.now)();
    let rules = older.rules.iter().map(|r| r.id.clone()).collect();
    let mut notes = maintenance::hand_over(&mut j, &rules, now)?;
    job::turn_on(&mut j, auto, &rules, program, &w.system)?;
    notes.extend(older.remove_hooks(&mut j));
    let result = maintenance::first(&mut j, &*w.host, &*w.provider, now, looked);
    record(w, now, &result)?;
    let failed = |e| format!("Automatic cleanup is on, but its first check failed. {e:#}");
    Ok(Done {
        failed: result.err().map(failed),
        notes,
    })
}

/// Save what a check from this screen did, like one from the job.
fn record(w: &World, now: u64, result: &Result<maintenance::Run>) -> Result<()> {
    let _turn = Check::turn(&w.dir);
    let mut check = job::check(&w.dir, now, result);
    // The person sees the result here, so it needs no notice.
    job::finish(&w.dir, &mut check, |_| false).ok();
    check.save(&w.dir)
}

/// Install the job again and check, and say how it went.
pub fn repair(w: &World) -> Result<&'static str> {
    let program = (w.program)()?;
    let mut j = open(w)?;
    let auto = j.data.auto.clone();
    let auto = auto.context("Automatic cleanup was turned off")?;
    ensure!(
        !j.data.paused,
        "Cleanup is paused. Run botmop resume, then repair this."
    );
    job::turn_on(&mut j, auto, &BTreeSet::new(), program, &w.system)?;
    let now = (w.now)();
    let result = maintenance::check(&mut j, &*w.host, &*w.provider, now);
    ensure!(
        !result.as_ref().is_ok_and(|run| run.stopped),
        maintenance::CUT_SHORT
    );
    record(w, now, &result)?;
    result?;
    Ok(match w.system.kind {
        // Nobody but the person can repair that line.
        Kind::Cron => "Checked just now. Cron goes on if your crontab has its line.",
        _ => "Automatic cleanup runs again.",
    })
}

/// What turning it off did.
pub struct Off {
    /// How many worktrees went back.
    pub back: usize,
    /// How many are still set aside.
    pub left: usize,
    /// Why those couldn't go back, and what is missing from others.
    pub held: Vec<String>,
    /// The line for cron, which only the person can delete.
    pub cron: Option<String>,
    /// Builds and packages that are gone from what went back, and what it did
    /// about old hooks.
    pub notes: Vec<String>,
}
impl Off {
    /// Whether everything went back as it was.
    pub fn whole(&self) -> bool {
        self.left == 0 && self.held.is_empty()
    }
    pub fn lines(&self) -> Vec<String> {
        let back = match self.back {
            0 => String::new(),
            n => format!(" {} went back.", worktrees(n)),
        };
        let mut lines = vec![];
        if self.whole() {
            lines.push(format!("Automatic cleanup is off.{back}"));
        } else {
            let text = "Automatic cleanup is off, but not everything went back.";
            lines.push(format!("{text}{back}"));
            lines.extend(self.held.clone());
            lines.push("See botmop history.".into());
        }
        if let Some(line) = &self.cron {
            lines.push("Delete this line with crontab -e:".into());
            lines.push(line.clone());
        }
        lines.extend(self.notes.clone());
        lines
    }
}
pub fn turn_off(w: &World) -> Result<Off> {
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
        let all = all.filter(|r| r.auto() && r.pending());
        all.filter(|r| !copies::partly_back(&j.dir, r)).count()
    };
    let before = aside(&j);
    let cron = Job::load(&w.dir).filter(|job| job.kind == Kind::Cron);
    let log = job::turn_off(&mut j, (w.now)(), &w.system)?;
    let left = aside(&j);
    // A worktree can also be back without all of its local files.
    let stays = ["  Held", "  Stopped partway"];
    let stays = |line: &String| stays.iter().any(|word| line.contains(word));
    let (held, mut notes): (Vec<_>, Vec<_>) = log.into_iter().partition(stays);
    // One that went back can still miss builds and packages.
    notes.retain(|line| line.contains(maintenance::BEGUN));
    notes.extend(drop_hooks(w, &mut j));
    Ok(Off {
        back: before.saturating_sub(left),
        left,
        held,
        cron: cron.filter(|_| job::idle(&j.data)).map(|job| job.cron()),
        notes,
    })
}
/// Whether an earlier setup left hooks that no rule needs.
pub fn idle_hooks(w: &World, state: &State) -> bool {
    !state.rules.iter().any(Rule::needs_hooks) && !w.agents.find().is_empty()
}
/// Remove Botmop's hooks, unless a rule needs them.
pub fn drop_hooks(w: &World, j: &mut Journal) -> Vec<String> {
    let needed = j.data.rules.iter().any(Rule::needs_hooks);
    let older = Older {
        hooks: if needed { vec![] } else { w.agents.find() },
        needed,
        ..Older::default()
    };
    let removes = older.agents(|h| h.edit.is_ok());
    let mut notes = older.remove_hooks(j);
    if let Some(agents) = removes.filter(|_| !notes.iter().any(|n| n.contains("stay in"))) {
        notes.insert(0, format!("Removed Botmop's old hooks from {agents}."));
    }
    notes
}

/// What the last check did, in a few words.
pub fn did(c: &Check) -> String {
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
    if text.is_empty() && c.events.iter().any(|e| e == maintenance::CUT_SHORT) {
        "Stopped early".into()
    } else if text.is_empty() {
        "Nothing to remove".into()
    } else {
        text.join(", ")
    }
}

/// What is in its undo hour, and until when.
pub fn set_aside(facts: &Facts, aside: &[&Receipt]) -> String {
    let size: u64 = aside.iter().filter_map(|r| r.bytes).sum();
    let (all, when) = (worktrees(aside.len()), deletion(facts, aside));
    format!("Set aside {all} · {}. {when}", bytes(size))
}
/// What is missing from the ones that came back in part.
pub fn incomplete(back: &[&Receipt]) -> Option<String> {
    match back {
        [] => None,
        [_] => Some("1 worktree is back, but not all of its local files are.".into()),
        many => Some(format!(
            "{} are back, but not all of their local files are.",
            worktrees(many.len())
        )),
    }
}
/// Until when these can come back.
pub fn deletion(facts: &Facts, aside: &[&Receipt]) -> String {
    let (staged, held): (Vec<&Receipt>, Vec<_>) =
        aside.iter().partition(|r| r.phase == Phase::Staged);
    let they = if staged.len() == 1 { "It's" } else { "They're" };
    let times: BTreeSet<_> = staged.iter().map(|r| facts.deletion(r)).collect();
    let mut lines = vec![];
    match (times.first(), times.last()) {
        _ if going(facts, aside) => {
            let it = if staged.len() == 1 { "it" } else { "them" };
            lines.push(format!(
                "Another Botmop command is at work and may delete {it} now."
            ));
        }
        (Some(None), Some(None)) => lines.push(format!("{they} deleted at the next run.")),
        (Some(None), _) => lines.push(format!("{they} deleted from the next run on.")),
        (Some(Some(first)), Some(last)) => {
            let time = clock::local(*first).time();
            lines.push(match *last == Some(*first) {
                true => format!("{they} deleted at {time}."),
                false => format!("{they} deleted from {time} on."),
            });
        }
        _ => {}
    }
    match held.len() {
        0 => {}
        n => lines.push(format!(
            "{n} couldn't go back yet. The next run tries again."
        )),
    }
    // Someone may want to look there while nothing is deleted.
    let unsure = staged.iter().filter(|r| !r.unsure.is_empty());
    let mut names: Vec<_> = unsure.map(|r| name(&r.tree)).collect();
    if names.len() > 3 {
        let more = names.len() - 2;
        names.truncate(2);
        names.push(format!("{more} more"));
    }
    if !names.is_empty() {
        lines.push(format!(
            "Botmop couldn't confirm every package file in {}.",
            list(&names)
        ));
    }
    lines.join(" ")
}
/// Whether the run that is at work now deletes some of these.
fn going(facts: &Facts, aside: &[&Receipt]) -> bool {
    let due = |r: &&Receipt| r.phase == Phase::Staged && facts.deletion(r).is_none();
    facts.running && aside.iter().any(due)
}
/// How to bring them back, for a screen that takes `u` for that.
pub const UNDO: &str = " Press u to undo.";
/// Say what someone got back. `late` is about one that was still set aside when
/// they asked for it.
pub fn came_back(name: &str, back: &Back, late: bool) -> String {
    let files = match back.files {
        0 => String::new(),
        n => format!(" with {}", count(n, "local file", "local files")),
    };
    if back.before {
        return format!("{name} is already back. Botmop keeps it from now on.");
    }
    let unsure = maintenance::missing(&back.unsure, back.remade);
    let unsure = unsure.map_or(String::new(), |text| format!(" {text}."));
    let first = maintenance::undone(&back.packages);
    let first = first.map_or(String::new(), |text| format!("{text}. "));
    let again = format!("{first}Install and build again.");
    if let Some(branch) = &back.branch {
        return match late {
            true => format!(
                "Too late for {name} as it was, because the cleanup had just deleted it. Botmop made it again from its last commit{files}, on branch {branch}. {again}{unsure}"
            ),
            false => format!(
                "Brought back {name} from its last commit{files}, on branch {branch}. {again} Botmop keeps it from now on.{unsure}"
            ),
        };
    }
    if let Some(lost) = maintenance::begun(&back.lost, back.caches) {
        return format!(
            "Brought back {name}{files}, but the cleanup had begun to delete {lost}. {again} Botmop keeps it from now on.{unsure}"
        );
    }
    // A removal by hand that stopped partway, or a restore that did, can't tell
    // which folders had begun to go.
    let again = match back.packages.is_empty() && back.unsure.is_empty() {
        true => String::new(),
        false => format!(" {again}"),
    };
    format!("Brought back {name}{files}.{again} Botmop keeps it from now on.{unsure}")
}
/// When `left` worktrees have their turn that a person stopped before that.
pub fn rest(facts: &Facts, left: usize) -> Option<String> {
    let when = match facts.next().filter(|_| facts.cron().is_none()) {
        Some(at) => {
            let at = maintenance::goes_on(&facts.state, at);
            format!("at {}", clock::local(at).time())
        }
        None => "at the next run".into(),
    };
    match left {
        0 => None,
        1 => Some(format!("1 is left. It goes on {when}.")),
        n => Some(format!("{n} are left. They go on {when}.")),
    }
}
