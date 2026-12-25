//! A made-up computer for tests: real Git projects in a disposable folder,
//! with a clock, chats and a job system that each test controls.
#![allow(clippy::disallowed_methods)]
use crate::automatic::World;
use anyhow::{Result, ensure};
use botmop::{
    activity::Activity,
    chats::Chats,
    copies, disk, disposable, git,
    hooks::Settings,
    job::{self, Kind, Scheduler},
    journal::{self, Action, Agents, Phase, Rule, State},
    maintenance::{self, Host},
    policy::{self, DAY},
    provider::{Merge, Provider, Remote},
};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, SystemTime},
};

pub const HOUR: u64 = policy::HOUR;

struct Programs {
    claude: PathBuf,
    busy: Arc<Mutex<BTreeSet<PathBuf>>>,
    gate: Arc<Gate>,
}
impl Host for Programs {
    fn snapshot(&self) -> Activity {
        self.gate.pass();
        let mut a = Activity::default();
        a.paths = self.busy.lock().unwrap().clone();
        a.chats = Chats::from(Some(&self.claude), None, &a.paths);
        a
    }
}
/// Put a named pipe in place of a file. A program that opens it waits until
/// someone writes to it, as Git does on a disk that doesn't answer.
pub fn stuck(file: &Path) -> PathBuf {
    fs::remove_file(file).ok();
    let made = Command::new("mkfifo").arg(file).status().unwrap();
    assert!(made.success());
    file.into()
}
/// Let the program that waits for it go on, with an empty file.
pub fn stop(pipe: PathBuf) {
    use std::os::unix::fs::OpenOptionsExt;
    let aside = pipe.with_extension("aside");
    fs::rename(&pipe, &aside).unwrap();
    let mut open = fs::File::options();
    // This fails until the program has the pipe open.
    open.write(true).custom_flags(libc::O_NONBLOCK);
    for _ in 0..500 {
        if open.open(&aside).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("nothing waits for {}", aside.display());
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
/// Holds the check of what runs back, so a test sees the work partway.
#[derive(Default)]
pub struct Gate {
    /// How many more looks may pass, when it holds any back.
    left: Mutex<Option<usize>>,
    news: Condvar,
}
impl Gate {
    pub fn after(&self, looks: usize) {
        *self.left.lock().unwrap() = Some(looks);
    }
    pub fn open(&self) {
        *self.left.lock().unwrap() = None;
        self.news.notify_all();
    }
    fn pass(&self) {
        let left = self.left.lock().unwrap();
        let mut left = self.news.wait_while(left, |n| *n == Some(0)).unwrap();
        if let Some(n) = &mut *left {
            *n -= 1;
        }
    }
}

pub struct Computer {
    _tmp: tempfile::TempDir,
    pub root: PathBuf,
    pub now: Arc<AtomicU64>,
    /// Where Botmop is, or why its place doesn't last.
    pub program: Arc<Mutex<Result<PathBuf, String>>>,
    pub busy: Arc<Mutex<BTreeSet<PathBuf>>>,
    pub gate: Arc<Gate>,
    /// Whether the system starts jobs.
    pub works: Arc<AtomicBool>,
    kind: Kind,
}
impl Computer {
    /// `atlas` with a merged worktree `checkout`, and one `coupons` that isn't.
    pub fn new(kind: Kind) -> Self {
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
        let c = Self {
            _tmp: tmp,
            now: Arc::default(),
            program: Arc::new(Mutex::new(Ok(root.join("bin/botmop")))),
            busy: Arc::default(),
            gate: Arc::default(),
            works: Arc::new(AtomicBool::new(true)),
            kind,
            root,
        };
        c.tree("atlas", "checkout", true);
        c.tree("atlas", "coupons", false);
        // Everything was made just now, so the time is a few days later.
        c.at(4 * DAY + HOUR);
        c
    }
    pub fn dir(&self) -> PathBuf {
        self.root.join("state")
    }
    /// This computer, as a Botmop that starts now sees it.
    pub fn world(&self) -> World {
        let (now, program) = (self.now.clone(), self.program.clone());
        let (works, on) = (self.works.clone(), self.root.join("timer-on"));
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
        World {
            dir: self.dir(),
            host: Box::new(Programs {
                claude: self.root.join("claude"),
                busy: self.busy.clone(),
                gate: self.gate.clone(),
            }),
            provider: Box::new(Offline),
            agents: Settings {
                claude: Some(self.root.join("claude")),
                codex: Some(self.root.join("codex")),
            },
            system: Scheduler::new(self.kind, self.root.join("jobs"), Box::new(call)),
            program: Box::new(move || {
                let program = program.lock().unwrap().clone();
                program.map_err(anyhow::Error::msg)
            }),
            now: Box::new(move || now.load(Relaxed)),
            agent: None,
        }
    }
    /// Set the clock to this long after the real time.
    pub fn at(&self, later: u64) {
        self.now.store(botmop::now() + later, Relaxed);
    }
    pub fn later(&self, more: u64) {
        self.now.fetch_add(more, Relaxed);
    }
    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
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
        String::from_utf8(out.stdout).unwrap()
    }
    pub fn path(&self, project: &str, name: &str) -> PathBuf {
        let repo = self.root.join("dev").join(project);
        repo.join(".claude/worktrees").join(name)
    }
    /// A worktree that Claude Code made, with one commit.
    pub fn tree(&self, project: &str, name: &str, merged: bool) -> PathBuf {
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
    pub fn chat(&self, path: &Path, ago: u64) {
        let plain = |c: char| if c.is_ascii_alphanumeric() { c } else { '-' };
        let name: String = path.to_str().unwrap().chars().map(plain).collect();
        let dir = self.root.join("claude/projects").join(name);
        fs::create_dir_all(&dir).unwrap();
        let file = fs::File::create(dir.join("one.jsonl")).unwrap();
        let at = Duration::from_secs(self.now.load(Relaxed) - ago);
        file.set_modified(SystemTime::UNIX_EPOCH + at).unwrap();
    }
    /// A rule from the older setup, for the agents' worktrees in a project.
    pub fn rule(&self, project: &str, prefix: &str, days: u64) -> String {
        let repo = self.root.join("dev").join(project);
        let root = repo.join(".claude/worktrees");
        self.add_rule(&repo, &root, |remote| Action::Merged {
            remote,
            base: "main".into(),
            prefix: String::new(),
            existing: true,
            generated: true,
            agents: Some(Agents {
                prefix: prefix.into(),
                days,
            }),
            local: true,
            ignored: false,
        })
    }
    pub fn add_rule(&self, repo: &Path, root: &Path, act: impl Fn(Remote) -> Action) -> String {
        let mut j = crate::automatic::open(&self.world()).unwrap();
        let id = format!("A00000{}", j.data.rules.len() + 1);
        j.data.rules.push(Rule {
            id: id.clone(),
            created: self.now.load(Relaxed),
            repo: repo.into(),
            repo_id: disk::identity(&repo.join(".git")).unwrap(),
            root: root.into(),
            root_id: disk::identity(root).unwrap(),
            action: act(Remote::default()),
            auto: false,
        });
        j.save().unwrap();
        id
    }
    /// Session hooks as the older guide described them, for Claude Code in
    /// `claude/settings.json` and for Codex in `codex/hooks.json`.
    pub fn hooks(&self) -> [PathBuf; 2] {
        let entry = r#"[{"hooks": [{"type": "command", "command": "/usr/bin/botmop hook"}]}]"#;
        let both = format!("\"SessionStart\": {entry},\n    \"SessionEnd\": {entry}");
        ["claude/settings.json", "codex/hooks.json"].map(|name| {
            let path = self.root.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let text = format!("{{\n  \"model\": \"x\",\n  \"hooks\": {{\n    {both}\n  }}\n}}\n");
            fs::write(&path, text).unwrap();
            path
        })
    }
    pub fn state(&self) -> State {
        journal::load(&self.dir()).unwrap()
    }
    /// A check stopped once the `test.log` of the first worktree was gone, right
    /// after Git had put the worktree back. Then someone made another one there.
    pub fn cut_off(&self) {
        let mut j = crate::automatic::open(&self.world()).unwrap();
        let r = j.data.receipts[0].clone();
        let staged = j.stage(&r.id);
        let tree = git::lookup(&r.tree.repo, &staged).unwrap();
        let go_on = &mut || Ok(());
        let copied = copies::save(&j.dir, &r.id, &tree, &|_| false, r.changed, go_on).unwrap();
        assert_eq!(copied.saved.unwrap().files(), 1);
        j.data.receipts[0].phase = Phase::Removing;
        j.save().unwrap();
        drop(j);
        let [from, to] = [&staged, &r.tree.path].map(|p| p.to_str().unwrap());
        self.git(&r.tree.repo, &["worktree", "move", from, to]);
        fs::write(r.tree.path.join("test.log"), "someone's").unwrap();
    }
    /// What the background job does when its time comes.
    pub fn hourly(&self) {
        self.later(HOUR);
        let world = self.world();
        let mut j = crate::automatic::open(&world).unwrap();
        let now = (world.now)();
        self.later(job::wait(&j.data, now, &world.host.awake(now)));
        let now = (world.now)();
        let result = maintenance::check(&mut j, &*world.host, &*world.provider, now);
        let mut check = job::check(&world.dir, now, &result);
        check.job = true;
        check.save(&world.dir).unwrap();
        result.unwrap();
    }
}
