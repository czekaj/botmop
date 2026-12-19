use super::*;
use botmop::{
    artifact::Kind,
    disk::{Space, Usage},
    git::{Commit, History, Landed, Owner, Tree},
    inventory::{Event, Options, Output, Report, Row, Tally},
    journal::Target,
    policy::DAY,
};
use ratatui::{Terminal, backend::TestBackend};

fn render(w: u16, h: u16, render: impl FnOnce(&mut Frame)) -> String {
    let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
    term.draw(render).unwrap();
    term.backend()
        .buffer()
        .content
        .iter()
        .map(|c| c.symbol())
        .collect()
}

#[test]
fn method_and_default_stay_visible_on_small_monochrome_terminals() {
    for (w, h, color) in [(44, 14, false), (68, 18, true), (82, 21, true)] {
        let prompt = form::MethodPrompt {
            title: "Clean once",
            scope: "2 folders",
            total: Some(1250000000),
            saved: None,
            current: Method::Trash,
            remember: true,
            can_save: true,
        };
        let view = render(w, h, |f| {
            prompt.draw(f, f.area(), Theme::palette(color, true, false))
        });
        for label in [
            "◉  macOS Trash",
            "○  Permanent deletion",
            "Save as my default",
            "2 folders",
            "review",
        ] {
            assert!(view.contains(label), "{w}×{h} lost {label}");
        }
    }
}
#[test]
fn motion_is_optional_and_independent_of_the_gauge() {
    let view = |frame, motion| {
        render(86, 23, |f| {
            progress::draw(
                f,
                Theme::palette(true, true, false),
                &progress::Status {
                    title: "Checking worktrees".into(),
                    count: Some("3 of 8".into()),
                    gauge: Some((0.375, "/worktrees/demo".into())),
                    key: Some("quit"),
                    note: None,
                },
                &mut Default::default(),
                frame,
                motion,
            );
        })
    };
    assert_ne!(view(0, true), view(6, true));
    assert_eq!(view(0, false), view(6, false));
    for part in ["Checking worktrees", "3 of 8", "/worktrees/demo", "q quit"] {
        assert!(view(0, false).contains(part), "lost {part}");
    }
    assert_eq!(include_str!("mop.txt").lines().count(), 24 * 32);
    // The bar starts in the same column as the title above it.
    let still = lines(&view(0, false), 86);
    let at = still
        .iter()
        .position(|l| l.contains("Checking worktrees"))
        .unwrap();
    let indent = |l: &String| l.chars().take_while(|c| *c == ' ').count();
    assert_eq!(indent(&still[at]), indent(&still[at + 1]), "{still:#?}");
    let bar = gauge(0.375, 8, Theme::palette(true, true, false));
    assert_eq!(bar.to_string(), "━━━─────");
}

/// A rendered screen, one string per row.
fn lines(view: &str, width: usize) -> Vec<String> {
    let cells = view.chars().collect::<Vec<_>>();
    cells.chunks(width).map(|l| l.iter().collect()).collect()
}

#[test]
fn the_steps_name_only_the_screens_a_cleanup_has() {
    let theme = Theme::palette(true, true, false);
    let steps = |names: &[&str], at| tabs(theme, names, at).to_string();
    assert_eq!(steps(&STEPS, 0), "◉ Folders ── ○ Method ── ○ Review");
    assert_eq!(steps(&STEPS, 2), "✓ Folders ── ✓ Method ── ◉ Review");
    // Linux has one method, so no step asks for it or marks it done.
    assert_eq!(steps(&FIXED_STEPS, 0), "◉ Folders ── ○ Review");
    assert_eq!(steps(&FIXED_STEPS, 1), "✓ Folders ── ◉ Review");
}

#[test]
fn a_receipt_says_freed_only_when_the_disk_agrees() {
    use crate::console::freed;
    let gb = 1_000_000_000;
    let plain = |text: &str| (text.to_owned(), None);
    assert_eq!(
        freed(2, gb, Some(1_000_000_000)),
        plain("2 folders removed  ·  1.00 GB freed")
    );
    // Sizes are estimates, so a disk within a tenth agrees.
    assert_eq!(
        freed(1, gb, Some(950_000_000)),
        plain("1 folder removed  ·  1.00 GB freed")
    );
    // A disk that reports late must not read as nothing freed.
    let (summary, note) = freed(2, gb, Some(0));
    assert_eq!(summary, "2 folders removed  ·  1.00 GB");
    let note = note.unwrap();
    assert!(
        note.starts_with("Free space changed by +0 B so far."),
        "{note}"
    );
    assert!(note.lines().count() == 2 && note.lines().all(|l| l.chars().count() <= 76));
    let (_, shrank) = freed(2, gb, Some(-5_000_000));
    assert!(shrank.unwrap().contains("by −5.00 MB so far"));
    // No reading from the disk, or nothing removed: nothing to compare.
    assert_eq!(freed(2, gb, None), plain("2 folders removed  ·  1.00 GB"));
    assert_eq!(freed(0, 0, Some(0)), plain("No folders removed"));
}

#[test]
fn statuses_and_warnings_use_plain_words() {
    let row = sample("downloads_off", Owner::Git);
    let report = Report::new(vec![], vec![], &Options::default());
    let brief = |code| crate::console::brief(code, &row, &report);
    assert_eq!(brief("downloads_off"), "Install, unselected");
    assert_eq!(brief("no_outputs"), "Nothing to clean");
    assert_eq!(brief("unsupported_kind"), "Nothing supported");
    let explained = crate::console::lines(&row, 2 * DAY).join("\n");
    // The words stand alone, without the program's own name for the reason.
    let words = "An install. Choose it on the cleanup screen or add --downloads";
    assert!(explained.contains(words), "{explained}");
    assert!(!explained.contains("downloads_off"), "{explained}");
    assert_eq!(
        crate::console::UNSEEN,
        "Botmop can't see scheduled or remote jobs, or other people using these folders."
    );
}

fn sample(reason: &str, owner: Owner) -> Row {
    let tree = Tree {
        repo: "/dev/app".into(),
        path: "/trees/site".into(),
        branch: Some("feature".into()),
        head: "0123456789abcdef".into(),
        admin: "/git/worktrees/site".into(),
        root_id: Default::default(),
        admin_id: Default::default(),
        repo_id: Default::default(),
        locked: false,
        owner,
    };
    let usage = Usage {
        latest: DAY,
        exclusive: 1_000_000,
        ..Default::default()
    };
    Row {
        id: "W101".into(),
        tree,
        usage: usage.clone(),
        reasons: if reason == "ready" {
            vec![]
        } else {
            vec![reason.into()]
        },
        outputs: vec![Output {
            path: "dist".into(),
            kind: Kind::Build,
            usage,
            reason: reason.into(),
            target: None,
            hidden: None,
        }],
        other_bytes: 0,
        other_folders: vec![],
        filtered: 0,
        history: None,
    }
}

#[test]
fn preview_explains_eligibility_and_names_the_blocker() {
    let report = Report {
        schema: 1,
        scanned_at: 2 * DAY,
        days: 3,
        rows: vec![
            sample("ready", Owner::Git),
            sample("app_open", Owner::Claude),
            sample("recent", Owner::Codex),
        ],
        warnings: vec![],
        ready_bytes: 1_000_000,
        waiting_bytes: 1_000_000,
        offered_bytes: 0,
        allocated_bytes: 3_000_000,
        estimated_bytes: 3_000_000,
        unknown_bytes: 0,
    };
    let rows = report.rows.iter().collect::<Vec<_>>();
    let draw = |w, rows: &[&Row]| {
        render(w, 21, |f| {
            browser::Browser::default().draw(
                f,
                f.area(),
                Theme::palette(true, true, false),
                &report,
                rows,
            )
        })
    };
    for w in [44, 65, 76, 82] {
        let view = draw(w, &rows);
        let waits = if w >= 48 {
            "After apps quit"
        } else {
            "App open"
        };
        for text in [
            "Can clean now",
            "Claude Code open",
            "1 of 3 days idle",
            "Not cleaned",
            waits,
        ] {
            assert!(view.contains(text), "width {w} lost {text}");
        }
        assert!(!view.contains("Removed") && !view.contains("Waiting"));
        // The header and the preview panel carry what helps a person decide.
        assert!(view.contains("Last change 1d ago"), "width {w}: {view}");
        for clutter in ["Preview", "files", "W101"] {
            assert!(!view.contains(clutter), "width {w} shows {clutter}: {view}");
        }
        // With nothing waiting for an app, that total has no place.
        let rest = draw(w, &[rows[0], rows[2]]);
        for text in ["Can clean now", "1 of 3 days idle", "Not cleaned"] {
            assert!(rest.contains(text), "width {w} lost {text}");
        }
        assert!(
            !rest.contains("apps quit") && !rest.contains("App open"),
            "width {w} names a total that is empty: {rest}"
        );
    }
    let total = |waiting_bytes| {
        crate::console::summary(&Report {
            waiting_bytes,
            rows: vec![],
            ..Report::new(vec![], vec![], &Options::default())
        })
    };
    assert_eq!(total(0), "Can clean now  0 B    0 worktrees");
    assert!(total(1_000_000).contains("    After apps quit  1.00 MB    "));
}

#[test]
fn shared_space_counts_only_when_every_copy_is_selected() {
    // Two real files stand in for copies, so this also runs on Linux.
    let copy = |file: &str, reason: &str| {
        let mut row = sample(reason, Owner::Git);
        let output = &mut row.outputs[0];
        let space = Space {
            private: 0,
            copies: Some((7, 2)),
        };
        output.usage = Usage::default();
        let file = std::fs::metadata(file).unwrap();
        output.usage.add(&file, Some(space), DAY);
        output.target = Some(Target {
            tree: row.tree.clone(),
            rel: "dist".into(),
            kind: Kind::Build,
            digest: String::new(),
            parent_id: Default::default(),
            root_id: Default::default(),
            bytes: output.usage.estimate(),
            copies: Default::default(),
        });
        row
    };
    let report = |second: &str| {
        let rows = vec![copy("Cargo.toml", "ready"), copy("Cargo.lock", second)];
        Report::new(rows, vec![], &Options::default())
    };

    let both = report("ready");
    let targets = both.targets("ready");
    let shared = targets[0].copies.waiting();
    assert!(shared > 0 && targets.iter().all(|t| t.bytes == 0));
    assert_eq!((both.ready_bytes, both.waiting_bytes), (shared, 0));
    let mut folders = cleanup::Folders::new(&targets, &[], vec![], true);
    let view = |folders: &cleanup::Folders| {
        render(82, 21, |f| {
            folders.draw(f, f.area(), Theme::palette(true, true, false), None)
        })
    };
    let size = bytes(shared);
    let all = view(&folders);
    // This cleanup has one method, so the steps don't name one.
    assert!(all.contains("◉ Folders ── ○ Review"), "{all}");
    assert!(!all.contains("Method"), "{all}");
    let choice = view(&cleanup::Folders::new(&targets, &[], vec![], false));
    assert!(
        choice.contains("◉ Folders ── ○ Method ── ○ Review"),
        "{choice}"
    );
    // The bar starts under the first letter of the heading above it.
    let rows = lines(&all, 82);
    let at = rows.iter().position(|l| l.contains("selected")).unwrap();
    assert!(!rows[at].starts_with(' '), "{}", rows[at]);
    assert!(rows[at + 1].starts_with(['━', '─']), "{}", rows[at + 1]);
    assert!(all.contains(&format!("{size} selected")), "{all}");
    assert!(all.contains(&format!("Shares {size} with copies")), "{all}");
    folders.items[1].selected = false;
    let one = view(&folders);
    assert!(one.contains(&format!("{} selected", bytes(0))), "{one}");

    // The space returns with the copy that has to wait, or not at all.
    let later = report("app_open");
    assert_eq!((later.ready_bytes, later.waiting_bytes), (0, shared));
    let never = report("recent");
    assert_eq!((never.ready_bytes, never.waiting_bytes), (0, 0));
}

#[test]
fn the_list_opens_before_every_worktree_is_checked() {
    let checked = sample("ready", Owner::Git);
    let waiting = Row::waiting(&sample("recent", Owner::Codex).tree);
    assert!(waiting.is_waiting() && !checked.is_waiting());
    let report = Report::new(vec![checked.early(), waiting], vec![], &Options::default());
    let rows = report.rows.iter().collect::<Vec<_>>();
    let view = |checking| {
        let mut list = browser::Browser::default();
        list.checking = checking;
        render(82, 21, |f| {
            list.draw(
                f,
                f.area(),
                Theme::palette(true, true, false),
                &report,
                &rows,
            )
        })
    };
    let early = view(Some((1, 2)));
    for text in [
        "Checking 1 of 2",
        "◌ Checking",
        "● Can clean now",
        " q quit",
    ] {
        assert!(early.contains(text), "lost {text}");
    }
    // Cleaning waits for the last check, which settles what each folder frees.
    assert!(!early.contains(" c clean"));
    let done = view(None);
    assert!(done.contains(" c clean") && done.contains("2 worktrees"));
}
#[test]
fn the_cleaning_screen_counts_folders_and_says_when_it_is_stopping() {
    let view = |place: Option<(usize, &str)>, stopping| {
        let place = place.map(|(i, path)| (i, path.to_owned()));
        let status = progress::Status::cleaning(place, 200, stopping);
        render(86, 23, |f| {
            let theme = Theme::palette(true, true, false);
            progress::draw(f, theme, &status, &mut Default::default(), 0, false);
        })
    };
    let start = view(None, false);
    assert!(start.contains("Rechecking and cleaning folders") && start.contains("q stop"));
    let middle = view(Some((11, "~/dev/app/dist")), false);
    for part in ["12 of 200", "~/dev/app/dist", "q stop"] {
        assert!(middle.contains(part), "lost {part}");
    }
    let stopping = view(Some((11, "~/dev/app/dist")), true);
    assert!(stopping.contains("Stopping after this folder"));
    assert!(stopping.contains("12 of 200") && !stopping.contains("q stop"));
}
#[test]
fn progress_counts_what_is_found_and_then_what_is_checked() {
    let mut tally = Tally::default();
    let mut step = |event| {
        tally.accept(event).unwrap();
        let status = progress::Status::of(&tally);
        assert_eq!(status.key, Some("quit"));
        (status.title, status.count, status.gauge)
    };
    let finding = |count: &str| ("Finding worktrees".into(), Some(count.to_owned()), None);
    assert_eq!(step(Event::Repos(1)), finding("1 repository"));
    assert_eq!(step(Event::Repos(14)), finding("14 repositories"));
    assert_eq!(step(Event::Listed(212)), finding("212 worktrees"));
    let row = sample("ready", Owner::Git);
    let trees = vec![row.tree.clone(), row.tree.clone()];
    let (title, count, gauge) = step(Event::Trees(trees));
    assert_eq!(
        (title.as_str(), count.as_deref()),
        ("Checking worktrees", Some("0 of 2"))
    );
    assert_eq!(gauge, Some((0., String::new())));
    let (_, count, gauge) = step(Event::Checked(1, Box::new(Ok(row))));
    assert_eq!(count.as_deref(), Some("1 of 2"));
    assert_eq!(gauge, Some((0.5, "/trees/site".into())));
}

fn history(ahead: usize, behind: usize) -> History {
    let commit = |id: &str, time, subject: &str| Commit {
        id: id.into(),
        time,
        subject: subject.into(),
    };
    let commits = [
        commit("a1b2c3d", DAY + DAY / 2, "Fix the login redirect"),
        commit("9f8e7d6", DAY, "Add a test for the redirect"),
    ];
    History {
        base: "main".into(),
        ahead,
        behind,
        commits: commits.into_iter().take(ahead).collect(),
        remote: false,
        landed: (ahead > 0).then_some(Landed::Missing),
        held: None,
    }
}
/// The card as Enter opens it on the only row of a list.
fn card(size: (u16, u16), row: Row, commits: card::Commits, color: bool) -> String {
    let report = Report {
        schema: 1,
        scanned_at: 2 * DAY,
        days: 3,
        rows: vec![row],
        warnings: vec![],
        ready_bytes: 0,
        waiting_bytes: 0,
        offered_bytes: 0,
        allocated_bytes: 0,
        estimated_bytes: 0,
        unknown_bytes: 0,
    };
    let rows = report.rows.iter().collect::<Vec<_>>();
    let mut list = browser::Browser::default();
    list.details = true;
    list.commits.know(&rows[0].id, commits);
    let theme = Theme::palette(color, true, false);
    for line in card::lines(rows[0], &report, list.commits.get("W101"), 60, theme) {
        assert!(line.width() <= 60, "{line}");
    }
    render(size.0, size.1, |f| {
        list.draw(f, f.area(), theme, &report, &rows)
    })
}

#[test]
fn the_card_shows_what_a_worktree_holds_and_whether_it_can_be_cleaned() {
    let commits = card::Commits::Read(history(2, 14));
    let view = card((100, 30), sample("ready", Owner::Claude), commits, true);
    for text in [
        "app / feature",
        " ● Can clean now ",
        "/trees/site",
        "✓ Idle 1 day",
        "✓ No local changes",
        "✓ Not in use",
        "Folders  ·  1",
        "● dist",
        "Site build",
        "Commits on this branch  ·  2",
        "Not found in main.",
        "a1b2c3d  Fix the login redirect",
        "12h ago",
        "9f8e7d6  Add a test for the redirect",
        "1d ago",
        "main has 14 newer commits.",
        "Claude worktree  ·  W101  ·  commit 0123456789ab",
        " esc back",
    ] {
        assert!(view.contains(text), "lost {text} in {view}");
    }
    assert!(!view.contains("↑↓ scroll"));
    // A scan can't tell that an app is closed, so the card never says so.
    assert!(!view.contains("closed"));
    // Counts no decision needs stay off the card.
    assert!(!view.contains("allocated") && !view.contains("0 files"));
    // The list's own keys and its rows are gone while the card is open.
    assert!(!view.contains("inspect") && !view.contains("Estimate"));
}

#[test]
fn the_card_names_what_holds_a_worktree_back() {
    let view = |reason, owner| {
        let commits = card::Commits::Read(history(0, 0));
        card((100, 30), sample(reason, owner), commits, true)
    };
    let recent = view("recent", Owner::Codex);
    for text in [
        " ◷ 1 of 3 days idle ",
        "◷ 1 of 3 days idle ●○○",
        "Needs 3 full days without changes before cleanup.",
        "◇ dist",
        "━  1 of 3 days idle",
        "Every commit here is already in main.",
    ] {
        assert!(recent.contains(text), "lost {text} in {recent}");
    }
    assert!(!recent.contains("newer commit") && !recent.contains("After apps quit"));
    let open = view("app_open", Owner::Claude);
    for text in [
        " ◷ Claude Code open ",
        "◷ Claude Code open",
        "Quit Claude Code and its helpers, then scan again.",
        "◷ dist",
        "After Claude Code quits",
        "◷ After apps quit  1.00 MB",
    ] {
        assert!(open.contains(text), "lost {text} in {open}");
    }
    let changed = view("local_changes", Owner::Git);
    assert!(changed.contains(" ◇ Local changes ") && changed.contains("✕ Local changes"));
    assert!(!changed.contains("No local changes"));
    // A worktree in use hides whether its app is open, so the card says
    // nothing about the app.
    let used = view("in_use", Owner::Claude);
    assert!(used.contains("✕ In use") && !used.contains("Claude Code"));
    let paused = view("paused", Owner::Git);
    assert!(paused.contains("✕ Cleanup is paused") && paused.contains("✓ No local changes"));

    use card::Tone::*;
    let report = Report::new(vec![], vec![], &Options::default());
    let tone = |reason| card::state(&sample(reason, Owner::Claude), &report).0;
    let tones = ["ready", "app_open", "recent", "local_changes"].map(tone);
    assert_eq!(tones, [Go, Wait, Wait, Hold]);
}

#[test]
fn the_card_fits_small_and_plain_terminals() {
    for (size, color) in [((44, 14), false), ((60, 19), true), ((76, 21), false)] {
        let commits = card::Commits::Read(history(2, 1));
        let view = card(size, sample("ready", Owner::Claude), commits, color);
        for text in [
            "app / feature",
            "● Can clean now",
            "/trees/site",
            " esc back",
        ] {
            assert!(view.contains(text), "{size:?} lost {text} in {view}");
        }
        // What doesn't fit is a scroll away.
        assert!(view.contains("↑↓ scroll"), "{size:?} {view}");
    }
}

#[test]
fn the_card_says_where_its_commits_stand() {
    let view = |commits| card((100, 30), sample("ready", Owner::Git), commits, true);
    assert!(view(card::Commits::Reading).contains("◌ Reading the commits"));
    assert!(view(card::Commits::Failed).contains("Could not read the commits."));
    assert!(view(card::Commits::NoBase).contains("No main branch to compare with."));

    // A worktree is read once, however often it is asked for, and a project
    // Git can't open ends as a failure instead of reading forever.
    let mut reader = card::Reader::default();
    let tree = sample("ready", Owner::Git).tree;
    let id = tree.id();
    assert!(reader.get(&id).is_none());
    reader.want(&tree, false);
    reader.want(&tree, true);
    assert!(matches!(reader.get(&id), Some(card::Commits::Reading)));
    let ids = std::collections::BTreeSet::from([id.clone()]);
    assert_eq!(reader.read(&ids), 0);
    while reader.poll() {
        std::thread::yield_now();
    }
    assert!(matches!(reader.get(&id), Some(card::Commits::Failed)));
    assert_eq!(reader.read(&ids), 1);

    let long = view(card::Commits::Read(history(62, 1)));
    for text in [
        "Commits on this branch  ·  62",
        "and 60 older",
        "main has 1 newer commit.",
    ] {
        assert!(long.contains(text), "lost {text} in {long}");
    }

    // The heading never says the commits are missing. The line under it says
    // what was found, or that Botmop couldn't tell.
    let stands = |landed, remote, size| {
        let base = if remote { "origin/main" } else { "main" }.into();
        let commits = card::Commits::Read(History {
            base,
            remote,
            landed,
            ..history(2, 3)
        });
        card(size, sample("ready", Owner::Git), commits, true)
    };
    let wide = (100, 30);
    let merged = stands(Some(Landed::Merged), true, wide);
    assert!(merged.contains("The same changes were merged into origin/main."));
    assert!(!merged.contains("Not found") && !merged.contains("Commits not in"));
    let same = stands(Some(Landed::Same), true, wide);
    assert!(same.contains("Nothing here is missing from origin/main."));
    let fetched = stands(Some(Landed::Missing), true, wide);
    assert!(fetched.contains("Not found in origin/main as of your last fetch."));
    assert!(stands(Some(Landed::Missing), false, wide).contains("Not found in main."));
    let unknown = stands(None, true, wide);
    assert!(unknown.contains("Commits on this branch  ·  2"));
    assert!(unknown.contains("Botmop couldn't tell whether origin/main has these changes."));
    assert!(!unknown.contains("Not found") && !unknown.contains("same changes"));
    assert!(!unknown.contains("▲") && !unknown.contains("this computer"));
    // A narrow card wraps the sentence instead of cutting it.
    let narrow = stands(Some(Landed::Missing), true, (46, 40));
    assert!(narrow.contains("Not found in origin/main") && narrow.contains("fetch."));

    let mut detached = sample("ready", Owner::Git);
    detached.tree.branch = None;
    let commits = card::Commits::Read(history(2, 0));
    assert!(card(wide, detached, commits, true).contains("Commits here  ·  2"));
}

/// A folder of a worktree, with the target a scan gives it once it passes.
fn folder(row: &Row, path: &str, kind: Kind, bytes: u64, reason: &str) -> Output {
    let usage = Usage {
        latest: DAY,
        exclusive: bytes,
        ..Default::default()
    };
    let target = Target {
        tree: row.tree.clone(),
        rel: path.into(),
        kind,
        digest: String::new(),
        parent_id: Default::default(),
        root_id: Default::default(),
        bytes,
        copies: Default::default(),
    };
    Output {
        path: path.into(),
        kind,
        usage,
        reason: reason.into(),
        target: matches!(reason, "ready" | "app_open").then_some(target),
        hidden: None,
    }
}
/// A worktree whose main branch lacks `ahead` of its commits.
fn unmerged(ahead: usize, held: Option<botmop::git::Held>) -> History {
    History {
        held,
        ..history(ahead, 3)
    }
}

#[test]
fn unmerged_commits_are_marked_apart_from_the_cleanup_status() {
    use botmop::git::Held;
    let mut rows = vec![
        sample("ready", Owner::Git),
        sample("recent", Owner::Codex),
        sample("ready", Owner::Claude),
    ];
    for (i, row) in rows.iter_mut().enumerate() {
        row.id = format!("W10{i}");
        row.tree.branch = Some(format!("task-{i}"));
    }
    let options = Options {
        at: 2 * DAY,
        days: 3,
        ..Default::default()
    };
    let report = Report::new(rows, vec![], &options);
    let rows = report.rows.iter().collect::<Vec<_>>();
    let mut list = browser::Browser::default();
    let theme = Theme::palette(true, true, false);
    let view = |list: &mut browser::Browser, w: u16| {
        render(w, 21, |f| list.draw(f, f.area(), theme, &report, &rows))
    };
    // Nothing is marked, and the column has no name, until a worktree has
    // commits its main branch lacks.
    list.commits.know("W100", card::Commits::Reading);
    list.commits
        .know("W101", card::Commits::Read(history(0, 2)));
    let merged = History {
        landed: Some(Landed::Merged),
        ..history(2, 3)
    };
    list.commits.know("W102", card::Commits::Read(merged));
    let quiet = view(&mut list, 100);
    assert!(!quiet.contains("not in main"), "{quiet}");
    let rows_shown = lines(&quiet, 100);
    let mut tasks = rows_shown.iter().filter(|l| l.contains("task-"));
    assert!(!tasks.any(|l| l.contains('↑')), "{quiet}");

    // The mark shows whatever the cleanup status is.
    list.commits.know(
        "W100",
        card::Commits::Read(unmerged(2, Some(Held::Here(2)))),
    );
    let remote = Held::Remote("origin/task-1".into());
    list.commits
        .know("W101", card::Commits::Read(unmerged(120, Some(remote))));
    for w in [60, 82, 100] {
        let marked = view(&mut list, w);
        let lines = lines(&marked, w as usize);
        let line = |name: &str| lines.iter().find(|l| l.contains(name)).unwrap().clone();
        // A narrow list has no room to name the column. The panel under it
        // says what the mark means.
        assert_eq!(marked.contains("↑ not in main"), w >= 82, "{marked}");
        assert!(marked.contains("↑ 2 commits not in main"), "{marked}");
        assert!(line("task-0").contains("↑2 "), "width {w}: {marked}");
        assert!(
            line("task-0").contains("Can clean now"),
            "width {w}: {marked}"
        );
        assert!(line("task-1").contains("↑99+"), "width {w}: {marked}");
        assert!(line("task-1").contains("days idle"), "width {w}: {marked}");
        assert!(!line("task-2").contains('↑'), "width {w}: {marked}");
    }
    // The panel under the list says where the commits are.
    let first = view(&mut list, 100);
    let said = "↑ 2 commits not in main, only on this computer";
    assert!(first.contains(said), "{first}");
    list.index = 1;
    let second = view(&mut list, 120);
    let said = "↑ 120 commits not in main, also on origin/task-1 as of last fetch";
    assert!(second.contains(said), "{second}");
    // A narrow window keeps where they are and drops what it has no room for.
    for (w, said) in [
        (60, "↑ 120 commits, also on origin/task-1 as of last fetch"),
        (48, "↑ 120 commits, also on origin/task-1 as of"),
    ] {
        let narrow = view(&mut list, w);
        assert!(narrow.contains(said), "width {w}: {narrow}");
    }
    list.index = 0;
    let narrow = view(&mut list, 48);
    let said = "↑ 2 commits, only on this computer";
    assert!(narrow.contains(said), "{narrow}");
    // A remote can hold the older commits and lack the newest.
    let partly = unmerged(3, Some(Held::Here(1)));
    assert_eq!(
        partly.elsewhere().as_deref(),
        Some("Only this computer has 1 of them.")
    );
    list.commits.know("W100", card::Commits::Read(partly));
    let said = "↑ 3 commits not in main, 1 only on this computer";
    let some = view(&mut list, 100);
    assert!(some.contains(said), "{some}");
    // Room is counted in the cells a terminal draws. A wide letter takes
    // two, so this line is 47 cells of 44 letters: too long for the 44 cells
    // of a 48-column window, where the short form fits.
    let wide = History {
        base: "設定値".into(),
        ..unmerged(1, Some(Held::Here(1)))
    };
    list.commits.know("W100", card::Commits::Read(wide));
    let narrow = view(&mut list, 48);
    let said = "↑ 1 commit, only on this computer";
    assert!(narrow.contains(said), "{narrow}");
    let roomy = view(&mut list, 51);
    assert!(roomy.contains("↑ 1 commit not in"), "{roomy}");
    assert!(roomy.contains("only on this computer"), "{roomy}");
    list.commits.know(
        "W100",
        card::Commits::Read(unmerged(2, Some(Held::Here(2)))),
    );

    // The card says it under the path, in full, at any width.
    let read = |held| card::Commits::Read(unmerged(1, held));
    let wide = card(
        (100, 30),
        sample("ready", Owner::Git),
        read(Some(Held::Here(1))),
        true,
    );
    let said = "▲ 1 commit here isn't in main. Only this computer has it.";
    assert!(wide.contains(said), "{wide}");
    assert!(
        wide.contains("Not found in main. Only this computer has it."),
        "{wide}"
    );
    assert!(wide.contains(" ● Can clean now "), "{wide}");
    let narrow = card(
        (46, 40),
        sample("ready", Owner::Git),
        read(Some(Held::Here(1))),
        true,
    );
    assert!(
        narrow.contains("▲ 1 commit here isn't in main."),
        "{narrow}"
    );
    assert!(narrow.contains("computer has it."), "{narrow}");
    // Where Git couldn't say, the card names no place.
    let unknown = card((100, 30), sample("ready", Owner::Git), read(None), true);
    assert!(
        unknown.contains("▲ 1 commit here isn't in main."),
        "{unknown}"
    );
    assert!(!unknown.contains("this computer") && !unknown.contains("last fetch"));
    // Merged work gets no warning.
    let landed = History {
        landed: Some(Landed::Merged),
        ..history(2, 3)
    };
    let fine = card(
        (100, 30),
        sample("ready", Owner::Git),
        card::Commits::Read(landed),
        true,
    );
    assert!(
        !fine.contains('▲') && !fine.contains("this computer"),
        "{fine}"
    );
}

#[test]
fn the_review_names_unmerged_work_before_the_folders() {
    let mut first = sample("ready", Owner::Git);
    first.tree.admin = "/git/worktrees/one".into();
    let mut second = sample("ready", Owner::Git);
    second.tree.admin = "/git/worktrees/two".into();
    second.tree.path = "/trees/docs".into();
    let target = |row: &Row, path: &str| {
        folder(row, path, Kind::Build, 1_000_000, "ready")
            .target
            .unwrap()
    };
    let ready = [
        target(&first, "dist"),
        target(&first, "dist-test"),
        target(&second, "dist"),
    ];
    let line = "app / feature  ·  2 commits, only on this computer";
    let unmerged = std::collections::BTreeMap::from([
        (first.tree.id(), line.to_owned()),
        ("W-not-chosen".to_owned(), "another worktree".to_owned()),
    ]);
    let (phrase, lines) = cleanup::outline(&ready, &[], &unmerged, Method::Permanent, false);
    assert_eq!(phrase, "CLEAN");
    // Each worktree is named once, ahead of everything else, and only when
    // one of its folders is in the cleanup.
    assert_eq!(lines[0], "Commits not in the main branch");
    assert_eq!(lines[1], format!("  {line}"));
    assert_eq!(lines[2], crate::console::STAYS);
    assert_eq!(lines.iter().filter(|l| l.contains("2 commits")).count(), 1);
    assert!(!lines.iter().any(|l| l.contains("another worktree")));
    let at = |text: &str| lines.iter().position(|l| l.contains(text)).unwrap();
    assert!(at("Commits not in") < at("Can clean now"));
    assert!(at("Can clean now") < at("No undo."));

    // With the work merged, the review starts with the folders.
    let none = Default::default();
    let (phrase, lines) = cleanup::outline(&ready[2..], &ready[..1], &none, Method::Trash, true);
    assert_eq!((phrase, lines[0].as_str()), ("TRASH", "Can clean now"));
    assert!(!lines.iter().any(|l| l.contains("Commits not in")));
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("Queue for up to 24 hours"))
    );
    assert!(
        lines.iter().any(|l| l == "New default  ·  macOS Trash"),
        "{lines:?}"
    );

    // The plain report words it the same way.
    first.history = Some(unmerged_history());
    first.id = first.tree.id();
    first.outputs[0].target = Some(ready[0].clone());
    second.history = Some(history(0, 0));
    second.id = second.tree.id();
    second.outputs[0].target = Some(ready[2].clone());
    let report = Report::new(vec![first, second], vec![], &Options::default());
    let named = report.unmerged(&ready);
    assert_eq!(
        crate::console::unmerged_lines(&named),
        [format!("  {line}")]
    );
    assert!(report.unmerged(&ready[2..]).is_empty());
}
fn unmerged_history() -> History {
    unmerged(2, Some(botmop::git::Held::Here(2)))
}

#[test]
fn installs_are_offered_on_the_cleanup_screen_and_join_it_when_asked_for() {
    use botmop::inventory::Offer;
    let mut row = sample("ready", Owner::Git);
    row.outputs = vec![
        folder(&row, "node_modules", Kind::Npm, 80_000_000, "downloads_off"),
        folder(&row, "dist", Kind::Build, 3_000_000, "ready"),
        folder(&row, "node_modules/.vite", Kind::Vite, 2_000_000, "ready"),
    ];
    row.usage.exclusive = 85_000_000;
    let offers = row.offers();
    assert_eq!(offers.len(), 1);
    // The install takes the cache inside it along.
    assert_eq!(offers[0].usage.estimate(), 82_000_000);
    let report = Report::new(vec![row.clone()], vec![], &Options::default());
    assert_eq!(
        (report.ready_bytes, report.offered_bytes),
        (5_000_000, 80_000_000)
    );
    assert!(crate::console::summary(&report).contains("    Installs  80.0 MB    "));

    // The list and the card give installs a part of their own.
    let rows = report.rows.iter().collect::<Vec<_>>();
    let theme = Theme::palette(true, true, false);
    let mut list = browser::Browser::default();
    let view = render(100, 21, |f| list.draw(f, f.area(), theme, &report, &rows));
    for text in ["● Can clean now", "↻ Installs", "80.0 MB", " c clean"] {
        assert!(view.contains(text), "lost {text} in {view}");
    }
    let opened = card((100, 30), row.clone(), card::Commits::NoBase, true);
    for text in [
        "↻ Installs  80.0 MB",
        "↻ node_modules",
        "Install, unselected",
        "An install. Choose it on the cleanup screen or add --downloads",
    ] {
        assert!(opened.contains(text), "lost {text} in {opened}");
    }

    // While an app holds the worktree, the cleanup screen doesn't offer its
    // install, and the card doesn't say it does.
    let mut busy = row.clone();
    busy.reasons = vec!["app_open".into()];
    assert!(busy.offers().is_empty());
    let opened = card((100, 30), busy, card::Commits::NoBase, true);
    let asked = "An install. Add --downloads to clean it with this worktree’s other folders";
    assert!(opened.contains(asked), "{opened}");
    assert!(
        !opened.contains("Choose it on the cleanup screen"),
        "{opened}"
    );

    // A worktree with nothing but an install still opens the cleanup screen.
    let mut only = row.clone();
    only.outputs.truncate(1);
    only.usage.exclusive = 80_000_000;
    let alone = Report::new(vec![only], vec![], &Options::default());
    let rows = alone.rows.iter().collect::<Vec<_>>();
    let view = render(100, 21, |f| list.draw(f, f.area(), theme, &alone, &rows));
    assert!(
        view.contains(" c clean") && view.contains("↻ Install, unselected"),
        "{view}"
    );

    let targets = report.targets("ready");
    let mut folders = cleanup::Folders::new(&targets, &[], row.offers(), true);
    let draw =
        |folders: &cleanup::Folders, w| render(w, 21, |f| folders.draw(f, f.area(), theme, None));
    let before = draw(&folders, 100);
    for text in [
        "5.00 MB selected   ·   2 of 2 folders",
        "↻ 1 install  ·  up to 82.0 MB  ·  i adds them  ·  each needs installing again",
        " i installs",
    ] {
        assert!(before.contains(text), "lost {text} in {before}");
    }
    assert!(draw(&folders, 60).contains("↻ 1 install  ·  up to 82.0 MB  ·  i adds them"));

    // One that passes its check joins the list, selected, in place of the
    // cache inside it. One that fails a check stays.
    let passed = folder(&row, "node_modules", Kind::Npm, 82_000_000, "ready");
    let other = Offer {
        path: "packages/ui/node_modules".into(),
        ..row.offers()[0].clone()
    };
    let mut both = cleanup::Folders::new(&targets, &[], vec![row.offers()[0].clone(), other], true);
    both.add(vec![
        passed.target.clone().map(Ok),
        Some(Err(anyhow::anyhow!("lock_mismatch"))),
    ]);
    let after = draw(&both, 100);
    for text in [
        "85.0 MB selected   ·   2 of 2 folders",
        "↻ 1 install added  ·  1 failed a check",
        "npm install",
    ] {
        assert!(after.contains(text), "lost {text} in {after}");
    }
    assert!(
        !after.contains("Vite cache") && !after.contains(" i installs"),
        "{after}"
    );

    // The person unselected the cache, and the install would remove it after
    // all. So their choices stay as they are: the install joins unselected,
    // beside the folders inside it, and its row says why.
    let mut kept = cleanup::Folders::new(&targets, &[], row.offers(), true);
    let cache = |item: &&mut cleanup::Item| item.target.rel.ends_with(".vite");
    kept.items.iter_mut().find(cache).unwrap().selected = false;
    kept.add(vec![passed.target.clone().map(Ok)]);
    let state = |kept: &cleanup::Folders| -> Vec<_> {
        let row = |item: &cleanup::Item| (item.target.rel.clone(), item.selected);
        kept.items.iter().map(row).collect()
    };
    let rows = |rows: &[(&str, bool)]| -> Vec<_> {
        let row = |(rel, selected): &(&str, bool)| (std::path::PathBuf::from(rel), *selected);
        rows.iter().map(row).collect()
    };
    let beside = rows(&[
        ("dist", true),
        ("node_modules/.vite", false),
        ("node_modules", false),
    ]);
    assert_eq!(state(&kept), beside);
    // The install's figure counts the cache, so all there is to select is
    // the build and the install.
    assert_eq!(kept.listed(), 85_000_000);
    kept.index = 2;
    let held = draw(&kept, 100);
    for text in [
        "3.00 MB selected   ·   1 of 3 folders",
        "↻ 1 install added  ·  1 not selected: it holds a folder you unselected",
        "□ Holds a folder you unselected. Selecting this removes that folder too.",
    ] {
        assert!(held.contains(text), "lost {text} in {held}");
    }
    // Selecting another row changes nothing about the install.
    kept.index = 1;
    kept.toggle();
    kept.toggle();
    assert_eq!(state(&kept), beside);
    // Selecting the install is the person's own choice. It takes the folders
    // inside it along, the note about it goes, and it stays in focus.
    kept.index = 2;
    kept.toggle();
    assert_eq!(
        state(&kept),
        rows(&[("dist", true), ("node_modules", true)])
    );
    assert_eq!(kept.index, 1);
    let chosen = draw(&kept, 100);
    for text in [
        "85.0 MB selected   ·   2 of 2 folders",
        "↻ Reinstalling may require downloads and scripts.",
    ] {
        assert!(chosen.contains(text), "lost {text} in {chosen}");
    }
    assert!(
        !chosen.contains("not selected") && !chosen.contains("Vite cache"),
        "{chosen}"
    );
    // Selecting every row does the same.
    let mut every = cleanup::Folders::new(&targets, &[], row.offers(), true);
    every.items.iter_mut().find(cache).unwrap().selected = false;
    every.add(vec![passed.target.clone().map(Ok)]);
    every.index = 1;
    every.all(false);
    assert_eq!(every.items.len(), 3);
    every.all(true);
    assert_eq!(
        state(&every),
        rows(&[("dist", true), ("node_modules", true)])
    );
    assert_eq!(every.index, 1);

    // A check that was stopped leaves the install on offer.
    folders.add(vec![None]);
    let stopped = draw(&folders, 100);
    assert!(
        stopped.contains("↻ 1 install  ·  up to 82.0 MB"),
        "{stopped}"
    );
    assert!(stopped.contains("2 of 2 folders") && stopped.contains(" i installs"));

    // When none of the installs pass, the screen stops asking for them.
    let mut none = cleanup::Folders::new(&[], &[], row.offers(), true);
    assert!(draw(&none, 100).contains("Press i to add the installs."));
    none.add(vec![Some(Err(anyhow::anyhow!("lock_mismatch")))]);
    let failed = draw(&none, 100);
    for text in [
        "No install passed the check. Esc goes back.",
        "↻ 1 install failed a check",
    ] {
        assert!(failed.contains(text), "lost {text} in {failed}");
    }
    assert!(!failed.contains("Press i") && !failed.contains(" i installs"));
}

#[test]
fn an_install_inside_another_is_counted_and_chosen_once() {
    let mut row = sample("ready", Owner::Git);
    let browsers = "node_modules/.cache/ms-playwright";
    row.outputs = vec![
        folder(&row, "node_modules", Kind::Npm, 80_000_000, "downloads_off"),
        folder(&row, browsers, Kind::Browsers, 50_000_000, "downloads_off"),
        folder(&row, "dist", Kind::Build, 3_000_000, "ready"),
    ];
    row.usage.exclusive = 133_000_000;
    // The scan measured a cache inside the packages that a filter left out
    // of the list. The packages take it along.
    row.outputs[0].hidden = Some(Usage {
        exclusive: 2_000_000,
        files: 1,
        ..Default::default()
    });
    let offers = row.offers();
    let sizes: Vec<_> = offers.iter().map(|o| o.usage.estimate()).collect();
    assert_eq!(sizes, [132_000_000, 50_000_000]);
    let report = Report::new(vec![row.clone()], vec![], &Options::default());
    assert_eq!(report.offered_bytes, 132_000_000);

    let theme = Theme::palette(true, true, false);
    let targets = report.targets("ready");
    let draw =
        |folders: &cleanup::Folders| render(100, 21, |f| folders.draw(f, f.area(), theme, None));
    let new = || cleanup::Folders::new(&targets, &[], row.offers(), true);
    assert!(draw(&new()).contains("↻ 1 install  ·  up to 132 MB  ·  i adds them"));
    let passed = |path: &str, kind, bytes| {
        let target = folder(&row, path, kind, bytes, "ready").target;
        target.map(Ok)
    };
    let packages = || passed("node_modules", Kind::Npm, 132_000_000);
    let inner = || passed(browsers, Kind::Browsers, 50_000_000);

    // Both pass: the packages take the browsers along.
    let mut both = new();
    both.add(vec![packages(), inner()]);
    let view = draw(&both);
    for text in ["135 MB selected   ·   2 of 2 folders", "↻ 1 install added"] {
        assert!(view.contains(text), "lost {text} in {view}");
    }
    assert!(!view.contains("Browsers"), "{view}");

    // The packages fail: the browsers still stand by themselves.
    let mut child = new();
    child.add(vec![Some(Err(anyhow::anyhow!("lock_mismatch"))), inner()]);
    let view = draw(&child);
    for text in [
        "53.0 MB selected   ·   2 of 2 folders",
        "↻ 1 install added  ·  1 failed a check",
    ] {
        assert!(view.contains(text), "lost {text} in {view}");
    }

    // A check stopped after the packages passed offers the browsers no more,
    // and one stopped before them replaces the browsers once they pass.
    let mut early = new();
    early.add(vec![packages(), None]);
    let view = draw(&early);
    assert!(
        view.contains("↻ 1 install added") && !view.contains(" i installs"),
        "{view}"
    );
    let mut late = new();
    late.add(vec![None, inner()]);
    assert!(draw(&late).contains("↻ 1 install  ·  up to 132 MB"));
    late.add(vec![packages()]);
    let view = draw(&late);
    assert!(
        view.contains("135 MB selected   ·   2 of 2 folders"),
        "{view}"
    );
    assert!(!view.contains("Browsers"), "{view}");

    // The person unselected a cache inside the packages, so the packages join
    // unselected beside it. The browsers inside them are still theirs to
    // choose, in a row of their own.
    let mut nested = row.clone();
    nested.outputs[0].hidden = None;
    let vite = folder(
        &nested,
        "node_modules/.vite",
        Kind::Vite,
        2_000_000,
        "ready",
    );
    nested.outputs.push(vite);
    let report = Report::new(vec![nested.clone()], vec![], &Options::default());
    let targets = report.targets("ready");
    let kept = || {
        let mut kept = cleanup::Folders::new(&targets, &[], nested.offers(), true);
        let cache = |item: &&mut cleanup::Item| item.target.rel.ends_with(".vite");
        kept.items.iter_mut().find(cache).unwrap().selected = false;
        kept
    };
    let state = |kept: &cleanup::Folders| -> Vec<_> {
        let row = |item: &cleanup::Item| (item.target.rel.clone(), item.selected);
        kept.items.iter().map(row).collect()
    };
    let rows = |rows: &[(&str, bool)]| -> Vec<_> {
        let row = |(rel, selected): &(&str, bool)| (std::path::PathBuf::from(rel), *selected);
        rows.iter().map(row).collect()
    };
    let mut apart = kept();
    apart.add(vec![packages(), inner()]);
    assert_eq!(
        state(&apart),
        rows(&[
            ("dist", true),
            ("node_modules/.vite", false),
            ("node_modules", false),
            (browsers, true),
        ])
    );
    let view = draw(&apart);
    assert!(
        view.contains("53.0 MB selected   ·   2 of 4 folders"),
        "{view}"
    );
    // The packages' figure counts the cache and the browsers.
    assert_eq!(apart.listed(), 135_000_000);
    // Selecting the packages takes both along.
    apart.index = 2;
    apart.toggle();
    assert_eq!(
        state(&apart),
        rows(&[("dist", true), ("node_modules", true)])
    );
    // Browsers whose check was stopped stay on offer beside unselected
    // packages, and go with the packages once those are selected.
    let mut stopped = kept();
    stopped.add(vec![packages(), None]);
    let view = draw(&stopped);
    assert!(view.contains("↻ 1 install  ·  up to 50.0 MB"), "{view}");
    stopped.index = 2;
    stopped.toggle();
    let view = draw(&stopped);
    assert!(
        !view.contains(" i installs") && view.contains("2 of 2 folders"),
        "{view}"
    );
}

#[test]
fn a_worktree_with_almost_nothing_to_clean_leads_with_what_is_protected() {
    let mut row = sample("ready", Owner::Git);
    row.outputs = vec![
        folder(&row, "dist", Kind::Build, 142_000_000, "later_writes"),
        folder(&row, "node_modules", Kind::Npm, 9_000_000, "lock_mismatch"),
        folder(&row, "node_modules/.vite", Kind::Vite, 4_100, "ready"),
        // Its files are copies that other folders share.
        folder(&row, "node_modules/.vitest-cache", Kind::Vitest, 0, "ready"),
    ];
    row.usage.exclusive = 151_004_100;
    let report = Report::new(vec![row.clone()], vec![], &Options::default());
    assert_eq!(report.ready_bytes, 4_100);
    assert_eq!(
        crate::console::verdict(&row, &report),
        "Changed after build"
    );

    // The list names the reason, and the panel under it the folder and size.
    let rows = report.rows.iter().collect::<Vec<_>>();
    let theme = Theme::palette(true, true, false);
    let mut list = browser::Browser::default();
    for w in [80, 100] {
        let view = render(w, 21, |f| list.draw(f, f.area(), theme, &report, &rows));
        let lines = lines(&view, w as usize);
        let line = lines.iter().find(|l| l.contains("app / feature")).unwrap();
        assert!(line.contains("◇ Changed after build"), "width {w}: {view}");
        assert!(!line.contains("Can clean now"), "width {w}: {view}");
        let said = "◇ dist  ·  142 MB  ·  Files changed after the build or install ended";
        assert!(view.contains(said), "width {w}: {view}");
        // The little that can be cleaned is still a cleanup away.
        assert!(view.contains(" c clean"), "width {w}: {view}");
    }

    // The card is headed by the reason and shows each folder's reason whole.
    for size in [(80, 40), (100, 40)] {
        let view = card(size, row.clone(), card::Commits::NoBase, true);
        for text in [
            " ◇ Changed after build ",
            "Files changed after the build or install ended",
            "Installed packages differ from the lockfile",
            "Shares its disk space with copies in other folders",
            "● node_modules/.vite",
        ] {
            assert!(view.contains(text), "{size:?} lost {text} in {view}");
        }
        let lines = lines(&view, size.0 as usize);
        let title = lines.iter().find(|l| l.contains("app / feature")).unwrap();
        assert!(!title.contains("Can clean now"), "{size:?}: {view}");
        let shared = lines.iter().find(|l| l.contains(".vitest-cache")).unwrap();
        assert!(shared.contains('◇') && shared.contains("Shared with copies"));
        assert!(!shared.contains("Can clean now"), "{size:?}: {view}");
    }

    // A worktree where the cleanable part counts keeps its heading.
    let mut most = row.clone();
    most.outputs[0] = folder(&most, "dist", Kind::Build, 142_000_000, "ready");
    assert_eq!(
        crate::console::verdict(&most, &report),
        "Can clean now · 142 MB"
    );
    assert_eq!(card::state(&most, &report).2, "Can clean now");
    // So does a small one with nothing protected beside it.
    let mut small = row.clone();
    small.outputs.truncate(3);
    small.outputs.remove(0);
    small.outputs.remove(0);
    small.usage.exclusive = 4_100;
    assert_eq!(card::state(&small, &report).2, "Can clean now");
}

#[test]
fn a_worktree_with_nothing_botmop_cleans_names_what_is_there() {
    use botmop::inventory::Folder;
    // Git ignores them, as it does what a build tool wrote.
    let folder = |path: &str, bytes| Folder {
        path: path.into(),
        bytes,
        ignored: true,
    };
    let mut row = sample("ready", Owner::Git);
    row.outputs.clear();
    row.usage.exclusive = 768_000_000;
    row.other_bytes = 768_000_000;
    row.other_folders = vec![folder("build", 383_000_000), folder(".build", 344_000_000)];
    let report = Report::new(vec![row.clone()], vec![], &Options::default());
    assert_eq!(crate::console::verdict(&row, &report), "Nothing supported");
    let old = ["Protected", "Nothing to clean", "No build or package"];

    // The list says the space isn't cleaned, and the panel under it names
    // the folders that hold it.
    let rows = report.rows.iter().collect::<Vec<_>>();
    let theme = Theme::palette(true, true, false);
    let mut list = browser::Browser::default();
    for w in [80, 100] {
        let view = render(w, 21, |f| list.draw(f, f.area(), theme, &report, &rows));
        for text in [
            "◇ Nothing supported",
            "Not cleaned",
            "◇ build 383 MB  ·  .build 344 MB  ·  Not folders Botmop cleans",
        ] {
            assert!(view.contains(text), "width {w} lost {text} in {view}");
        }
        for text in old {
            assert!(!view.contains(text), "width {w} says {text}: {view}");
        }
    }

    // The card says which folders Botmop cleans and where the space is.
    for size in [(80, 40), (100, 40)] {
        let view = card(size, row.clone(), card::Commits::NoBase, true);
        for text in [
            " ◇ Nothing supported ",
            "Not cleaned",
            "Botmop cleans Vite and VitePress builds",
            "Other files  ·  768 MB",
            "The project’s own files",
            "◇ build",
            "383 MB",
            "◇ .build",
            "344 MB",
        ] {
            assert!(view.contains(text), "{size:?} lost {text} in {view}");
        }
        for text in old {
            assert!(!view.contains(text), "{size:?} says {text}: {view}");
        }
    }
    let explained = crate::console::lines(&row, 2 * DAY).join("\n");
    for text in [
        "This worktree has none.",
        "    768 MB  Other files",
        "    383 MB  build",
        "    344 MB  .build",
    ] {
        assert!(explained.contains(text), "{explained}");
    }

    // With only the project's own folders, there is nothing a tool
    // generated, so nothing Botmop lacks support for.
    let mut own = row.clone();
    for f in &mut own.other_folders {
        f.ignored = false;
    }
    let report = Report::new(vec![own.clone()], vec![], &Options::default());
    assert_eq!(crate::console::verdict(&own, &report), "Nothing to clean");
    let rows = report.rows.iter().collect::<Vec<_>>();
    let view = render(100, 21, |f| list.draw(f, f.area(), theme, &report, &rows));
    let tip = "◇ None of the folders Botmop cleans is here";
    assert!(
        view.contains("◇ Nothing to clean") && view.contains(tip),
        "{view}"
    );
    assert!(!view.contains("Nothing supported"), "{view}");
    let view = card((100, 40), own, card::Commits::NoBase, true);
    for text in [
        " ◇ Nothing to clean ",
        "This worktree has none.",
        "Other files  ·  768 MB",
        "◇ build",
    ] {
        assert!(view.contains(text), "lost {text} in {view}");
    }
    assert!(!view.contains("Nothing supported"), "{view}");
    // So it is where a cleanup left only the source files.
    let mut cleaned = row.clone();
    cleaned.usage.exclusive = 28_700;
    cleaned.other_bytes = 28_700;
    cleaned.other_folders.clear();
    assert_eq!(
        crate::console::verdict(&cleaned, &report),
        "Nothing to clean"
    );
    let view = card((100, 40), cleaned, card::Commits::NoBase, true);
    assert!(view.contains(" ◇ Nothing to clean "), "{view}");
    for text in ["Nothing supported", "Other files"] {
        assert!(!view.contains(text), "says {text}: {view}");
    }

    // Beside folders Botmop cleans, the rest has a section only when it is
    // a large part of the worktree.
    let mut mixed = sample("ready", Owner::Git);
    mixed.other_folders = vec![folder("assets", 2_000_000)];
    mixed.other_bytes = 2_000_000;
    mixed.usage.exclusive = 3_000_000;
    let view = card((80, 40), mixed.clone(), card::Commits::NoBase, true);
    assert!(view.contains("Other files  ·  2.00 MB"), "{view}");
    assert!(view.contains("◇ assets"), "{view}");
    mixed.usage.exclusive = 300_000_000;
    let view = card((80, 40), mixed.clone(), card::Commits::NoBase, true);
    assert!(!view.contains("Other files"), "{view}");
    // The plain report gives the total either way, also with no folder to
    // name, as when one file at the top holds the space.
    mixed.other_folders.clear();
    let explained = crate::console::lines(&mixed, 2 * DAY).join("\n");
    assert!(explained.contains("   2.00 MB  Other files"), "{explained}");

    // A worktree whose folders --kind or --path left out has some. It
    // doesn't read as if it had none.
    let mut skipped = row.clone();
    skipped.filtered = 1;
    assert_eq!(crate::console::verdict(&skipped, &report), "Filtered out");
    let explained = crate::console::lines(&skipped, 2 * DAY).join("\n");
    assert!(explained.contains("left out by --kind or --path"));
    assert!(!explained.contains("This worktree has none"), "{explained}");
    let filtered = Report::new(vec![skipped.clone()], vec![], &Options::default());
    let rows = filtered.rows.iter().collect::<Vec<_>>();
    let view = render(100, 21, |f| list.draw(f, f.area(), theme, &filtered, &rows));
    let tip = "◇ Its folders are left out by --kind or --path";
    assert!(
        view.contains("◇ Filtered out") && view.contains(tip),
        "{view}"
    );
    let view = card((100, 40), skipped, card::Commits::NoBase, true);
    for text in [" ◇ Filtered out ", "left out by --kind or --path"] {
        assert!(view.contains(text), "lost {text} in {view}");
    }
    for text in ["Nothing supported", "This worktree has none"] {
        assert!(!view.contains(text), "says {text}: {view}");
    }
}

#[test]
fn a_cleanup_review_reads_again_what_rests_on_branches_that_changed() {
    use card::Commits::*;
    let tree = sample("ready", Owner::Git).tree;
    let id = tree.id();
    let state = |reader: &card::Reader| match reader.get(&id) {
        Some(Reading) => "reading",
        Some(Read(_)) => "read",
        Some(NoBase) => "no main branch",
        Some(Failed) => "failed",
        None => "not asked",
    };
    let found = || Ok(Some(history(1, 0)));
    let mut reader = card::Reader::default();
    // An answer from before any review counts as it is. The number says
    // which branches it rests on.
    reader.want(&tree, false);
    reader.take(tree.clone(), 0, Some(1), Ok(None));
    assert_eq!(state(&reader), "no main branch");
    // A review keeps it while the branches are as they were.
    reader.begin();
    reader.review(&tree, Some(1));
    assert_eq!(state(&reader), "no main branch");
    // Once a branch changed it is read again, also where the project had no
    // main branch before: it may have one now.
    reader.begin();
    reader.review(&tree, Some(2));
    assert_eq!(state(&reader), "reading");
    // An answer that was on its way from before the review rests on the old
    // branches, so the review waits for a new one.
    reader.take(tree.clone(), 1, Some(1), found());
    assert_eq!(state(&reader), "reading");
    // The read that started after the review counts, whatever it found.
    reader.take(tree.clone(), 2, Some(3), found());
    assert_eq!(state(&reader), "read");

    // An answer on its way counts when it rests on the branches the review
    // found.
    reader.begin();
    reader.review(&tree, Some(4));
    reader.begin();
    reader.review(&tree, Some(5));
    assert_eq!(state(&reader), "reading");
    reader.take(tree.clone(), 3, Some(5), Ok(None));
    assert_eq!(state(&reader), "no main branch");

    // A read that failed is tried again.
    reader.begin();
    reader.review(&tree, Some(6));
    reader.take(tree.clone(), 5, Some(6), Err(anyhow::anyhow!("git failed")));
    assert_eq!(state(&reader), "failed");
    reader.begin();
    reader.review(&tree, Some(6));
    assert_eq!(state(&reader), "reading");
    reader.take(tree.clone(), 6, Some(6), found());
    assert_eq!(state(&reader), "read");
    // Where the branches can't be listed, no earlier answer is taken on
    // trust.
    reader.begin();
    reader.review(&tree, None);
    assert_eq!(state(&reader), "reading");
    reader.take(tree.clone(), 6, None, found());
    assert_eq!(state(&reader), "reading");
    reader.take(tree.clone(), 7, None, found());
    assert_eq!(state(&reader), "read");

    // A review finds the worktree at a commit made after the scan. A read
    // that waits its turn starts from that commit, and so does the one that
    // replaces an answer about the older commit.
    let mut newer = tree.clone();
    newer.head = "f".repeat(40);
    let at_newer = |reader: &card::Reader| {
        let waiting = reader.waiting().map(|t| t.head == newer.head);
        waiting.collect::<Vec<_>>()
    };
    let mut reader = card::Reader::default();
    reader.want(&tree, false);
    assert_eq!(at_newer(&reader), [false]);
    reader.begin();
    reader.review(&newer, Some(1));
    assert_eq!(at_newer(&reader), [true]);
    reader.take(tree.clone(), 0, Some(0), found());
    assert_eq!(state(&reader), "reading");
    assert_eq!(at_newer(&reader), [true, true]);
}
