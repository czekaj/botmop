//! Automatic cleanup, as the screens and the commands both use it: what is
//! written down about it, the list before a yes, and turning it on and off.
use crate::commands::{ALLOW, scripts_allowed};
use crate::console::bytes;
use anyhow::{Context, Result, ensure};
use botmop::{
    caller, clock, copies,
    job::{self, Job, Kind, Scheduler},
    journal::{self, Auto, Check, Journal, Phase, Receipt, State, Waiting},
    maintenance::{self, Host, Looked, Step, System},
    policy::DAY,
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
    /// Until when Botmop keeps the local files of a removed worktree.
    pub until: BTreeMap<String, u64>,
    pub now: u64,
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
    pub fn auto(&self) -> Option<&Auto> {
        self.state.auto.as_ref()
    }
    /// The worktrees that are in their undo hour, newest first.
    pub fn aside(&self) -> Vec<&Receipt> {
        let all = self.state.receipts.iter().rev();
        all.filter(|r| r.auto() && r.pending()).collect()
    }
    /// The ones that automatic cleanup removed, newest first.
    pub fn removed(&self) -> Vec<&Receipt> {
        let all = self.state.receipts.iter().rev();
        all.filter(|r| r.auto() && r.phase == Phase::Removed)
            .collect()
    }
    /// When a worktree that was set aside is deleted.
    pub fn deletion(&self, r: &Receipt) -> Option<u64> {
        let at = clock::next(self.job.as_ref()?.minute, r.due() - job::SPARE - 1);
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
) -> Auto {
    let mut look = auto.clone();
    let all = std::mem::take(&mut look.projects);
    let (new, old) = all
        .into_iter()
        .partition(|p| adds.is_empty() || adds.contains(&p.repo));
    look.projects = new;
    maintenance::preview(state, &mut look, &*w.host, &*w.provider, at, stop, each);
    look.projects.extend::<Vec<_>>(old);
    look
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

/// Turn it on and set aside what was listed. `before` is the setting that the
/// list went on from, and `person` says whether a person gave the yes. When only
/// the first check failed, it's on and this says why.
pub fn turn_on(
    w: &World,
    auto: Auto,
    before: &Option<Auto>,
    kept: BTreeSet<String>,
    looked: &Looked,
    person: bool,
) -> Result<Option<String>> {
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
    job::turn_on(&mut j, auto, program, &w.system)?;
    let now = (w.now)();
    let result = maintenance::first(&mut j, &*w.host, &*w.provider, now, looked);
    record(w, now, &result)?;
    let failed = |e| format!("Automatic cleanup is on, but its first check failed. {e:#}");
    Ok(result.err().map(failed))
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
    job::turn_on(&mut j, auto, program, &w.system)?;
    let now = (w.now)();
    let result = maintenance::check(&mut j, &*w.host, &*w.provider, now);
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
}
impl Off {
    /// Whether everything went back as it was.
    pub fn whole(&self) -> bool {
        self.left == 0 && self.held.is_empty()
    }
    pub fn text(&self) -> String {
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
        lines.join("\n")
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
        all.filter(|r| r.auto() && r.pending()).count()
    };
    let before = aside(&j);
    let cron = Job::load(&w.dir).filter(|job| job.kind == Kind::Cron);
    let mut log = job::turn_off(&mut j, (w.now)(), &w.system)?;
    let left = aside(&j);
    // A worktree can also be back without all of its local files.
    log.retain(|line| line.contains("  Held"));
    Ok(Off {
        back: before.saturating_sub(left),
        left,
        held: log,
        cron: cron.filter(|_| job::idle(&j.data)).map(|job| job.cron()),
    })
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
    if text.is_empty() {
        "Nothing to remove".into()
    } else {
        text.join(", ")
    }
}

/// What is in its undo hour, and until when.
pub fn set_aside(facts: &Facts, aside: &[&Receipt]) -> String {
    let size: u64 = aside.iter().filter_map(|r| r.bytes).sum();
    let they = if aside.len() == 1 { "It's" } else { "They're" };
    let at = aside.iter().filter_map(|r| facts.deletion(r)).max();
    let when = match at {
        Some(at) => format!("at {}", clock::local(at).time()),
        None => "at the next run".into(),
    };
    format!(
        "Set aside {} · {}. {they} deleted {when}.",
        worktrees(aside.len()),
        bytes(size)
    )
}
