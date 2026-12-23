//! GitHub access is confined to a separately approved merged-PR rule.
use crate::{
    git::{self, Tree},
    signals,
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    path::Path,
    process::{Command, Stdio},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

/// Empty in a rule that looks for merges on this computer.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Remote {
    pub name: String,
    pub id: u64,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Merge {
    pub number: u64,
    pub merged: u64,
}

/// Several worktrees can be checked at the same time.
pub trait Provider: Sync {
    fn identify(&self, repo: &Path) -> Result<Remote>;
    fn check(&self, tree: &Tree, remote: &Remote, base: &str) -> Result<Merge>;
}

/// GitHub gave no answer, which says nothing about a merge.
pub const UNREAD: &str = "GitHub read failed. Check gh auth status and rate limits";

pub struct Github;
fn api(path: &str) -> Result<Value> {
    let out = signals::apart(&mut Command::new("gh"))
        .current_dir("/")
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null())
        .args(["api", "--hostname", "github.com", "--method", "GET", path])
        .output()
        .context(UNREAD)?;
    ensure!(out.status.success(), UNREAD);
    serde_json::from_slice(&out.stdout).context(UNREAD)
}
pub fn origin(repo: &Path) -> Result<String> {
    let raw = git::run(repo, &["config", "--get-all", "remote.origin.url"])?;
    let raw = raw.trim_end_matches('\n');
    let name = [
        "git@github.com:",
        "https://github.com/",
        "ssh://git@github.com/",
    ]
    .into_iter()
    .find_map(|prefix| raw.strip_prefix(prefix))
    .context("expected a github.com origin")?;
    let name = name.strip_suffix(".git").unwrap_or(name);
    ensure!(
        name.split('/').count() == 2
            && name.split('/').all(|s| !matches!(s, "" | "." | "..")
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))),
        "invalid GitHub repository name"
    );
    Ok(name.into())
}
impl Provider for Github {
    fn identify(&self, repo: &Path) -> Result<Remote> {
        let name = origin(repo)?;
        let obj = api(&format!("repos/{name}"))?;
        ensure!(
            obj["full_name"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(&name)),
            "repository changed"
        );
        Ok(Remote {
            name,
            id: obj["id"].as_u64().context("missing repository ID")?,
        })
    }
    fn check(&self, t: &Tree, r: &Remote, base: &str) -> Result<Merge> {
        ensure!(origin(&t.repo)? == r.name, "origin changed");
        let branch = t.branch.as_deref().context("detached HEAD")?;
        let owner = r.name.split_once('/').context("invalid owner")?.0;
        let encoded: String = branch.bytes().map(|b| format!("%{b:02X}")).collect();
        let list = api(&format!(
            "repos/{}/pulls?state=all&per_page=100&head={owner}%3A{encoded}",
            r.name
        ))?;
        let result = select(&list, r.id, branch, &t.head, base)?;
        let detail = api(&format!("repos/{}/pulls/{}", r.name, result.number))?;
        ensure!(
            detail["merged"] == true
                && select(&Value::Array(vec![detail]), r.id, branch, &t.head, base)? == result,
            "merge no longer matches"
        );
        Ok(result)
    }
}
fn select(list: &Value, repo: u64, branch: &str, head: &str, base: &str) -> Result<Merge> {
    let rows = list.as_array().context("missing PR list")?;
    ensure!(rows.len() < 100 && branch != base, "ambiguous PR history");
    let mut found = None;
    for p in rows {
        ensure!(
            p["head"]["ref"] == branch
                && p["head"]["repo"]["id"] == repo
                && p["base"]["repo"]["id"] == repo,
            "repository mismatch"
        );
        ensure!(p["state"] == "closed", "pull_request_open");
        if p["head"]["sha"] != head || p["base"]["ref"] != base || p["merged_at"].is_null() {
            continue;
        }
        ensure!(found.is_none(), "multiple matching merges");
        let merged =
            OffsetDateTime::parse(p["merged_at"].as_str().context("absent date")?, &Rfc3339)?
                .unix_timestamp();
        found = Some(Merge {
            number: p["number"].as_u64().context("missing number")?,
            merged: merged.try_into()?,
        });
    }
    found.context("no exact merged PR")
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn match_source_tip_only() {
        let row = json!({"number":5,"state":"closed","merged_at":"2026-01-01T00:00:00Z","merge_commit_sha":"squashed","head":{"ref":"fix","sha":"source","repo":{"id":7}},"base":{"ref":"main","repo":{"id":7}}});
        let check = |v: &Value| select(v, 7, "fix", "source", "main");
        assert_eq!(check(&json!([row])).unwrap().number, 5);
        assert!(select(&json!([row]), 7, "fix", "squashed", "main").is_err());
        assert!(select(&json!([row]), 8, "fix", "source", "main").is_err());
        assert!(select(&json!([row]), 7, "fix", "source", "other").is_err());
        assert!(check(&json!([row, row])).is_err());
        let mut open = row.clone();
        open["state"] = json!("open");
        let e = check(&json!([row, open])).unwrap_err();
        assert_eq!(e.to_string(), "pull_request_open");
        assert!(check(&json!([row,{"state":"open"}])).is_err());
    }
}
