use super::*;
use botmop::{
    artifact::Kind,
    disk::{Space, Usage},
    git::{Owner, Tree},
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
    for w in [44, 65, 76, 82] {
        let view = render(w, 21, |f| {
            browser::Browser::default().draw(
                f,
                f.area(),
                Theme::palette(true, true, false),
                &report,
                &rows,
            )
        });
        for text in [
            "Can clean now",
            "Claude Code open",
            "1 of 3 days idle",
            "Protected",
        ] {
            assert!(view.contains(text), "width {w} lost {text}");
        }
        assert!(!view.contains("Removed") && !view.contains("Waiting"));
    }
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
