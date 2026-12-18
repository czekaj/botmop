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
    assert_eq!(brief("downloads_off"), "Needs --downloads");
    assert_eq!(brief("no_outputs"), "Nothing to clean");
    let explained = crate::console::lines(&row, 2 * DAY).join("\n");
    // The words stand alone, without the program's own name for the reason.
    assert!(explained.contains("Requires --downloads"), "{explained}");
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
        }],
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
            "Protected",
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
        for text in ["Can clean now", "1 of 3 days idle", "Protected"] {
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
    let mut folders = cleanup::Folders::new(&targets, &[], true);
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
    let choice = view(&cleanup::Folders::new(&targets, &[], false));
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
    folders.selected[1] = false;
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
        allocated_bytes: 0,
        estimated_bytes: 0,
        unknown_bytes: 0,
    };
    let rows = report.rows.iter().collect::<Vec<_>>();
    let mut list = browser::Browser::default();
    list.details = true;
    list.commits.insert(rows[0].id.clone(), commits);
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
    let (tx, rx) = std::sync::mpsc::channel();
    let mut reading = card::Commits::Reading(rx);
    assert!(reading.poll());
    assert!(view(reading).contains("◌ Reading the commits"));
    let (_, gone) = std::sync::mpsc::channel();
    let mut failed = card::Commits::Reading(gone);
    assert!(!failed.poll());
    assert!(view(failed).contains("Could not read the commits."));
    assert!(view(card::Commits::NoBase).contains("No main branch to compare with."));

    let (tx2, rx2) = std::sync::mpsc::channel();
    tx2.send(Ok(Some(history(62, 1)))).unwrap();
    let mut read = card::Commits::Reading(rx2);
    assert!(!read.poll());
    let long = view(read);
    for text in [
        "Commits on this branch  ·  62",
        "and 60 older",
        "main has 1 newer commit.",
    ] {
        assert!(long.contains(text), "lost {text} in {long}");
    }
    drop(tx);

    // The heading never says the commits are missing. The line under it says
    // what was found, and nothing when nothing was looked for.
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
    assert!(!unknown.contains("Not found") && !unknown.contains("same changes"));
    // A narrow card wraps the sentence instead of cutting it.
    let narrow = stands(Some(Landed::Missing), true, (46, 40));
    assert!(narrow.contains("Not found in origin/main") && narrow.contains("fetch."));

    let mut detached = sample("ready", Owner::Git);
    detached.tree.branch = None;
    let commits = card::Commits::Read(history(2, 0));
    assert!(card(wide, detached, commits, true).contains("Commits here  ·  2"));
}
