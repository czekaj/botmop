use crate::{
    activity::Activity,
    artifact::{self, Kind},
    disk::{self, Copies, Usage},
    git::{self, Tree},
    journal::{State, Target},
    policy::{self, DAY},
};
use anyhow::{Result, ensure};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug)]
pub struct Options {
    pub days: u64,
    pub downloads: bool,
    pub kinds: Vec<Kind>,
    pub paths: Vec<PathBuf>,
    pub at: u64,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            days: 3,
            downloads: false,
            kinds: vec![],
            paths: vec![],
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
}
#[derive(Clone, Debug, Serialize)]
pub struct Row {
    pub id: String,
    pub tree: Tree,
    pub usage: Usage,
    pub reasons: Vec<String>,
    pub outputs: Vec<Output>,
}
impl Row {
    pub fn bytes(&self, code: &str) -> u64 {
        freed([self], &[code])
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
#[derive(Debug, Serialize)]
pub struct Report {
    pub schema: u32,
    pub scanned_at: u64,
    pub days: u64,
    pub rows: Vec<Row>,
    pub warnings: Vec<String>,
    pub ready_bytes: u64,
    pub waiting_bytes: u64,
    pub allocated_bytes: u64,
    pub estimated_bytes: u64,
    pub unknown_bytes: u64,
}
impl Report {
    pub fn new(mut rows: Vec<Row>, warnings: Vec<String>, options: &Options) -> Self {
        let mut whole: Vec<_> = rows.iter_mut().map(|r| &mut r.usage.copies).collect();
        Copies::compact(&mut whole);
        let mut folders: Vec<_> = rows
            .iter_mut()
            .flat_map(|r| &mut r.outputs)
            .map(|o| &mut o.usage.copies)
            .collect();
        Copies::compact(&mut folders);
        for o in rows.iter_mut().flat_map(|r| &mut r.outputs) {
            if let Some(target) = &mut o.target {
                target.copies = o.usage.copies.clone();
            }
        }
        rows.sort_by_key(|r| std::cmp::Reverse(r.usage.estimate()));
        let ready = freed(&rows, &["ready"]);
        Self {
            schema: 1,
            scanned_at: options.at,
            days: options.days,
            ready_bytes: ready,
            // Includes what those folders share with the ones ready now.
            waiting_bytes: freed(&rows, &["ready", "app_open"]).saturating_sub(ready),
            allocated_bytes: rows.iter().map(|r| r.usage.allocated).sum(),
            estimated_bytes: Usage::together(rows.iter().map(|r| &r.usage)),
            unknown_bytes: rows.iter().map(|r| r.usage.unknown).sum(),
            rows,
            warnings,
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
pub fn scan(
    repos: &BTreeSet<PathBuf>,
    options: &Options,
    state: &State,
    mut progress: impl FnMut(usize, usize, &Path),
) -> Result<Report> {
    let activity = Activity::observe();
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
    for repo in repos {
        let listed = match git::list(repo) {
            Ok(listed) => listed,
            Err(e) => {
                warnings.push(format!("{} · {e}", repo.display()));
                continue;
            }
        };
        for result in listed {
            match result {
                Ok(tree) if !tree.path.starts_with(crate::journal::location()?) => trees.push(tree),
                Ok(_) => {}
                Err(e) => warnings.push(e.to_string()),
            }
        }
    }
    let mut rows = Vec::new();
    for (i, t) in trees.iter().enumerate() {
        progress(i + 1, trees.len(), &t.path);
        match inspect(t, options, state, &activity) {
            Ok(row) => rows.push(row),
            Err(e) => warnings.push(format!("{} · {e}", t.path.display())),
        }
    }
    Ok(Report::new(rows, warnings, options))
}

pub fn inspect(t: &Tree, options: &Options, state: &State, activity: &Activity) -> Result<Row> {
    let mut reasons = vec![];
    if let Some(r) = state.held(t) {
        reasons.push(r.into())
    }
    if let Err(e) = t.check() {
        reasons.push(policy::code(&e));
    }
    let mut usage = Usage::default();
    let mut groups: BTreeMap<PathBuf, (Kind, Usage)> = BTreeMap::new();
    let mut stack: Vec<PathBuf> = vec![];
    let mut walk = walkdir::WalkDir::new(&t.path)
        .follow_root_links(false)
        .into_iter();
    while let Some(item) = walk.next() {
        let e = item?;
        let p = e.path();
        let rel = p.strip_prefix(&t.path)?;
        let m = e.metadata()?;
        if m.dev() != t.root_id.dev
            || !disk::valid_path(rel)
            || (rel.ends_with(".git") && e.depth() > 1)
        {
            reasons.push("incomplete".to_string());
            if m.is_dir() {
                walk.skip_current_dir()
            }
            continue;
        }
        while stack.last().is_some_and(|dir| !rel.starts_with(dir)) {
            stack.pop();
        }
        if m.is_dir()
            && (stack.is_empty() || (stack.len() == 1 && stack[0].ends_with("node_modules")))
            && let Some(k) = Kind::at(rel)
        {
            groups.insert(rel.into(), (k, Usage::default()));
            stack.push(rel.into());
        }
        let space = if m.is_file() && m.nlink() == 1 {
            disk::space(p)
        } else {
            None
        };
        let changed = if m.is_dir() {
            state.changed(&m)
        } else {
            disk::latest(&m)
        };
        usage.add(&m, space, changed);
        if let Some(parent) = stack.last() {
            groups.get_mut(parent).unwrap().1.add(&m, space, changed);
        }
    }
    for name in ["HEAD", "index", "logs/HEAD", "gitdir"] {
        let path = t.admin.join(name);
        if !disk::vacant(&path) {
            usage.latest = usage
                .latest
                .max(path.symlink_metadata()?.mtime().max(0) as u64);
        }
    }
    usage.latest = usage.latest.max(state.release_time(t).unwrap_or(0));
    if usage.latest == 0
        || usage.latest > options.at
        || options.at.saturating_sub(usage.latest) < options.days * DAY
    {
        reasons.push("recent".into());
    }
    if activity.using(&t.admin) {
        reasons.push("in_use".into());
    }
    if let Some(code) = activity.reason(&t.path, t.owner) {
        reasons.push(code.into());
    }
    reasons.dedup();
    let mut outputs = vec![];
    // A node_modules folder comes before the caches inside it.
    let all = groups.clone();
    let mut whole: Vec<PathBuf> = vec![];
    for (path, (kind, mut u)) in groups {
        if whole.iter().any(|p| path.starts_with(p)) {
            continue;
        }
        if (!options.kinds.is_empty() && !options.kinds.contains(&kind))
            || (!options.paths.is_empty() && !options.paths.contains(&path))
        {
            continue;
        }
        let mut reason = reasons.first().cloned().unwrap_or("ready".into());
        if kind.download() && !options.downloads {
            reason = "downloads_off".into();
        }
        let mut target = None;
        if matches!(reason.as_str(), "ready" | "app_open") {
            let mut total = u.clone();
            for (p, (_, nested)) in &all {
                if p != &path && p.starts_with(&path) {
                    total.merge(nested);
                }
            }
            match verify(t, &path, kind, total.estimate()) {
                Ok(plan) => {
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
        });
    }
    outputs.sort_by_key(|o| std::cmp::Reverse(o.usage.estimate()));
    Ok(Row {
        id: t.id(),
        tree: t.clone(),
        usage,
        reasons,
        outputs,
    })
}
pub fn verify(t: &Tree, rel: &Path, kind: Kind, bytes: u64) -> Result<Target> {
    let root = t.path.join(rel);
    let m = artifact::verify(t, rel, kind)?;
    Ok(Target {
        tree: t.clone(),
        rel: rel.to_owned(),
        kind,
        digest: m.digest,
        parent_id: disk::identity(root.parent().unwrap())?,
        root_id: disk::identity(&root)?,
        bytes,
        copies: Copies::default(),
    })
}
