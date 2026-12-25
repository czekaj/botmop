//! `botmop on`, `botmop off` and `botmop status`: what the screens do about
//! automatic cleanup, from the command line.
use crate::automatic::{
    self, Facts, Older, World, count, did, open, others, set_aside, summary, waits, worktrees,
};
use crate::console::{bytes, days, human_path, name, project};
use crate::live::{self, Shown};
use anyhow::{Context, Result, bail, ensure};
use botmop::{
    clock, copies, git,
    git::Owner,
    job::{Job, Kind},
    journal::{self, Auto, Project, Receipt, Waiting},
    maintenance::{self, Goes, Looked, Step},
    policy::{self, DAY},
    progress::{self, Progress, State},
    safe,
};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};
use unicode_width::UnicodeWidthStr;

/// Who gave the command, and where the answer goes.
pub struct Shell<'a> {
    pub out: &'a mut dyn Write,
    pub json: bool,
    /// Whether this is a terminal that someone can answer in.
    pub terminal: bool,
    /// How to show what goes on meanwhile.
    pub live: Shown,
    /// Ask for this word, and say whether it came.
    pub ask: &'a dyn Fn(&str) -> Result<bool>,
    /// The repositories on this computer.
    pub find: &'a dyn Fn() -> Result<BTreeSet<PathBuf>>,
}
impl Shell<'_> {
    fn say(&mut self, text: &str) -> Result<()> {
        for line in text.lines() {
            writeln!(self.out, "{}", safe(line))?;
        }
        Ok(())
    }
    fn json(&mut self, value: &serde_json::Value) -> Result<()> {
        writeln!(self.out, "{value}")?;
        Ok(())
    }
    /// Whether a person sits here, and not an agent with a terminal.
    fn person(&self, w: &World) -> bool {
        self.terminal && w.agent.is_none()
    }
}

pub struct On<'a> {
    pub projects: &'a [PathBuf],
    pub days: Option<u64>,
    pub yes: bool,
}
/// What a yes would do.
struct Plan {
    auto: Auto,
    goes: Vec<Goes>,
    waits: BTreeMap<String, Waiting>,
    problems: Vec<String>,
    older: Older,
}
pub const ALLOW: &str = "Only you can turn this on. Run botmop on in your own terminal, or let agents and scripts do it with botmop config scripts allow";

pub fn on(w: &World, shell: &mut Shell, ask: &On) -> Result<()> {
    let facts = Facts::read(w)?;
    let old = facts.auto();
    let person = shell.person(w);
    ensure!(!ask.yes || person || w.allowed() || old.is_some(), ALLOW);
    if ask.yes || person && !shell.json {
        // Say so before the list. Looking works from anywhere.
        (w.program)()?;
    }
    let named = ask
        .projects
        .iter()
        .map(|p| git::primary(p).with_context(|| format!("No Git project in {}", human_path(p))))
        .collect::<Result<BTreeSet<_>>>()?;
    let mut found = (shell.find)()?;
    found.retain(|repo| has_agents(repo));
    let mut projects: Vec<Project> = old.map_or(vec![], |a| a.projects.clone());
    let covered = |all: &[Project], repo: &PathBuf| all.iter().any(|p| p.repo == *repo);
    let wanted = match (named.is_empty(), old) {
        (true, None) => &found,
        _ => &named,
    };
    let mut adds = vec![];
    for repo in wanted {
        if !covered(&projects, repo) {
            let new = Project::find(repo)
                .map_err(|e| anyhow::anyhow!("{}: {}", human_path(repo), policy::reason(&e)))?;
            projects.push(new);
            adds.push(repo.clone());
        }
    }
    ensure!(
        !projects.is_empty(),
        "No Codex or Claude Code worktrees found. Name a project with --project DIR"
    );
    let mut left_out: BTreeSet<_> = old.iter().flat_map(|a| a.left_out.clone()).collect();
    if old.is_none() {
        left_out.extend(found.iter().cloned());
    }
    left_out.retain(|repo| !covered(&projects, repo));
    let new: Vec<_> = found
        .iter()
        .filter(|repo| !covered(&projects, repo) && !left_out.contains(*repo))
        .collect();
    let days = ask.days.or(old.map(|a| a.days)).unwrap_or(3);
    let auto = Auto {
        since: old.map_or((w.now)(), |a| a.since),
        days,
        projects,
        left_out: left_out.into_iter().collect(),
        by: match (old, w.agent) {
            (Some(old), _) => old.by.clone(),
            (None, Some(agent)) => Some(agent.into()),
            (None, None) => (!shell.terminal).then(|| "A script".into()),
        },
    };
    if let Some(old) = old
        && adds.is_empty()
        && days >= old.days
    {
        let text = if days > old.days {
            // Waiting longer takes less, so it needs no yes.
            let mut j = open(w)?;
            let same = automatic::choice(&j.data.auto) == automatic::choice(&facts.state.auto);
            ensure!(same, automatic::CHANGED);
            j.set_auto(Some(auto))?;
            format!(
                "Automatic cleanup waits for {} now.",
                crate::console::days(days)
            )
        } else if facts.trouble.is_some() {
            let what = "Checking your worktrees";
            live::work(shell.live, what, &Arc::default(), || automatic::repair(w))?.into()
        } else {
            format!("Automatic cleanup is on for {}.", names(old))
        };
        let changed = days > old.days || facts.trouble.is_some();
        if shell.json {
            let old = old.clone();
            let plan = Plan {
                auto: Auto { days, ..old },
                goes: vec![],
                waits: BTreeMap::new(),
                problems: vec![],
                older: Older::default(),
            };
            return shell.json(&plan.json(w, true, changed));
        }
        shell.say(&text)?;
        for repo in new {
            shell.say(&format!(
                "{} isn't in it yet. Add it with botmop on --project {}",
                project(repo),
                human_path(repo)
            ))?;
        }
        return Ok(());
    }

    ensure!(!ask.yes || person || w.allowed(), ALLOW);
    let only_new = if old.is_some() && days >= old.map_or(0, |a| a.days) {
        adds.clone()
    } else {
        vec![]
    };
    let checks = Arc::new(Progress::default());
    let plan = live::watch(shell.live, "Checking your worktrees", &checks, || {
        Plan::look(w, &facts, &auto, &only_new, &checks)
    });
    if !shell.json {
        let title = match (old.is_some(), &adds[..]) {
            (true, []) => format!("Wait only {} from now on?", crate::console::days(days)),
            (true, some) => format!(
                "Add {} to automatic cleanup?",
                some.iter()
                    .map(|p| project(p))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            _ => format!("Turn on automatic cleanup for {}?", names(&plan.auto)),
        };
        shell.say(&title)?;
        plan.write(w, shell)?;
    }
    let yes = ask.yes
        || person && !shell.json && {
            shell.say("")?;
            (shell.ask)("y")?
        };
    if !yes {
        if shell.json {
            return shell.json(&plan.json(w, old.is_some(), false));
        }
        if !person {
            shell.say(match w.allowed() {
                true => "\nNothing changed. Add --yes to turn it on.",
                false => "\nNothing changed. Run botmop on in your own terminal to turn it on.",
            })?;
        }
        return Ok(());
    }
    let looked = Looked::new(plan.goes.clone(), plan.waits.clone());
    let what = match plan.goes.len() {
        0 => "Turning on automatic cleanup".to_string(),
        n => format!("Setting aside {}", worktrees(n)),
    };
    let done = live::work(shell.live, &what, &looked.progress, || {
        automatic::turn_on(
            w,
            plan.auto.clone(),
            &facts.state.auto,
            BTreeSet::new(),
            &looked,
            &plan.older,
            person,
        )
    })?;
    let facts = Facts::read(w)?;
    if shell.json {
        let mut value = plan.json(w, true, true);
        value["cron"] = facts.cron().into();
        value["notes"] = done.notes.into();
        shell.json(&value)?;
    } else {
        shell.say("\nAutomatic cleanup is on.")?;
        let aside = facts.aside();
        if !aside.is_empty() {
            shell.say(&set_aside(&facts, &aside))?;
            shell.say("botmop off brings them back. botmop status shows each one.")?;
        }
        let items = looked.progress.items();
        let left = items.iter().filter(|i| matches!(i.state, State::Left));
        if let Some(rest) = automatic::rest(&facts, left.count()) {
            shell.say(&rest)?;
        }
        for note in &done.notes {
            shell.say(note)?;
        }
        if let Some(line) = facts.cron() {
            shell
                .say("Add this line with crontab -e, because this system starts jobs with cron:")?;
            shell.say(&line)?;
        }
    }
    done.failed.map_or(Ok(()), |why| bail!(why))
}
fn has_agents(repo: &Path) -> bool {
    let agent = |t: &git::Tree| matches!(t.owner, Owner::Codex | Owner::Claude);
    git::list(repo).is_ok_and(|mut trees| trees.any(|t| t.is_ok_and(|t| agent(&t))))
}
fn names(auto: &Auto) -> String {
    let all: BTreeSet<_> = auto.projects.iter().map(|p| project(&p.repo)).collect();
    all.into_iter().collect::<Vec<_>>().join(", ")
}
impl Plan {
    fn look(
        w: &World,
        facts: &Facts,
        auto: &Auto,
        adds: &[PathBuf],
        shown: &Arc<Progress>,
    ) -> Self {
        let _shown = progress::show(shown);
        let plan = Mutex::new(Self {
            auto: auto.clone(),
            goes: vec![],
            waits: others(facts, adds),
            problems: vec![],
            older: Older::default(),
        });
        let held = || plan.lock().unwrap_or_else(PoisonError::into_inner);
        let each = |step| match step {
            Step::Total(_) => {}
            Step::Goes(goes) => held().goes.push(goes),
            Step::Waits(w) => drop(held().waits.insert(w.tree.id(), w)),
            Step::Problem(text) => held().problems.push(text),
        };
        let stop = &shown.stop;
        let look = automatic::look(w, &facts.state, auto, adds, (w.now)(), stop, &each);
        let (auto, older) = look;
        let mut plan = plan.into_inner().unwrap_or_else(PoisonError::into_inner);
        plan.goes.sort_by_key(|g| Reverse(g.bytes));
        (plan.auto, plan.older) = (auto, older);
        plan
    }
    fn write(&self, w: &World, shell: &mut Shell) -> Result<()> {
        let size = self.goes.iter().map(|g| g.bytes).sum();
        shell.say(&match self.goes.len() {
            0 => "\nGoes now: nothing".into(),
            n => format!("\nGoes now: {} · {}", worktrees(n), bytes(size)),
        })?;
        let wide = self.goes.iter().map(|g| name(&g.tree).width()).max();
        for g in &self.goes {
            let (name, wide) = (name(&g.tree), wide.unwrap_or(0));
            let quiet = days((w.now)().saturating_sub(g.latest) / DAY);
            shell.say(&format!(
                "  {name}{}  {:>9}   merged   quiet {quiet}",
                " ".repeat(wide - name.width()),
                bytes(g.bytes)
            ))?;
        }
        if !self.waits.is_empty() {
            shell.say(&summary(&self.waits.values().cloned().collect::<Vec<_>>()))?;
        }
        for text in &self.problems {
            shell.say(text)?;
        }
        let older = self.older.texts(&self.auto);
        if !older.is_empty() {
            shell.say("")?;
        }
        for text in older {
            shell.say(&text)?;
        }
        shell.say(&format!(
            "\nAfter that, every hour: Claude Code and Codex worktrees that are merged, unused and quiet for {}.\nBranches stay. Test reports and other extra files are copied for {}. A worktree with a .env file or a database waits for you.",
            days(self.auto.days),
            days(copies::limit(&w.dir)?),
        ))
    }
    fn json(&self, w: &World, on: bool, changed: bool) -> serde_json::Value {
        let now = (w.now)();
        let goes = self.goes.iter().map(|g| {
            serde_json::json!({
                "path": g.tree.path, "project": g.tree.repo, "branch": g.tree.branch,
                "bytes": g.bytes, "quiet_days": now.saturating_sub(g.latest) / DAY,
            })
        });
        serde_json::json!({
            "schema": 1, "on": on, "changed": changed, "days": self.auto.days,
            "projects": self.auto.projects.iter().map(|p| &p.repo).collect::<Vec<_>>(),
            "goes": goes.collect::<Vec<_>>(),
            "waiting": self.waits.values().map(waiting).collect::<Vec<_>>(),
            "problems": self.problems,
            "replaces": self.older.rules.iter().map(|r| &r.id).collect::<Vec<_>>(),
            "hooks": self.older.hooks.iter().map(|h| serde_json::json!({
                "path": h.path, "removes": h.edit.is_ok(), "lines": h.lines,
            })).collect::<Vec<_>>(),
        })
    }
}
fn waiting(w: &Waiting) -> serde_json::Value {
    serde_json::json!({
        "path": w.tree.path, "project": w.tree.repo, "branch": w.tree.branch,
        "code": w.code, "reason": w.text,
    })
}

pub fn off(w: &World, shell: &mut Shell, everything: bool) -> Result<()> {
    ensure!(
        !everything || shell.person(w) && !shell.json,
        "Only you can delete Botmop's history. Run this in your own terminal"
    );
    let facts = Facts::read(w)?;
    let (mut left, mut whole) = (0, true);
    // An earlier `off` may have left something to finish.
    let open = |r: &Receipt| r.auto() && (r.pending() || copies::unfinished(&w.dir, r));
    let open = facts.state.receipts.iter().any(open) || automatic::idle_hooks(w, &facts.state);
    if facts.auto().is_some() || facts.job.is_some() || open {
        let what = "Turning off automatic cleanup";
        let off = live::work(shell.live, what, &Arc::default(), || automatic::turn_off(w))?;
        if shell.json {
            shell.json(&serde_json::json!({
                "schema": 1, "on": false, "put_back": off.back, "held": off.held, "cron": off.cron,
                "notes": off.notes,
            }))?;
        } else {
            shell.say(&off.lines().join("\n"))?;
        }
        (left, whole) = (off.left, off.whole());
    } else if shell.json {
        shell.json(&serde_json::json!({
            "schema": 1, "on": false, "put_back": 0, "held": [], "cron": null, "notes": [],
        }))?;
    } else {
        shell.say("Automatic cleanup is off.")?;
    }
    let state = journal::load(&w.dir)?;
    let old = state.rules.len() + state.queue.len();
    if old > 0 && !everything && !shell.json {
        shell.say("Rules and folders you approved before still count. See botmop status.")?;
    }
    ensure!(left == 0, "Some worktrees are still set aside");
    ensure!(whole, "Some worktrees came back without all of their files");
    if everything { erase(w, shell) } else { Ok(()) }
}
/// Delete what Botmop keeps about this computer.
fn erase(w: &World, shell: &mut Shell) -> Result<()> {
    let mut j = open(w)?;
    // One that is back without all of its local files is named below.
    let partly = |r: &Receipt| copies::partly_back(&j.dir, r);
    let pending = j.data.receipts.iter();
    let pending = pending.filter(|r| r.pending() && !partly(r)).count();
    ensure!(
        pending == 0,
        "Botmop still holds {} that it moved aside. Restore or discard them first. See botmop history",
        count(pending, "folder", "folders")
    );
    let mut all = j.data.receipts.iter();
    if let Some(r) = all.find(|r| copies::unfinished(&j.dir, r) || partly(r)) {
        bail!(
            "{} came back without all of its local files. Botmop still has a copy. Get them with botmop restore {}, or give them up with botmop discard {1}",
            name(&r.tree),
            r.id,
        );
    }
    let kept = copies::list(&j.dir)?.kept;
    let size = kept.iter().map(|(_, c)| c.bytes()).sum();
    let rules = match j.data.rules.len() {
        0 => String::new(),
        n => format!(" {},", count(n, "rule", "rules")),
    };
    let copies = match kept.len() {
        0 => String::new(),
        n => format!(
            " and {} of local files ({})",
            count(n, "copy", "copies"),
            bytes(size)
        ),
    };
    shell.say(&format!(
        "\nThis deletes Botmop's settings,{rules} its history of {}{copies}.\nBotmop can't bring back a removed worktree after that. No undo.",
        count(j.data.receipts.len(), "cleanup", "cleanups"),
    ))?;
    if !(shell.ask)("DELETE")? {
        return Ok(());
    }
    // What Git refuses now can go later, while the history still names it.
    for line in maintenance::forget(&j.data)
        .context("Nothing was deleted, because Git refused a step. Try again")?
    {
        shell.say(&line)?;
    }
    let cron = Job::load(&j.dir).filter(|job| job.kind == Kind::Cron);
    w.system.remove(&j.dir)?;
    if let Some(job) = cron {
        shell.say("Delete this line with crontab -e:")?;
        shell.say(&job.cron())?;
    }
    // Without rules, nothing needs the hooks.
    j.data.rules.clear();
    for note in automatic::drop_hooks(w, &mut j) {
        shell.say(&note)?;
    }
    let left = j.erase()?;
    for path in &left {
        shell.say(&format!("Left {}, which isn't Botmop's", human_path(path)))?;
    }
    shell.say("Deleted. The branches and your worktrees are still there.")
}

/// What `botmop status` says about automatic cleanup, line by line.
pub fn status(facts: &Facts) -> Vec<String> {
    let Some(auto) = facts.auto() else {
        return vec!["Automatic cleanup is off. Turn it on with botmop on.".into()];
    };
    let now = facts.now;
    let mut lines = vec![
        format!("Automatic cleanup is on for {}.", names(auto)),
        String::new(),
    ];
    if let (Some(text), Some(fix)) = (&facts.trouble, facts.fix()) {
        lines.insert(1, format!("{text} {fix} with botmop on."));
    }
    let by = auto.by.as_ref().map(|by| format!(" by {by}"));
    let mut row = |name: &str, value: String| lines.push(format!("{name:<13}{value}"));
    row(
        "Turned on",
        format!("{}{}", clock::when(auto.since, now), by.unwrap_or_default()),
    );
    let longer = auto.projects.iter().filter_map(|p| {
        let own = p.days.filter(|own| *own > auto.days)?;
        Some(format!(", {} {}", project(&p.repo), days(own)))
    });
    let longer = longer.collect::<String>();
    row(
        "Waits for",
        format!("{} without use{longer}", days(auto.days)),
    );
    row(
        "Last run",
        match &facts.last {
            Some(c) => format!("{}   {}", clock::when(c.at, now), did(c)),
            None => "Not yet".into(),
        },
    );
    row("Next run", facts.next_run());
    let removed = facts.removed();
    if !removed.is_empty() {
        let size = removed.iter().filter_map(|r| r.bytes).sum();
        let text = format!("{} · {}", worktrees(removed.len()), bytes(size));
        row("Removed", text);
    }
    let aside = facts.aside();
    if !aside.is_empty() {
        lines.push(String::new());
        lines.push(set_aside(facts, &aside));
        for r in &aside {
            let (id, name) = (&r.id, name(&r.tree));
            lines.push(format!("  {name}   botmop restore {id}"));
        }
    }
    let partly = facts.partly_back();
    if let Some(text) = automatic::incomplete(&partly) {
        lines.extend([String::new(), text]);
        for r in &partly {
            let (id, name) = (&r.id, name(&r.tree));
            lines.push(format!("  {name}   botmop restore {id}"));
        }
    }
    let waiting = facts.last.as_ref().map_or(&[][..], |c| &c.waiting);
    if !waiting.is_empty() {
        lines.extend([String::new(), "Waiting".into()]);
        let wide = waiting.iter().map(|w| name(&w.tree).width()).max();
        for w in waiting {
            let (name, wide) = (name(&w.tree), wide.unwrap_or(0));
            let kept = facts.state.pins.contains(&w.tree.id());
            let why = if kept {
                "Kept by you".into()
            } else {
                waits(w).0
            };
            let gap = " ".repeat(wide - name.width());
            lines.push(format!("  {name}{gap}   {why}"));
        }
    }
    if let Some(line) = facts.cron() {
        let text = "Add this line with crontab -e, because this system starts jobs with cron:";
        lines.extend([String::new(), text.into(), line]);
    }
    lines
}
/// The same for scripts.
pub fn status_json(facts: &Facts) -> serde_json::Value {
    let Some(auto) = facts.auto() else {
        return serde_json::json!({"on": false});
    };
    let aside = facts.aside();
    let aside = aside.iter().map(|r| {
        serde_json::json!({
            "receipt": r.id, "path": r.tree.path, "bytes": r.bytes, "deleted_at": facts.deletion(r),
            "unconfirmed": r.unsure,
        })
    });
    let partly = facts.partly_back();
    let partly = partly
        .iter()
        .map(|r| serde_json::json!({"receipt": r.id, "path": r.tree.path}));
    let removed = facts.removed();
    let all = facts.last.iter().flat_map(|c| &c.waiting);
    serde_json::json!({
        "on": true, "since": auto.since, "by": auto.by, "days": auto.days,
        "projects": auto.projects.iter().map(|p| &p.repo).collect::<Vec<_>>(),
        "last_run": facts.last.as_ref().map(|c| c.at),
        "next_run": facts.next(),
        "problem": facts.trouble,
        "removed": removed.len(),
        "removed_bytes": removed.iter().filter_map(|r| r.bytes).sum::<u64>(),
        "set_aside": aside.collect::<Vec<_>>(),
        "partly_back": partly.collect::<Vec<_>>(),
        "waiting": all.map(waiting).collect::<Vec<_>>(),
    })
}

const SCRIPTS: &str = "scripts.json";
/// Since when agents and scripts may turn automatic cleanup on.
pub fn scripts_allowed(dir: &std::path::Path) -> Option<u64> {
    let saved = botmop::disk::read(&dir.join(SCRIPTS), 1024).ok()?;
    serde_json::from_slice::<Option<u64>>(&saved).ok().flatten()
}
/// Show or change that.
pub fn scripts(w: &World, shell: &mut Shell, allow: Option<bool>) -> Result<()> {
    match allow {
        Some(true) => {
            ensure!(
                shell.person(w) && !shell.json,
                "Only you can allow this. Run it in your own terminal"
            );
            shell.say("Let agents and scripts turn on automatic cleanup with botmop on --yes.\nIt still removes only merged, unused worktrees, and branches stay.")?;
            if !(shell.ask)("ALLOW")? {
                return Ok(());
            }
            let j = open(w)?;
            journal::store(&j.dir, SCRIPTS, &Some((w.now)()))?;
        }
        Some(false) => {
            let j = open(w)?;
            journal::store(&j.dir, SCRIPTS, &None::<u64>)?;
        }
        None => {}
    }
    let since = scripts_allowed(&w.dir);
    if shell.json {
        return shell
            .json(&serde_json::json!({"schema": 1, "allowed": since.is_some(), "since": since}));
    }
    shell.say(&match since {
        Some(at) => format!(
            "Agents and scripts may turn on automatic cleanup, since {}.",
            clock::when(at, (w.now)())
        ),
        None => "Only you can turn on automatic cleanup.".into(),
    })
}

#[cfg(test)]
mod tests;
