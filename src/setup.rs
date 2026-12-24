//! Repository setup and cleanup preferences. The wizard shares the same
//! rule validation and approval path as explicit "auto" commands.
use super::{Auto, Cli, Grant, auto, console::human_path, json, tty};
use anyhow::{Context, Result, ensure};
use botmop::{
    artifact::Kind,
    disk,
    git::{self, Owner, Tree},
    journal::{self, Journal},
    projects,
    removal::Method,
};
use std::{
    collections::BTreeSet,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub fn configure(cli: &Cli, next: Option<Method>) -> Result<()> {
    let dir = journal::location()?;
    let saved = journal::load(&dir)?.default_method;
    let mut session = (super::ui::enabled(cli) && (next.is_some() || cfg!(target_os = "macos")))
        .then(|| super::ui::Wizard::open(String::new()))
        .transpose()?;
    let next = if next.is_none()
        && let Some(form) = session.as_mut()
    {
        let Some((method, _)) = form.choose_method(
            "Preferences",
            "Default for future cleanups and new rules",
            saved,
            false,
        )?
        else {
            return Ok(());
        };
        Some(method)
    } else {
        next
    };
    if let Some(method) = next {
        method.supported()?;
        ensure!(
            tty() && !cli.json,
            "setting a default requires an interactive terminal"
        );
        let summary = format!("Default for generated files  ·  {}", method.label());
        let notes = vec![
            "Use this method for future cleanups and new rules.".into(),
            match method {
                Method::Trash => "Space stays in use until Trash is emptied.",
                Method::Permanent => "Files are deleted immediately. There is no undo.",
            }
            .to_string(),
            "Existing rules and queued jobs keep the method you approved.".into(),
        ];
        let approved = if let Some(mut form) = session {
            form.confirm("Preferences", "SAVE", &summary, &notes)?
        } else {
            println!("{summary}\n{}", notes.join("\n"));
            super::confirm("SAVE")?
        };
        if approved {
            let mut j = Journal::open(dir)?;
            j.data.default_method = Some(method);
            j.save()?;
            println!("Default saved  ·  {}", method.label());
        }
        return Ok(());
    }
    if cli.json {
        return json(&serde_json::json!({"schema":1,"default_method":saved}));
    }
    println!(
        "Default for outputs  {}",
        saved.map_or("Choose at first cleanup", Method::label)
    );
    Ok(())
}

/// List, add or remove the folders to search for projects.
pub fn folders(cli: &Cli, dirs: &[PathBuf], remove: bool) -> Result<()> {
    let dir = journal::location()?;
    if !dirs.is_empty() {
        // An open journal keeps other Botmop commands out.
        let j = Journal::open(dir.clone())?;
        let mut saved = projects::saved(&j.dir)?.unwrap_or_default();
        for path in dirs {
            if remove {
                // The folder may be gone already.
                let folder = path.canonicalize().or_else(|_| std::path::absolute(path))?;
                ensure!(
                    saved.remove(&folder),
                    "{} is not a saved folder",
                    human_path(&folder)
                );
            } else {
                saved.insert(projects::choose(path)?);
            }
        }
        projects::save(&j.dir, &saved)?;
    }
    let saved = projects::saved(&dir)?.unwrap_or_default();
    let suggested = projects::suggest(&dir);
    if cli.json {
        return json(&serde_json::json!({"schema":1,"folders":saved,"suggested":suggested}));
    }
    println!("Project folders\n  ~/dev  ·  Always included");
    for folder in &saved {
        println!("  {}", human_path(folder));
    }
    mention_folders(&suggested);
    Ok(())
}
fn names(folders: &[PathBuf], separator: &str) -> String {
    let names: Vec<_> = folders.iter().map(|p| human_path(p)).collect();
    names.join(separator)
}
pub fn mention_folders(suggested: &[PathBuf]) {
    if !suggested.is_empty() {
        println!(
            "\nFound projects with worktrees in {}. Include them with botmop config folders {}",
            names(suggested, ", "),
            names(suggested, " ")
        );
    }
}
/// Offer common project folders once. Either answer is remembered.
pub fn offer_folders(dir: &Path) -> Result<()> {
    if !projects::saved(dir).is_ok_and(|s| s.is_none()) {
        return Ok(());
    }
    let suggested = projects::suggest(dir);
    if suggested.is_empty() {
        return Ok(());
    }
    println!(
        "Found projects with worktrees in {}.",
        names(&suggested, ", ")
    );
    let folders = loop {
        print!("Include them in every scan? [Y/n]  ");
        crate::print::Out.flush()?;
        let mut answer = String::new();
        if io::stdin().read_line(&mut answer)? == 0 {
            return Ok(());
        }
        match answer.trim().to_lowercase().as_str() {
            "" | "y" | "yes" => break suggested.into_iter().collect(),
            "n" | "no" => break BTreeSet::new(),
            _ => println!("Enter y or n."),
        }
    };
    let j = Journal::open(dir.to_owned())?;
    projects::save(&j.dir, &folders)?;
    println!("Saved. Change this with botmop config folders.");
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
    crate::print::Out.flush()?;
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
    let codex = git::codex_worktrees();
    let agent = |p: &Path| {
        p.ends_with(".codex/worktrees")
            || p.ends_with(".claude/worktrees")
            || codex.as_deref() == Some(p)
    };
    let mut candidates = BTreeSet::new();
    for t in trees {
        if let Some(root) = t
            .path
            .ancestors()
            .skip(1)
            .find(|p| agent(p))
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

const RETIRE: &str = "Remove finished worktrees after their work is merged";
/// Whether an agent's worktrees are under this root, or will be.
fn managed_root(root: &Path, trees: &[&Tree]) -> bool {
    git::agent_folder(root) != (false, false) || trees.iter().any(|t| t.owner != Owner::Git)
}
fn quiet_days(form: &mut super::ui::Wizard, title: &str) -> Result<Option<u64>> {
    let periods = [3, 7, 14, 30];
    let mut options = periods
        .iter()
        .map(|n| format!("{n} quiet days"))
        .collect::<Vec<_>>();
    options.push("Enter a different period…".into());
    let Some(age) = form.select(
        title,
        &options,
        false,
        "A change, a new session or a program using the worktree restarts the quiet period.",
    )?
    else {
        return Ok(None);
    };
    if let Some(n) = periods.get(age[0]) {
        return Ok(Some(*n));
    }
    let Some(input) = form.input("Quiet days before cleanup", "3")? else {
        return Ok(None);
    };
    parse_days(&input).map(Some)
}
fn parse_days(input: &str) -> Result<u64> {
    let days = input
        .parse::<u64>()
        .context("enter a whole number of days")?;
    ensure!((3..=3650).contains(&days), "choose 3 to 3650 quiet days");
    Ok(days)
}

fn interactive_rule(
    trees: &[Tree],
    roots: &[PathBuf],
    form: &mut super::ui::Wizard,
) -> Result<Option<Auto>> {
    let mut labels = roots
        .iter()
        .map(|root| {
            let count = trees.iter().filter(|t| t.path.starts_with(root)).count();
            format!("{}  ·  {count} worktrees", human_path(root))
        })
        .collect::<Vec<_>>();
    labels.push("Enter another directory…".into());
    let Some(selected) = form.select(
        "Where are your linked worktrees?",
        &labels,
        false,
        "This rule covers current and future worktrees under the selected root.",
    )?
    else {
        return Ok(None);
    };
    let root = if let Some(p) = roots.get(selected[0]) {
        p.clone()
    } else {
        let Some(input) = form.input("Directory for linked worktrees", "")? else {
            return Ok(None);
        };
        ensure!(!input.is_empty(), "enter a dedicated directory");
        choose_root(&input, roots)?
    };
    let matching = trees
        .iter()
        .filter(|t| t.path.starts_with(&root) && t.path != root)
        .collect::<Vec<_>>();
    let managed = managed_root(&root, &matching);
    let kinds = [
        "Clean generated files and keep worktrees".into(),
        RETIRE.into(),
    ];
    let grant = Grant {
        root,
        enable: true,
        preview: false,
    };
    let Some(kind) = form.select(
        "What should Botmop clean?",
        &kinds,
        false,
        if managed {
            "Both need session hooks for agent worktrees. Each has its own approval."
        } else {
            "Generated files and merged worktrees need separate approvals."
        },
    )?
    else {
        return Ok(None);
    };
    if kind[0] == 1 {
        let Some(how) = form.select(
            "How do you merge finished work?",
            &[
                "With pull requests on GitHub".into(),
                "Into a branch on this computer".into(),
            ],
            false,
            "Choose the second if you merge here, whether or not you push afterwards.",
        )?
        else {
            return Ok(None);
        };
        let local = how[0] == 1;
        let every = if managed {
            let Some(branches) = form.select(
                "Which branches count?",
                &["Every branch".into(), "Only branches with a prefix".into()],
                false,
                "The work in each worktree still has to be merged.",
            )?
            else {
                return Ok(None);
            };
            branches[0] == 0
        } else {
            false
        };
        let prefix = if every {
            None
        } else {
            let example = if !managed {
                "agent/"
            } else if git::agent_folder(&grant.root).0 {
                "codex/"
            } else {
                "claude/"
            };
            let Some(prefix) = form.input("Source branch prefix", example)? else {
                return Ok(None);
            };
            Some(prefix)
        };
        let Some(base) = form.input("Destination branch", "main")? else {
            return Ok(None);
        };
        let Some(past) = form.select(
            "Which merges count?",
            &["Future merges only".into(), "Include past merges".into()],
            false,
            if managed {
                "Every worktree still needs its quiet days and a fresh merge check."
            } else {
                "Every checkout still needs 24 quiet hours and a fresh merge check."
            },
        )?
        else {
            return Ok(None);
        };
        let days = if managed {
            let Some(days) = quiet_days(form, "How long should a worktree stay unused?")? else {
                return Ok(None);
            };
            Some(days)
        } else {
            None
        };
        return Ok(Some(Auto::Merged {
            grant,
            local,
            any_branch: prefix.is_none(),
            prefix,
            base,
            include_existing: past[0] == 1,
            copy_ignored: false,
            agents: managed,
            days,
        }));
    }
    let suggestions = suggestions(&matching);
    let mut labels = suggestions
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>();
    labels.push("Enter paths…".into());
    let Some(selected) = form.select(
        "Which folders should Botmop verify?",
        &labels,
        true,
        "Select one or more checkout-relative paths. Botmop verifies the contents before removal.",
    )?
    else {
        return Ok(None);
    };
    let mut chosen = BTreeSet::new();
    for i in selected {
        if let Some(path) = suggestions.get(i) {
            chosen.insert(path.clone());
        } else {
            let Some(list) = form.input("Relative paths separated by commas", "")? else {
                return Ok(None);
            };
            chosen.extend(paths(&list, &[])?);
        }
    }
    let Some(days) = quiet_days(form, "How long should files stay unchanged?")? else {
        return Ok(None);
    };
    Ok(Some(Auto::Outputs {
        grant,
        path: chosen.into_iter().collect(),
        days,
        downloads: false,
        removal: super::Removal::default(),
    }))
}

pub fn init(cli: &Cli, preview: bool) -> Result<()> {
    ensure!(cli.repo.len() <= 1, "select a single repository");
    let repo = git::primary(cli.repo.first().map_or(Path::new("."), PathBuf::as_path))
        .context("run inside a Git repository or pass --repo DIR")?;
    let state = journal::load(&journal::location()?)?;
    let existing: Vec<_> = state.rules.iter().filter(|r| r.repo == repo).collect();
    let trees = super::worktrees(&repo)?;
    let options = roots(&trees);
    if cli.json {
        return json(
            &serde_json::json!({"schema":1,"repo":repo,"roots":options,"rules":existing,"default_method":state.default_method}),
        );
    }
    if !preview && super::ui::enabled(cli) {
        let scope = if state.paused {
            format!("{}  ·  Paused", human_path(&repo))
        } else {
            human_path(&repo)
        };
        let mut form = super::ui::Wizard::open(scope)?;
        let Some(request) = interactive_rule(&trees, &options, &mut form)? else {
            drop(form);
            println!("Cancelled. No changes.");
            return Ok(());
        };
        return auto(cli, &request, Some(form));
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
    let managed = managed_root(&root, &matching);
    println!("\n  1  Clear generated files and keep the worktrees");
    println!("  2  {RETIRE}");
    if managed {
        println!("Both need session hooks for agent worktrees.")
    }
    let Some(choice) = ask("Choose a rule [1]")? else {
        return Ok(());
    };
    let grant = Grant {
        root,
        enable: true,
        preview: false,
    };
    let request = if choice == "2" {
        println!("\n  1  Merged with pull requests on GitHub");
        println!("  2  Merged into a branch on this computer, whether or not you push it");
        let Some(how) = ask("How do you merge finished work? [1]")? else {
            return Ok(());
        };
        ensure!(matches!(how.as_str(), "" | "1" | "2"), "choose 1 or 2");
        let Some(prefix) = ask(if managed {
            "Source branch prefix, such as claude/, or return for every branch"
        } else {
            "Source branch prefix, such as agent/"
        })?
        else {
            return Ok(());
        };
        let Some(base) = ask("Destination branch [main]")? else {
            return Ok(());
        };
        let Some(past) = ask("Include past merges? [y/N]")? else {
            return Ok(());
        };
        let days = if managed {
            let Some(timing) = ask("Quiet days before removal [3]")? else {
                return Ok(());
            };
            Some(if timing.is_empty() {
                super::AGENT_DAYS
            } else {
                parse_days(&timing)?
            })
        } else {
            None
        };
        let prefix = Some(prefix).filter(|p| !(managed && p.is_empty()));
        Auto::Merged {
            grant,
            local: how == "2",
            any_branch: prefix.is_none(),
            prefix,
            base: if base.is_empty() { "main".into() } else { base },
            include_existing: past.eq_ignore_ascii_case("y"),
            copy_ignored: false,
            agents: managed,
            days,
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
            parse_days(&timing)?
        };
        Auto::Outputs {
            grant,
            path,
            days,
            downloads: false,
            removal: super::Removal::default(),
        }
    };
    println!("\nReview your rule");
    auto(cli, &request, None)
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
