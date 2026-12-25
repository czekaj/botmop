//! These screens on a made-up computer.
#![allow(clippy::disallowed_methods)]
use super::*;
use crate::{
    automatic::open,
    sample::{Computer, HOUR},
};
use botmop::{
    activity::Activity,
    git,
    inventory::{self, Options},
    job::{Job, Kind},
    journal::{Check, Phase, State},
};
use ratatui::{Terminal, backend::TestBackend};
use std::{fs, ops::Deref, time::SystemTime};

struct Sample {
    computer: Computer,
    ui: Automatic,
}
impl Deref for Sample {
    type Target = Computer;
    fn deref(&self) -> &Computer {
        &self.computer
    }
}
impl Drop for Sample {
    fn drop(&mut self) {
        // A test that fails partway can't leave the work waiting.
        self.computer.gate.open();
    }
}
impl Sample {
    fn new() -> Self {
        Self::with(Kind::Systemd)
    }
    fn with(kind: Kind) -> Self {
        let computer = Computer::new(kind);
        Self {
            ui: Automatic::new(computer.world()).unwrap(),
            computer,
        }
    }
    /// Close Botmop and open it again.
    fn reopen(&mut self) {
        self.ui = Automatic::new(self.world()).unwrap();
    }
    fn rows(&self) -> Vec<Row> {
        const LONG: &str = "a-project-with-quite-a-long-name";
        let mut rows = vec![];
        let state = State::default();
        for repo in ["atlas", "studio", "notes", LONG] {
            let repo = self.root.join("dev").join(repo);
            if !repo.exists() {
                continue;
            }
            for tree in git::list(&repo).unwrap().flatten() {
                let (options, a) = (Options::default(), Activity::default());
                if agent_made(&tree) {
                    rows.push(inventory::inspect(&tree, &options, &state, &a).unwrap());
                }
            }
        }
        rows
    }
    /// Press keys, and let what each one starts finish.
    fn press(&mut self, keys: &str) -> Flow {
        let mut flow = Flow::Stay;
        for c in keys.chars() {
            let key = match c {
                '⏎' => Key::Enter,
                '⎋' => Key::Esc,
                '⇥' => Key::Tab,
                '↓' => Key::Down,
                c => Key::Char(c),
            };
            // The screen knows its size before anyone can press a key.
            self.screen(80, 24);
            let rows = self.rows();
            flow = self.ui.key(key, &rows, false).unwrap();
            if self.settle() != Flow::Stay {
                flow = Flow::List;
            }
        }
        flow
    }
    fn settle(&mut self) -> Flow {
        loop {
            let flow = self.ui.poll().unwrap();
            let working = match &self.ui.view {
                View::Review(review) => !review.done,
                _ => self.ui.working(),
            };
            if flow != Flow::Stay || !working {
                return flow;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn screen(&mut self, w: u16, h: u16) -> String {
        let rows = self.rows();
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| {
            let theme = Theme::palette(true, true, false);
            let area = viewport(f.area()).unwrap();
            self.ui.draw(f, area, theme, &rows, false, false);
        })
        .unwrap();
        let cells = term.backend().buffer().content.chunks(w.into());
        let line = |cells: &[ratatui::buffer::Cell]| -> String {
            let text: String = cells.iter().map(|c| c.symbol()).collect();
            text.trim_end().into()
        };
        cells.map(line).collect::<Vec<_>>().join("\n")
    }
    #[track_caller]
    fn shows(&mut self, parts: &[&str]) {
        let view = self.screen(80, 24);
        for part in parts {
            assert!(view.contains(part), "lost {part:?}:\n{view}");
        }
    }
    /// The same for text that can go on in the next line.
    #[track_caller]
    fn says(&mut self, text: &str) {
        let view = self.screen(80, 24);
        let words: Vec<_> = view.split_whitespace().collect();
        assert!(words.join(" ").contains(text), "lost {text:?}:\n{view}");
    }
    #[track_caller]
    fn hides(&mut self, parts: &[&str]) {
        let view = self.screen(80, 24);
        for part in parts {
            assert!(!view.contains(part), "has {part:?}:\n{view}");
        }
    }
    fn hourly(&mut self) {
        self.computer.hourly();
        self.ui.facts = Facts::read(&self.ui.world).unwrap();
    }
    fn banner(&self) -> String {
        match self.ui.banner(&self.rows()) {
            Banner::Hidden => "hidden".into(),
            Banner::Off => "off".into(),
            Banner::On(more) => format!("on {more}"),
            Banner::Trouble(text, fix) => format!("{text} {fix}"),
            Banner::Work(text, more) => format!("{text} {more}"),
        }
    }
    fn turn_on(&mut self) {
        self.ui.open();
        self.press("⏎y");
        assert!(self.ui.on(), "{}", self.screen(80, 24));
        if matches!(self.ui.view, View::Ended(_)) {
            self.press("⏎");
        }
    }
}
fn agent_made(tree: &git::Tree) -> bool {
    matches!(tree.owner, Owner::Codex | Owner::Claude)
}

#[test]
fn three_keys_turn_it_on_and_one_brings_everything_back() {
    let mut s = Sample::new();
    let (checkout, coupons) = (s.path("atlas", "checkout"), s.path("atlas", "coupons"));
    s.tree("studio", "brand-colors", true);
    s.at(4 * DAY + HOUR);
    assert_eq!(s.banner(), "off");
    s.ui.open();
    s.shows(&[
        "Clean up these projects automatically",
        "› ✓ atlas",
        "2 agent worktrees",
        "  ✓ studio",
        "1 agent worktree ",
        "↵ next   space leave out   f add a folder   esc back",
    ]);
    s.press("⏎");
    s.shows(&[
        "Turn on automatic cleanup for 2 projects?",
        "Goes now: 2 worktrees",
        "› ✓ studio / claude/brand-colors",
        "  ✓ atlas / claude/checkout",
        "merged   quiet 4 days",
        "unused and quiet for 3 days.",
        "Test reports and other extra files are copied for 30 days.",
        "y turn on   space keep this one   + - days   esc back",
    ]);
    s.hides(&["coupons"]);
    // Nothing has changed until now.
    assert!(!s.root.join("state/journal.json").exists());
    assert!(!s.root.join("jobs").exists() && checkout.exists());
    s.press("y");
    // The list stays, with what became of each one.
    s.shows(&[
        "Set aside 2 worktrees · ",
        "They're deleted at ",
        "Press u to undo.",
        "✓ studio / claude/brand-colors",
        "✓ atlas / claude/checkout",
        "Set aside\n",
        "↵ done   u undo   q quit",
    ]);
    assert!(s.banner().starts_with("Set aside 2 worktrees"));
    s.press("⏎");
    s.shows(&[
        "● On",
        "Set aside 2 worktrees",
        "They're deleted at ",
        "Press u to undo.",
        "Last run     Today ",
        "Next run     ",
        "Projects     atlas, studio",
        "atlas / claude/coupons",
        "1 commit isn't merged",
        "u undo",
    ]);
    assert!(!checkout.exists() && coupons.exists());
    assert!(s.root.join("jobs/botmop.timer").is_file());
    assert_eq!(s.banner(), "on 2 worktrees set aside");
    s.press("u");
    s.shows(&["Brought back 2 worktrees. Botmop keeps them from now on."]);
    assert!(checkout.join("page.txt").is_file());
    // The next checks leave them alone.
    s.hourly();
    s.hourly();
    s.shows(&["Kept by you"]);
    assert!(checkout.exists() && s.path("studio", "brand-colors").exists());
}

#[test]
fn an_agent_sees_the_list_but_cannot_say_yes() {
    let mut s = Sample::new();
    Arc::get_mut(&mut s.ui.world).unwrap().agent = Some("Codex");
    s.ui.open();
    s.press("⏎");
    s.shows(&[
        "Goes now: 1 worktree",
        "Codex opened this Botmop, and only you can say yes.",
        "terminal and press a.",
    ]);
    s.hides(&["y turn on"]);
    s.press("y");
    s.shows(&["2 of 2"]);
    assert!(!s.ui.on() && s.path("atlas", "checkout").exists());
    // The person allows it and takes that back while the list is open.
    let mark = s.root.join("state/scripts.json");
    fs::write(&mark, "1766400000").unwrap();
    s.shows(&["y turn on"]);
    fs::write(&mark, "null").unwrap();
    s.press("y");
    s.shows(&["only you can say yes."]);
    assert!(!s.ui.on() && s.path("atlas", "checkout").exists());
}

#[test]
fn leaving_before_the_yes_changes_nothing() {
    let mut s = Sample::new();
    s.ui.open();
    s.press("⏎");
    s.press("⎋");
    s.shows(&["Clean up these projects automatically"]);
    assert_eq!(s.press("⎋"), Flow::List);
    assert_eq!(s.banner(), "off");
    let left = fs::read_dir(s.root.join("state")).unwrap().count();
    assert!(left == 0 && s.path("atlas", "checkout").exists());
}

#[test]
fn kept_and_changed_worktrees_stay_after_the_yes() {
    let mut s = Sample::new();
    let checkout = s.path("atlas", "checkout");
    let long = s.tree("atlas", "a-much-longer-name", true);
    let small = s.tree("atlas", "nav", true);
    s.at(4 * DAY + HOUR);
    s.ui.open();
    s.press("⏎");
    s.shows(&["Goes now: 3 worktrees"]);
    s.press(" ");
    s.shows(&[
        "› − atlas / claude/a-much-longer-name",
        "kept",
        "Goes now: 2",
    ]);
    // Someone goes on in one of the others after the list was made.
    fs::write(checkout.join("page.txt"), "new words").unwrap();
    s.press("y");
    assert!(long.exists() && checkout.exists() && !small.exists());
    s.shows(&[
        "Set aside 1 of 2 worktrees",
        "− atlas / claude/checkout",
        "Stays · Local changes",
    ]);
    s.press("⏎");
    s.shows(&["Set aside 1 worktree", "Kept by you", "Local changes"]);
    // The kept one can go later after all.
    let waiting = s.ui.facts.last.as_ref().unwrap().waiting.clone();
    let at = waiting.iter().position(|w| w.tree.path == long).unwrap();
    s.press(&"↓".repeat(at));
    s.press(" ");
    s.shows(&["can go once it's ready"]);
    s.hourly();
    assert!(!long.exists());
}

#[test]
fn the_list_leaves_out_what_the_full_check_would_hold() {
    let mut s = Sample::new();
    let nav = s.tree("atlas", "nav", true);
    let packages = s.path("atlas", "checkout").join("node_modules/demo");
    fs::create_dir_all(&packages).unwrap();
    fs::write(packages.join("run.log"), "no install wrote this").unwrap();
    s.at(4 * DAY + HOUR);
    s.ui.open();
    s.press("⏎");
    s.shows(&["Goes now: 1 worktree "]);
    s.hides(&["claude/checkout"]);
    s.press("y");
    assert!(packages.exists() && !nav.exists());
    s.press("⏎");
    s.shows(&["Has packages that Botmop can't verify"]);
}

#[test]
fn more_days_hold_the_recent_ones_and_space_keeps_the_one_shown() {
    let mut s = Sample::new();
    let recent = s.tree("atlas", "a-recent-and-large-one", true);
    let checkout = s.path("atlas", "checkout");
    s.at(9 * DAY);
    s.chat(&recent, 4 * DAY);
    s.ui.open();
    s.press("⏎");
    s.shows(&["Goes now: 2 worktrees", "quiet 4 days", "quiet 9 days"]);
    s.press("++");
    s.shows(&["Goes now: 1 worktree ", "quiet for 5 days."]);
    s.hides(&["a-recent-and-large-one"]);
    // It is the first line now, though another one is larger.
    s.press(" ");
    s.shows(&["› − atlas / claude/checkout", "Goes now: nothing"]);
    s.press("y");
    assert!(recent.exists() && checkout.exists());
    let state = s.state();
    assert_eq!(state.auto.unwrap().days, 5);
    assert_eq!(state.pins.len(), 1);
    s.hourly();
    s.shows(&["Kept by you", "4 of 5 days quiet"]);
    assert!(recent.exists());
}

#[test]
fn later_it_lists_what_went_and_brings_one_back() {
    let mut s = Sample::new();
    let checkout = s.path("atlas", "checkout");
    fs::write(checkout.join("test.log"), "passed").unwrap();
    s.at(4 * DAY + HOUR);
    s.turn_on();
    s.hourly();
    s.hourly();
    assert_eq!(s.state().receipts[0].phase, Phase::Removed);
    // It went an hour ago, which can be yesterday.
    let now = s.now.load(Relaxed);
    s.shows(&[
        "Removed      1 worktree",
        &format!("› {} ", clock::when(now - HOUR, now)),
        "atlas / claude/checkout",
        "files until ",
        "Waiting 1   Not merged 1",
        "u bring back   tab waiting   p projects   x turn off",
    ]);
    s.press("⇥");
    s.shows(&["1 commit isn't merged", "tab removed", "space keep"]);
    s.press("⇥u");
    s.shows(&[
        "Brought back atlas / claude/checkout from its last commit with 1 local",
        "file, on branch botmop/recover-R000001. Install and build again. Botmop",
        "keeps it from now on.",
    ]);
    assert_eq!(
        fs::read_to_string(checkout.join("test.log")).unwrap(),
        "passed"
    );
    assert!(checkout.join("page.txt").is_file());
}

/// Someone's own file may be in packages that Botmop couldn't confirm.
#[test]
fn it_names_the_packages_that_the_store_could_not_confirm() {
    let mut s = Sample::new();
    s.at(4 * DAY + HOUR);
    s.turn_on();
    // This worktree has no packages, so a run finds nothing to note itself.
    let note = |s: &mut Sample| {
        let mut j = open(&s.ui.world).unwrap();
        j.data.receipts[0].unsure = vec!["node_modules".into()];
        j.save().unwrap();
        drop(j);
        s.reopen();
        s.ui.open();
    };
    note(&mut s);
    s.says("couldn't confirm every package file in atlas / claude/checkout.");
    s.hourly();
    s.hourly();
    assert_eq!(s.state().receipts[0].phase, Phase::Removed);
    note(&mut s);
    s.shows(&["Botmop couldn't confirm every file in node_modules, so"]);
    s.press("u");
    s.says(
        "Botmop keeps it from now on. Botmop couldn't confirm every file in node_modules, so files you added or changed there don't come back unless Botmop copied them.",
    );
}

#[test]
fn a_worktree_goes_when_the_screen_said() {
    for early in [0, 40] {
        let mut s = Sample::new();
        s.ui.open();
        s.press("⏎");
        s.press(" y");
        let job = Job::load(&s.root.join("state")).unwrap();
        let start = |s: &Sample| clock::next(job.minute, s.now.load(Relaxed));
        // The job sets it aside half a minute after its time.
        let mut j = open(&s.ui.world).unwrap();
        j.data.pins.clear();
        j.save().unwrap();
        drop(j);
        s.now.store(start(&s) + 30 - HOUR, Relaxed);
        s.hourly();
        let said = s.ui.facts.deletion(s.ui.facts.aside()[0]).unwrap();
        assert_eq!(said, start(&s));
        // The next run may start a little earlier in its minute. Then it
        // waits until the hour is over.
        s.now.store(said + 40 - early - HOUR, Relaxed);
        let mut j = open(&s.ui.world).unwrap();
        let world = s.ui.world.clone();
        let now = s.now.load(Relaxed);
        let due = j.data.receipts[0].due(now, &world.host.awake(now));
        assert_eq!(due, said + 30);
        maintenance::check(&mut j, &*world.host, &*world.provider, due - 1).unwrap();
        assert_eq!(j.data.receipts[0].phase, Phase::Staged);
        drop(j);
        s.hourly();
        assert_eq!(s.ui.facts.removed().len(), 1, "{early}");
        assert!(s.now.load(Relaxed) >= due);
    }
}

#[test]
fn time_alone_adds_no_worktree_to_the_list() {
    let mut s = Sample::new();
    let checkout = s.path("atlas", "checkout");
    s.at(5 * DAY - HOUR);
    s.ui.open();
    s.press("⏎");
    s.shows(&["Goes now: 1 worktree "]);
    s.press("++");
    s.shows(&["Goes now: nothing"]);
    // It gets its fifth quiet day while the person still reads.
    s.later(2 * HOUR);
    s.shows(&["Goes now: nothing"]);
    s.press("y");
    assert!(s.ui.on() && checkout.exists());
    s.shows(&["The next check decides"]);
    s.hourly();
    assert!(!checkout.exists());
}

#[test]
fn a_worktree_used_since_the_list_was_made_waits_however_long_ago() {
    let mut s = Sample::new();
    let checkout = s.path("atlas", "checkout");
    s.ui.open();
    s.press("⏎");
    s.shows(&["Goes now: 1 worktree "]);
    // A test writes its report, and the list stays open for days.
    let report = fs::File::create(checkout.join("test.log")).unwrap();
    let at = SystemTime::now() + Duration::from_secs(HOUR);
    report.set_modified(at).unwrap();
    s.press("y");
    assert!(s.ui.on() && checkout.exists());
    s.shows(&["The next check decides"]);
    s.hourly();
    assert!(!checkout.exists());
}

#[test]
fn a_yes_needs_the_changed_list_on_the_screen() {
    let mut s = Sample::new();
    s.ui.open();
    s.press("⏎+");
    let rows = s.rows();
    s.screen(80, 24);
    for key in ['-', 'y'] {
        s.ui.key(Key::Char(key), &rows, false).unwrap();
    }
    assert!(matches!(s.ui.view, View::Review(_)) && !s.ui.on());
    s.press("y");
    assert!(s.ui.on() && !s.path("atlas", "checkout").exists());
}

#[test]
fn a_yes_to_an_old_list_changes_nothing() {
    let mut s = Sample::new();
    s.turn_on();
    s.press("u");
    let brand = s.tree("studio", "brand-colors", true);
    s.at(8 * DAY);
    s.reopen();
    s.ui.open();
    s.press("p⏎");
    s.shows(&["Add studio to automatic cleanup?"]);
    // Someone turns it off in another window.
    let mut j = open(&s.ui.world).unwrap();
    maintenance::turn_off(&mut j, s.now.load(Relaxed)).unwrap();
    drop(j);
    s.press("y");
    s.shows(&["changed in another window"]);
    assert!(s.state().auto.is_none() && brand.exists());
}

#[test]
fn an_open_screen_notices_a_job_that_stopped() {
    let mut s = Sample::new();
    s.turn_on();
    s.shows(&["● On"]);
    fs::remove_file(s.root.join("timer-on")).unwrap();
    let before = |seconds| Instant::now().checked_sub(Duration::from_secs(seconds));
    s.ui.looked = before(4).unwrap();
    s.ui.poll().unwrap();
    s.shows(&["● On"]);
    (s.ui.looked, s.ui.facts.read) = (before(4).unwrap(), before(31).unwrap());
    s.ui.poll().unwrap();
    s.shows(&["! Needs a look", "The background job is off.", "r repair"]);
    // So does the first screen while nobody presses a key.
    s.press("r⎋");
    assert_eq!(s.banner(), "on 1 worktree set aside");
    assert!(s.ui.wait(true).is_some());
    fs::remove_file(s.root.join("timer-on")).unwrap();
    (s.ui.looked, s.ui.facts.read) = (before(4).unwrap(), before(31).unwrap());
    s.ui.poll().unwrap();
    assert!(s.banner().contains("The background job is off."));
}

#[test]
fn turning_off_removes_the_job_and_puts_back_what_waited() {
    let mut s = Sample::new();
    let checkout = s.path("atlas", "checkout");
    s.turn_on();
    assert!(!checkout.exists());
    s.press("x");
    s.shows(&[
        "Turn off automatic cleanup?",
        "Removes the background job. 1 worktree set aside goes back.",
        "y turn off   esc back",
    ]);
    s.press("⎋");
    assert!(s.ui.on() && !checkout.exists());
    assert_eq!(s.press("xy"), Flow::List);
    let notice = s.ui.notice.clone().unwrap();
    assert_eq!(notice, "Automatic cleanup is off. 1 worktree went back.");
    assert!(checkout.join("page.txt").is_file() && s.ui.changed);
    assert!(!s.root.join("jobs/botmop.timer").exists());
    assert!(!s.root.join("timer-on").exists());
    assert_eq!(s.banner(), "off");
    // A new start begins again at the projects.
    s.ui.open();
    s.shows(&["1 of 2"]);
}

#[test]
fn turning_off_during_a_check_stops_it_and_waits_for_it() {
    let mut s = Sample::new();
    s.turn_on();
    // A check that runs now, and stops when someone asks it to.
    let j = open(&s.ui.world).unwrap();
    let (tx, rx) = mpsc::channel();
    let check = std::thread::spawn(move || {
        let from = Instant::now();
        while !j.off_asked() && from.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(10));
        }
        tx.send(j.off_asked()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
    });
    assert_eq!(s.press("xy"), Flow::List);
    assert!(rx.recv().unwrap());
    check.join().unwrap();
    assert!(!s.ui.on() && s.path("atlas", "checkout").exists());
    // The request doesn't stop a later start.
    s.turn_on();
    s.hourly();
    assert!(s.ui.on());
}

#[test]
fn turning_off_names_local_files_that_did_not_come_back() {
    let mut s = Sample::new();
    let checkout = s.path("atlas", "checkout");
    fs::write(checkout.join("test.log"), "passed").unwrap();
    s.at(4 * DAY + HOUR);
    s.turn_on();
    // A check stopped while it deleted the worktree, and the copy it had made
    // of the local files isn't complete any more.
    let mut j = open(&s.ui.world).unwrap();
    let r = j.data.receipts[0].clone();
    let staged = j.stage(&r.id);
    let tree = git::lookup(&r.tree.repo, &staged).unwrap();
    let saved = copies::save(&j.dir, &r.id, &tree, &|_| false, r.changed, &mut || Ok(()))
        .unwrap()
        .saved;
    assert!(saved.is_some());
    j.data.receipts[0].phase = Phase::Removing;
    j.save().unwrap();
    fs::remove_file(staged.join("test.log")).unwrap();
    fs::remove_dir_all(copies::folder(&j.dir, &r.id).join("files")).unwrap();
    drop(j);
    s.press("xy");
    s.shows(&["is off, but not everything went back"]);
    s.says("Run botmop restore R000001 again to finish");
    assert!(!s.ui.on() && checkout.join("page.txt").is_file());
}

/// One that waits for a decision about a file is neither set aside nor gone.
#[test]
fn one_that_is_back_without_a_local_file_says_so() {
    let mut s = Sample::new();
    let checkout = s.path("atlas", "checkout");
    fs::write(checkout.join("test.log"), "passed").unwrap();
    s.at(4 * DAY + HOUR);
    s.turn_on();
    s.computer.cut_off();
    // It stays like that, however many checks there are.
    for _ in 0..3 {
        s.hourly();
    }
    let back = "1 worktree is back, but not all of its local files are.";
    s.says(&format!("{back} botmop status names the commands."));
    s.shows(&["atlas / claude/checkout", "Back without all of its files"]);
    let waiting = &s.ui.facts.last.as_ref().unwrap().waiting;
    assert!(summary(waiting).contains("Files missing 1"));
    let aside = ["et aside", "at next run", "Staged", "u undo", "go back yet"];
    s.hides(&aside);
    let rows = s.rows();
    let more = "1 worktree misses local files";
    assert!(matches!(s.ui.banner(&rows), Banner::On(text) if text == more));
    for (w, h) in [(40, 12), (62, 14), (120, 40)] {
        s.screen(w, h);
    }
    s.press("x");
    s.says(&format!("{back} Botmop tries once more to put them back."));
    s.hides(&["goes back", "et aside"]);
    s.press("y");
    s.shows(&["is off, but not everything went back"]);
    s.says("Run botmop restore R000001 again to finish");
    s.hides(&aside);
    let mine = || fs::read_to_string(checkout.join("test.log")).unwrap();
    assert!(!s.ui.on() && mine() == "someone's");
    // It's still open, so turning the setting on again goes on with it.
    fs::remove_file(checkout.join("test.log")).unwrap();
    s.reopen();
    s.turn_on();
    s.hourly();
    assert_eq!(s.state().receipts[0].phase, Phase::Restored);
    assert_eq!(mine(), "passed");
}

/// Someone deletes that worktree before they decide about the file.
#[test]
fn a_copy_that_waits_for_a_decision_has_no_date() {
    let mut s = Sample::new();
    let checkout = s.path("atlas", "checkout");
    fs::write(checkout.join("test.log"), "passed").unwrap();
    s.at(4 * DAY + HOUR);
    s.turn_on();
    s.computer.cut_off();
    s.hourly();
    let repo = s.root.join("dev/atlas");
    let remove = ["worktree", "remove", "--force", checkout.to_str().unwrap()];
    s.git(&repo, &remove);
    s.later(90 * DAY);
    s.hourly();
    s.shows(&["Removed      1 worktree", "files stay"]);
    s.hides(&["files until", "not all of its local files"]);
    s.press("u");
    s.shows(&["Brought back atlas / claude/checkout"]);
    let text = fs::read_to_string(checkout.join("test.log")).unwrap();
    assert_eq!(text, "passed");
}

#[test]
fn turning_off_names_the_builds_that_had_begun_to_go() {
    let mut s = Sample::new();
    let checkout = s.path("atlas", "checkout");
    s.at(4 * DAY + HOUR);
    s.turn_on();
    // A check stopped right after it deleted a build folder.
    let mut j = open(&s.ui.world).unwrap();
    let r = &mut j.data.receipts[0];
    let retire = r.retirement.as_mut().unwrap();
    retire.generated.insert("dist".into(), "gone".into());
    r.phase = Phase::Removing;
    j.save().unwrap();
    drop(j);
    s.press("xy");
    s.shows(&["Automatic cleanup is off. 1 worktree went back."]);
    s.says("had begun to delete dist, so install and build again");
    assert!(!s.ui.on() && checkout.join("page.txt").is_file());
}

#[test]
fn a_moved_program_is_named_and_one_key_repairs_it() {
    let mut s = Sample::new();
    s.turn_on();
    s.hourly();
    s.hourly();
    let moved = s.root.join("bin/moved");
    fs::rename(s.root.join("bin/botmop"), &moved).unwrap();
    *s.program.lock().unwrap() = Ok(moved.clone());
    s.later(5 * HOUR);
    s.reopen();
    let text = s.banner();
    assert!(
        text.starts_with("Automatic cleanup hasn't run since ")
            && text.ends_with("Botmop was moved. Repair"),
        "{text}"
    );
    s.ui.open();
    s.shows(&["! Needs a look", "Botmop was moved.", "r repair"]);
    s.shows(&["Next run     Once it's repaired"]);
    s.press("r");
    s.shows(&["● On", "Automatic cleanup runs again."]);
    s.hides(&["Once it's repaired"]);
    let job = Job::load(&s.root.join("state")).unwrap();
    assert_eq!(job.program, moved);
    let timer = fs::read_to_string(s.root.join("jobs/botmop.service")).unwrap();
    assert!(timer.contains("bin/moved"), "{timer}");
    assert_eq!(s.banner(), "on ");
}

#[test]
fn a_system_that_refuses_the_job_leaves_it_off() {
    let mut s = Sample::new();
    s.works.store(false, Relaxed);
    s.rule("atlas", "", 3);
    s.reopen();
    s.ui.open();
    s.press("⏎y");
    s.shows(&["The system didn't start the background job", "esc back"]);
    assert!(s.state().auto.is_none() && s.path("atlas", "checkout").exists());
    // The older rule still does its work then.
    assert_eq!(s.state().rules.len(), 1);
    assert!(!s.root.join("jobs/botmop.timer").exists());
    assert_eq!(s.press("⎋"), Flow::List);
    assert_eq!(s.banner(), "off");
}

#[test]
fn another_command_or_a_pause_stops_the_yes_with_a_reason() {
    let mut s = Sample::new();
    let j = open(&s.ui.world).unwrap();
    s.ui.open();
    s.press("⏎y");
    s.shows(&["Another Botmop command is running."]);
    drop(j);
    let mut j = open(&s.ui.world).unwrap();
    j.data.paused = true;
    j.save().unwrap();
    drop(j);
    s.reopen();
    s.ui.open();
    s.press("⏎y");
    s.shows(&["Cleanup is paused. Run botmop resume, then turn this on."]);
    assert!(s.state().auto.is_none() && s.path("atlas", "checkout").exists());
    let pause = |s: &Sample, paused| {
        let mut j = open(&s.ui.world).unwrap();
        j.data.paused = paused;
        j.save().unwrap();
    };
    // Repairing the job starts nothing while cleanup is paused.
    pause(&s, false);
    s.reopen();
    s.turn_on();
    pause(&s, true);
    fs::remove_file(s.root.join("timer-on")).unwrap();
    s.reopen();
    s.ui.open();
    s.press("r");
    s.shows(&["Cleanup is paused. Run botmop resume, then repair this."]);
}

#[test]
fn a_program_in_a_passing_place_is_refused_before_the_list() {
    let mut s = Sample::new();
    let why = "Botmop runs from /tmp, a temporary folder. Install it with Homebrew";
    *s.program.lock().unwrap() = Err(why.into());
    s.ui.open();
    s.shows(&["a temporary folder"]);
    s.press("⏎");
    s.shows(&["1 of 2", "a temporary folder"]);
}

#[test]
fn a_new_project_waits_until_someone_adds_it() {
    let mut s = Sample::new();
    s.turn_on();
    let brand = s.tree("studio", "brand-colors", true);
    s.tree("notes", "quick-search", true);
    s.at(8 * DAY);
    s.reopen();
    assert_eq!(s.banner(), "on 2 projects aren't in it yet");
    s.hourly();
    assert!(brand.exists());
    s.ui.open();
    s.press("p");
    s.shows(&["› ✓ notes", "new", "  ✓ studio", "  ✓ atlas", "↵ save"]);
    // Leaving one out is an answer too.
    s.press(" ");
    s.press("⏎");
    s.shows(&[
        "Add studio to automatic cleanup?",
        "studio / claude/brand-colors",
        "y add",
    ]);
    s.hides(&["quick-search", "for 2 projects"]);
    s.press("y");
    assert!(!brand.exists() && s.path("notes", "quick-search").exists());
    s.press("⏎");
    s.shows(&["Projects     atlas, studio"]);
    assert!(!s.banner().contains("yet"), "{}", s.banner());
    // Taking one out needs no other yes.
    s.press("p");
    s.press(" ");
    s.press("⏎");
    s.shows(&["Saved your projects."]);
    assert_eq!(s.state().auto.unwrap().projects.len(), 1);
}

#[test]
fn it_needs_a_project_and_takes_a_typed_folder() {
    let mut s = Sample::new();
    s.ui.open();
    s.press(" ");
    s.shows(&["− atlas", "space add"]);
    s.press("⏎");
    s.shows(&["Choose a project.", "1 of 2"]);
    s.press("f");
    s.shows(&["Folder with your projects", "↵ add   esc back"]);
    // Letters are part of the name here, also `q`.
    s.press("/no/such/q");
    s.shows(&["/no/such/q▏"]);
    s.press("⏎");
    s.shows(&["1 of 2", "/no/such/q▏"]);
    s.press("⎋f");
    let more = s.root.join("more");
    fs::create_dir(&more).unwrap();
    let keys = format!("{}⏎", more.display());
    let mut flow = Flow::Stay;
    for c in keys.chars() {
        flow = s.press(&c.to_string());
    }
    assert_eq!(flow, Flow::Scan);
    let saved = projects::saved(&s.root.join("state")).unwrap().unwrap();
    assert!(saved.contains(&more));
    s.shows(&["− atlas", "No Codex or Claude Code worktrees in"]);
}

#[test]
fn chats_it_cannot_read_are_named_before_the_yes() {
    let mut s = Sample::new();
    fs::write(s.root.join("claude/sessions/1.json"), "a new form").unwrap();
    s.ui.open();
    s.press("⏎");
    s.shows(&["Goes now: nothing", "2 worktrees wait."]);
    s.press("y");
    assert!(s.path("atlas", "checkout").exists());
    s.hourly();
    s.hourly();
    s.hourly();
    s.reopen();
    assert!(s.banner().contains("Claude Code"), "{}", s.banner());
    assert!(s.banner().ends_with("Check again"), "{}", s.banner());
}

#[test]
fn an_open_chat_or_program_holds_a_worktree_with_its_reason() {
    let mut s = Sample::new();
    let checkout = s.path("atlas", "checkout");
    let nav = s.tree("atlas", "nav", true);
    s.at(4 * DAY + HOUR);
    s.busy.lock().unwrap().insert(nav.join("page.txt"));
    let record = serde_json::json!({
        "pid": std::process::id(), "sessionId": "one", "cwd": checkout, "updatedAt": 0,
    });
    fs::write(s.root.join("claude/sessions/1.json"), record.to_string()).unwrap();
    s.turn_on();
    s.shows(&["A chat is open", "A program is using it"]);
    assert!(checkout.exists() && nav.exists());
}

#[test]
fn without_a_job_system_it_shows_the_line_for_cron_until_it_runs() {
    let mut s = Sample::with(Kind::Cron);
    s.ui.open();
    s.press("⏎");
    s.shows(&["starts jobs with cron"]);
    s.press("y");
    s.shows(&["Set aside 1", "Add this line with crontab -e", "* * * *"]);
    s.press("⏎");
    s.shows(&["Add this line with crontab -e", "* * * *"]);
    s.hourly();
    s.hides(&["crontab"]);
    // The line is the person's to delete.
    s.press("x");
    s.shows(&["The next screen has one line for you to delete."]);
    s.press("y");
    s.shows(&[
        "Automatic cleanup is off.",
        "Delete this line with crontab -e:",
        "* * * *",
    ]);
}

#[test]
fn a_new_project_with_a_long_name_fits_every_width() {
    let mut s = Sample::new();
    s.turn_on();
    s.tree("a-project-with-quite-a-long-name", "home", true);
    s.at(8 * DAY);
    s.reopen();
    s.ui.open();
    s.press("p");
    for width in 36..=100 {
        let view = s.screen(width, 24);
        assert!(view.contains("a-project"), "{width}:\n{view}");
    }
}

#[test]
fn every_screen_fits_small_and_large_windows() {
    let sizes = [(36, 10), (44, 14), (60, 16), (80, 24), (120, 40)];
    let mut s = Sample::new();
    for name in ["one", "two", "three", "four", "five", "six", "seven"] {
        s.tree("atlas", name, true);
    }
    s.at(4 * DAY + HOUR);
    s.ui.open();
    let check = |s: &mut Sample, parts: &[&str]| {
        for (w, h) in sizes {
            let view = s.screen(w, h);
            for part in parts {
                assert!(view.contains(part), "{w}×{h} lost {part:?}:\n{view}");
            }
        }
    };
    check(&mut s, &["✓ atlas", "↵ next"]);
    s.press("⏎");
    // A yes covers what the window shows, so a small one can't take it.
    let small = s.screen(36, 10);
    assert!(small.contains("Make this window larger"), "{small}");
    let rows = s.rows();
    s.ui.key(Key::Char('y'), &rows, false).unwrap();
    assert!(matches!(s.ui.view, View::Review(_)) && !s.ui.on());
    for (w, h) in &sizes[2..] {
        let view = s.screen(*w, *h);
        for part in ["Goes now: 8", "y turn on", "Branches stay.", ".env"] {
            assert!(view.contains(part), "{w}×{h} lost {part:?}:\n{view}");
        }
    }
    s.screen(80, 24);
    s.ui.key(Key::Char('y'), &rows, false).unwrap();
    s.settle();
    check(&mut s, &["Set aside 8 worktrees", "deleted at", "u undo"]);
    s.press("⏎");
    check(
        &mut s,
        &["On", "Last run", "Next run", "u undo", "Set aside 8"],
    );
    s.press("x");
    check(&mut s, &["Turn off automatic cleanup?", "y turn off"]);
    s.press("⎋");
    s.hourly();
    s.hourly();
    check(&mut s, &["Last run", "Removed", "u bring back"]);
}

/// Say yes to three worktrees, and hold the work back while it moves the
/// second one.
fn partway() -> Sample {
    partway_after(|_| {})
}
/// The same, with something that happens after the list was made.
fn partway_after(happens: impl FnOnce(&Sample)) -> Sample {
    let mut s = Sample::new();
    s.tree("atlas", "navigation", true);
    s.tree("studio", "brand-colors", true);
    s.at(4 * DAY + HOUR);
    s.ui.open();
    s.press("⏎");
    s.shows(&["Goes now: 3 worktrees"]);
    // One look at what runs for all, then two for each that moves.
    s.gate.after(4);
    happens(&s);
    let rows = s.rows();
    s.ui.key(Key::Char('y'), &rows, false).unwrap();
    let from = Instant::now();
    let moving = |s: &Sample| {
        let work = s.ui.work.as_ref().expect("the work ended early");
        let items = work.progress.items();
        matches!(items[0].state, work::State::Aside)
            && matches!(&items[1].state, work::State::Works(w) if w.step() == work::Step::Unused)
            && !s.path("atlas", "navigation").exists()
    };
    while !moving(&s) {
        assert!(
            from.elapsed() < Duration::from_secs(60),
            "it never got there"
        );
        assert_eq!(s.ui.poll().unwrap(), Flow::Stay);
        std::thread::sleep(Duration::from_millis(5));
    }
    s
}

#[test]
fn the_working_screen_answers_what_a_person_asks() {
    let mut s = partway();
    let at = s.ui.work.as_ref().unwrap().progress.at().unwrap();
    let job = Job::load(&s.dir()).unwrap();
    s.ui.work.as_mut().unwrap().job = Some(job.clone());
    let until = clock::local(automatic::deleted(&job, at)).time();
    let rest = clock::local(clock::next(job.minute, botmop::now())).time();
    s.shows(&[
        "Setting aside 3 worktrees",
        "1 of 3 done",
        "━━",
        "✓ studio / claude/brand-colors",
        "Set aside\n",
        "▸ atlas / claude/navigation",
        "Making sure nothing uses it",
        "atlas / claude/checkout",
        &format!("Nothing is deleted yet. Everything can come back until {until}."),
        &format!("Quit any time. The rest goes on at {rest}."),
        "esc back   q stop and quit",
    ]);
    for (w, h) in [(36, 10), (44, 14), (60, 16), (80, 24), (120, 40)] {
        let view = s.screen(w, h);
        for part in ["Setting aside 3", "1 of 3", "✓ studio", "▸ atlas", "q "] {
            assert!(view.contains(part), "{w}×{h} lost {part:?}:\n{view}");
        }
        assert!(view.contains("Making sure nothing"), "{w}×{h}:\n{view}");
    }
    s.gate.open();
    s.settle();
    s.shows(&["Set aside 3 worktrees"]);
}

#[test]
fn one_can_come_back_while_the_others_have_their_turn() {
    let mut s = partway();
    s.says("Choose one with ↑ ↓ to undo it.");
    s.hides(&["u undo"]);
    let rows = s.rows();
    let key = |s: &mut Sample, key| s.ui.key(key, &rows, false).unwrap();
    // Nothing is chosen, so this does nothing.
    key(&mut s, Key::Char('u'));
    assert!(s.ui.undoing.is_none());
    key(&mut s, Key::Up);
    s.shows(&["u undo   esc back   q stop and quit"]);
    key(&mut s, Key::Char('u'));
    s.shows(&["Bringing back studio / claude/brand-colors"]);
    let from = Instant::now();
    while s.ui.undoing.is_some() {
        assert!(from.elapsed() < Duration::from_secs(30), "it never came");
        s.ui.poll().unwrap();
        std::thread::sleep(Duration::from_millis(5));
    }
    s.shows(&[
        "Brought back studio / claude/brand-colors. Botmop keeps it from now on.",
        "Back in its place",
    ]);
    s.hides(&["u undo", "Set aside"]);
    let place = s.path("studio", "brand-colors");
    assert!(place.join("page.txt").is_file() && s.ui.working());
    s.gate.open();
    s.settle();
    s.shows(&[
        "Set aside 2 of 3 worktrees",
        "1 came back",
        "Back in its place",
        "u undo",
    ]);
    // The list shows it again.
    assert!(s.ui.gone.len() == 2 && s.ui.changed);
    s.hourly();
    assert!(place.join("page.txt").is_file());
}

#[test]
fn one_that_could_not_come_back_stays_on_offer() {
    let mut s = partway();
    // Someone wants back the one that has its turn, but its place is taken.
    let place = s.path("atlas", "navigation");
    fs::create_dir(&place).unwrap();
    let mut j = Journal::open_to_undo(s.dir()).unwrap();
    let id = j.data.receipts.last().unwrap().id.clone();
    let e = maintenance::restore(&mut j, &id, s.now.load(Relaxed)).unwrap_err();
    assert!(e.to_string().contains("Something else is at"), "{e:#}");
    drop(j);
    s.gate.open();
    s.settle();
    s.shows(&["Kept aside", "u undo"]);
    s.hides(&["Back in its place", "came back"]);
    fs::remove_dir(&place).unwrap();
    s.press("u");
    assert!(place.join("page.txt").is_file());
}

#[test]
fn an_undo_that_outlasts_the_work_still_says_how_it_went() {
    let mut s = Sample::new();
    s.turn_on();
    let ends = |s: &mut Sample| {
        let (tx, after) = mpsc::channel();
        tx.send("Brought back atlas / claude/checkout.".into())
            .unwrap();
        s.ui.undoing = Some(Undoing {
            name: "atlas / claude/checkout".into(),
            after,
            thread: None,
        });
        s.ui.poll().unwrap();
        assert!(s.ui.undoing.is_none());
    };
    s.ui.view = View::On(On {
        message: Some("Checked 2 worktrees.".into()),
        ..On::default()
    });
    ends(&mut s);
    s.says("Brought back atlas / claude/checkout. Checked 2 worktrees.");
    s.ui.view = View::List;
    ends(&mut s);
    let said = s.ui.notice.as_deref();
    assert_eq!(said, Some("Brought back atlas / claude/checkout."));
}

#[test]
fn the_work_goes_on_behind_the_list() {
    let mut s = partway();
    let rows = s.rows();
    assert_eq!(s.ui.key(Key::Esc, &rows, false).unwrap(), Flow::List);
    assert!(!s.ui.active() && s.ui.working());
    let banner = s.banner();
    assert!(
        banner.starts_with("Setting aside 3 worktrees 1 of 3 done"),
        "{banner}"
    );
    s.ui.open();
    s.shows(&["Setting aside 3 worktrees", "1 of 3 done"]);
    s.ui.key(Key::Esc, &rows, false).unwrap();
    s.gate.open();
    assert_eq!(s.settle(), Flow::Stay);
    assert!(!s.ui.active());
    let banner = s.banner();
    assert!(banner.starts_with("Set aside 3 worktrees"), "{banner}");
    // The list behind it leaves them out and needs no other scan.
    assert!(s.ui.gone.len() == 3 && !s.ui.changed);
    s.ui.open();
    s.shows(&["Set aside 3 worktrees", "u undo"]);
    s.press("u");
    s.shows(&["Brought back 3 worktrees."]);
    assert!(s.ui.changed && s.path("atlas", "checkout").exists());
}

#[test]
fn quitting_partway_finishes_one_and_leaves_the_rest_for_the_next_run() {
    let mut s = partway();
    let checkout = s.path("atlas", "checkout");
    let rows = s.rows();
    assert_eq!(s.ui.key(Key::Char('q'), &rows, false).unwrap(), Flow::Stay);
    s.shows(&["Stopping after this one. The rest goes on at "]);
    s.hides(&["q stop"]);
    s.gate.open();
    assert_eq!(s.settle(), Flow::Quit);
    assert!(!s.path("atlas", "navigation").exists());
    assert!(checkout.join("page.txt").is_file());
    let state = s.state();
    let aside = |r: &Receipt| r.phase == Phase::Staged;
    assert!(state.receipts.len() == 2 && state.receipts.iter().all(aside));
    let said = s.ui.farewell().unwrap();
    for part in [
        "Set aside 2 of 3 worktrees",
        "They're deleted at ",
        "1 is left. It goes on at ",
        "botmop status",
    ] {
        assert!(said.contains(part), "lost {part:?}:\n{said}");
    }
    // Whoever comes back sees which one was left.
    s.reopen();
    s.ui.open();
    s.shows(&["atlas / claude/checkout", "Its turn comes at the next run"]);
    s.hourly();
    assert!(!checkout.exists());
}

#[test]
fn quitting_partway_keeps_the_reason_of_one_that_stays() {
    let mut s = partway_after(|s| {
        let page = s.path("atlas", "checkout").join("page.txt");
        fs::write(page, "one more idea").unwrap();
    });
    let from = Instant::now();
    while !s.screen(80, 24).contains("Stays · Local changes") {
        assert!(from.elapsed() < Duration::from_secs(60), "it never stayed");
        std::thread::sleep(Duration::from_millis(5));
    }
    let rows = s.rows();
    s.ui.key(Key::Char('q'), &rows, false).unwrap();
    s.gate.open();
    assert_eq!(s.settle(), Flow::Quit);
    let said = s.ui.farewell().unwrap();
    assert!(said.contains("Set aside 2 of 3 worktrees"), "{said}");
    // It had its turn, so nothing is left for the next run.
    assert!(!said.contains(" left"), "{said}");
    s.reopen();
    s.ui.open();
    s.shows(&["atlas / claude/checkout", "Local changes"]);
}

#[test]
fn undo_stays_on_offer_while_a_run_goes_on() {
    let mut s = Sample::new();
    s.turn_on();
    s.shows(&["Press u to undo.", "u undo"]);
    // Its undo hour isn't over yet, whatever the minute of the job is.
    let job = Job::load(&s.dir()).unwrap();
    let from = s.now.load(Relaxed);
    let run = clock::next(job.minute, from) + 300;
    s.now.store(run.min(from + HOUR - 300), Relaxed);
    s.ui.open();
    let run = open(&s.ui.world).unwrap();
    // An open screen notices by itself.
    let look = |s: &mut Sample| {
        s.ui.looked = Instant::now() - Duration::from_secs(4);
        s.ui.poll().unwrap();
    };
    look(&mut s);
    assert!(s.ui.facts.running);
    s.shows(&["Press u to undo.", "u undo"]);
    let says = |s: &mut Sample, text: &str| {
        s.reopen();
        s.ui.open();
        s.says(text);
        s.shows(&["Press u to undo.", "u undo"]);
    };
    says(&mut s, "It's deleted at");
    // It may be the run that deletes this one.
    let before = s.now.load(Relaxed);
    let due = automatic::deleted(&job, s.state().receipts[0].changed);
    s.now.store(due + 60, Relaxed);
    says(
        &mut s,
        "Another Botmop command is at work and may delete it now.",
    );
    s.now.store(before, Relaxed);
    drop(run);
    // A program that another test starts right now has the lock too, until it
    // runs.
    let from = Instant::now();
    while botmop::journal::busy(&s.dir()) {
        assert!(from.elapsed() < Duration::from_secs(60), "still locked");
        std::thread::sleep(Duration::from_millis(5));
    }
    look(&mut s);
    s.shows(&["Press u to undo.", "u undo"]);
}

#[test]
fn quitting_early_after_a_break_does_not_stand_in_for_a_check() {
    let mut s = Sample::new();
    s.turn_on();
    let brand = s.tree("studio", "brand-colors", true);
    // Nothing checks for days, and then someone adds a project.
    s.at(8 * DAY);
    s.reopen();
    s.ui.open();
    s.press("p⏎");
    s.shows(&["Add studio to automatic cleanup?"]);
    let before = s.state().last_run;
    s.gate.after(0);
    let rows = s.rows();
    s.ui.key(Key::Char('y'), &rows, false).unwrap();
    s.ui.key(Key::Char('q'), &rows, false).unwrap();
    s.gate.open();
    assert_eq!(s.settle(), Flow::Quit);
    assert!(before.is_some() && s.state().last_run == before);
    assert_eq!(s.state().auto.unwrap().projects.len(), 2);
    // The first check after the break only looks, and the screen knows that.
    let job = Job::load(&s.dir()).unwrap();
    let next = clock::next(job.minute, s.now.load(Relaxed));
    let said = s.ui.farewell().unwrap();
    let text = format!(
        "1 is left. It goes on at {}.",
        clock::local(next + HOUR).time()
    );
    assert!(said.contains(&text), "{said}");
    s.hourly();
    assert!(brand.exists() && s.state().receipts[0].phase == Phase::Staged);
    s.hourly();
    assert!(!brand.exists() && s.state().receipts[0].phase == Phase::Removed);
}

#[test]
fn the_result_offers_to_undo_only_what_it_shows() {
    let mut s = partway();
    s.gate.open();
    s.settle();
    s.shows(&["Set aside 3 worktrees", "They're deleted at", "u undo"]);
    // A later run took one of them again after someone brought it back.
    s.ui.facts.state.receipts[0].created += 1;
    s.press("u");
    let state = s.state();
    let phases: Vec<_> = state.receipts.iter().map(|r| r.phase.clone()).collect();
    assert_eq!(phases, [Phase::Staged, Phase::Restored, Phase::Restored]);
}

#[test]
fn one_that_cannot_go_back_does_not_look_as_if_it_stayed() {
    let mut s = partway();
    // Something uses it after the move, and its place isn't free any more.
    let place = s.path("atlas", "navigation");
    fs::create_dir(&place).unwrap();
    fs::write(place.join("notes.txt"), "mine").unwrap();
    let id = s.state().receipts.last().unwrap().id.clone();
    s.busy.lock().unwrap().insert(s.dir().join(id));
    s.gate.open();
    s.settle();
    s.shows(&[
        "Set aside 2 of 3 worktrees",
        "1 couldn't go back",
        "! atlas / claude/navigation",
        "Kept aside",
    ]);
    let said = s.ui.farewell().unwrap();
    let text = "1 couldn't go back yet. The next run tries again.";
    assert!(said.contains(text), "{said}");
    assert!(s.ui.gone.len() == 3, "it isn't in its place");
    s.busy.lock().unwrap().clear();
    fs::remove_file(place.join("notes.txt")).unwrap();
    fs::remove_dir(&place).unwrap();
    s.press("u");
    s.shows(&["Brought back 3 worktrees."]);
    assert!(place.join("page.txt").is_file());
}

#[test]
fn a_repair_that_stops_early_is_not_a_finished_check() {
    let mut s = Sample::new();
    s.turn_on();
    let saved = || fs::read(s.dir().join("last-check.json")).unwrap();
    let before = saved();
    let progress: Arc<Progress> = Arc::default();
    progress.stop.store(true, Relaxed);
    let shown = work::show(&progress);
    let error = automatic::repair(&s.ui.world).unwrap_err();
    drop(shown);
    assert!(error.to_string().starts_with("Stopped before"), "{error}");
    assert!(saved() == before);
    automatic::repair(&s.ui.world).unwrap();
    assert!(saved() != before);
}

#[test]
fn a_window_that_closes_ends_the_same_way() {
    let mut s = partway();
    let checkout = s.path("atlas", "checkout");
    let gate = s.gate.clone();
    let open = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        gate.open();
    });
    // The screen goes, and this waits for what is on its way.
    s.reopen();
    open.join().unwrap();
    let state = s.state();
    let aside = |r: &Receipt| r.phase == Phase::Staged;
    assert!(state.receipts.len() == 2 && state.receipts.iter().all(aside));
    assert!(checkout.exists());
    s.hourly();
    assert!(!checkout.exists());
}

/// What someone would notice on this computer.
fn result(s: &Computer) -> serde_json::Value {
    let state = s.state();
    let auto = state.auto.as_ref();
    let names = |all: &[Project]| all.iter().map(|p| project(&p.repo)).collect::<Vec<_>>();
    let last = Check::load(&s.dir());
    let waiting = last.iter().flat_map(|c| &c.waiting);
    let jobs = fs::read_dir(s.root.join("jobs")).into_iter().flatten();
    let mut jobs: Vec<_> = jobs
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    jobs.sort();
    let receipts = state.receipts.iter();
    let receipts: Vec<_> = receipts
        .map(|r| (&r.tree.branch, format!("{:?}", r.phase)))
        .collect();
    let waiting: Vec<_> = waiting.map(|w| (&w.tree.branch, &w.code)).collect();
    let there = ["checkout", "coupons"].map(|name| s.path("atlas", name).exists());
    serde_json::json!({
        "days": auto.map(|a| a.days),
        "by": auto.map(|a| &a.by),
        "projects": auto.map(|a| names(&a.projects)),
        "left_out": auto.map(|a| a.left_out.len()),
        "receipts": receipts,
        "waiting": waiting,
        "pins": state.pins.len(),
        "jobs": jobs,
        "started": s.root.join("timer-on").exists(),
        "there": there,
    })
}
/// Give a command as the person who types `y`.
fn give(
    c: &Computer,
    command: impl FnOnce(&World, &mut crate::commands::Shell) -> Result<()>,
) -> String {
    let mut out = vec![];
    let mut shell = crate::commands::Shell {
        out: &mut out,
        json: false,
        terminal: true,
        live: crate::live::Shown::Not,
        ask: &|_| Ok(true),
        find: &|| Ok([c.root.join("dev/atlas"), c.root.join("dev/studio")].into()),
    };
    command(&c.world(), &mut shell).unwrap();
    String::from_utf8(out).unwrap()
}

#[test]
fn the_commands_do_what_the_screens_do() {
    use crate::commands::{On, off, on, status};
    let (mut a, b) = (Sample::new(), Sample::new());
    for s in [&a, &b] {
        s.tree("studio", "brand-colors", true);
        s.at(4 * DAY + HOUR);
    }
    a.turn_on();
    let ask = On {
        projects: &[],
        days: None,
        yes: false,
    };
    give(&b, |w, shell| on(w, shell, &ask));
    let both = |a: &Sample, b: &Sample| assert_eq!(result(a), result(b));
    both(&a, &b);
    assert_eq!(result(&a)["receipts"].as_array().unwrap().len(), 2);
    // Status has every line of the screen.
    let text = status(&Facts::read(&a.world()).unwrap()).join("\n");
    let view = a.screen(80, 24);
    let aside = view.lines().find(|l| l.contains("Set aside 2")).unwrap();
    let aside = aside.trim().trim_end_matches(" Press u to undo.");
    assert!(text.contains(aside), "{aside:?} isn't in\n{text}");
    for name in ["Last run", "Next run"] {
        let line = view.lines().find(|l| l.contains(name)).unwrap().trim();
        assert!(text.contains(line), "{line:?} isn't in\n{text}");
    }
    let waits = view.lines().find(|l| l.contains("coupons")).unwrap();
    let waits = waits.trim().trim_start_matches("› ");
    assert!(text.contains(waits), "{waits:?} isn't in\n{text}");

    assert_eq!(a.press("xy"), Flow::List);
    let said = give(&b, |w, shell| off(w, shell, false));
    assert_eq!(said.trim(), a.ui.notice.clone().unwrap());
    both(&a, &b);
}

#[test]
fn the_yes_names_the_older_setup_that_it_takes_over() {
    let mut s = Sample::new();
    s.rule("atlas", "", 7);
    let files = s.hooks();
    s.at(8 * DAY);
    s.reopen();
    s.ui.open();
    s.press("⏎");
    s.shows(&[
        "Goes now: 1 worktree",
        "Replaces your rule for atlas and keeps its 7 days.",
        "Removes Botmop's old hooks from Claude Code and Codex.",
        "Branches stay.",
        "y turn on",
    ]);
    // With more days for all, that is nothing special.
    s.press("++++");
    s.shows(&["Replaces your rule for atlas.", "quiet for 7 days."]);
    s.press("----");
    // The agent saves its settings after the list was made, and the entries
    // are on other lines now.
    let text = format!("\n{}", fs::read_to_string(&files[0]).unwrap());
    fs::write(&files[0], &text).unwrap();
    s.press("y");
    s.shows(&["Set aside 1 worktree"]);
    // The path is longer on some systems, so the lines break elsewhere.
    let view = s.screen(80, 24);
    let words = view.split_whitespace().collect::<Vec<_>>().join(" ");
    let note = "because it changed meanwhile. Delete the entries in lines 5 and 6 yourself.";
    assert!(words.contains(note), "{view}");
    s.press("⏎");
    s.shows(&["● On", "Set aside 1 worktree", "yourself."]);
    assert_eq!(fs::read_to_string(&files[0]).unwrap(), text);
    assert!(!fs::read_to_string(&files[1]).unwrap().contains("botmop"));
    assert!(s.state().rules.is_empty());
    s.press("u");
    s.hides(&["old hooks"]);
    // Turning it off gets the rest, each on its own line.
    s.press("xy");
    s.shows(&[
        "Automatic cleanup is off.",
        "Removed Botmop's old hooks from Claude Code.",
    ]);
    s.hides(&["\u{fffd}"]);
    assert!(!fs::read_to_string(&files[0]).unwrap().contains("botmop"));
}
