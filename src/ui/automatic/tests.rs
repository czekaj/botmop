//! These screens on a made-up computer: real Git projects in a disposable
//! folder, with a clock, chats and a job system that each test controls.
#![allow(clippy::disallowed_methods)]
use super::*;
use botmop::{
    activity::Activity,
    chats::Chats,
    disposable, git,
    inventory::{self, Options},
    provider::{Merge, Remote},
};
use ratatui::{Terminal, backend::TestBackend};
use std::{fs, process::Command, sync::Mutex};

const HOUR: u64 = policy::HOUR;

struct Computer {
    claude: PathBuf,
    busy: Arc<Mutex<BTreeSet<PathBuf>>>,
}
impl Host for Computer {
    fn snapshot(&self) -> Activity {
        let mut a = Activity::default();
        a.paths = self.busy.lock().unwrap().clone();
        a.chats = Chats::from(Some(&self.claude), None, &a.paths);
        a
    }
}
/// No project here is on GitHub.
struct Offline;
impl Provider for Offline {
    fn identify(&self, _: &Path) -> Result<Remote> {
        anyhow::bail!("offline")
    }
    fn check(&self, _: &git::Tree, _: &Remote, _: &str) -> Result<Merge> {
        anyhow::bail!("offline")
    }
}

struct Sample {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    now: Arc<std::sync::atomic::AtomicU64>,
    /// Where Botmop is, or why its place doesn't last.
    program: Arc<Mutex<Result<PathBuf, String>>>,
    busy: Arc<Mutex<BTreeSet<PathBuf>>>,
    /// Whether the system starts jobs.
    works: Arc<AtomicBool>,
    kind: Kind,
    ui: Automatic,
}
impl Sample {
    /// `atlas` with a merged worktree `checkout`, and one `coupons` that isn't.
    fn new() -> Self {
        Self::with(Kind::Systemd)
    }
    fn with(kind: Kind) -> Self {
        use std::os::unix::fs::DirBuilderExt;
        let tmp = disposable::folder().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::DirBuilder::new()
            .mode(0o700)
            .create(root.join("state"))
            .unwrap();
        for dir in ["bin", "claude/projects", "claude/sessions"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        fs::write(root.join("bin/botmop"), "").unwrap();
        let program = Arc::new(Mutex::new(Ok(root.join("bin/botmop"))));
        let now = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let (busy, works) = (Arc::default(), Arc::new(AtomicBool::new(true)));
        let ui = Self::open(&root, &now, &program, &busy, &works, kind);
        let s = Self {
            _tmp: tmp,
            root,
            now,
            program,
            busy,
            works,
            kind,
            ui,
        };
        s.tree("atlas", "checkout", true);
        s.tree("atlas", "coupons", false);
        // Everything was made just now, so the time is a few days later.
        s.at(4 * DAY + HOUR);
        s
    }
    fn open(
        root: &Path,
        now: &Arc<std::sync::atomic::AtomicU64>,
        program: &Arc<Mutex<Result<PathBuf, String>>>,
        busy: &Arc<Mutex<BTreeSet<PathBuf>>>,
        works: &Arc<AtomicBool>,
        kind: Kind,
    ) -> Automatic {
        let (now, program, works) = (now.clone(), program.clone(), works.clone());
        let on = root.join("timer-on");
        let call = move |_: &str, args: &[&str]| -> Result<String> {
            let has = |word: &str| args.contains(&word);
            if has("restart") && works.load(Relaxed) {
                fs::write(&on, "")?;
            } else if has("disable") {
                fs::remove_file(&on).ok();
            } else if has("is-active") {
                ensure!(on.exists(), "inactive");
            }
            Ok(String::new())
        };
        Automatic::new(World {
            dir: root.join("state"),
            host: Box::new(Computer {
                claude: root.join("claude"),
                busy: busy.clone(),
            }),
            provider: Box::new(Offline),
            system: Scheduler::new(kind, root.join("jobs"), Box::new(call)),
            program: Box::new(move || {
                let program = program.lock().unwrap().clone();
                program.map_err(anyhow::Error::msg)
            }),
            now: Box::new(move || now.load(Relaxed)),
            agent: None,
        })
        .unwrap()
    }
    /// Close Botmop and open it again.
    fn reopen(&mut self) {
        self.ui = Self::open(
            &self.root,
            &self.now,
            &self.program,
            &self.busy,
            &self.works,
            self.kind,
        );
    }
    /// Set the clock to this long after the real time.
    fn at(&self, later: u64) {
        self.now.store(botmop::now() + later, Relaxed);
    }
    fn later(&self, more: u64) {
        self.now.fetch_add(more, Relaxed);
    }
    fn git(&self, dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args([
                "-c",
                "user.name=Sam",
                "-c",
                "user.email=sam@example.invalid",
            ])
            .args(args)
            .current_dir(dir)
            .env("HOME", &self.root)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{args:?}: {text}");
    }
    fn path(&self, project: &str, name: &str) -> PathBuf {
        let repo = self.root.join("dev").join(project);
        repo.join(".claude/worktrees").join(name)
    }
    /// A worktree that Claude Code made, with one commit.
    fn tree(&self, project: &str, name: &str, merged: bool) -> PathBuf {
        let repo = self.root.join("dev").join(project);
        if !repo.exists() {
            fs::create_dir_all(&repo).unwrap();
            self.git(&repo, &["init", "-q", "-b", "main"]);
            fs::write(repo.join(".gitignore"), ".claude/\n*.log\n.env\n").unwrap();
            self.git(&repo, &["add", "."]);
            self.git(&repo, &["commit", "-qm", "First version"]);
        }
        let (path, branch) = (self.path(project, name), format!("claude/{name}"));
        let place = path.to_str().unwrap();
        self.git(&repo, &["worktree", "add", "-qb", &branch, place]);
        // A larger name makes a larger worktree, so the order is known.
        fs::write(path.join("page.txt"), "x".repeat(name.len() * 10_000)).unwrap();
        self.git(&path, &["add", "."]);
        self.git(&path, &["commit", "-qm", "New page"]);
        if merged {
            self.git(&repo, &["merge", "-q", "--no-ff", "-m", "Merge", &branch]);
            self.git(&repo, &["rm", "-q", "page.txt"]);
            self.git(&repo, &["commit", "-qm", "Move the page"]);
        }
        path
    }
    /// A chat that last used this folder that long ago.
    fn chat(&self, path: &Path, ago: u64) {
        let plain = |c: char| if c.is_ascii_alphanumeric() { c } else { '-' };
        let name: String = path.to_str().unwrap().chars().map(plain).collect();
        let dir = self.root.join("claude/projects").join(name);
        fs::create_dir_all(&dir).unwrap();
        let file = fs::File::create(dir.join("one.jsonl")).unwrap();
        let at = Duration::from_secs(self.now.load(Relaxed) - ago);
        file.set_modified(SystemTime::UNIX_EPOCH + at).unwrap();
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
                View::Busy(_) => true,
                View::Review(review) => !review.done,
                _ => false,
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
            let mut spin = ThrobberState::default();
            self.ui.draw(f, area, theme, &rows, false, &mut spin);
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
    #[track_caller]
    fn hides(&mut self, parts: &[&str]) {
        let view = self.screen(80, 24);
        for part in parts {
            assert!(!view.contains(part), "has {part:?}:\n{view}");
        }
    }
    fn state(&self) -> State {
        journal::load(&self.root.join("state")).unwrap()
    }
    /// What the background job does when its time comes.
    fn hourly(&mut self) {
        self.later(HOUR);
        let world = self.ui.world.clone();
        let mut j = open(&world).unwrap();
        self.later(job::wait(&j.data, (world.now)()));
        let now = (world.now)();
        let result = maintenance::check(&mut j, &*world.host, &*world.provider, now);
        let mut check = job::check(&world.dir, now, &result);
        check.job = true;
        check.save(&world.dir).unwrap();
        result.unwrap();
        self.ui.facts = Facts::read(&world).unwrap();
    }
    fn banner(&self) -> String {
        match self.ui.banner(&self.rows()) {
            Banner::Hidden => "hidden".into(),
            Banner::Off => "off".into(),
            Banner::On(more) => format!("on {more}"),
            Banner::Trouble(text, fix) => format!("{text} {fix}"),
        }
    }
    fn turn_on(&mut self) {
        self.ui.open();
        self.press("⏎y");
        assert!(self.ui.on(), "{}", self.screen(80, 24));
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
    s.shows(&["Brought back atlas / claude/checkout."]);
    assert_eq!(
        fs::read_to_string(checkout.join("test.log")).unwrap(),
        "passed"
    );
    assert!(checkout.join("page.txt").is_file());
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
        let due = j.data.receipts[0].due();
        assert_eq!(due, said + 30);
        let world = s.ui.world.clone();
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
    let saved = copies::save(&j.dir, &r.id, &tree, &|_| false, r.changed).unwrap();
    assert!(saved.is_some());
    j.data.receipts[0].phase = Phase::Removing;
    j.save().unwrap();
    fs::remove_file(staged.join("test.log")).unwrap();
    fs::remove_dir_all(copies::folder(&j.dir, &r.id).join("files")).unwrap();
    drop(j);
    s.press("xy");
    s.shows(&["is off, but not everything went back", "botmop restore"]);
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
    s.ui.open();
    s.press("⏎y");
    s.shows(&["The system didn't start the background job", "esc back"]);
    assert!(s.state().auto.is_none() && s.path("atlas", "checkout").exists());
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
    let View::Busy(busy) = &s.ui.view else {
        panic!("the yes did nothing")
    };
    let looked = busy.looked.clone().unwrap();
    while looked.done.load(Relaxed) < 8 && Arc::strong_count(&looked) > 2 {
        std::thread::sleep(Duration::from_millis(5));
    }
    check(&mut s, &["Checking 8 worktrees", "8 of 8 done", "q stop"]);
    s.settle();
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
