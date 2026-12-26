#[macro_use]
mod print;

mod automatic;
mod commands;
mod console;
mod live;
#[cfg(test)]
mod sample;
mod setup;
mod ui;

use anyhow::{Context, Result, ensure};
use automatic::Facts;
use botmop::removal::Method;
use botmop::{
    arrival,
    artifact::Kind,
    clock::Awake,
    copies, disk, git,
    inventory::{Options, Scan},
    job,
    journal::{self, Action, Agents, Check, Event, Journal, Rule, Target},
    maintenance::{self, System},
    policy::{self, DAY},
    progress::{self, Progress},
    projects,
    provider::{self, Github, Provider, Remote},
    report::{self, Channel},
    safe, signals,
};
use clap::{Args, CommandFactory, Parser, Subcommand};
use live::Shown;
use std::{
    collections::BTreeSet,
    io::{self, IsTerminal, Read, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Parser, Debug)]
#[command(
    version,
    about = "Reclaim space from idle Git worktrees",
    after_help = "botmop              Browse worktrees. Enter opens one, c reviews folders, w reviews removal.\nbotmop clean        Preview a batch. Add --yes, --repo and --trash or --delete to apply it.\nbotmop on           Clean up finished Codex and Claude Code worktrees every hour."
)]
struct Cli {
    /// Limit discovery to this repository. Repeat for multiple repositories.
    #[arg(long, global = true, value_name = "DIR")]
    repo: Vec<PathBuf>,
    /// Print structured output without prompting.
    #[arg(long, global = true)]
    json: bool,
    /// Use a scrollback-friendly report without color or cursor movement.
    #[arg(long, global = true)]
    plain: bool,
    /// Keep live status and progress without animated frames.
    #[arg(long, global = true)]
    no_motion: bool,
    #[command(flatten)]
    browse: Scope,
    #[command(flatten)]
    removal: Removal,
    /// Include folders that need to wait for an app to quit in the review.
    #[arg(long)]
    when_quiet: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}
#[derive(Args, Debug, Default, PartialEq)]
struct Scope {
    /// Minimum days since the last local activity (default 3).
    #[arg(long, value_parser=clap::value_parser!(u64).range(1..=3650))]
    days: Option<u64>,
    /// Include verified installations that may require a download to rebuild.
    #[arg(long)]
    downloads: bool,
    /// Limit the preview to these types of output.
    #[arg(long, value_enum, value_delimiter = ',')]
    kind: Vec<Kind>,
    /// Limit the preview to an exact checkout-relative output directory.
    #[arg(long, value_name = "RELATIVE")]
    path: Vec<PathBuf>,
}
#[derive(Subcommand, Debug)]
enum Cmd {
    /// Show or change the default for future output cleanup.
    Config {
        #[command(subcommand)]
        setting: Setting,
    },
    /// Report storage by linked checkout. No changes.
    Scan(Scope),
    /// Show what can be cleaned now and why other folders stay.
    Plan {
        #[command(flatten)]
        scope: Scope,
        /// Make the read-only intent explicit.
        #[arg(long)]
        preview: bool,
        /// Select the largest eligible paths until the estimate meets this goal.
        #[arg(long,value_name="SIZE",value_parser=parse_size)]
        free: Option<u64>,
    },
    /// Unattended output cleanup. Preview unless --yes is given.
    Clean {
        #[command(flatten)]
        removal: Removal,
        #[command(flatten)]
        scope: Scope,
        /// Show the report only.
        #[arg(long)]
        preview: bool,
        /// Apply once without prompting. Requires --repo and --trash or --delete.
        #[arg(long, conflicts_with = "preview")]
        yes: bool,
        /// Also queue folders that wait for an app to quit, for up to 24 hours.
        #[arg(long)]
        when_quiet: bool,
    },
    /// Show the files and checks behind a worktree ID.
    Explain { id: String },
    /// Turn on automatic cleanup of finished Codex and Claude Code worktrees.
    On {
        /// Cover only this project. Repeat for more. The default is all of them.
        #[arg(long, value_name = "DIR")]
        project: Vec<PathBuf>,
        /// Required quiet days, at least three (default 3).
        #[arg(long, value_parser=clap::value_parser!(u64).range(3..=3650))]
        days: Option<u64>,
        /// Say yes to the list. An agent or a script needs your permission,
        /// see botmop config scripts.
        #[arg(long)]
        yes: bool,
    },
    /// Turn automatic cleanup off and put back what is set aside.
    Off {
        /// Also delete Botmop's settings, history and copies of local files.
        #[arg(long)]
        everything: bool,
    },
    /// Set up a rule for one repository. No files are removed.
    Init {
        /// List detected roots and existing rules without prompting.
        #[arg(long)]
        preview: bool,
    },
    /// Preview, enable or revoke a repository rule.
    Auto {
        #[command(subcommand)]
        rule: Auto,
    },
    /// Process approved rules and queued items once.
    Run,
    /// Show automatic cleanup, rules and what waits. Fails when cleanup does.
    Status,
    /// Print the receipt log, including interrupted operations.
    History,
    /// Protect one worktree and cancel its queued cleanup.
    Keep { id: String },
    /// Remove a Botmop pin.
    Unkeep { id: String },
    /// Clear sessions that crashed or never reported their end.
    ClearSessions { id: String },
    /// Stop cleanup and cancel queued items. Staged worktrees stay held.
    Pause,
    /// Restart observation for existing rules.
    Resume,
    /// Recover a folder from Trash, undo a staged move or recover a checkout.
    Restore { receipt: String },
    /// Delete a folder that an unfinished cleanup left behind, or the copy of
    /// a removed worktree's local files. No undo.
    Discard { receipt: String },
    /// Record a session lifecycle event from JSON on stdin.
    Hook,
    /// Print a macOS launch agent for hourly checks.
    Launchd,
    /// Print a Linux systemd user unit for hourly checks.
    Systemd {
        #[arg(value_enum)]
        unit: Unit,
    },
    /// Write completion definitions to stdout.
    Completions { shell: clap_complete::Shell },
}
#[derive(Args, Debug)]
struct Grant {
    /// Dedicated directory containing linked worktrees.
    #[arg(long)]
    root: PathBuf,
    /// Show the scope without granting permission (default).
    #[arg(long, conflicts_with = "enable")]
    preview: bool,
    /// Request approval at the terminal.
    #[arg(long)]
    enable: bool,
}
#[derive(Subcommand, Debug)]
enum Auto {
    /// Discard verified outputs after an observed quiet period.
    Outputs {
        #[command(flatten)]
        removal: Removal,
        #[command(flatten)]
        grant: Grant,
        /// Exact relative path in each checkout. Repeat for more paths.
        #[arg(long, required = true)]
        path: Vec<PathBuf>,
        /// Required quiet days, at least three.
        #[arg(long, default_value="3",value_parser=clap::value_parser!(u64).range(3..=3650))]
        days: u64,
        /// Include supported reinstallable packages and browsers.
        #[arg(long)]
        downloads: bool,
    },
    /// Remove clean worktrees after their work is merged. Branches stay.
    Merged {
        #[command(flatten)]
        grant: Grant,
        /// Accept a merge into the target branch on this computer, without a
        /// pull request. It has to stay there for three days.
        #[arg(long)]
        local: bool,
        /// Trusted destination branch.
        #[arg(long, default_value = "main")]
        base: String,
        /// Source branch prefix, such as agent/.
        #[arg(long, required_unless_present = "any_branch")]
        prefix: Option<String>,
        /// With --agents, cover every branch, whatever its name.
        #[arg(long, requires = "agents", conflicts_with = "prefix")]
        any_branch: bool,
        /// Include already merged branches in this observation period.
        #[arg(long)]
        include_existing: bool,
        /// Cover Codex and Claude Code worktrees instead of ordinary ones.
        #[arg(long)]
        agents: bool,
        /// Copy ignored files that Botmop can't verify, then remove them with
        /// the worktree. botmop config copies says how long the copy stays.
        #[arg(long)]
        copy_ignored: bool,
        /// Required quiet days with --agents, at least three (default 3).
        #[arg(long, requires = "agents", value_parser=clap::value_parser!(u64).range(3..=3650))]
        days: Option<u64>,
    },
    /// Revoke one rule and freeze its pending retirements.
    Disable { id: String },
}

#[derive(Subcommand, Debug)]
enum Setting {
    /// Choose Trash or permanent deletion. Existing jobs keep their approved method.
    Deletion {
        #[arg(value_enum)]
        method: Option<Method>,
    },
    /// List or add folders that hold your projects. Botmop always checks ~/dev.
    Folders {
        /// Search these folders and up to two levels below them.
        #[arg(value_name = "DIR")]
        dirs: Vec<PathBuf>,
        /// Stop searching these folders.
        #[arg(long, requires = "dirs")]
        remove: bool,
    },
    /// Show or change how long to keep the local files of removed worktrees.
    Copies {
        /// Delete each copy after this many days (default 30).
        #[arg(long, value_parser=clap::value_parser!(u64).range(1..=3650))]
        days: Option<u64>,
    },
    /// Show or change whether agents and scripts may turn on automatic cleanup.
    Scripts {
        #[arg(value_enum)]
        change: Option<Scripts>,
    },
    /// Send scheduled cleanup reports to a Discord or Fluxer channel.
    Reports {
        /// Stop sending reports and forget the webhook address.
        #[arg(long)]
        remove: bool,
    },
}
#[derive(Clone, Copy, Debug, PartialEq, clap::ValueEnum)]
enum Scripts {
    /// Let botmop on --yes work there. You confirm this in a terminal.
    Allow,
    /// Take that back.
    Deny,
}
#[derive(Args, Debug, Default)]
struct Removal {
    /// Move outputs to macOS Trash. Space returns when Trash is emptied.
    #[arg(long, conflicts_with = "delete")]
    trash: bool,
    /// Permanently remove outputs without sending them to Trash.
    #[arg(long)]
    delete: bool,
}
impl Removal {
    fn explicit(&self) -> Option<Method> {
        if self.trash {
            Some(Method::Trash)
        } else if self.delete {
            Some(Method::Permanent)
        } else {
            None
        }
    }
}
/// Quiet days for a rule with --agents that doesn't name any.
const AGENT_DAYS: u64 = 3;
fn parse_size(s: &str) -> std::result::Result<u64, String> {
    let s = s.to_ascii_uppercase();
    let n = s.bytes().take_while(u8::is_ascii_digit).count();
    let unit = match &s[n..] {
        "B" | "" => 1,
        "KB" => 1000,
        "MB" => 1_000_000,
        "GB" => 1_000_000_000,
        "TB" => 1_000_000_000_000,
        _ => return Err("use a whole number with KB, MB, GB or TB".into()),
    };
    s[..n]
        .parse::<u64>()
        .ok()
        .and_then(|v| v.checked_mul(unit))
        .filter(|v| *v > 0)
        .context("expected a positive size such as 2GB")
        .map_err(|e| e.to_string())
}
fn tty() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}
fn confirm(phrase: &str) -> Result<bool> {
    ensure!(tty(), "approval requires a terminal");
    print!("\nType {phrase} to confirm, or press return to cancel  ");
    print::Out.flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    if input.trim() == phrase {
        Ok(true)
    } else {
        println!("Cancelled. No changes.");
        Ok(false)
    }
}
fn json(v: &impl serde::Serialize) -> Result<()> {
    let mut out = io::BufWriter::new(print::Out);
    serde_json::to_writer(&mut out, v)?;
    writeln!(out)?;
    Ok(out.flush()?)
}
fn write_log(log: &[String], structured: bool) -> Result<()> {
    if structured {
        return json(&serde_json::json!({"schema":1,"events":log}));
    }
    let home = std::env::home_dir().map(|p| format!("{}/", p.display()));
    for line in log {
        let line = safe(line);
        println!(
            "{}",
            home.as_ref()
                .map_or_else(|| line.clone(), |h| line.replace(h, "~/"))
        );
    }
    Ok(())
}
/// The repositories to scan: the ones named, or else every one Botmop finds.
/// `progress` hears how many there are so far.
fn repos(named: &[PathBuf], progress: &mut dyn FnMut(usize)) -> Result<projects::Found> {
    if named.is_empty() {
        return projects::find(&journal::location()?, progress);
    }
    let repos = named.iter().map(|p| git::primary(p));
    Ok(projects::Found {
        repos: repos.collect::<Result<_>>()?,
        ..Default::default()
    })
}
/// List the worktrees Botmop can read and mention the others.
fn worktrees(repo: &Path) -> Result<Vec<git::Tree>> {
    let mut trees = vec![];
    for tree in git::list(repo)? {
        match tree {
            Ok(tree) => trees.push(tree),
            Err(e) => eprintln!("Skipped · {}", safe(&e.to_string())),
        }
    }
    Ok(trees)
}
fn show(cli: &Cli) -> Result<()> {
    let apply = matches!(cli.cmd, Some(Cmd::Clean { yes: true, .. }));
    if let Some(Cmd::Clean {
        yes: true, removal, ..
    }) = &cli.cmd
    {
        ensure!(!cli.repo.is_empty(), "clean --yes requires --repo DIR");
        removal
            .explicit()
            .context("clean --yes requires --trash or --delete")?
            .supported()?;
    }
    let scope = match &cli.cmd {
        Some(Cmd::Scan(s) | Cmd::Clean { scope: s, .. } | Cmd::Plan { scope: s, .. }) => s,
        _ => &cli.browse,
    };
    let options = Options {
        days: scope.days.unwrap_or(3),
        unattended: matches!(cli.cmd, Some(Cmd::Clean { .. })),
        downloads: scope.downloads,
        reading: scope.downloads,
        kinds: scope.kind.clone(),
        paths: scope.path.clone(),
        carried: false,
        at: botmop::now(),
    };
    let dir = journal::location()?;
    let state = journal::load(&dir)?;
    let interactive = ui::enabled(cli) && !matches!(cli.cmd, Some(Cmd::Clean { .. }));
    if interactive && cli.cmd.is_none() && cli.repo.is_empty() {
        setup::offer_folders(&dir)?;
    }
    let color = interactive && std::env::var_os("NO_COLOR").is_none();
    let progress = interactive && io::stderr().is_terminal();
    let width = crossterm::terminal::size().map_or(80, |s| s.0 as usize);
    // The scan runs on its own, so the screen keeps drawing and reading keys.
    let named = cli.repo.clone();
    let scan = || {
        let named = named.clone();
        let options = Options {
            at: botmop::now(),
            ..options.clone()
        };
        let state = journal::load(&journal::location()?)?;
        let find = move |progress: &mut dyn FnMut(usize)| repos(&named, progress);
        Ok(Scan::start(find, options, state))
    };
    let mut report = if interactive && cli.cmd.is_none() {
        if let Some(method) = cli.removal.explicit() {
            method.supported()?;
        }
        let start = ui::Start {
            saved: state.default_method,
            explicit: cli.removal.explicit(),
            when_quiet: cli.when_quiet,
            world: Some(automatic::World::here(dir.clone())?),
        };
        match ui::browse(&scan, !cli.no_motion, start)? {
            ui::Outcome::Quit(rest) => {
                // The window may be gone.
                for line in rest.iter().flat_map(|text| text.lines()) {
                    writeln!(io::stdout(), "{}", safe(line)).ok();
                }
                return Ok(());
            }
            ui::Outcome::Clean(approved, at) => {
                return execute_batch(approved, at, options.days, cli);
            }
            ui::Outcome::Remove(plans, at) => {
                return remove(plans, at, !cli.no_motion);
            }
            ui::Outcome::Empty(report) => report,
        }
    } else if progress {
        match ui::progress::watch(scan()?, !cli.no_motion)? {
            Some(report) => report,
            None => return Ok(()),
        }
    } else {
        let scan = scan()?;
        let progress = scan.progress.clone();
        let shown = Shown::here(cli.json, cli.plain || cli.no_motion);
        live::watch(shown, "Checking worktrees", &progress, || scan.wait())?
    };
    let plan = matches!(cli.cmd, Some(Cmd::Clean { .. } | Cmd::Plan { .. }));
    // A report names the worktrees whose commits the main branch lacks. The
    // commands that only look a worktree up by ID have no use for that.
    match &cli.cmd {
        Some(Cmd::Explain { id }) => {
            let mut row = report.find(id)?.clone();
            row.history = row.tree.history().ok().flatten();
            if cli.json {
                return json(&serde_json::json!({"schema":1,"row":row}));
            }
            console::detail(&row, report.scanned_at);
            return Ok(());
        }
        Some(Cmd::Keep { .. } | Cmd::Unkeep { .. } | Cmd::ClearSessions { .. }) => {}
        _ if apply => {}
        _ => report.read_commits(),
    }
    match &cli.cmd {
        Some(Cmd::Keep { id } | Cmd::Unkeep { id }) => {
            let id = report.find(id)?.id.clone();
            let mut j = Journal::open(journal::location()?)?;
            let action = if matches!(cli.cmd, Some(Cmd::Keep { .. })) {
                j.data.pins.insert(id.clone());
                j.data.freeze(Some(&id));
                "Protected"
            } else {
                ensure!(
                    !cli.json && confirm(&format!("UNKEEP {id}"))?,
                    "pin unchanged"
                );
                j.data.pins.remove(&id);
                "Unpinned"
            };
            j.save()?;
            return write_log(&[format!("{action} {id}")], cli.json);
        }
        Some(Cmd::ClearSessions { id }) => {
            let tree = &report.find(id)?.tree;
            let id = tree.id();
            ensure!(
                state.active(tree),
                "no open sessions recorded in this worktree"
            );
            println!(
                "{}\nMake sure that no agent is still working here.",
                console::human_path(&tree.path)
            );
            ensure!(
                !cli.json && confirm(&format!("CLEAR {id}"))?,
                "sessions unchanged"
            );
            let mut j = Journal::open(journal::location()?)?;
            ensure!(
                j.data.sessions.get(&tree.path) == state.sessions.get(&tree.path),
                "another session started, so nothing was cleared"
            );
            j.data.clear_sessions(tree, botmop::now());
            j.save()?;
            return write_log(&[format!("Cleared sessions in {id}")], false);
        }
        Some(Cmd::Plan {
            free: Some(goal), ..
        }) => {
            let targets = report.targets("ready");
            let volumes: BTreeSet<_> = targets.iter().map(|t| t.root_id.dev).collect();
            ensure!(volumes.len() <= 1, "choose one volume with --repo");
            let mut total = 0;
            let mut selected = vec![];
            for target in targets {
                if total >= *goal {
                    break;
                }
                selected.push(target);
                total = Target::together(&selected);
            }
            let short = goal.saturating_sub(total);
            if cli.json {
                return json(
                    &serde_json::json!({"schema":1,"goal_bytes":goal,"estimate_bytes":total,"shortfall_bytes":short,"targets":selected,"warnings":report.warnings}),
                );
            }
            println!(
                "{} goal    {} estimated    {} short",
                console::bytes(*goal),
                console::bytes(total),
                console::bytes(short)
            );
            console::print_targets(&selected);
            for warning in report.warnings {
                eprintln!("{}", safe(&warning))
            }
            return Ok(());
        }
        _ => {}
    }
    if let Some(Cmd::Clean {
        removal,
        yes,
        when_quiet,
        ..
    }) = &cli.cmd
    {
        if *yes {
            let ready = report.targets("ready");
            let waiting = if *when_quiet {
                report.targets("app_open")
            } else {
                vec![]
            };
            for row in &report.rows {
                let unseen = |code: &&String| ["incomplete", git::NESTED].contains(&code.as_str());
                if let Some(code) = row.reasons.iter().find(unseen) {
                    let why = policy::describe(code);
                    report
                        .warnings
                        .push(format!("{} · incomplete worktree scan · {why}", row.id));
                }
            }
            if !report.warnings.is_empty() {
                if cli.json {
                    json(&serde_json::json!({"schema":1,"events":[],"warnings":report.warnings}))?;
                } else {
                    for warning in &report.warnings {
                        eprintln!("{}", safe(warning));
                    }
                }
                anyhow::bail!("Scan incomplete. No folders were cleaned.");
            }
            if ready.is_empty() && waiting.is_empty() {
                return write_log(&["No eligible folders.".into()], cli.json);
            }
            let method = removal.explicit().context("choose --trash or --delete")?;
            return execute_batch(
                ui::Approved {
                    ready,
                    waiting,
                    method,
                    remember: false,
                },
                report.scanned_at,
                options.days,
                cli,
            );
        }
        if cli.json {
            let mut value = serde_json::to_value(&report)?;
            value["method"] = serde_json::to_value(removal.explicit())?;
            return json(&value);
        }
        println!("Preview only. Use --yes with --repo and --trash or --delete to apply.");
    }
    if cli.json {
        return json(&report);
    }
    console::report(&report, plan, width, color);
    if cli.repo.is_empty() && projects::saved(&dir).is_ok_and(|s| s.is_none()) {
        setup::mention_folders(&projects::suggest(&dir));
    }
    Ok(())
}
/// Remove the worktrees that someone reviewed.
fn remove(plans: Vec<maintenance::Checkout>, at: u64, motion: bool) -> Result<()> {
    let mut j = Journal::open(journal::location()?)?;
    let host = maintenance::WithoutApps(&System);
    let count = plans.len();
    // Copies get old without a schedule too.
    let mut said = copies::expire(&j.dir, &j.data.receipts, botmop::now())?;
    let days = console::days(copies::limit(&j.dir)?);
    let items = plans.iter().map(maintenance::Checkout::item).collect();
    let progress = Arc::new(Progress::new(items));
    let words = ui::progress::Words {
        head: "Remove worktrees",
        title: format!("Removing {}", automatic::worktrees(count)),
        safe: format!("Branches stay. So do copies of local files, for {days}."),
    };
    let mut failures = 0;
    let mut done = 0;
    let each = || -> Result<()> {
        for (i, plan) in plans.into_iter().enumerate() {
            if progress.stopping() {
                break;
            }
            let now = botmop::now();
            ensure!(
                (at..=at + 900).contains(&now),
                "Preview expired. Start a new scan for the remaining worktrees."
            );
            let title = format!("[{}/{count}] {}", i + 1, console::human_path(plan.path()));
            match maintenance::remove_checkout(&mut j, plan, &host, now) {
                Ok(id) => {
                    said.push(title);
                    said.push(format!("Removed · Recover it with botmop restore {id}"));
                    if let Some(kept) = copies::load(&j.dir, &id)? {
                        said.push(format!("Kept {} for {days}", console::local_files(&kept)));
                    }
                    let gone = j.data.receipts.iter().find(|r| r.id == id);
                    said.extend(gone.and_then(|r| maintenance::missing(&r.unsure, true)));
                }
                Err(e) if e.to_string() == progress::STOPPED => break,
                Err(e) => {
                    failures += 1;
                    said.push(title);
                    said.push(format!("Stays · {e:#}"));
                }
            }
            done += 1;
            if j.usable().is_err() {
                break;
            }
        }
        Ok(())
    };
    let hold = signals::hold();
    let ended = ui::progress::clean(motion, &words, &progress, || {
        let _shown = progress::show(&progress);
        each()
    });
    drop(hold);
    if ended.is_ok() && done < count {
        let left = count - done;
        said.push(format!("Stopped. {left} of {count} stay as they were."));
    }
    // The screen is gone now, so this stays in the terminal.
    for line in said {
        writeln!(io::stdout(), "{}", safe(&line)).ok();
    }
    ended?;
    ensure!(
        failures == 0,
        "{failures} of {count} had errors. See botmop history."
    );
    Ok(())
}
fn execute_batch(approved: ui::Approved, scanned_at: u64, days: u64, cli: &Cli) -> Result<()> {
    let ui::Approved {
        ready,
        waiting,
        method,
        remember,
    } = approved;
    let queued = waiting.len();
    let now = botmop::now();
    ensure!(
        (scanned_at..=scanned_at + 900).contains(&now),
        "Preview expired. Start a new scan."
    );
    let mut j = Journal::open(journal::location()?)?;
    if !waiting.is_empty() {
        maintenance::queue(&mut j, waiting, method, days, now)?;
    }
    let start = j.data.receipts.len();
    if remember {
        j.data.default_method = Some(method);
        j.save()?;
    }
    let interactive = cli.cmd.is_none() && ui::enabled(cli);
    let progress = Arc::new(Progress::default());
    let folders = automatic::count(ready.len(), "folder", "folders");
    let mut work = || {
        let control = maintenance::Control {
            stop: &progress.stop,
            each: &mut |_, _| {},
        };
        let reviewed = maintenance::WithoutApps(&System);
        let host: &dyn maintenance::Host = if interactive { &reviewed } else { &System };
        maintenance::clean_with(&mut j, &ready, method, days, host, now, control)
    };
    let mut log = if interactive && io::stderr().is_terminal() && !ready.is_empty() {
        let words = ui::progress::Words {
            head: "Clean folders",
            title: format!("Cleaning {folders}"),
            safe: match method {
                Method::Trash => "Everything stays in Trash until you empty it.",
                Method::Permanent => "Only the folders on this list go.",
            }
            .into(),
        };
        let _hold = signals::hold();
        ui::progress::clean(!cli.no_motion, &words, &progress, || {
            let _shown = progress::show(&progress);
            work()
        })
    } else {
        let shown = Shown::here(cli.json, cli.plain || cli.no_motion);
        live::work(shown, &format!("Cleaning {folders}"), &progress, work)
    }?;
    let new = &j.data.receipts[start..];
    let completed = new
        .iter()
        .filter(|r| matches!(r.phase, journal::Phase::Removed | journal::Phase::Trashed))
        .filter_map(|r| r.output.as_ref());
    let count = completed.clone().count();
    const SOME: &str = "Some selected folders could not be cleaned";
    if interactive {
        ui::receipts(&log, new, method, queued, remember)?;
        // A folder that someone changed meanwhile just stays. But Botmop fails
        // when it's the one that couldn't go on.
        ensure!(count == ready.len() || j.usable().is_ok(), SOME);
        return Ok(());
    }
    if queued > 0 {
        log.push(format!(
            "Queued {queued} folders. Run botmop run after quitting apps."
        ));
    }
    let bytes = Target::together(completed);
    write_log(&log, cli.json)?;
    if !cli.json {
        if method == Method::Trash {
            println!(
                "\n{} moved to Trash  ·  0 B reclaimed",
                console::bytes(bytes)
            );
            if count > 0 {
                println!("Find receipt IDs with botmop history. Undo with botmop restore <ID>.");
            }
        } else {
            let seen = new.iter().filter_map(|r| r.observed_delta);
            let observed = (seen.clone().count() > 0).then(|| seen.sum());
            let (summary, note) = console::freed(count, bytes, observed);
            println!("\n{summary}");
            if let Some(note) = note {
                println!("{note}");
            }
        }
    }
    ensure!(count == ready.len(), SOME);
    Ok(())
}
fn auto(cli: &Cli, auto: &Auto, mut form: Option<ui::Wizard>) -> Result<()> {
    if let Auto::Disable { id } = auto {
        let mut j = Journal::open(journal::location()?)?;
        ensure!(j.data.rules.iter().any(|r| r.id == *id), "unknown rule");
        j.data.rules.retain(|r| r.id != *id);
        j.data.watches.retain(|k, _| !k.starts_with(id));
        for r in &mut j.data.receipts {
            if r.retirement
                .as_ref()
                .is_some_and(|a| a.grant.as_ref() == Some(id))
                && r.phase == journal::Phase::Staged
            {
                r.phase = journal::Phase::Held;
            }
        }
        j.save()?;
        return write_log(&[format!("Disabled {id}")], cli.json);
    }
    ensure!(cli.repo.len() <= 1, "select a single repository");
    let repo = git::primary(cli.repo.first().map_or(Path::new("."), PathBuf::as_path))?;
    let grant = match auto {
        Auto::Outputs { grant, .. } | Auto::Merged { grant, .. } => grant,
        _ => unreachable!(),
    };
    if grant.enable && ui::enabled(cli) && form.is_none() {
        form = Some(ui::Wizard::open(console::human_path(&repo))?);
    }
    let root = grant.root.canonicalize()?;
    let root_id = disk::identity(&root)?.numbers();
    let repo_id = disk::identity(&repo.join(".git"))?.numbers();
    ensure!(
        disk::valid_path(&root)
            && !repo.starts_with(&root)
            && !root.starts_with(repo.join(".git"))
            && !journal::location()?.starts_with(&root)
            && !root.starts_with(journal::location()?),
        "choose a dedicated checkout root"
    );
    let trees = worktrees(&repo)?;
    let eligible: Vec<_> = trees
        .iter()
        .filter(|t| t.path.starts_with(&root) && t.path != root)
        .collect();
    let mut decision = None;
    let summary = match auto {
        Auto::Outputs {
            path,
            downloads,
            days,
            ..
        } => {
            for p in path {
                ensure!(
                    disk::valid_path(p)
                        && !p.is_absolute()
                        && Kind::at(p).is_some_and(|k| !k.download() || *downloads),
                    "unsupported path or missing --downloads"
                );
            }
            let Auto::Outputs { removal, .. } = auto else {
                unreachable!()
            };
            let saved = journal::load(&journal::location()?)?.default_method;
            if grant.enable {
                ensure!(tty() && !cli.json, "enabling a rule requires a terminal");
                let wizard = matches!(cli.cmd, Some(Cmd::Init { .. }));
                decision = if let Some(form) = form.as_mut()
                    && cfg!(target_os = "macos")
                    && removal.explicit().is_none()
                    && (wizard || saved.is_none())
                {
                    let scope = format!(
                        "{}  ·  {days} quiet days  ·  {}",
                        console::human_path(&repo),
                        path.iter()
                            .map(|p| p.display().to_string())
                            .collect::<Vec<_>>()
                            .join(", ")
                    );
                    form.choose_method("Set up a rule", &scope, saved, saved.is_none())?
                } else {
                    setup::choice(removal, saved, wizard)?
                };
                if decision.is_none() {
                    return Ok(());
                }
            }
            let method = decision.map(|v| v.0).or(removal.explicit()).or(saved);
            let effect = match method {
                Some(Method::Trash) => "Move to macOS Trash. Space returns when Trash is emptied.",
                Some(Method::Permanent) => {
                    "Delete permanently. Edits inside these directories will be lost."
                }
                None => "Choose Trash or permanent deletion when enabling this rule.",
            };
            format!(
                "After {days} quiet days  ·  {effect}\nPaths  {}{}",
                path.iter()
                    .map(|p| p.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", "),
                if *downloads {
                    " Reinstallation may require downloads."
                } else {
                    ""
                }
            )
        }
        Auto::Merged {
            base,
            prefix,
            include_existing,
            agents,
            days,
            local,
            copy_ignored,
            ..
        } => {
            let prefix = prefix.as_deref();
            ensure!(
                !base.is_empty() && safe(base) == *base && prefix.is_none_or(|p| safe(p) == p),
                "use plain branch names"
            );
            // Claude Code names some branches worktree-example.
            ensure!(
                prefix.map_or(*agents, |p| p.len() > 1
                    && (p.ends_with('/') || (*agents && p.ends_with('-')))),
                if *agents {
                    "use a branch prefix ending in / or -, such as claude/ or worktree-"
                } else {
                    "use a branch prefix ending in /"
                }
            );
            ensure!(
                *agents || git::agent_folder(&root) == (false, false),
                "choose a Git-owned root outside agent storage, or add --agents"
            );
            let proof = if *local {
                arrival::readable(&repo, base).map_err(|e| {
                    anyhow::anyhow!(
                        "Can't use {base} in this repository. {}",
                        policy::reason(&e)
                    )
                })?;
                format!(
                    "Read merges into {base} on this computer. GitHub isn't asked. The worktree's last commit has to stay in {base} for 3 days. A squashed or rebased copy of it doesn't count.\n"
                )
            } else {
                format!(
                    "Read PRs from github.com/{} via gh. ",
                    provider::origin(&repo).map_err(|_| {
                        anyhow::anyhow!(
                            "Merged pull requests need an origin on github.com. Merges on this computer (--local) don't."
                        )
                    })?
                )
            };
            let past = if *include_existing {
                "Includes past merges"
            } else {
                "Future merges only"
            };
            let others = if *copy_ignored {
                let kept = console::days(copies::limit(&journal::location()?)?);
                format!(
                    "Any other ignored file goes too, once Botmop has copied it. The copy stays for {kept}. A folder marked as a cache goes without one. A file named like local data or credentials, such as .env, blocks removal, and so does an install that Botmop can't verify."
                )
            } else {
                "Any other ignored file blocks removal.".into()
            };
            if *agents {
                let days = days.unwrap_or(AGENT_DAYS);
                let branches = prefix.map_or("every branch".into(), |p| format!("{p}* branches"));
                format!(
                    "{proof}Remove finished Codex and Claude Code worktrees for {branches} merged into {base}.\nBuild and package folders that Botmop can verify go with them. So do Claude settings and a node_modules link that match the main checkout. {others}\nEvery recorded session in a worktree has to end first. The app can stay open.\n{past}  ·  {days} quiet days  ·  1 hour to undo  ·  branches kept"
                )
            } else {
                let prefix = prefix.unwrap_or_default();
                format!(
                    "{proof}Retire clean checkouts for {prefix}* branches merged into {base}.\nBuild and package folders that Botmop can verify go with them. {others}\n{past}  ·  24 quiet hours  ·  1 hour to undo  ·  branches kept"
                )
            }
        }
        _ => unreachable!(),
    };
    if cli.json {
        ensure!(
            !grant.enable,
            "enabling a rule requires the interactive command"
        );
        return json(
            &serde_json::json!({"schema":1,"repo":repo,"root":root,"scope":summary,"worktrees":eligible}),
        );
    }
    let mut details = vec![
        format!("Repository  {}", console::human_path(&repo)),
        format!("Root  {}", console::human_path(&root)),
    ];
    details.extend(summary.lines().map(String::from));
    details.push(format!(
        "\n{} current checkouts under this root",
        eligible.len()
    ));
    for t in &eligible {
        details.push(format!(
            "  {}  {}",
            t.owner.label(),
            console::human_path(&t.path)
        ));
    }
    if !grant.enable {
        println!("{}", details.join("\n"));
        return Ok(());
    }
    if eligible.iter().any(|t| t.owner != git::Owner::Git) {
        details.push("Agent worktrees require session hooks for automatic cleanup.".into());
    }
    details
        .push("Future checkouts are included. Confirm you control this root and its jobs.".into());
    if let Some((method, true)) = decision {
        details.push(format!("Save as my default  ·  {}", method.label()));
    }
    let approved = if let Some(mut form) = form {
        let heading = if matches!(auto, Auto::Merged { .. }) {
            "Retire worktrees after merge"
        } else {
            "Clean generated files"
        };
        form.confirm("Set up a rule", "ENABLE", heading, &details)?
    } else {
        println!("{}", details.join("\n"));
        confirm("ENABLE")?
    };
    if !approved {
        return Ok(());
    }
    let action = match auto {
        Auto::Outputs {
            path,
            downloads,
            days,
            ..
        } => Action::Outputs {
            paths: path.clone(),
            days: *days,
            method: decision.context("missing method approval")?.0,
            downloads: *downloads,
        },
        Auto::Merged {
            base,
            prefix,
            include_existing,
            agents,
            days,
            local,
            copy_ignored,
            ..
        } => Action::Merged {
            remote: if *local {
                Remote::default()
            } else {
                Github.identify(&repo)?
            },
            local: *local,
            base: base.clone(),
            prefix: prefix.clone().filter(|_| !agents).unwrap_or_default(),
            existing: *include_existing,
            generated: true,
            ignored: *copy_ignored,
            agents: agents.then(|| Agents {
                prefix: prefix.clone().unwrap_or_default(),
                days: days.unwrap_or(AGENT_DAYS),
            }),
        },
        _ => unreachable!(),
    };
    let created = botmop::now();
    let id = format!(
        "A{}",
        botmop::id(&serde_json::to_vec(&(&repo, &root, &action, created))?)
    );
    let rule = Rule {
        auto: false,
        id: id.clone(),
        created,
        repo,
        repo_id,
        root,
        root_id,
        action,
    };
    rule.valid()?;
    let mut j = Journal::open(journal::location()?)?;
    ensure!(
        !j.data.rules.iter().any(|r| r.repo == rule.repo
            && (r.root.starts_with(&rule.root) || rule.root.starts_with(&r.root))
            && std::mem::discriminant(&r.action) == std::mem::discriminant(&rule.action)),
        "overlapping rule already enabled"
    );
    if let Some((method, true)) = decision {
        j.data.default_method = Some(method);
    }
    j.data.rules.push(rule);
    j.save()?;
    println!(
        "Saved {id}. Checks run through botmop run. Schedule it hourly for automatic cleanup."
    );
    Ok(())
}

fn hook() -> Result<()> {
    let event: serde_json::Value = serde_json::from_reader(io::stdin().take(1024 * 1024))?;
    let string = |s: &str| event[s].as_str().context("missing session field");
    let cwd = Path::new(string("cwd")?).canonicalize()?;
    let id = botmop::id(string("session_id")?.as_bytes());
    let event = string("hook_event_name")?;
    ensure!(
        matches!(event, "SessionStart" | "SessionEnd"),
        "unsupported session event"
    );
    let path = journal::location()?;
    if disk::vacant(&path) {
        return Ok(());
    }
    let state = journal::load(&path)?;
    let tree = state
        .rules
        .iter()
        .filter(|r| cwd.starts_with(&r.root))
        .find_map(|r| git::containing(&r.repo, &cwd).ok())
        .or_else(|| {
            let mut queue = state.queue.into_iter().map(|x| x.target.tree);
            queue.find(|t| cwd.starts_with(&t.path))
        })
        .or_else(|| {
            // A worktree that Botmop set aside is still the one it was.
            let staged = |id: &str| path.join(id).canonicalize();
            let mut aside = state.receipts.into_iter();
            aside
                .find(|r| {
                    r.pending()
                        && r.retirement.is_some()
                        && staged(&r.id).is_ok_and(|dir| cwd.starts_with(dir))
                })
                .map(|r| r.tree)
        });
    let Some(t) = tree else { return Ok(()) };
    ensure!(!string("session_id")?.is_empty(), "empty session id");
    let ids = (t.admin_id.numbers(), t.root_id.numbers());
    let key = botmop::id(&serde_json::to_vec(&(id, ids.0, ids.1))?);
    let event = Event {
        tree: t,
        session: key,
        start: event == "SessionStart",
        at: botmop::now(),
    };
    journal::record(&path, &event)
}
/// Read one line without showing it. The address also works through a pipe,
/// which keeps it out of shell history.
fn secret(prompt: &str) -> Result<String> {
    use crossterm::{
        event::{Event, KeyCode, KeyEventKind, KeyModifiers, read},
        terminal::{disable_raw_mode, enable_raw_mode},
    };
    let mut input = String::new();
    if !tty() {
        io::stdin().take(4096).read_to_string(&mut input)?;
        return Ok(input);
    }
    print!("{prompt}  ");
    print::Out.flush()?;
    enable_raw_mode()?;
    let result = loop {
        let key = match read() {
            Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => key,
            Ok(_) => continue,
            Err(e) => break Err(e.into()),
        };
        match key.code {
            KeyCode::Enter => break Ok(std::mem::take(&mut input)),
            KeyCode::Esc => break Ok(String::new()),
            KeyCode::Char('c' | 'd') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                break Ok(String::new());
            }
            KeyCode::Char(c) if input.len() < 4096 => input.push(c),
            KeyCode::Backspace => {
                input.pop();
            }
            _ => {}
        }
    };
    disable_raw_mode()?;
    println!();
    result
}
/// What people need to know about the copies, without what is in them.
/// A copy that can't be read is listed by its receipt, and doesn't hide the rest.
fn copies_json(dir: &Path) -> Result<serde_json::Value> {
    let listing = copies::list(dir)?;
    let kept = listing.kept.iter().map(
        |(id, c)| serde_json::json!({"receipt":id,"at":c.at,"files":c.files(),"bytes":c.bytes()}),
    );
    Ok(serde_json::json!({
        "days":copies::limit(dir)?,
        "kept":kept.collect::<Vec<_>>(),
        "unreadable":listing.unreadable,
        "unfinished":listing.unfinished,
    }))
}
fn keep_copies(days: Option<u64>, structured: bool) -> Result<()> {
    let dir = journal::location()?;
    if let Some(days) = days {
        // Opening the journal creates the private folder and keeps others out.
        let j = Journal::open(dir.clone())?;
        copies::set_limit(&j.dir, days)?;
    }
    if structured {
        return json(&copies_json(&dir)?);
    }
    println!(
        "Copies of local files  Kept for {}",
        console::days(copies::limit(&dir)?)
    );
    if days.is_some() {
        println!("The next cleanup deletes the older ones.");
    }
    Ok(())
}
fn reports(remove: bool) -> Result<()> {
    // Opening the journal creates the private folder and keeps others out.
    let j = Journal::open(journal::location()?)?;
    if remove {
        println!(
            "{}",
            if Channel::remove(&j.dir)? {
                "Reports are off."
            } else {
                "Reports were already off."
            }
        );
        return Ok(());
    }
    let url = secret("Paste a Discord or Fluxer webhook address (hidden as you type)")?;
    if url.trim().is_empty() {
        println!("Cancelled. No changes.");
        return Ok(());
    }
    let channel = Channel::new(&url)?;
    channel
        .send("**Botmop is connected.** Scheduled cleanup reports will appear here.")
        .context("the test message was not accepted, so nothing was saved")?;
    channel.save(&j.dir)?;
    println!(
        "Sent a test message to {}. Scheduled checks will report there.",
        channel.host()
    );
    Ok(())
}
fn run(structured: bool, still: bool) -> Result<()> {
    if cfg!(debug_assertions) {
        botmop::disposable::check()?;
    }
    let dir = journal::location()?;
    let alone = match job::replaced(&dir) {
        Ok(true) => return Ok(()),
        Ok(false) => None,
        Err(why) => Some(why.to_string()),
    };
    if job::started()
        && let Ok(state) = journal::load(&dir)
    {
        // The journal is free meanwhile, so someone can still undo.
        let wait = job::wait(&state, botmop::now(), &Awake::now());
        std::thread::sleep(std::time::Duration::from_secs(wait));
    }
    let now = botmop::now();
    let mut changes = String::new();
    let mut partly = None;
    let told = Channel::load(&dir).ok().flatten();
    let told = told.map_or_else(BTreeSet::new, |channel| channel.told().clone());
    // Close the journal before sending, so a slow connection can't hold up
    // another Botmop command.
    let result = Journal::open(dir.clone()).and_then(|mut j| {
        let before = report::before(&j.data);
        let shown = Shown::here(structured, still);
        let run = live::work(shown, "Checking your worktrees", &Arc::default(), || {
            maintenance::check(&mut j, &System, &Github, now)
        });
        changes = report::changes(&before, &told, &j.data);
        partly = Some(report::partly(&j.data));
        run
    });
    let error = result.as_ref().err().filter(|e| !report::busy(e));
    let stopped = result.as_ref().is_ok_and(|run| run.stopped);
    let mut failure = error.map(report::failure);
    if result.is_ok() || error.is_some() {
        let turn = Check::turn(&dir);
        let mut check = job::check(&dir, now, &result);
        if error.is_none() && check.failed_for() >= job::PATIENCE {
            failure = check.trouble().map(|text| report::problem(&text));
        }
        if job::started()
            && let Err(e) = job::finish(&dir, &mut check, job::notice)
        {
            eprintln!("botmop · log not written: {}", safe(&format!("{e:#}")));
        }
        // One that stopped early doesn't know what every worktree waits for.
        if !stopped && let Err(e) = check.save(&dir) {
            eprintln!("botmop · result not saved: {}", safe(&format!("{e:#}")));
        }
        drop(turn);
    }
    // This was the last run that starts by itself, so it can't wait for a day.
    if let Some(why) = alone.as_deref().map(|why| why.trim_end_matches('.')) {
        job::notice(&format!("Automatic cleanup needs a look. {why}."));
        failure.get_or_insert_with(|| report::problem(why));
    }
    let sent = Channel::load(&dir).and_then(|channel| {
        channel.map_or(Ok(()), |mut c| c.deliver(&dir, &changes, partly, failure))
    });
    if let Err(e) = sent {
        eprintln!("botmop · report not sent: {}", safe(&format!("{e:#}")));
    }
    write_log(&result?.log, structured)?;
    // Someone turned automatic cleanup off, and it couldn't remove the job.
    if job::started()
        && let Ok(j) = Journal::open(dir)
        && job::idle(&j.data)
    {
        job::Scheduler::here()?.remove(&j.dir)?;
    }
    ensure!(!stopped, maintenance::CUT_SHORT);
    Ok(())
}
/// Where the job finds Botmop, also after an upgrade if there is such a path.
/// A person sees what this prints and may know that the folder stays.
fn program() -> Result<String> {
    let path = match job::program() {
        Ok(path) => path,
        Err(e) => {
            let path = std::env::current_exe()?;
            if !path.is_file() {
                return Err(e);
            }
            let e = safe(&format!("{e:#}"));
            eprintln!("{e}. Without that, this job stops when the folder goes.");
            path
        }
    };
    let path = path.to_str().context("unsupported executable path")?;
    Ok(path.into())
}
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum Unit {
    /// Runs Botmop once. Save it as botmop.service.
    Service,
    /// Starts the service every hour. Save it as botmop.timer.
    Timer,
}
fn systemd(unit: Unit) -> Result<()> {
    ensure!(
        !cfg!(target_os = "macos"),
        "systemd is for Linux. Use botmop launchd on macOS"
    );
    let path = program()?;
    ensure!(
        disk::valid_path(Path::new(&path)) && !path.contains(['$', '"', '\\']),
        "unsupported executable path"
    );
    let path = path.replace('%', "%%");
    match unit {
        Unit::Service => println!(
            r#"[Unit]
Description=Clean up idle Git worktrees with Botmop

[Service]
Type=oneshot
Environment=PATH=/usr/local/bin:/usr/bin:/bin:/home/linuxbrew/.linuxbrew/bin
ExecStart="{path}" run"#
        ),
        Unit::Timer => println!(
            "[Unit]
Description=Check idle Git worktrees every hour

[Timer]
OnCalendar=hourly
Persistent=true

[Install]
WantedBy=timers.target"
        ),
    }
    Ok(())
}
fn launchd() -> Result<()> {
    ensure!(
        cfg!(target_os = "macos"),
        "launchd is for macOS. Use botmop systemd on Linux"
    );
    let path = program()?
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    println!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0">
<dict>
  <key>Label</key><string>dev.botmop.hourly</string>
  <key>ProgramArguments</key><array><string>{path}</string><string>run</string></array>
  <key>StartInterval</key><integer>3600</integer>
  <key>EnvironmentVariables</key><dict>
    <key>PATH</key><string>/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin</string>
  </dict>
</dict>
</plist>"#
    );
    Ok(())
}
/// A copy that no receipt has, such as one a removal made just before it
/// stopped, or one from a journal that someone deleted and started again.
fn discard_unclaimed(cli: &Cli, dir: &Path, id: &str) -> Result<()> {
    // Anything else could name a folder outside the copies.
    ensure!(journal::receipt_id(id), "receipt not found");
    let kept = copies::load(dir, id)?;
    // One without a record is a copy that stopped before anything was removed.
    let there = || !disk::vacant(&copies::folder(dir, id));
    ensure!(kept.is_some() || there(), "receipt not found");
    ensure!(!cli.json, "discarding a folder requires a terminal");
    println!("{id}  No receipt");
    match &kept {
        Some(kept) => println!(
            "Permanently delete the copy of {}. No receipt has it, so restore can't use it. No undo.",
            console::local_files(kept)
        ),
        None => println!(
            "Permanently delete an unfinished copy of local files. Restore can't use it. No undo."
        ),
    }
    if !confirm(&format!("DISCARD {id}"))? {
        return Ok(());
    }
    let j = Journal::open(dir.to_path_buf())?;
    // A removal may have given the number to a receipt meanwhile.
    let unclaimed = j.data.receipts.iter().all(|r| r.id != id);
    ensure!(
        unclaimed && copies::load(&j.dir, id)? == kept && there(),
        "{id} changed while you decided. Nothing was deleted"
    );
    copies::remove(&j.dir, id)?;
    write_log(&[format!("Discarded the copy for {id}")], false)
}
fn discard(cli: &Cli, id: &str) -> Result<()> {
    let dir = journal::location()?;
    let state = journal::load(&dir)?;
    let receipt = state.receipts.iter().find(|r| r.id == id);
    let Some(receipt) = receipt else {
        return discard_unclaimed(cli, &dir, id);
    };
    ensure!(!cli.json, "discarding a folder requires a terminal");
    receipt.known()?;
    if !receipt.pending()
        && let Some(kept) = copies::of(&dir, receipt)?
    {
        println!("{id}  {}", console::human_path(&receipt.source()));
        println!(
            "Permanently delete the copy of {}. No undo. Restore can still recover the commit.",
            console::local_files(&kept)
        );
        if !confirm(&format!("DISCARD {id}"))? {
            return Ok(());
        }
        let j = Journal::open(dir)?;
        // The journal or the copy may have changed while the person decided.
        let now = j.data.receipts.iter().find(|r| r.id == id);
        let same = now.is_some_and(|r| r.tree == receipt.tree && !r.pending());
        ensure!(
            same && copies::of(&j.dir, receipt)?.as_ref() == Some(&kept),
            "{id} changed while you decided. Nothing was deleted"
        );
        copies::remove(&j.dir, id)?;
        return write_log(&[format!("Discarded the copy for {id}")], false);
    }
    let left = maintenance::leftover(&dir, receipt)?;
    println!("{id}  {}", console::human_path(&receipt.source()));
    if left {
        println!(
            "Permanently delete the copy in {}, including any edits. No undo.",
            console::human_path(&dir.join(id))
        );
    } else if receipt.untouched(&dir) {
        println!("Nothing was moved. This only closes {id}.");
    } else if receipt.output.is_some() {
        println!("Botmop has no copy left to restore. Look for {id} in Trash if you need it.");
    } else {
        match receipt.in_place() {
            true => println!("The worktree is back in its folder, so this only closes {id}."),
            false => println!(
                "Nothing is left to delete. This closes {id}, so restore can look for its commit."
            ),
        }
        if let Ok(Some(kept)) = copies::of(&dir, receipt) {
            println!(
                "Botmop keeps the copy of {} until {}.",
                console::local_files(&kept),
                console::date(botmop::now() + copies::limit(&dir)? * DAY)
            );
        }
    }
    if !confirm(&format!("DISCARD {id}"))? {
        return Ok(());
    }
    let mut j = Journal::open(dir)?;
    // A cleanup may have moved it, or someone may have asked for it back, while
    // the person decided. They agreed only to what they saw.
    let now = j.data.receipts.iter().find(|r| r.id == id);
    let agreed = now.map(|r| maintenance::agreed(&j.dir, receipt, left, r));
    ensure!(
        agreed.transpose()?.unwrap_or(false),
        "{id} changed while you decided. Nothing was deleted"
    );
    let shown = Shown::here(false, cli.plain || cli.no_motion);
    let (doing, done) = match left {
        true => ("Deleting", "Discarded"),
        false => ("Closing", "Closed"),
    };
    live::work(shown, &format!("{doing} {id}"), &Arc::default(), || {
        maintenance::discard(&mut j, id, &System, botmop::now())
    })?;
    let mut log = vec![format!("{done} {id}")];
    let closed = j.data.receipts.iter().find(|r| r.id == id);
    let kept = closed.and_then(|r| copies::of(&j.dir, r).ok().flatten());
    if !left && kept.is_some_and(|copy| copy.handed()) {
        log.push(format!(
            "Some local files changed or went since. Put back the missing ones with botmop restore {id}"
        ));
    }
    write_log(&log, false)
}
/// Say when Botmop last ran and what it skipped or couldn't do.
fn last_run(state: &journal::State, check: Option<&Check>) {
    const SHOWN: usize = 10;
    let date = |at: Option<u64>| at.map_or_else(|| "never".into(), console::date);
    if let Some((at, failure)) = check.and_then(|c| Some((c.at, c.failure.as_ref()?))) {
        println!("Last run failed  {}  ·  {}", date(Some(at)), safe(failure));
        println!("Last complete run  {}", date(state.last_run));
        return;
    }
    println!("Last run  {}", date(state.last_run));
    let events = check.map_or(&[][..], |c| &c.events);
    for event in events.iter().take(SHOWN) {
        println!("  {}", safe(event));
    }
    if events.len() > SHOWN {
        println!("  {} more in botmop status --json", events.len() - SHOWN);
    }
}
const FAILING: &str = "Automatic cleanup needs you. Try botmop on";
/// Point the older setup commands at the one that does it all.
fn newer(cli: &Cli) {
    if !cli.json {
        eprintln!(
            "botmop on cleans up finished Codex and Claude Code worktrees in every project and starts its own hourly job.\n"
        );
    }
}
fn with_shell(
    cli: &Cli,
    command: impl FnOnce(&automatic::World, &mut commands::Shell) -> Result<()>,
) -> Result<()> {
    let world = automatic::World::here(journal::location()?)?;
    let find = || {
        let found = projects::find(&world.dir, &mut |_| ())?;
        for warning in found.warnings {
            eprintln!("Skipped · {}", safe(&warning));
        }
        Ok(found.repos)
    };
    let mut shell = commands::Shell {
        out: &mut print::Out,
        json: cli.json,
        terminal: tty(),
        live: Shown::here(cli.json, cli.plain || cli.no_motion),
        ask: &confirm,
        find: &find,
    };
    command(&world, &mut shell)
}
fn execute(cli: Cli) -> Result<()> {
    ensure!(
        cli.cmd.is_none()
            || (cli.browse == Scope::default()
                && cli.removal.explicit().is_none()
                && !cli.when_quiet),
        "put cleanup options after the subcommand"
    );
    ensure!(
        cli.repo.is_empty()
            || matches!(
                cli.cmd,
                None | Some(
                    Cmd::Scan(_)
                        | Cmd::Plan { .. }
                        | Cmd::Explain { .. }
                        | Cmd::Keep { .. }
                        | Cmd::Unkeep { .. }
                        | Cmd::ClearSessions { .. }
                        | Cmd::Clean { .. }
                        | Cmd::Init { .. }
                        | Cmd::Auto {
                            rule: Auto::Outputs { .. } | Auto::Merged { .. }
                        }
                )
            ),
        "this command is global and does not accept --repo"
    );
    match &cli.cmd {
        Some(Cmd::Completions { shell }) => {
            clap_complete::generate(*shell, &mut Cli::command(), "botmop", &mut print::Out);
            Ok(())
        }
        Some(Cmd::Config {
            setting: Setting::Deletion { method },
        }) => setup::configure(&cli, *method),
        Some(Cmd::Config {
            setting: Setting::Folders { dirs, remove },
        }) => setup::folders(&cli, dirs, *remove),
        Some(Cmd::Config {
            setting: Setting::Copies { days },
        }) => keep_copies(*days, cli.json),
        Some(Cmd::Config {
            setting: Setting::Reports { remove },
        }) => reports(*remove),
        Some(Cmd::Config {
            setting: Setting::Scripts { change },
        }) => with_shell(&cli, |w, shell| {
            commands::scripts(w, shell, change.map(|c| c == Scripts::Allow))
        }),
        Some(Cmd::On { project, days, yes }) => with_shell(&cli, |w, shell| {
            let ask = commands::On {
                projects: project,
                days: *days,
                yes: *yes,
            };
            commands::on(w, shell, &ask)
        }),
        Some(Cmd::Off { everything }) => {
            with_shell(&cli, |w, shell| commands::off(w, shell, *everything))
        }
        Some(Cmd::Run) => run(cli.json, cli.plain || cli.no_motion),
        Some(Cmd::Discard { receipt }) => discard(&cli, receipt),
        Some(Cmd::Launchd) => {
            newer(&cli);
            launchd()
        }
        Some(Cmd::Systemd { unit }) => {
            newer(&cli);
            systemd(*unit)
        }
        Some(Cmd::Hook) => hook(),
        Some(Cmd::Init { preview }) => {
            newer(&cli);
            setup::init(&cli, *preview)
        }
        Some(Cmd::Auto { rule }) => {
            if matches!(rule, Auto::Merged { agents: true, .. }) {
                newer(&cli);
            }
            auto(&cli, rule, None)
        }
        Some(Cmd::History | Cmd::Status) => {
            let dir = journal::location()?;
            let status = matches!(cli.cmd, Some(Cmd::Status));
            let facts = match status {
                true => Some(automatic::World::here(dir.clone()).and_then(|w| Facts::read(&w))?),
                false => None,
            };
            // Read once, so that every part of the answer is from one moment.
            let history;
            let state = match &facts {
                Some(facts) => &facts.state,
                None => {
                    history = journal::load(&dir)?;
                    &history
                }
            };
            let check = facts.as_ref().and_then(|f| f.last.as_ref());
            let on = facts.as_ref().is_some_and(|f| f.auto().is_some());
            let trouble = facts.as_ref().and_then(|f| f.trouble.as_ref());
            if cli.json {
                let mut value = serde_json::to_value(state)?;
                if status {
                    value["last_check"] = serde_json::to_value(check)?;
                    value["copies"] = copies_json(&dir)?;
                }
                if let Some(facts) = &facts {
                    value["automatic"] = commands::status_json(facts);
                }
                json(&value)?;
                ensure!(trouble.is_none(), FAILING);
                return Ok(());
            }
            if let Some(facts) = &facts {
                for line in commands::status(facts) {
                    println!("{}", safe(&line));
                }
                println!();
            }
            if status {
                let older = !state.rules.is_empty() || !state.queue.is_empty();
                if !on || older || state.paused {
                    println!(
                        "{}  ·  {} rules  ·  {} queued  ·  {} pinned",
                        if state.paused {
                            "Paused"
                        } else {
                            "Monitoring settings"
                        },
                        state.rules.len(),
                        state.queue.len(),
                        state.pins.len()
                    );
                }
                if !on {
                    last_run(state, check);
                }
                if !on || state.default_method.is_some() {
                    println!(
                        "Default for outputs  {}",
                        state
                            .default_method
                            .map_or("Choose at first cleanup", Method::label)
                    );
                }
                let listing = copies::list(&dir).unwrap_or_else(|e| {
                    println!("Copies of local files  Cannot read them. {e}");
                    copies::Listing::default()
                });
                let (kept, unreadable) = (&listing.kept, &listing.unreadable);
                if !unreadable.is_empty() {
                    println!(
                        "Copies of local files  Cannot read the copy for {}",
                        unreadable.join(", ")
                    );
                }
                let unclaimed = |id: &str| state.receipts.iter().all(|r| r.id != id);
                for (id, saved) in kept {
                    if unclaimed(id) {
                        println!(
                            "{id}  Copy with no receipt  ·  {}  ·  kept until {}  ·  botmop discard {id}",
                            console::local_files(saved),
                            console::date(saved.at + copies::limit(&dir)? * DAY)
                        );
                    }
                }
                for id in listing.unfinished.iter().filter(|id| unclaimed(id)) {
                    println!(
                        "{id}  Unfinished copy  ·  restore can't use it  ·  botmop discard {id}"
                    );
                }
                if !kept.is_empty() {
                    let limit = console::days(copies::limit(&dir)?);
                    let open = kept.iter().filter(|(_, c)| c.undecided()).count();
                    println!(
                        "Copies of local files  {}  ·  {}  ·  {}",
                        match kept.len() {
                            1 => "1 worktree".into(),
                            n => format!("{n} worktrees"),
                        },
                        console::bytes(kept.iter().map(|(_, c)| c.bytes()).sum()),
                        match open {
                            0 => format!("kept for {limit}"),
                            n if n == kept.len() => "kept until you decide".into(),
                            n => format!("kept for {limit}, {n} until you decide"),
                        }
                    );
                }
                if let Some(channel) = Channel::load(&dir)? {
                    println!("Reports  {}", safe(channel.host()));
                }
                for r in &state.rules {
                    console::rule(r);
                }
                for item in &state.queue {
                    println!(
                        "Until {}  ·  {}  ·  {}",
                        console::date(item.created + DAY),
                        item.method.label(),
                        console::human_path(&item.target.path())
                    );
                    if let Err(e) = item.known() {
                        println!("         {e}");
                    }
                }
                for pin in &state.pins {
                    println!("Pinned  {pin}");
                }
                let open = state.sessions.iter().filter(|(_, open)| !open.is_empty());
                for (path, _) in open {
                    // A worktree that no longer exists has nothing to clear.
                    if let Ok(t) = git::primary(path).and_then(|repo| git::lookup(&repo, path))
                        && state.active(&t)
                    {
                        println!(
                            "Open session  {}  ·  If it crashed, run botmop clear-sessions {}",
                            console::human_path(path),
                            t.id()
                        );
                    }
                }
            }
            let mut shown = 0;
            for r in state.receipts.iter().rev() {
                let read = copies::of(&dir, r);
                // A restore that hasn't put back every local file isn't done.
                // Nor is one that waits for a decision about them.
                let waits = matches!(&read, Ok(Some(kept)) if kept.undecided());
                let waits = waits && r.phase == journal::Phase::Removed;
                let unfinished = waits || copies::unfinished(&dir, r);
                // The lines about automatic cleanup already name this one.
                if on && r.auto() && r.phase == journal::Phase::Staged {
                    continue;
                }
                if !(r.pending() || unfinished || matches!(cli.cmd, Some(Cmd::History))) {
                    continue;
                }
                shown += 1;
                println!(
                    "{}  {:?}  {}  {}",
                    r.id,
                    r.phase,
                    console::date(r.changed),
                    console::human_path(&r.source())
                );
                if let Err(e) = r.known() {
                    println!("         {e}");
                    continue;
                }
                if r.phase == journal::Phase::Staged {
                    let due = r.due(botmop::now(), &Awake::now());
                    println!("         Undo before {}", console::date(due));
                }
                let unsure = match r.phase {
                    journal::Phase::Removed | journal::Phase::Restored => {
                        let gone = r.phase == journal::Phase::Removed || r.remade.is_some();
                        maintenance::missing(&r.unsure, gone)
                    }
                    // The Trash still has all of it.
                    journal::Phase::Trashed => None,
                    _ => maintenance::unconfirmed(&r.unsure),
                };
                if let Some(text) = unsure {
                    println!("         {text}");
                }
                if r.phase == journal::Phase::Trashed {
                    println!("         macOS Trash  ·  botmop restore {}", r.id);
                    if let Some(path) = &r.trash_path {
                        println!("         {}", console::human_path(path));
                    }
                }
                // One copy that can't be read doesn't hide the others.
                let kept = match read {
                    Ok(kept) => kept,
                    Err(e) => {
                        println!("         Cannot read the copy of its local files. {e}");
                        // Restore needs it for the files that a removal took.
                        if matches!(
                            r.phase,
                            journal::Phase::Removed
                                | journal::Phase::Removing
                                | journal::Phase::Restored
                        ) {
                            println!(
                                "         Copy in {}  ·  botmop restore {} after Botmop can read it",
                                console::human_path(&copies::folder(&dir, &r.id)),
                                r.id
                            );
                        }
                        None
                    }
                };
                if waits && let Some(kept) = &kept {
                    println!(
                        "         {}  ·  not all of them went back  ·  kept until you decide",
                        console::local_files(kept)
                    );
                    println!("         Get them with botmop restore {}", r.id);
                    println!("         Delete the copy with botmop discard {}", r.id);
                } else if r.phase == journal::Phase::Removed
                    && let Some(kept) = &kept
                {
                    println!(
                        "         {}  ·  kept until {}  ·  botmop restore {}",
                        console::local_files(kept),
                        console::date(kept.at + copies::limit(&dir)? * DAY),
                        r.id
                    );
                }
                if r.phase == journal::Phase::Restored
                    && let Some(kept) = &kept
                {
                    println!(
                        "         {}  ·  not all back yet  ·  kept until {}  ·  botmop restore {}",
                        console::local_files(kept),
                        console::date(kept.at + copies::limit(&dir)? * DAY),
                        r.id
                    );
                }
                if r.pending() {
                    if let Some(kept) = &kept {
                        println!(
                            "         {}  ·  kept until this cleanup ends",
                            console::local_files(kept)
                        );
                    }
                    let left = dir.join(&r.id);
                    if !disk::vacant(&left) {
                        println!("         Review {}", console::human_path(&left));
                    }
                    if r.untouched(&dir) {
                        println!(
                            "         Nothing was moved. Close it with botmop discard {}",
                            r.id
                        );
                        continue;
                    }
                    if r.phase == journal::Phase::Removing && r.output.is_none() {
                        println!(
                            "         Its removal had begun, so some builds and packages may be gone"
                        );
                    }
                    let partly =
                        r.phase == journal::Phase::Removing && r.in_place() && kept.is_some();
                    if partly {
                        println!(
                            "         The worktree is back in its folder, but not all of its local files are"
                        );
                        println!("         Put back the rest with botmop restore {}", r.id);
                        println!(
                            "         If you don't need the rest, close this with botmop discard {}",
                            r.id
                        );
                        println!("         The copy then goes at its time limit");
                    }
                    let source = r.source();
                    if !disk::vacant(&left) && !disk::vacant(&source) {
                        println!(
                            "         Something else is at {} now. Move that away first",
                            console::human_path(&source)
                        );
                    }
                    let there = r.phase == journal::Phase::Intent || r.in_place();
                    if !disk::vacant(&left) || (there && !partly) {
                        println!("         Put it back with botmop restore {}", r.id);
                    }
                    if !partly && maintenance::leftover(&dir, r).is_ok() {
                        println!("         Finish the cleanup with botmop discard {}", r.id);
                    }
                }
                if let Some(n) = r.observed_delta {
                    println!(
                        "         Free space changed by {}{} at the time",
                        if n < 0 { "−" } else { "+" },
                        console::bytes(n.unsigned_abs())
                    );
                }
            }
            if shown == 0 && matches!(cli.cmd, Some(Cmd::History)) {
                println!("No cleanup receipts yet.")
            }
            ensure!(trouble.is_none(), FAILING);
            Ok(())
        }
        Some(Cmd::Restore { receipt }) => {
            let dir = journal::location()?;
            let find = |s: &journal::State| s.receipts.iter().find(|r| r.id == *receipt).cloned();
            let before = find(&journal::load(&dir)?).context("receipt not found")?;
            let name = match &before.output {
                Some(folder) => console::human_path(&folder.path()),
                None => console::name(&before.tree),
            };
            let shown = Shown::here(cli.json, cli.plain || cli.no_motion);
            let what = format!("Bringing back {name}");
            // A cleanup that is running makes way for this.
            let back = live::work(shown, &what, &Arc::default(), || {
                let mut j = Journal::open_to_undo(dir)?;
                maintenance::restore(&mut j, receipt, botmop::now())
            })?;
            let said = automatic::came_back(&name, &back, before.pending());
            write_log(&[said], cli.json)
        }
        Some(Cmd::Pause | Cmd::Resume) => {
            let mut j = Journal::open(journal::location()?)?;
            match &cli.cmd {
                Some(Cmd::Pause) => {
                    j.data.paused = true;
                    j.data.freeze(None);
                    j.save()?;
                    write_log(
                        &["Paused. Queued items cancelled and staged worktrees held.".into()],
                        cli.json,
                    )
                }
                Some(Cmd::Resume) => {
                    ensure!(!cli.json && confirm("RESUME")?, "cleanup remains paused");
                    j.data.paused = false;
                    j.save()?;
                    println!("Observation restarted.");
                    Ok(())
                }
                _ => unreachable!(),
            }
        }
        _ => show(&cli),
    }
}
fn main() {
    let mut ended = execute(Cli::parse());
    if let (Ok(()), Some(e)) = (&ended, print::failed()) {
        ended = Err(anyhow::anyhow!("not all of the text was written: {e}"));
    }
    if let Err(e) = ended {
        if e.downcast_ref::<io::Error>()
            .is_some_and(|x| x.kind() == io::ErrorKind::BrokenPipe)
        {
            return;
        }
        // The window may be gone.
        writeln!(io::stderr(), "botmop · {}", safe(&format!("{e:#}"))).ok();
        std::process::exit(1)
    }
}
