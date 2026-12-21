//! When a worktree's work reached a branch on this computer, for people who
//! merge here and may never open a pull request. The log Git keeps for the
//! branch has to show it. Anything missing or unclear keeps the worktree.
use crate::{
    disk,
    git::{self, Tree},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

/// One move of a branch or a checkout from a commit to another.
struct Move {
    from: String,
    to: String,
    at: u64,
}
impl Move {
    /// Git writes zeros where nothing came before.
    fn first(&self) -> bool {
        self.from.bytes().all(|b| b == b'0')
    }
    fn parse(line: &str) -> Option<Self> {
        // The name in the middle can hold spaces. A tab starts the message.
        let (line, _) = line.split_once('\t').unwrap_or((line, ""));
        let (from, rest) = line.split_once(' ')?;
        let (to, rest) = rest.split_once(' ')?;
        let at = rest.rsplit(' ').nth(1)?.parse().ok()?;
        let id = |s: &str| s.len() >= 40 && s.bytes().all(|b| b.is_ascii_hexdigit());
        (id(from) && id(to)).then(|| Self {
            from: from.into(),
            to: to.into(),
            at,
        })
    }
}
fn moves(path: &Path) -> Result<Vec<Move>> {
    ensure!(!disk::vacant(path), "no_branch_log");
    let log = disk::read(path, 64 * 1024 * 1024)?;
    let moves: Option<Vec<_>> = String::from_utf8_lossy(&log)
        .lines()
        .map(Move::parse)
        .collect();
    let moves = moves.context("unclear_branch_log")?;
    ensure!(!moves.is_empty(), "no_branch_log");
    Ok(moves)
}

/// A branch on this computer, such as `main`.
struct Target {
    tip: String,
    moves: Vec<Move>,
}
impl Target {
    fn tip(repo: &Path, name: &str) -> Result<String> {
        let tip = git::run(repo, &["rev-parse", "--verify", name]).context("no_local_target")?;
        Ok(tip.trim().into())
    }
    fn read(repo: &Path, branch: &str) -> Result<Self> {
        let name = format!("refs/heads/{branch}");
        let path = log(repo, &name);
        ensure!(disk::valid_path(&path), "no_local_target");
        let tip = Self::tip(repo, &name)?;
        let moves = moves(&path)?;
        ensure!(
            moves.last().is_some_and(|last| last.to == tip),
            "unclear_branch_log"
        );
        Ok(Self { tip, moves })
    }
}
fn log(repo: &Path, name: &str) -> PathBuf {
    repo.join(".git/logs").join(name)
}

/// Whether Botmop can read when work reaches this branch.
pub fn readable(repo: &Path, branch: &str) -> Result<()> {
    Target::read(repo, branch).map(drop)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Arrival {
    /// What the branch moved to when it took the work. It has held the work
    /// since then without a break.
    pub commit: String,
    pub at: u64,
    /// Where the branch is now.
    pub tip: String,
}
impl Arrival {
    /// Only this worktree's exact last commit counts. Git can't say for sure
    /// that a squashed or rebased copy has all of the work.
    pub fn find(t: &Tree, branch: &str) -> Result<Self> {
        // A graft can make a commit look like part of a branch.
        ensure!(
            disk::vacant(&t.repo.join(".git/info/grafts")),
            "unclear_branch_log"
        );
        let target = Target::read(&t.repo, branch)?;
        let holding = since(t, &target.tip)?;
        ensure!(holding.contains(&target.tip), "not_in_target");

        // Walk back through the log for as long as the branch held the work.
        let mut arrival: Option<&Move> = None;
        let mut seen = false;
        for step in target.moves.iter().rev() {
            if let Some(newer) = arrival {
                ensure!(
                    step.to == newer.from && step.at <= newer.at,
                    "unclear_branch_log"
                );
            }
            if !holding.contains(&step.to) {
                seen = true;
                break;
            }
            arrival = Some(step);
        }
        let arrival = arrival.context("unclear_branch_log")?;
        // Git drops old entries after a while. Without the one before it, this
        // may not be when the work arrived.
        ensure!(seen || arrival.first(), "unclear_branch_log");

        let brought = since(t, &arrival.to)?;
        let mut work = own_work(t)?;
        work.extend(brought);
        ensure!(
            !reverts(t, &target.tip)?
                .iter()
                .any(|undone| work.iter().any(|c| c.starts_with(undone.as_str()))),
            "reverted"
        );
        ensure!(
            Target::tip(&t.repo, &format!("refs/heads/{branch}"))? == target.tip,
            "target_moved"
        );
        Ok(Self {
            commit: arrival.to.clone(),
            at: arrival.at,
            tip: target.tip,
        })
    }
}
/// The worktree's last commit and everything up to `tip` that builds on it.
fn since(t: &Tree, tip: &str) -> Result<BTreeSet<String>> {
    let range = format!("{}..{tip}", t.head);
    let listed = git::run(&t.repo, &["rev-list", "--ancestry-path", &range, "--"])?;
    let mut commits: BTreeSet<_> = listed.lines().map(String::from).collect();
    commits.insert(t.head.clone());
    Ok(commits)
}
/// The commits made since the worktree or its branch began. A new worktree
/// starts at a commit the target may already have, which is nobody's work yet.
fn own_work(t: &Tree) -> Result<BTreeSet<String>> {
    let branch = t.branch.as_deref().context("no_branch")?;
    let logs = [
        log(&t.repo, &format!("refs/heads/{branch}")),
        t.admin.join("logs/HEAD"),
    ];
    for path in logs {
        let moves = moves(&path)?;
        let first = &moves[0];
        let start = if first.first() {
            &first.to
        } else {
            &first.from
        };
        if *start != t.head {
            let range = format!("{start}..{}", t.head);
            let listed = git::run(&t.repo, &["rev-list", &range, "--"])?;
            return Ok(listed.lines().map(String::from).collect());
        }
    }
    anyhow::bail!("no_own_work")
}
/// The commits that later ones on the target say they revert. A reverted merge
/// stays in the branch's history, though the work is gone from its files.
fn reverts(t: &Tree, tip: &str) -> Result<Vec<String>> {
    const SAYS: &str = "This reverts commit ";
    let messages = git::run(
        &t.repo,
        &[
            "log",
            "--no-show-signature",
            "--format=%B",
            "--fixed-strings",
            &format!("--grep={SAYS}"),
            &format!("{}..{tip}", t.head),
            "--",
        ],
    )?;
    Ok(messages
        .split(SAYS)
        .skip(1)
        .map(|rest| {
            rest.chars()
                .take_while(char::is_ascii_hexdigit)
                .collect::<String>()
        })
        .filter(|id| id.len() >= 7)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_log_line_gives_both_commits_and_the_time() {
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        let line = format!("{a} {b} Ann  Lee 3 <ann@example.invalid> 1700000000 -0800\tmerge x: y");
        let step = Move::parse(&line).unwrap();
        assert_eq!((step.from, step.to, step.at), (a.clone(), b, 1_700_000_000));
        assert!(Move::parse(&format!("{a} {a} x <x> 5 +0000")).is_some());
        for broken in [
            "",
            "a b c",
            &format!("{a} {a}"),
            &format!("{a} short x <x> 5 +0000"),
        ] {
            assert!(Move::parse(broken).is_none(), "{broken}");
        }
    }
}
