//! Repository setup and cleanup preferences. The wizard shares the same
//! rule validation and approval path as explicit "auto" commands.
use super::{Auto, Cli, Grant, auto, console::human_path, json, tty};
use anyhow::{Context, Result, ensure};
use botmop::{
    artifact::Kind,
    disk,
    git::{self, Owner, Tree},
    journal,
    removal::Method,
};
use std::{
    collections::BTreeSet,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub fn configure(next: Option<Method>, structured: bool) -> Result<()> {
    let dir = journal::location()?;
    if let Some(method) = next {
        method.supported()?;
        ensure!(
            tty() && !structured,
            "setting a default requires an interactive terminal"
        );
        println!(
            "Use {} for future output cleanups and new rules.",
            method.label()
        );
        println!(
            "{}",
            match method {
                Method::Trash => "Space stays in use until Trash is emptied.",
                Method::Permanent => "Files are deleted immediately. There is no undo.",
            }
        );
        println!("Existing rules and queued jobs keep the method you approved.");
        if super::confirm("SAVE")? {
            let mut j = journal::Journal::open(dir)?;
            j.data.default_method = Some(method);
            j.save()?;
            println!("Default saved.");
        }
        return Ok(());
    }
    let saved = journal::load(&dir)?.default_method;
    if structured {
        return json(&serde_json::json!({"schema":1,"default_method":saved}));
    }
    println!(
        "Default for outputs  {}",
        saved.map_or("Choose at first cleanup", Method::label)
    );
    Ok(())
}

/// The first choice becomes the user default only alongside a confirmed
/// cleanup or rule. Explicit flags and later rule choices never overwrite it.
pub fn choice(
    options: &super::Removal,
    saved: Option<Method>,
    wizard: bool,
) -> Result<Option<(Method, bool)>> {
    if let Some(method) = options.explicit() {
        return Ok(Some((method.supported()?, false)));
    }
    if let Some(method) = saved
        && !wizard
    {
        return Ok(Some((method.supported()?, false)));
    }
    if !cfg!(target_os = "macos") {
        return Ok(Some((
            saved.unwrap_or(Method::Permanent).supported()?,
            false,
        )));
    }
    println!(
        "\n{}",
        if saved.is_none() {
            "Choose your default for generated files"
        } else {
            "Choose a method for this rule"
        }
    );
    println!("  1  macOS Trash     Undo until emptied. Uses space until then.");
    println!("  2  Permanent       Free space now. No undo.");
    let label = match saved {
        None => "Choose 1 or 2, or q to cancel",
        Some(Method::Trash) => "Choose a method [1]",
        Some(Method::Permanent) => "Choose a method [2]",
    };
    loop {
        let Some(answer) = ask(label)? else {
            return Ok(None);
        };
        if let Some(chosen) = selection(&answer, saved) {
            return Ok(Some(chosen));
        }
        println!("Enter 1, 2 or q.");
    }
}

fn selection(answer: &str, saved: Option<Method>) -> Option<(Method, bool)> {
    let method = match answer {
        "1" | "trash" => Method::Trash,
        "2" | "permanent" => Method::Permanent,
        "" => saved?,
        _ => return None,
    };
    Some((method, saved.is_none()))
}

fn ask(label: &str) -> Result<Option<String>> {
    print!("{label}  ");
    io::stdout().flush()?;
    let mut answer = String::new();
    let n = io::stdin().read_line(&mut answer)?;
    let answer = answer.trim();
    if n == 0 || answer == "q" {
        println!("Cancelled. No changes.");
        return Ok(None);
    }
    Ok(Some(answer.into()))
}

fn roots(trees: &[Tree]) -> Vec<PathBuf> {
    let mut candidates = BTreeSet::new();
    for t in trees {
        if let Some(root) = t
            .path
            .ancestors()
            .skip(1)
            .find(|p| p.ends_with(".codex/worktrees") || p.ends_with(".claude/worktrees"))
            .or_else(|| t.path.parent())
            && !t.repo.starts_with(root)
        {
            candidates.insert(root.to_owned());
        }
    }
    candidates.into_iter().collect()
}
fn choose_root(value: &str, choices: &[PathBuf]) -> Result<PathBuf> {
    if let Ok(i) = value.parse::<usize>() {
        return choices
            .get(i.checked_sub(1).context("choose a listed number")?)
            .cloned()
            .context("choose a listed number");
    }
    let p = if let Some(s) = value.strip_prefix("~/") {
        std::env::home_dir().context("no home directory")?.join(s)
    } else {
        PathBuf::from(value)
    };
    p.canonicalize()
        .context("choose an existing worktree directory")
}
fn suggestions(trees: &[&Tree]) -> Vec<PathBuf> {
    let mut paths = BTreeSet::new();
    for t in trees {
        let mut entries = walkdir::WalkDir::new(&t.path)
            .follow_root_links(false)
            .min_depth(1)
            .max_depth(5)
            .into_iter();
        while let Some(Ok(e)) = entries.next() {
            if !e.file_type().is_dir() {
                continue;
            }
            let Ok(rel) = e.path().strip_prefix(&t.path) else {
                continue;
            };
            if !disk::valid_path(rel) || rel.ends_with(".git") {
                entries.skip_current_dir();
                continue;
            }
            if let Some(kind) = Kind::at(rel) {
                if kind == Kind::Npm {
                    for sub in [".vite", ".vitest-cache"] {
                        if e.path().join(sub).is_dir() {
                            paths.insert(rel.join(sub));
                        }
                    }
                } else if !kind.download() {
                    paths.insert(rel.to_owned());
                }
                entries.skip_current_dir();
            }
        }
    }
    paths.into_iter().collect()
}

fn paths(input: &str, choices: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut selected = BTreeSet::new();
    for part in input.split(',').map(str::trim) {
        let path = if let Ok(n) = part.parse::<usize>() {
            choices
                .get(n.checked_sub(1).context("unknown path number")?)
                .context("unknown path number")?
                .clone()
        } else {
            PathBuf::from(part)
        };
        ensure!(
            disk::valid_path(&path)
                && !path.is_absolute()
                && Kind::at(&path).is_some_and(|kind| !kind.download()),
            "choose a supported build or cache path, such as dist or node_modules/.vite"
        );
        selected.insert(path);
    }
    Ok(selected.into_iter().collect())
}

pub fn init(cli: &Cli, preview: bool) -> Result<()> {
    ensure!(cli.repo.len() <= 1, "select a single repository");
    let repo = git::primary(cli.repo.first().map_or(Path::new("."), PathBuf::as_path))
        .context("run inside a Git repository or pass --repo DIR")?;
    let state = journal::load(&journal::location()?)?;
    let existing: Vec<_> = state.rules.iter().filter(|r| r.repo == repo).collect();
    let trees = git::list(&repo)?.into_iter().collect::<Result<Vec<_>>>()?;
    let options = roots(&trees);
    if cli.json {
        return json(
            &serde_json::json!({"schema":1,"repo":repo,"roots":options,"rules":existing,"default_method":state.default_method}),
        );
    }
    println!("Automatic cleanup for {}", human_path(&repo));
    if let Some(method) = state.default_method {
        println!("Default for outputs  ·  {}", method.label());
    }
    for rule in existing {
        super::console::rule(rule);
    }
    if state.paused {
        println!("Cleanup is paused. New rules will also be paused.")
    }
    println!("\nWorktree roots");
    if options.is_empty() {
        println!("No dedicated roots detected. Choose an existing directory for future worktrees.")
    }
    for (i, root) in options.iter().enumerate() {
        let count = trees.iter().filter(|t| t.path.starts_with(root)).count();
        println!("  {}  {}  ({count})", i + 1, human_path(root));
    }
    if preview || !tty() {
        println!("\nPreview only. Run botmop init in a terminal to add a rule.");
        return Ok(());
    }
    println!(
        "\nSetup saves one rule. It never removes files or starts a scheduler. Press q to cancel."
    );
    let Some(answer) = ask("Choose a root by number or enter its path")? else {
        return Ok(());
    };
    if answer.is_empty() {
        println!("Cancelled. No changes.");
        return Ok(());
    }
    let root = choose_root(&answer, &options)?;
    let matching: Vec<_> = trees
        .iter()
        .filter(|t| t.path.starts_with(&root) && t.path != root)
        .collect();
    let managed = root
        .components()
        .any(|c| c.as_os_str() == ".codex" || c.as_os_str() == ".claude")
        || matching.iter().any(|t| t.owner != Owner::Git);
    println!("\n  1  Clear generated files and keep the worktrees");
    if !managed {
        println!("  2  Retire clean worktrees after a verified GitHub merge")
    } else {
        println!(
            "Agent worktrees require session hooks for scheduled cleanup. The app keeps control of the checkout."
        )
    }
    let Some(choice) = ask("Choose a rule [1]")? else {
        return Ok(());
    };
    let grant = Grant {
        root,
        enable: true,
        preview: false,
    };
    let request = if choice == "2" && !managed {
        let Some(prefix) = ask("Source branch prefix, such as agent/")? else {
            return Ok(());
        };
        let Some(base) = ask("Destination branch [main]")? else {
            return Ok(());
        };
        let Some(past) = ask("Include past merges? [y/N]")? else {
            return Ok(());
        };
        Auto::Merged {
            grant,
            prefix,
            base: if base.is_empty() { "main".into() } else { base },
            include_existing: past.eq_ignore_ascii_case("y"),
        }
    } else {
        ensure!(choice.is_empty() || choice == "1", "choose a listed rule");
        let choices = suggestions(&matching);
        println!(
            "\nChoose exact paths relative to each worktree. Contents are verified before cleanup."
        );
        for (i, p) in choices.iter().enumerate() {
            println!("  {}  {}", i + 1, p.display());
        }
        let Some(answer) = ask("Paths or numbers, separated by commas (for example dist)")? else {
            return Ok(());
        };
        if answer.is_empty() {
            println!("Cancelled. No changes.");
            return Ok(());
        }
        let path = paths(&answer, &choices)?;
        let Some(timing) = ask("Quiet days before cleanup [3]")? else {
            return Ok(());
        };
        let days = if timing.is_empty() {
            3
        } else {
            timing
                .parse::<u64>()
                .context("enter a whole number of days")?
        };
        ensure!((3..=3650).contains(&days), "choose 3 to 3650 quiet days");
        Auto::Outputs {
            grant,
            path,
            days,
            downloads: false,
            removal: super::Removal::default(),
        }
    };
    println!("\nReview your rule");
    auto(cli, &request)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn first_use_needs_a_choice_and_later_overrides_do_not_change_it() {
        assert_eq!(selection("", None), None);
        assert_eq!(selection("1", None), Some((Method::Trash, true)));
        assert_eq!(selection("2", None), Some((Method::Permanent, true)));
        let saved = Some(Method::Trash);
        assert_eq!(selection("", saved), Some((Method::Trash, false)));
        assert_eq!(selection("2", saved), Some((Method::Permanent, false)));
        let once = super::super::Removal {
            delete: true,
            trash: false,
        };
        assert_eq!(
            choice(&once, saved, false).unwrap(),
            Some((Method::Permanent, false))
        );
        assert_eq!(
            choice(&once, None, false).unwrap(),
            Some((Method::Permanent, false))
        );
    }

    #[test]
    fn wizard_requires_specific_rebuildable_paths() {
        let list = vec!["dist".into(), "apps/site/node_modules/.vite".into()];
        assert_eq!(paths("1,2,dist", &list).unwrap().len(), 2);
        for input in [
            "",
            "0",
            "3",
            "/dist",
            "../dist",
            ".env",
            "node_modules",
            "dist,private",
        ] {
            assert!(paths(input, &list).is_err(), "{input}");
        }
    }
}
