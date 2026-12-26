use super::*;
use botmop::{
    artifact::Kind,
    disk::{Space, Usage},
    git::{Commit, History, Landed, Owner, Tree},
    inventory::{Event, Options, Output, Report, Row, Tally},
    journal::Target,
    policy::DAY,
    progress::{self as work, Progress, Size, State, Step},
};
use ratatui::{Terminal, backend::TestBackend};
use std::sync::Arc;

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
    for (w, h, color) in [
        (36, 10, false),
        (44, 14, false),
        (68, 18, true),
        (82, 21, true),
    ] {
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
    let bar = render(9, 1, |f| {
        f.render_widget(gauge(0.375, Theme::palette(true, true, false)), f.area());
    });
    assert_eq!(bar, " ━━━─────");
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
    assert_eq!(steps(&STEPS, 0), "Folders   1 of 3");
    assert_eq!(steps(&STEPS, 2), "Review   3 of 3");
    // Linux has one method, so no step asks for it or marks it done.
    assert_eq!(steps(&FIXED_STEPS, 0), "Folders   1 of 2");
    assert_eq!(steps(&FIXED_STEPS, 1), "Review   2 of 2");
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
        stamp: Some("test".into()),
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
            review: None,
            hidden: None,
        }],
        other_bytes: 0,
        other_folders: vec![],
        filtered: 0,
        patches: vec![],
        promised: vec![],
        left_out: vec![],
        unread: vec![],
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
        notes: vec![],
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
    for w in [36, 44, 65, 76, 82, 185] {
        let view = draw(w, &rows);
        assert!(
            view.contains("c Choose folders") && view.contains("1.00 MB ready"),
            "{view}"
        );
        if w >= 62 {
            assert!(
                view.contains("Claude Code open") && view.contains("1 of 3 days idle"),
                "{view}"
            );
        }
        for clutter in [
            "Not cleaned",
            "After apps quit",
            "Last change",
            "W101",
            "━",
            "╭",
        ] {
            assert!(!view.contains(clutter), "width {w} shows {clutter}: {view}");
        }
        let screen = lines(&view, w as usize);
        let selected = screen.iter().position(|l| l.contains("› app")).unwrap();
        assert!(screen[selected - 1].trim().is_empty());
        assert!(screen[selected + 1].trim().is_empty());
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
            review: None,
            note: None,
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

    let mut peers = [copy("Cargo.toml", "ready"), copy("Cargo.lock", "recent")];
    for r in &mut peers {
        r.usage = r.outputs[0].usage.clone();
    }
    let chart = |rows: &[Row]| {
        let chart = projects::Chart::new(rows, &browser::Browser::default(), None);
        render(86, 22, |f| {
            chart.draw(f, f.area(), Theme::palette(true, true, false))
        })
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
    assert!(chart(&peers).contains("Shared") && chart(&peers).contains("100.0%"));
    peers[1].tree.repo = "/another/app".into();
    assert!(chart(&peers).contains(&format!("{size} shared")));
    let all = view(&folders);
    // This cleanup has one method, so the steps don't name one.
    assert!(all.contains("Folders   1 of 2"), "{all}");
    assert!(!all.contains("Method"), "{all}");
    let choice = view(&cleanup::Folders::new(&targets, &[], vec![], false));
    assert!(choice.contains("Folders   1 of 3"), "{choice}");
    // The choice and its total are separate. No duplicate bar.
    let rows = lines(&all, 82);
    let at = rows.iter().position(|l| l.contains("selected")).unwrap();
    assert!(!rows[at].starts_with(' '), "{}", rows[at]);
    assert!(rows[at + 1].trim().is_empty(), "{}", rows[at + 1]);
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
    let report = Report::new(vec![checked, waiting], vec![], &Options::default());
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
    assert!(early.contains(" c Choose folders") && early.contains("━━──"));
    let done = view(None);
    assert!(!done.contains("━━"));
    assert!(done.contains(" c Choose folders") && done.contains("2 worktrees"));
}
/// Work on made-up worktrees, seen from another thread.
struct Shown {
    progress: Arc<Progress>,
    trees: Vec<botmop::git::Tree>,
}
impl Shown {
    fn new(names: &[(&str, u64)]) -> Self {
        let tree = |name: &str| {
            let mut tree = sample("ready", Owner::Claude).tree;
            tree.repo = "/dev/atlas".into();
            tree.branch = Some(format!("claude/{name}"));
            tree.admin_id.ino = name.len() as u64 + 1000;
            tree
        };
        let trees: Vec<_> = names.iter().map(|(name, _)| tree(name)).collect();
        let size = |length| Size { files: 10, length };
        let items = trees.iter().zip(names);
        let items = items.map(|(t, (_, n))| work::Item::new(t, *n, size(*n)));
        Self {
            progress: Arc::new(Progress::new(items.collect())),
            trees,
        }
    }
    fn screen(&self, width: u16, height: u16, color: bool) -> String {
        render(width, height, |f| {
            let theme = Theme::palette(color, true, false);
            let screen = working::Screen {
                head: "Automatic cleanup",
                title: "Setting aside 4 worktrees".into(),
                progress: &self.progress,
                over: None,
                notes: vec![("Nothing is deleted yet.".into(), theme.accent)],
                keys: &[("q", "stop and quit")],
                motion: false,
            };
            let area = viewport(f.area()).unwrap();
            screen.draw(f, area, theme, &mut Default::default());
        })
    }
}
#[test]
fn the_list_shows_how_far_each_worktree_is() {
    let gb = 1_000_000_000;
    let all = [
        ("search", 3 * gb),
        ("menu", 2 * gb),
        ("checkout", gb),
        ("a", gb),
    ];
    let shown = Shown::new(&all);
    let _here = work::show(&shown.progress);
    work::turn(&shown.trees[0], None).end(State::Aside);
    let why = anyhow::anyhow!("local_changes");
    work::turn(&shown.trees[1], None).end(State::stays(&why));
    let turn = work::turn(&shown.trees[2], None);
    work::step(Step::Compare);
    work::read(340_000_000);
    for color in [true, false] {
        for (w, h) in [(36, 10), (60, 16), (80, 24), (120, 40)] {
            let view = shown.screen(w, h, color);
            for part in [
                "2 of 4",
                "✓ atlas / claude/search",
                "− atlas / claude/menu",
                "▸ atlas / claude/checkout",
                "0.3 of 1.0 GB",
            ] {
                assert!(view.contains(part), "{w}×{h} lost {part:?}:\n{view}");
            }
        }
        let view = shown.screen(80, 24, color);
        for part in [
            "Set aside",
            "Stays · Local changes",
            "Comparing files  0.3 of 1.0 GB",
            "· atlas / claude/a ",
            "Nothing is deleted yet.",
        ] {
            assert!(view.contains(part), "lost {part:?}:\n{view}");
        }
    }
    // More of the bar is full, and a step that ends counts from the start.
    let before = shown.progress.ratio();
    work::read(600_000_000);
    assert!(shown.progress.ratio() > before);
    work::step(Step::Unused);
    assert!(
        shown
            .screen(80, 24, true)
            .contains("Making sure nothing uses it")
    );
    drop(turn);
    // Nobody said how it ended, so its turn still comes.
    assert!(
        shown
            .screen(80, 24, true)
            .contains("· atlas / claude/checkout")
    );
}
#[test]
fn progress_counts_what_is_found_and_then_what_is_checked() {
    let mut tally = Tally::default();
    let checks = Arc::new(Progress::default());
    let mut step = |event| {
        tally.accept(event).unwrap();
        let status = progress::Status::of(&tally, &checks);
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
    // The line below the bar names the one that is being checked.
    let _here = work::show(&checks);
    let _turn = work::turn(&row.tree, None);
    work::step(Step::Count);
    (0..1200).for_each(|_| work::file());
    let name = crate::console::name(&row.tree);
    let (_, count, gauge) = step(Event::Checked(1, Box::new(Ok(row))));
    assert_eq!(count.as_deref(), Some("1 of 2"));
    let now = format!("{name}  ·  Counting files  1,200");
    assert_eq!(gauge, Some((0.5, now)));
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
        tip: "base-tip".into(),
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
#[test]
fn the_list_names_an_open_chat_and_chats_it_cannot_read() {
    let note = "Botmop can't read Codex chats. Check for open ones yourself.";
    let report = Report {
        notes: vec![note.into()],
        ..Report::new(
            vec![sample("chat_open", Owner::Claude)],
            vec![],
            &Options::default(),
        )
    };
    let rows = report.rows.iter().collect::<Vec<_>>();
    let theme = Theme::palette(true, true, false);
    for (width, height) in [(80, 21), (80, 12), (60, 21), (60, 12)] {
        for details in [false, true] {
            let mut list = browser::Browser::default();
            list.details = details;
            let view = render(width, height, |f| {
                list.draw(f, f.area(), theme, &report, &rows)
            });
            let status = ["Open chat", "chat is open"];
            let named = status.iter().any(|text| view.contains(text));
            // A narrow card wraps the note. The card of a short window scrolls down to it.
            let noted = view.contains("Botmop can't read Codex chats.");
            assert!(named && (details && height < 16 || noted), "{view}");
        }
    }
}
fn card(size: (u16, u16), row: Row, commits: card::Commits, color: bool) -> String {
    show_card(size, row, commits, color, true)
}
fn show_card(
    size: (u16, u16),
    row: Row,
    commits: card::Commits,
    color: bool,
    expanded: bool,
) -> String {
    let report = Report {
        schema: 1,
        scanned_at: 2 * DAY,
        days: 3,
        rows: vec![row],
        warnings: vec![],
        notes: vec![],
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
    list.expanded = expanded;
    list.commits.know(&rows[0].id, commits);
    let theme = Theme::palette(color, true, false);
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
        "/trees/site",
        "W101",
        "0123456789ab",
        "Site build",
        "dist",
        "Commits on this branch  ·  2",
        "Not found in main.",
        "a1b2c3d  Fix the login redirect",
        "9f8e7d6  Add a test for the redirect",
        "main has 14 newer commits.",
        "c folders",
        " esc back",
    ] {
        assert!(view.contains(text), "lost {text} in {view}");
    }
    assert!(!view.contains("↑↓ scroll") && !view.contains("w   Remove worktree"));
    // A scan can't tell that an app is closed, so the card never says so.
    assert!(!view.contains("closed"));
    // The list's own keys and its rows are gone while the card is open.
    assert!(!view.contains("inspect") && !view.contains("Estimate"));
}

#[test]
fn the_card_names_what_holds_a_worktree_back() {
    let view = |reason, owner| {
        let commits = card::Commits::Read(history(0, 0));
        show_card((100, 30), sample(reason, owner), commits, true, false)
    };
    let recent = view("recent", Owner::Codex);
    assert!(recent.contains("1 of 3 days idle") && recent.contains("Needs 3 full days"));
    assert!(!recent.contains("w   Remove worktree") && !recent.contains("c folders"));
    let open = view("app_open", Owner::Claude);
    assert!(open.contains("Claude Code open") && open.contains("Quit Claude Code"));
    let changed = view("local_changes", Owner::Git);
    assert!(changed.contains("Local changes") && !changed.contains("w   Remove worktree"));
    let used = view("in_use", Owner::Claude);
    assert!(used.contains("In use") && !used.contains("Claude Code"));
    let paused = view("paused", Owner::Git);
    assert!(paused.contains("Cleanup is paused") && !paused.contains("c folders"));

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
        for text in ["app / feature", "c folders", "/trees/site", " esc back"] {
            assert!(view.contains(text), "{size:?} lost {text} in {view}");
        }
        // What doesn't fit is a scroll away.
        assert!(
            view.contains("↑↓ scroll") || view.contains("1 newer commit"),
            "{size:?} {view}"
        );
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
    while reader.poll() {
        std::thread::yield_now();
    }
    assert!(matches!(reader.get(&id), Some(card::Commits::Failed)));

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
    assert!(!merged.contains("Not found") && !merged.contains("Branch checks"));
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
        review: None,
        note: None,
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
        review: None,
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
        // A single contextual line explains the selected worktree's mark.
        assert!(!marked.contains("↑ not in main"), "{marked}");
        assert!(marked.contains("↑ 2 commits not in main"), "{marked}");
        assert!(line("task-0").contains("↑2 "), "width {w}: {marked}");
        assert_eq!(
            line("task-0").contains("Can clean now"),
            w >= 62,
            "{marked}"
        );
        assert!(line("task-1").contains("↑99+"), "width {w}: {marked}");
        assert_eq!(line("task-1").contains("days idle"), w >= 62, "{marked}");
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
    let narrow = view(&mut list, 44);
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
    let narrow = view(&mut list, 44);
    let said = "↑ 1 commit, only on this computer";
    assert!(narrow.contains(said), "{narrow}");
    let roomy = view(&mut list, 51);
    assert!(roomy.contains("↑ 1 commit not in"), "{roomy}");
    assert!(roomy.contains("only on this computer"), "{roomy}");
    list.commits.know(
        "W100",
        card::Commits::Read(unmerged(2, Some(Held::Here(2)))),
    );

    // The same location appears on the compact card and in the shared detail report.
    let read = |held| card::Commits::Read(unmerged(1, held));
    for expanded in [false, true] {
        for size in [(100, 30), (46, 40)] {
            let view = show_card(
                size,
                sample("ready", Owner::Git),
                read(Some(Held::Here(1))),
                true,
                expanded,
            );
            assert!(
                view.contains("main") && view.contains("Only this computer has it."),
                "{view}"
            );
        }
    }
    let unknown = card((100, 30), sample("ready", Owner::Git), read(None), true);
    assert!(unknown.contains("Not found in main."));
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
    let lines = cleanup::outline(&ready, &[], &unmerged, Method::Permanent, false);
    assert_eq!(cleanup::phrase(Method::Permanent), "CLEAN");
    // Each worktree is named once, ahead of everything else, and only when
    // one of its folders is in the cleanup.
    assert_eq!(lines[0], "Branch checks at review time");
    assert_eq!(lines[1], format!("  {line}"));
    assert_eq!(lines[2], crate::console::STAYS);
    assert_eq!(lines.iter().filter(|l| l.contains("2 commits")).count(), 1);
    assert!(!lines.iter().any(|l| l.contains("another worktree")));
    let at = |text: &str| lines.iter().position(|l| l.contains(text)).unwrap();
    assert!(at("Branch checks") < at("Can clean now"));
    assert!(at("Can clean now") < at("No undo."));

    // With the work merged, the review starts with the folders.
    let none = Default::default();
    let lines = cleanup::outline(&ready[2..], &ready[..1], &none, Method::Trash, true);
    let phrase = cleanup::phrase(Method::Trash);
    assert_eq!((phrase, lines[0].as_str()), ("TRASH", "Can clean now"));
    assert!(!lines.iter().any(|l| l.contains("Branch checks")));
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

    // The list leads with the immediately available space. Details name installs.
    let rows = report.rows.iter().collect::<Vec<_>>();
    let theme = Theme::palette(true, true, false);
    let mut list = browser::Browser::default();
    let view = render(100, 21, |f| list.draw(f, f.area(), theme, &report, &rows));
    for text in ["● Can clean now", "5.00 MB ready", " c Choose folders"] {
        assert!(view.contains(text), "lost {text} in {view}");
    }
    let opened = card((100, 30), row.clone(), card::Commits::NoBase, true);
    for text in [
        "80.0 MB",
        "node_modules",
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
    assert!(
        opened.contains(asked.trim_end_matches(" folders")) && opened.contains("folders"),
        "{opened}"
    );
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
        view.contains(" c Choose folders") && view.contains("↻ Install, unselected"),
        "{view}"
    );

    let targets = report.targets("ready");
    let mut folders = cleanup::Folders::new(&targets, &[], row.offers(), true);
    let draw =
        |folders: &cleanup::Folders, w| render(w, 21, |f| folders.draw(f, f.area(), theme, None));
    let before = draw(&folders, 100);
    for text in [
        "5.00 MB selected   ·   2 of 2 folders",
        "↻ 1 install  ·  up to 82.0 MB",
        " i installs",
    ] {
        assert!(before.contains(text), "lost {text} in {before}");
    }
    assert!(draw(&folders, 60).contains("↻ 1 install  ·  up to 82.0 MB"));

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
    let state = |kept: &cleanup::Folders| -> Vec<_> {
        let row = |item: &cleanup::Item| (item.target.rel.clone(), item.selected);
        kept.items.iter().map(row).collect()
    };
    let rows = |rows: &[(&str, bool)]| -> Vec<_> {
        let row = |(rel, selected): &(&str, bool)| (std::path::PathBuf::from(rel), *selected);
        rows.iter().map(row).collect()
    };
    // Unselecting it brings the cache back, still selected. Selecting it
    // again takes the cache along again, and the total has it once.
    both.index = 1;
    both.toggle();
    let apart = rows(&[
        ("dist", true),
        ("node_modules", false),
        ("node_modules/.vite", true),
    ]);
    assert_eq!((state(&both), both.index), (apart, 1));
    let view = draw(&both, 100);
    for text in [
        "5.00 MB selected   ·   2 of 3 folders",
        "Vite cache",
        "↻ Reinstalling may require downloads and scripts.",
    ] {
        assert!(view.contains(text), "lost {text} in {view}");
    }
    assert!(!view.contains("not selected"), "{view}");
    both.toggle();
    let together = rows(&[("dist", true), ("node_modules", true)]);
    assert_eq!((state(&both), both.index), (together, 1));
    assert!(draw(&both, 100).contains("85.0 MB selected   ·   2 of 2 folders"));

    // What its check couldn't tell comes first.
    let mut noted = passed.target.clone().unwrap();
    noted.note = Some("The store couldn't confirm every file. Reinstalling may need downloads.");
    let picker = cleanup::Folders::new(&[noted], &[], vec![], false);
    let view = draw(&picker, 100);
    let words = "↻ The store couldn't confirm every file. Reinstalling may need downloads.";
    assert!(view.contains(words), "{view}");
    // An install that waits for its app says so too, whoever made it.
    for note in [
        "A package file may have changed after the install. Reinstalling may need downloads.",
        "pnpm's store couldn't confirm every file. Reinstalling may need downloads.",
    ] {
        let mut waits = passed.target.clone().unwrap();
        waits.note = Some(note);
        let view = draw(&cleanup::Folders::new(&[], &[waits], vec![], false), 100);
        let words = "After the app quits. Botmop couldn't confirm every file.";
        assert!(view.contains(words), "{view}");
    }

    // The person unselected the cache, and the install would remove it after
    // all. So their choices stay as they are: the install joins unselected,
    // beside the folders inside it, and its row says why.
    let mut kept = cleanup::Folders::new(&targets, &[], row.offers(), true);
    let cache = |item: &&mut cleanup::Item| item.target.rel.ends_with(".vite");
    kept.items.iter_mut().find(cache).unwrap().selected = false;
    kept.add(vec![passed.target.clone().map(Ok)]);
    let beside = rows(&[
        ("dist", true),
        ("node_modules/.vite", false),
        ("node_modules", false),
    ]);
    assert_eq!(state(&kept), beside);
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
    // Unselecting it brings the cache back the way they had left it. The
    // install is unselected because they said so, so the note stays away.
    kept.toggle();
    let back = rows(&[
        ("dist", true),
        ("node_modules", false),
        ("node_modules/.vite", false),
    ]);
    assert_eq!((state(&kept), kept.index), (back, 1));
    let view = draw(&kept, 100);
    for text in [
        "3.00 MB selected   ·   1 of 3 folders",
        "□ Holds a folder you unselected. Selecting this removes that folder too.",
    ] {
        assert!(view.contains(text), "lost {text} in {view}");
    }
    assert!(!view.contains("1 not selected"), "{view}");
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
    // Unselecting every row unselects the ones that come back too.
    every.all(false);
    let none = rows(&[
        ("dist", false),
        ("node_modules", false),
        ("node_modules/.vite", false),
    ]);
    assert_eq!((state(&every), every.index), (none, 1));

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
        "No install passed. Esc goes back.",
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
    assert!(draw(&new()).contains("↻ 1 install  ·  up to 132 MB"));
    let passed = |path: &str, kind, bytes| {
        let target = folder(&row, path, kind, bytes, "ready").target;
        target.map(Ok)
    };
    let state = |kept: &cleanup::Folders| -> Vec<_> {
        let row = |item: &cleanup::Item| (item.target.rel.clone(), item.selected);
        kept.items.iter().map(row).collect()
    };
    let rows = |rows: &[(&str, bool)]| -> Vec<_> {
        let row = |(rel, selected): &(&str, bool)| (std::path::PathBuf::from(rel), *selected);
        rows.iter().map(row).collect()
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
    // Without the packages, the browsers are on offer again.
    both.index = 1;
    both.toggle();
    let apart = rows(&[("dist", true), ("node_modules", false)]);
    assert_eq!(state(&both), apart);
    let view = draw(&both);
    for text in [
        "3.00 MB selected   ·   1 of 2 folders",
        "↻ 1 install  ·  up to 50.0 MB",
        " i installs",
    ] {
        assert!(view.contains(text), "lost {text} in {view}");
    }
    // They join in a row of their own, which goes and comes back with the
    // packages.
    both.add(vec![inner()]);
    let apart = rows(&[("dist", true), ("node_modules", false), (browsers, true)]);
    assert_eq!(state(&both), apart);
    both.toggle();
    assert!(draw(&both).contains("135 MB selected   ·   2 of 2 folders"));
    both.toggle();
    assert_eq!((state(&both), both.index), (apart, 1));
    assert!(draw(&both).contains("53.0 MB selected   ·   2 of 3 folders"));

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
    // Selecting the packages takes both along.
    apart.index = 2;
    apart.toggle();
    assert_eq!(
        state(&apart),
        rows(&[("dist", true), ("node_modules", true)])
    );
    // Unselecting them brings both back, each the way it was.
    apart.toggle();
    assert_eq!(
        state(&apart),
        rows(&[
            ("dist", true),
            ("node_modules", false),
            ("node_modules/.vite", false),
            (browsers, true),
        ])
    );
    assert!(draw(&apart).contains("53.0 MB selected   ·   2 of 4 folders"));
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

    // The list names the reason. The details name the folder and size.
    let rows = report.rows.iter().collect::<Vec<_>>();
    let theme = Theme::palette(true, true, false);
    let mut list = browser::Browser::default();
    for w in [80, 100] {
        let view = render(w, 21, |f| list.draw(f, f.area(), theme, &report, &rows));
        let lines = lines(&view, w as usize);
        let line = lines.iter().find(|l| l.contains("app / feature")).unwrap();
        assert!(line.contains("◇ Changed after build"), "width {w}: {view}");
        assert!(!line.contains("Can clean now"), "width {w}: {view}");
        assert!(!view.contains("Files changed after the build"), "{view}");
        // The little that can be cleaned is still a cleanup away.
        assert!(view.contains(" c Choose folders"), "width {w}: {view}");
    }

    // Details keep full reasons even for a folder sharing all its files.
    for size in [(80, 40), (100, 40)] {
        let view = card(size, row.clone(), card::Commits::NoBase, true);
        for text in [
            "Files changed after the build or install ended",
            "Installed packages differ from the lockfile",
            "Shares its disk space with copies in other",
            "node_modules/.vite",
        ] {
            assert!(view.contains(text), "{size:?} lost {text} in {view}");
        }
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
    row.other_folders = vec![folder("build", 383_000_000), folder("target", 344_000_000)];
    let report = Report::new(vec![row.clone()], vec![], &Options::default());
    assert_eq!(crate::console::verdict(&row, &report), "Nothing supported");
    let old = ["Protected", "Nothing to clean", "No build or package"];

    // Folder names stay in the report.
    let rows = report.rows.iter().collect::<Vec<_>>();
    let theme = Theme::palette(true, true, false);
    let mut list = browser::Browser::default();
    for w in [80, 100] {
        let view = render(w, 21, |f| list.draw(f, f.area(), theme, &report, &rows));
        assert!(
            view.contains("◇ Nothing supported") && !view.contains("build 383 MB"),
            "{view}"
        );
        for text in old {
            assert!(!view.contains(text), "width {w} says {text}: {view}");
        }
    }

    // The card says which folders Botmop cleans and where the space is.
    for size in [(80, 40), (100, 40)] {
        let view = card(size, row.clone(), card::Commits::NoBase, true);
        for text in [
            "Botmop cleans Vite and VitePress builds",
            "768 MB  Other files",
            "The project’s own files",
            "build",
            "383 MB",
            "target",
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
        "    344 MB  target",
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
    assert!(view.contains("◇ Nothing to clean"), "{view}");
    assert!(!view.contains("Nothing supported"), "{view}");
    let view = card((100, 40), own, card::Commits::NoBase, true);
    for text in ["This worktree has none.", "768 MB  Other files", "build"] {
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
    let view = show_card((100, 40), cleaned, card::Commits::NoBase, true, false);
    assert!(
        view.contains("Nothing to clean") && !view.contains("Other files"),
        "{view}"
    );

    let mut mixed = sample("ready", Owner::Git);
    mixed.other_folders = vec![folder("assets", 2_000_000)];
    mixed.other_bytes = 2_000_000;
    mixed.usage.exclusive = 3_000_000;
    let view = show_card((80, 40), mixed.clone(), card::Commits::NoBase, true, true);
    assert!(
        view.contains("2.00 MB  Other files") && view.contains("assets"),
        "{view}"
    );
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
    assert!(view.contains("◇ Filtered out"), "{view}");
    let view = card((100, 40), skipped, card::Commits::NoBase, true);
    assert!(view.contains("left out by --kind or --path"), "{view}");
    for text in ["Nothing supported", "This worktree has none"] {
        assert!(!view.contains(text), "says {text}: {view}");
    }
}

#[test]
fn a_checked_card_keeps_the_review_local_and_choices_explicit() {
    let mut row = sample("ready", Owner::Claude);
    row.usage.exclusive = 2_238_400_000;
    row.other_bytes = 618_000_000;
    row.other_folders = [(".local", 234), (".wrangler", 224), (".vite-cache", 121)]
        .into_iter()
        .map(|(name, mb)| botmop::inventory::Folder {
            path: name.into(),
            bytes: mb * 1_000_000,
            ignored: true,
        })
        .collect();
    row.outputs = vec![
        folder(&row, "dist", Kind::Build, 1_230_000_000, "ready"),
        folder(
            &row,
            "node_modules/.vitest-cache",
            Kind::Vitest,
            311_000_000,
            "ready",
        ),
        folder(&row, "dist-test", Kind::Build, 55_600_000, "ready"),
        folder(&row, ".vite-cache/deps", Kind::Vite, 23_800_000, "ready"),
        folder(&row, "node_modules", Kind::Npm, 0, "downloads_off"),
    ];
    for (o, (reason, detail)) in row.outputs.iter_mut().zip([
        ("unexpected_build_entry", "Extra file · _redirects"),
        ("unknown_cache_file", "Extra cache entry · v6-entry"),
        ("unknown_build", "Build script does not name this output"),
    ]) {
        o.reason = reason.into();
        o.review = o.target.take();
        o.review.as_mut().unwrap().review = Some(detail.into());
    }
    let mut other = sample("ready", Owner::Git);
    other.id = "W102".into();
    let pending = Row::waiting(&other.tree);
    let options = Options {
        at: 9 * DAY,
        ..Default::default()
    };
    let report = Report::new(vec![row, other, pending], vec![], &options);
    let rows: Vec<_> = report.rows.iter().collect();
    let mut b = browser::Browser::default();
    b.checking = Some((101, 162));
    assert_eq!(b.scope(&rows).len(), 2);
    assert_eq!(botmop::inventory::reviewable([rows[0]]), 1_596_600_000);
    b.details = true;
    // A pending history read cannot block a folder choice.
    b.commits.know("W101", card::Commits::Reading);
    assert_eq!(b.scope(&rows).len(), 1);
    b.commits.know("W101", card::Commits::Read(history(0, 49)));
    let checked = b.scope(&rows);
    assert_eq!(checked.len(), 1);
    assert_eq!(checked[0].id, "W101");
    let targets: Vec<_> = checked[0]
        .outputs
        .iter()
        .filter_map(|o| o.target.clone().or_else(|| o.review.clone()))
        .collect();
    let mut picker = cleanup::Folders::new(&targets, &[], vec![], true);
    assert_eq!(picker.items.iter().filter(|i| i.selected).count(), 1);
    let small = render(48, 14, |f| {
        picker.draw(f, f.area(), Theme::palette(true, true, false), None)
    });
    assert!(
        small.contains("Review · dist") && small.contains("Extra file · _redirects"),
        "{small}"
    );
    picker.all(true);
    assert_eq!(picker.items.iter().filter(|i| i.selected).count(), 1);
    picker.toggle();
    assert!(picker.items[0].selected);
    for w in [44, 80, 112] {
        let screen = render(w, 22, |f| {
            b.draw(
                f,
                f.area(),
                Theme::palette(true, true, false),
                &report,
                &rows,
            )
        });
        let view = lines(&screen, w as usize).join("\n");
        for want in [
            "c   Choose folders",
            "w   Remove worktree",
            "esc back",
            "1.60 GB more to review",
            "23.8 MB ready",
            "2.24 GB",
            "d details",
        ] {
            assert!(view.contains(want), "{want} in {view}");
        }
        for clutter in ["dist-test", "311 MB", "Other files", ".wrangler", "╭", "━"] {
            assert!(!view.contains(clutter), "{clutter} in {view}");
        }
        let expanded = show_card(
            (w, 40),
            rows[0].clone(),
            card::Commits::Read(history(0, 49)),
            true,
            true,
        );
        assert!(
            expanded.contains("dist-test") && expanded.contains(".wrangler"),
            "{expanded}"
        );
    }
}

#[test]
fn finished_batch_respects_the_live_filter_omissions_and_open_card() {
    let mut list = browser::Browser::default();
    let mut rows = Vec::new();
    for (id, reason, history) in [
        (
            "squash",
            "ready",
            History {
                landed: Some(Landed::Merged),
                ..history(2, 15)
            },
        ),
        ("ancestor", "ready", history(0, 49)),
        ("omitted", "ready", history(0, 5)),
        ("recent", "recent", history(0, 0)),
        ("pending", "ready", history(1, 3)),
        (
            "uncertain",
            "ready",
            History {
                landed: None,
                ..history(2, 2)
            },
        ),
    ] {
        let mut row = sample(reason, Owner::Git);
        row.id = id.into();
        list.commits.know(id, card::Commits::Read(history));
        rows.push(row);
    }
    rows.push(sample("ready", Owner::Git));
    list.commits.know("W101", card::Commits::Reading);
    list.excluded.insert("omitted".into());
    let report = Report::new(rows, vec![], &Options::default());
    let rows: Vec<_> = report.rows.iter().collect();
    let batch = list.finished(&rows);
    assert_eq!(
        batch.iter().map(|(r, _)| &*r.id).collect::<Vec<_>>(),
        ["squash", "ancestor"]
    );
    assert_eq!(list.finished(&rows[1..]).len(), 1);
    for width in [48, 80, 112] {
        let view = render(width, 19, |f| {
            list.draw(
                f,
                f.area(),
                Theme::palette(true, true, false),
                &report,
                &rows,
            )
        });
        assert!(view.contains("w Review 2 finished  ·  2.00 MB"), "{view}");
    }
    list.details = true;
    assert_eq!(list.finished(&rows).len(), 1);
    assert_eq!(list.finished(&rows)[0].0.id, "squash");
}

/// Nobody expects anything in `node_modules` to come back, so the page that
/// asks says what happens to a package someone is patching there.
#[test]
fn the_removal_page_says_what_happens_to_packages_someone_changed() {
    let mut rows = [sample("ready", Owner::Git), sample("ready", Owner::Git)];
    let history = history(0, 3);
    let notes = ["Some chats couldn't be read".to_string()];
    let page = |rows: &[Row], width, height| {
        let rows: Vec<_> = rows.iter().map(|r| (r, &history)).collect();
        let page = browser::Removal {
            rows: &rows,
            kept: "30 days",
            notes: &notes,
        };
        let theme = Theme::palette(false, true, false);
        render(width, height, |f| {
            page.draw(f, f.area(), theme, &mut 0);
        })
    };
    let sizes = [(48, 12), (80, 19), (112, 30)];
    // Everything in `node_modules` goes, and each size says so.
    let goes = [
        "Deletes builds, node_modules. Branches stay.",
        "Deletes builds and everything in node_modules. Branches stay.",
        "Deletes builds and everything in node_modules. Branches stay.",
    ];
    for ((width, height), goes) in sizes.into_iter().zip(goes) {
        let view = page(&rows, width, height);
        assert!(view.contains(goes), "{view}");
        assert!(!view.contains("your changes"), "{view}");
        assert!(view.contains(&notes[0]), "{view}");
    }
    rows[1].patches = vec!["@vue/shared@3.5.22".into()];
    let one = "Keeps your changes to @vue/shared@3.5.22 for 30 days.";
    for (width, height) in sizes {
        let view = page(&rows, width, height);
        // The name stays even where the line is cut.
        let shown = one.chars().take(usize::from(width) - 1);
        assert!(view.contains(&shown.collect::<String>()), "{view}");
        for label in ["Remove 2 worktrees", &notes[0], "/site", "y remove"] {
            assert!(view.contains(label), "{width}×{height} lost {label}");
        }
    }
    rows[0].patches = vec!["vue@3.5.22".into()];
    for (width, height) in sizes {
        let view = page(&rows, width, height);
        assert!(
            view.contains("Keeps your changes to 2 packages for 30 days."),
            "{view}"
        );
    }
    // Nothing brings the others back, so no size may cut that line off.
    rows[0].left_out = vec!["node_modules".into()];
    let others = [
        "Edits in node_modules may be gone for good.",
        "Your other edits in node_modules may not be copied and would be gone for good.",
        "Your other edits in node_modules may not be copied and would be gone for good.",
    ];
    for ((width, height), text) in sizes.into_iter().zip(others) {
        let view = page(&rows, width, height);
        for label in [text, "Keeps your changes to 2", &notes[0], "/site"] {
            assert!(
                view.contains(label),
                "{width}×{height} lost {label}: {view}"
            );
        }
    }
    let view = page(&rows, 112, 30);
    assert_eq!(view.matches("edits may be lost").count(), 1, "{view}");
    for row in &mut rows {
        row.patches.clear();
    }
    let view = page(&rows, 80, 19);
    let text = "Your edits in node_modules may not be copied and would be gone for good.";
    assert!(view.contains(text), "{view}");
    let view = page(&rows[..1], 112, 30);
    assert!(!view.contains("edits may be lost"), "{view}");
}
#[test]
fn responsive_browser_uses_the_window_and_keeps_primary_actions() {
    let theme = Theme::palette(true, true, false);
    let mut row = sample("ready", Owner::Claude);
    row.tree.repo = "/dev/myplate.food".into();
    row.tree.branch = Some("claude/keen-dubinsky-450fb8".into());
    row.tree.path = "/dev/myplate.food/.claude/worktrees/keen-dubinsky-450fb8".into();
    row.usage.exclusive = 2_238_400_000;
    row.outputs = vec![
        folder(&row, "dist", Kind::Build, 1_230_000_000, "ready"),
        folder(&row, ".vite-cache/deps", Kind::Vite, 23_800_000, "ready"),
    ];
    let dist = &mut row.outputs[0];
    dist.reason = "unexpected_build_entry".into();
    dist.review = dist.target.take();
    dist.review.as_mut().unwrap().review = Some("Extra file · _redirects".into());
    let mut list = browser::Browser::default();
    list.commits
        .know(&row.id, card::Commits::Read(history(0, 49)));
    let mut entries = vec![row.clone()];
    for (id, reason, branch) in [
        ("W102", "recent", "codex/fix-cart"),
        ("W103", "local_changes", "claude/header"),
        ("W104", "ready", "experiment"),
    ] {
        let mut other = sample(reason, Owner::Codex);
        if reason == "recent" {
            other.usage.latest = 8 * DAY;
        }
        other.id = id.into();
        other.tree.branch = Some(branch.into());
        list.commits.know(id, card::Commits::Read(history(0, 0)));
        entries.push(other);
    }
    let mut long = sample("ready", Owner::Git);
    long.id = "W105".into();
    long.tree.branch = Some(format!("feature/{}-long-end", "a".repeat(110)));
    entries.push(long);
    let report = Report::new(
        entries,
        vec![],
        &Options {
            at: 9 * DAY,
            ..Default::default()
        },
    );
    let rows: Vec<_> = report.rows.iter().collect();
    let targets: Vec<_> = row
        .outputs
        .iter()
        .filter_map(|o| o.target.clone().or_else(|| o.review.clone()))
        .collect();
    let picker = cleanup::Folders::new(&targets, &[], vec![], false);
    let short = viewport(Rect::new(0, 0, 80, 10)).unwrap();
    let first_page = render(80, 10, |f| list.draw(f, short, theme, &report, &rows));
    list.index = rows.len() - 1;
    let last_page = render(80, 10, |f| list.draw(f, short, theme, &report, &rows));
    assert!(first_page.contains('│') && !first_page.contains("long-end"));
    assert!(last_page.contains("long-end") && !last_page.contains("450fb8"));
    list.index = 0;
    assert!(viewport(Rect::new(0, 0, 35, 10)).is_none());
    assert!(viewport(Rect::new(0, 0, 80, 9)).is_none());
    for (w, h) in [(36, 10), (48, 14), (86, 22), (190, 42)] {
        let area = viewport(Rect::new(0, 0, w, h)).unwrap();
        list.details = false;
        let home = render(w, h, |f| list.draw(f, area, theme, &report, &rows));
        list.details = true;
        let card = render(w, h, |f| list.draw(f, area, theme, &report, &rows));
        let choose = render(w, h, |f| {
            picker.draw(f, area, theme, Some(Method::Permanent))
        });
        assert!(
            choose.contains("dist") && choose.contains(".vite-cache/deps"),
            "{choose}"
        );
        assert!(!choose.contains(" / claude/keen"), "{choose}");
        assert!(
            home.contains("450fb8") && choose.contains("450fb8/dist"),
            "{home}\n{choose}"
        );
        if h >= 22 {
            let screen = lines(&home, w as usize);
            let selected = screen.iter().position(|s| s.contains("› myplate")).unwrap();
            assert!(screen[selected + 1].trim().is_empty());
        }
        assert!(
            home.contains("w Review 2 finished") && home.contains("2.24 GB"),
            "{home}"
        );
        assert!(
            card.contains("w   Remove worktree")
                && card.contains("c   Choose folders")
                && card.contains("d details"),
            "{card}"
        );
        assert!(
            choose.contains("Extra file · _redirects")
                && choose.contains("space toggle")
                && choose.contains("review"),
            "{choose}"
        );
        if w == 190 {
            assert!(
                area.width > 160 && home.contains(&format!("{}-long-end", "a".repeat(110))),
                "{home}"
            );
        }
    }
}

#[test]
fn sorting_follows_the_selected_worktree_while_checks_finish() {
    let make = |id: &str, reason: &str, size, time| {
        let mut r = sample(reason, Owner::Git);
        r.id = id.into();
        r.usage.exclusive = size;
        r.usage.latest = time;
        r
    };
    let mut report = Report::new(
        vec![
            make("changed", "local_changes", 90, 1),
            make("small", "ready", 10, 2),
            make("large", "ready", 20, 3),
            make("folders", "ready", 40, 4),
            make("pending", "checking", 0, 0),
        ],
        vec![],
        &Options::default(),
    );
    let mut list = browser::Browser::default();
    list.checking = Some((4, 5));
    list.commits
        .know("small", card::Commits::Read(history(0, 0)));
    let ids = |rows: Vec<&Row>| rows.iter().map(|r| r.id.clone()).collect::<Vec<_>>();
    let rows = list.rows(&report);
    list.index = 3;
    list.follow(&rows);
    assert_eq!(
        ids(rows),
        ["changed", "folders", "large", "small", "pending"]
    );
    list.cycle_order();
    assert_eq!(
        ids(list.rows(&report)),
        ["small", "folders", "large", "changed", "pending"]
    );
    assert_eq!(list.index, 0);
    list.commits
        .know("large", card::Commits::Read(history(0, 1)));
    let rows = list.rows(&report);
    assert_eq!(rows[list.index].id, "small");
    assert_eq!(rows[0].id, "large");
    list.excluded.insert("large".into());
    list.cycle_order();
    assert_eq!(
        ids(list.rows(&report)),
        ["changed", "small", "large", "folders", "pending"]
    );
    *report.rows.iter_mut().find(|r| r.id == "pending").unwrap() = make("pending", "ready", 100, 5);
    list.cycle_order();
    let rows = list.rows(&report);
    assert_eq!(rows[0].id, "pending");
    assert_eq!(rows[list.index].id, "small");
    let batch = list.finished(&rows);
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].0.id, "small");
}

#[test]
fn projects_compare_space_by_state_and_filter_by_exact_repository() {
    use std::path::Path;
    let mut list = browser::Browser::default();
    let mut rows = vec![];
    for (repo, id, reason, mb) in [
        ("/dev/myplate.food", "done", "ready", 2240),
        ("/dev/myplate.food", "edit", "local_changes", 640),
        ("/dev/myplate.food", "busy", "in_use", 320),
        ("/dev/myplate.food", "files", "ready", 800),
        ("/dev/myplate.food", "pending", "checking", 0),
        ("/dev/shop", "store", "recent", 750),
        ("/other/shop", "fork", "local_changes", 250),
    ] {
        let mut r = sample(reason, Owner::Git);
        r.tree.repo = repo.into();
        r.id = id.into();
        r.usage.exclusive = mb * 1_000_000;
        rows.push(r);
    }
    list.commits
        .know("done", card::Commits::Read(history(0, 3)));
    let projects = projects::Chart::new(&rows, &list, None);
    for (w, h) in [(36, 10), (86, 22), (144, 30)] {
        let area = viewport(Rect::new(0, 0, w, h)).unwrap();
        let chart = render(w, h, |f| {
            projects.draw(f, area, Theme::palette(true, true, false))
        });
        for text in [
            "80.0%",
            "56.0%",
            "2.24 GB",
            "16.0%",
            "8.0%",
            "20.0%",
            "Checking",
            "↵ filter",
        ] {
            assert!(chart.contains(text), "lost {text}: {chart}");
        }
        if w > 36 {
            assert!(chart.contains("/dev/shop") && chart.contains("/other/shop"));
            assert!(chart.contains("15.0%") && chart.contains("5.0%") && chart.contains("█▓"));
        }
    }
    let selected = projects.step(Key::Down);
    assert_eq!(selected.as_deref(), Some(Path::new("/dev/shop")));
    rows[6].usage.exclusive = 6_000_000_000;
    list.project = projects::Chart::new(&rows, &list, selected.as_deref()).selected();
    let report = Report::new(rows, vec![], &Options::default());
    let filtered = list.rows(&report);
    assert_eq!(filtered.len(), 1);
    assert_eq!(filtered[0].id, "store");
    assert!(list.finished(&filtered).is_empty());
}
