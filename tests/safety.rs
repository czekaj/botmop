//! End-to-end tests only touch fresh repositories. No GitHub or user state.
//! They delete real folders. Start each one with `Fixture::new`, which refuses
//! to run on a personal computer.
#![allow(clippy::disallowed_methods)]
use anyhow::{Result, bail};
use botmop::{
    activity::Activity,
    artifact::{self, Kind},
    carried,
    chats::Chats,
    clock::Awake,
    copies, disk, disposable,
    git::{self, Tree},
    inventory::{self, Options},
    job::{self, Scheduler},
    journal::{self, Action, Agents, Auto, Event, Journal, Phase, Project, Rule, Target},
    maintenance::{self, Host},
    policy::{DAY, HOUR},
    progress::{self, Progress},
    provider::{self, Merge, Provider, Remote},
    removal::Method,
    report,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, PermissionsExt, symlink},
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    time::{Duration, Instant, SystemTime},
};

fn git(p: &Path, args: &[&str]) {
    git_at(p, botmop::now(), args)
}
/// As `git`, at a time that Git records in its logs.
fn git_at(p: &Path, at: u64, args: &[&str]) {
    let out = Command::new("git")
        .env("GIT_COMMITTER_DATE", format!("@{at} +0000"))
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .current_dir(p)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// What a Git command prints.
fn git_output(p: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(args)
        .current_dir(p)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8(out.stdout).unwrap()
}

struct Fixture {
    _tmp: tempfile::TempDir,
    tree: Tree,
    j: Journal,
    now: u64,
}
impl Fixture {
    fn new() -> Self {
        let tmp = disposable::folder().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        let main = dir.join("app");
        fs::create_dir(&main).unwrap();
        git(&main, &["init", "-b", "main"]);
        fs::write(
            main.join("package.json"),
            r#"{"scripts":{"build":"vite build"},"devDependencies":{"vite":"^7","vitest":"^3"}}"#,
        )
        .unwrap();
        fs::write(main.join(".gitignore"), "dist/\nnode_modules/\n.env\n").unwrap();
        git(&main, &["add", "."]);
        git(&main, &["commit", "-m", "Fixture"]);
        let worktree = dir.join("workers/fix");
        git(
            &main,
            &[
                "worktree",
                "add",
                "-b",
                "agent/fix",
                worktree.to_str().unwrap(),
            ],
        );
        let tree = git::lookup(&main, &worktree).unwrap();
        let j = Journal::open(dir.join("state")).unwrap();
        Self {
            _tmp: tmp,
            tree,
            j,
            now: botmop::now() + 4 * DAY,
        }
    }
    /// The journal that the botmop command uses in these tests.
    fn command_journal(&self) -> Journal {
        let home = self.tree.repo.parent().unwrap();
        Journal::open(home.join("xdg/botmop")).unwrap()
    }
    /// Use output from the published build tools. scripts/test.sh provides it.
    fn real(project: &str, outputs: &[&str]) -> Option<Self> {
        let Some(root) = std::env::var_os("BOTMOP_REAL_OUTPUT") else {
            eprintln!("skipped: no sample builds here");
            return None;
        };
        let root = PathBuf::from(root).join(project);
        let mut f = Self::new();
        for e in fs::read_dir(&root).unwrap() {
            let name = e.unwrap().file_name();
            if name != "node_modules" {
                f.copy(&root, Path::new(&name));
            }
        }
        git(&f.tree.path, &["add", "."]);
        git(&f.tree.path, &["commit", "-m", "Sample project"]);
        f.tree = f.tree.refresh().unwrap();
        for output in outputs.iter().filter(|p| p.starts_with("node_modules")) {
            f.copy(&root, Path::new(output));
        }
        Some(f)
    }
    /// A built Swift package from the image. A dependency's checkout names,
    /// by its whole path, the folder it borrows its commits from. The copies
    /// made here still name the ones in the image, so they are pointed at
    /// their own, as a build in this place leaves them.
    fn swift(project: &str) -> Option<Self> {
        let f = Self::real(project, &[])?;
        let built = PathBuf::from(std::env::var_os("BOTMOP_REAL_OUTPUT")?).join(project);
        f.checkouts_moved(&built, &f.tree.path);
        Some(f)
    }
    /// Point the Swift dependencies at their copies in the worktree's new
    /// place.
    fn checkouts_moved(&self, from: &Path, to: &Path) {
        for lender in [SWIFT_LENDER, SWIFT_WRAP_LENDER] {
            let note = to.join(lender);
            let line = fs::read_to_string(&note).unwrap();
            let here = line.replace(from.to_str().unwrap(), to.to_str().unwrap());
            assert_ne!(line, here, "the checkout borrows from somewhere else");
            rewrite(&note, &here);
        }
    }
    /// The sample pnpm workspace from the image. Its install keeps pnpm's
    /// store inside it, and the record names the store by its whole path,
    /// the one in the image. So it is pointed at this copy, as an install in
    /// this place leaves it.
    fn pnpm() -> Option<Self> {
        Self::pnpm_at("pnpm")
    }
    fn pnpm_at(project: &str) -> Option<Self> {
        let f = Self::real(project, &["node_modules"])?;
        let built = PathBuf::from(std::env::var_os("BOTMOP_REAL_OUTPUT")?).join(project);
        f.store_moved(&built, &f.tree.path);
        Some(f)
    }
    /// One of the smaller pnpm workspaces from the image. pnpm 10's have their
    /// store outside the install. `sharing` copies it together with the install,
    /// so its files stay the same ones, under two names each.
    fn smaller(project: &str, sharing: bool) -> Option<Self> {
        if !project.contains("ten") {
            return Self::pnpm_at(project);
        }
        if !sharing {
            return Self::real(project, &["node_modules"]);
        }
        let f = Self::real(project, &[])?;
        let root = PathBuf::from(std::env::var_os("BOTMOP_REAL_OUTPUT")?);
        let (store, both) = (
            root.join("pnpm-ten-store"),
            f.tree.repo.with_file_name("both"),
        );
        fs::create_dir(&both).unwrap();
        let install = root.join(project).join("node_modules");
        shell("cp", &[Path::new("-a"), &install, &store, &both]);
        fs::rename(both.join("node_modules"), f.tree.path.join("node_modules")).unwrap();
        f.store_moved(&store, &both.join("pnpm-ten-store"));
        Some(f)
    }
    /// The sample pnpm workspace as an agent's worktree whose packages are in
    /// a store that the main checkout keeps for every checkout. The record
    /// and the commands name the store by its whole path, the one in the
    /// image, so they are pointed at the copy here, as an install in this
    /// place leaves them. The links into the store need nothing, because the
    /// image places the worktree and the main checkout as these tests do.
    fn shared() -> Option<Self> {
        let f = Self::real("shared/workers/fix", &["node_modules"])?;
        let built = PathBuf::from(std::env::var_os("BOTMOP_REAL_OUTPUT")?).join("shared/app");
        let store = built.join(".pnpm-store");
        shell("cp", &[Path::new("-a"), &store, &f.tree.repo]);
        let (from, to) = (built.to_str()?, f.tree.repo.to_str()?);
        let record = f.tree.path.join("node_modules/.modules.yaml");
        let text = fs::read_to_string(&record).unwrap();
        assert!(
            text.contains(from),
            "the install keeps its store somewhere else"
        );
        rewrite(&record, &text.replace(from, to));
        for dir in [
            "node_modules/.bin",
            "node_modules/.pnpm/node_modules/.bin",
            "packages/web/node_modules/.bin",
        ] {
            for shim in fs::read_dir(f.tree.path.join(dir)).unwrap() {
                let shim = shim.unwrap().path();
                let text = fs::read_to_string(&shim).unwrap();
                assert!(text.contains(from), "{}", shim.display());
                kept_time(&shim, &text.replace(from, to));
            }
        }
        Some(f)
    }
    /// As `reason_with`, for an install, which only a scan for downloads
    /// checks.
    fn install_reason_with(&self, path: &str, file: &str, content: &str) -> String {
        let full = self.tree.path.join(file);
        let aside = self.tree.repo.join("aside");
        let existed = full.exists();
        if existed {
            fs::rename(&full, &aside).unwrap();
        }
        came_with_package(&self.put(file, content));
        let reason = self.install_reason(path);
        fs::remove_file(&full).unwrap();
        if existed {
            fs::rename(&aside, &full).unwrap();
        }
        reason
    }
    /// What the check says about one install.
    fn install_reason(&self, path: &str) -> String {
        let row = self.downloads();
        let output = row.outputs.iter().find(|o| o.path == Path::new(path));
        output
            .unwrap_or_else(|| panic!("{path}: {row:?}"))
            .reason
            .clone()
    }
    /// Point the pnpm install's record at its store in the worktree's new place.
    fn store_moved(&self, from: &Path, to: &Path) {
        let record = self.tree.path.join("node_modules/.modules.yaml");
        let text = fs::read_to_string(&record).unwrap();
        let here = text.replace(from.to_str().unwrap(), to.to_str().unwrap());
        assert_ne!(text, here, "the install keeps its store somewhere else");
        rewrite(&record, &here);
    }
    /// Have the install use a store outside the worktree, as pnpm does with the
    /// one in the home folder. Its files stay the same ones as the store's,
    /// under two names each, as pnpm makes them on most Linux computers.
    fn store_at_home(&self) -> PathBuf {
        let own = self.tree.path.join("node_modules/.pnpm-store");
        let home = self.tree.repo.parent().unwrap().join("home");
        fs::rename(&own, &home).unwrap();
        self.store_moved(&own, &home);
        home
    }
    /// Have pnpm's list say that a package has an install script, as that of
    /// esbuild does. pnpm runs one only in a project that allows it, and then it
    /// notes what the script changed.
    fn scripted(&self, package: &str) {
        let index = self.tree.path.join("node_modules/.pnpm-store/v11/index.db");
        if index.exists() {
            // The second of the row's values, which come after their names.
            let values = |script: u8| [b"\xa6sha512".as_slice(), &[script]].concat();
            let (no, yes) = (values(0xc2), values(0xc3));
            let index = rusqlite::Connection::open(index).unwrap();
            let key = format!("%\t{package}");
            let find = "SELECT data FROM package_index WHERE key LIKE ?1";
            let mut row: Vec<u8> = index.query_row(find, [&key], |row| row.get(0)).unwrap();
            let at = row.windows(no.len()).position(|part| part == no).unwrap();
            row.splice(at..at + no.len(), yes);
            let write = "UPDATE package_index SET data = ?2 WHERE key LIKE ?1";
            index.execute(write, (&key, row)).unwrap();
            return;
        }
        let store = self.tree.repo.with_file_name("both");
        let end = format!("-{package}.json");
        let files = walkdir::WalkDir::new(store.join("pnpm-ten-store/v10/index")).into_iter();
        let mut files = files.map(|e| e.unwrap().into_path());
        let list = files.find(|p| p.to_str().unwrap().ends_with(&end)).unwrap();
        let text = fs::read_to_string(&list).unwrap();
        let other = text.replace("\"requiresBuild\":false", "\"requiresBuild\":true");
        assert_ne!(text, other);
        fs::write(&list, other).unwrap();
    }
    /// Keep timestamps, because some checks compare them.
    fn copy(&self, from: &Path, rel: &Path) {
        let parent = self.tree.path.join(rel).parent().unwrap().to_owned();
        fs::create_dir_all(&parent).unwrap();
        let status = Command::new("cp")
            .arg("-a")
            .arg(from.join(rel))
            .arg(parent)
            .status()
            .unwrap();
        assert!(status.success());
    }
    fn reason(&self, path: &str) -> String {
        let row = self.inspect();
        let output = row.outputs.iter().find(|o| o.path == Path::new(path));
        output.unwrap_or_else(|| panic!("{row:?}")).reason.clone()
    }
    /// Add or replace one file, then put things back as they were. The file
    /// looks old, so only its name or contents can give it away.
    fn reason_with(&self, path: &str, file: &str, content: &str) -> String {
        let full = self.tree.path.join(file);
        let aside = self.tree.repo.join("aside");
        let existed = full.exists();
        if existed {
            fs::rename(&full, &aside).unwrap();
        }
        age(&self.put(file, content));
        let reason = self.reason(path);
        fs::remove_file(&full).unwrap();
        if existed {
            fs::rename(&aside, &full).unwrap();
        }
        reason
    }
    fn put(&self, name: &str, content: &str) -> PathBuf {
        let path = self.tree.path.join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        path
    }
    fn site(&self) {
        self.put(
            "dist/index.html",
            "<script type=module src=/assets/app-1234abcd.js></script>",
        );
        self.put("dist/assets/app-1234abcd.js", "console.log(1)");
    }
    fn caches(&self) {
        self.put(
            "node_modules/.vite/deps/_metadata.json",
            r#"{"hash":"abc","optimized":{}}"#,
        );
        self.put(
            "node_modules/.vitest-cache/CACHEDIR.TAG",
            "Signature: 8a477f597d28d172789f06886806bc55",
        );
        self.put(
            "node_modules/.vitest-cache/_metadata.json",
            r#"{"lockfileHash":"abc"}"#,
        );
    }
    /// Work from the moment the files turn three days old, so any change after
    /// this call makes the worktree recent.
    fn just_idle(&mut self) {
        self.now = self.inspect().usage.latest + 3 * DAY;
        std::thread::sleep(std::time::Duration::from_millis(1100));
    }
    fn clean(&mut self, path: &str) {
        let outputs = self.inspect().outputs;
        let found = outputs.iter().find(|o| o.path == Path::new(path));
        let target = found.and_then(|o| o.target.clone());
        let target = target.unwrap_or_else(|| panic!("{path}: {outputs:?}"));
        let method = Method::Permanent;
        let log = maintenance::clean(&mut self.j, &[target], method, 3, &Idle, self.now).unwrap();
        assert!(log[0].contains("Removed"), "{log:?}");
        assert!(!self.tree.path.join(path).exists());
    }
    fn review(&self) -> Option<maintenance::Checkout> {
        maintenance::Checkout::review(&self.page(), &self.tree.history().ok()??, 3)
    }
    /// What the page that asks to confirm a removal goes by. It reads the installs
    /// that the scan took by their dates.
    fn page(&self) -> inventory::Row {
        let mut row = self.inspect();
        row.read_installs().unwrap();
        row
    }
    fn inspect(&self) -> inventory::Row {
        inventory::inspect(
            &self.tree,
            &Options {
                at: self.now,
                ..Default::default()
            },
            &self.j.data,
            &Activity::default(),
        )
        .unwrap()
    }
    /// Include packages and browsers that can be installed again.
    fn downloads(&self) -> inventory::Row {
        let options = Options {
            at: self.now,
            downloads: true,
            reading: true,
            ..Default::default()
        };
        inventory::inspect(&self.tree, &options, &self.j.data, &Activity::default()).unwrap()
    }
    /// Swap one link for another and report the verdict on node_modules.
    fn reason_with_link(&self, link: &str, target: &str) -> String {
        let path = self.tree.path.join("node_modules").join(link);
        let before = fs::read_link(&path).ok();
        let _ = fs::remove_file(&path);
        symlink(target, &path).unwrap();
        let reason = self.downloads().outputs[0].reason.clone();
        fs::remove_file(&path).unwrap();
        if let Some(before) = before {
            symlink(before, &path).unwrap();
        }
        reason
    }
    fn target(&self) -> Target {
        let row = self.inspect();
        row.outputs[0]
            .target
            .clone()
            .unwrap_or_else(|| panic!("{row:?}"))
    }
    fn enroll(&mut self, action: Action) {
        let root = self.tree.path.parent().unwrap().to_owned();
        self.enroll_at(root, action);
    }
    fn enroll_at(&mut self, root: PathBuf, action: Action) {
        self.j.data.rules.push(Rule {
            auto: false,
            id: "A1".into(),
            repo: self.tree.repo.clone(),
            repo_id: self.tree.repo_id.clone(),
            root_id: disk::identity(&root).unwrap(),
            root,
            action,
            created: self.now,
        });
        self.j.save().unwrap();
    }
    fn retire(&mut self) -> Local {
        self.enroll(Action::Merged {
            remote: Remote {
                name: "test/app".into(),
                id: 1,
            },
            base: "main".into(),
            prefix: "agent/".into(),
            existing: true,
            generated: true,
            agents: None,
            local: false,
            ignored: false,
        });
        let provider = Local {
            merged: self.now,
            failed: AtomicBool::new(false),
        };
        for i in 0..=24 {
            let log = maintenance::run(&mut self.j, &Idle, &provider, self.now + i * HOUR).unwrap();
            assert!(log.is_empty() || log[0].contains("Staged"), "{log:?}");
        }
        assert_eq!(self.j.data.receipts[0].phase, Phase::Staged);
        assert!(!self.tree.path.exists());
        provider
    }
}
fn age(path: &Path) {
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(std::time::UNIX_EPOCH).unwrap();
}
/// Give a file the date of the package it is in, or an old one outside of any.
fn came_with_package(path: &Path) {
    let around = path.ancestors().skip(1).map(|p| p.join("package.json"));
    let mut around = around.take_while(|p| !p.parent().unwrap().ends_with("node_modules"));
    let Some(time) = around.find_map(|p| p.metadata().ok()?.modified().ok()) else {
        return age(path);
    };
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(time).unwrap();
}
/// The same for a file its tool left read-only, as SwiftPM leaves a
/// dependency's.
fn age_locked(path: &Path) {
    fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
    age(path);
}
/// Replace such a file and make it look old.
fn rewrite(path: &Path, content: &str) {
    fs::set_permissions(path, fs::Permissions::from_mode(0o644)).unwrap();
    fs::write(path, content).unwrap();
    age(path);
}
/// Replace a file's contents and keep its time, as if its tool had written
/// them.
fn kept_time(path: &Path, content: &str) {
    let time = path.metadata().unwrap().modified().unwrap();
    fs::write(path, content).unwrap();
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(time).unwrap();
}
/// Have a checkout's Git compare only the size and time of a file, and put
/// another file with the same ones in its place. The folder keeps its time.
/// This answers with what the file held.
fn swapped(checkout: &Path, file: &str) -> String {
    git(checkout, &["config", "core.checkStat", "minimal"]);
    git(checkout, &["config", "core.trustctime", "false"]);
    let path = checkout.join(file);
    let written = fs::read_to_string(&path).unwrap();
    age_locked(&path);
    git(checkout, &["update-index", "-q", "--refresh"]);
    let folder = path.parent().unwrap();
    let time = folder.metadata().unwrap().modified().unwrap();
    let other = folder.join("other");
    fs::write(&other, written.to_uppercase()).unwrap();
    age(&other);
    fs::rename(&other, &path).unwrap();
    assert_ne!(fs::read_to_string(&path).unwrap(), written);
    let folder = fs::File::open(folder).unwrap();
    folder.set_modified(time).unwrap();
    written
}
/// Check a folder with one of its files dated around `last`, the last file
/// that its tool wrote. The same moment is fine, also on a disk that keeps
/// whole seconds only. A nanosecond later is not.
fn around_the_end(file: &Path, last: &Path, reason: &dyn Fn() -> String) {
    let time = |path: &Path| path.metadata().unwrap().modified().unwrap();
    // The owner can set a file's time without opening it for writing.
    let set = |path, at| fs::File::open(path).unwrap().set_modified(at).unwrap();
    let (before, end) = (time(file), time(last));
    let since = end.duration_since(std::time::UNIX_EPOCH).unwrap();
    let whole = end - Duration::from_nanos(since.subsec_nanos().into());
    set(file, end + Duration::from_nanos(1));
    assert_eq!(reason(), "later_writes", "{}", file.display());
    set(file, end);
    assert_eq!(reason(), "ready", "{}", file.display());
    set(last, whole + Duration::from_secs(1));
    set(file, whole + Duration::from_secs(1));
    assert_eq!(reason(), "ready", "{}", file.display());
    set(last, end);
    set(file, before);
    assert_eq!(reason(), "ready", "{}", file.display());
}
/// Make every file in a folder look old.
fn age_all(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            age_all(&path)
        } else {
            age(&path)
        }
    }
}
/// The same where some of them are read-only, as Git leaves its own.
fn age_all_locked(dir: &Path) {
    for entry in walkdir::WalkDir::new(dir) {
        let entry = entry.unwrap();
        if entry.file_type().is_file() {
            age_locked(entry.path());
        }
    }
}
/// Copy or move a folder with its timestamps as they are.
fn shell(program: &str, args: &[&Path]) {
    let status = Command::new(program).args(args).status().unwrap();
    assert!(status.success(), "{program} {args:?}");
}
/// Where the sample dependency's checkout says which folder it borrows its
/// commits from.
const SWIFT_LENDER: &str = ".build/checkouts/swift-dep/.git/objects/info/alternates";
/// The same for the dependency that has a submodule.
const SWIFT_WRAP_LENDER: &str = ".build/checkouts/swift-wrap/.git/objects/info/alternates";
/// Where that dependency keeps the submodule's files, and Git the rest of it.
const SWIFT_SUBMODULE: &str = "Sources/Wrap/code";
const SWIFT_SUBMODULE_STORE: &str = ".git/modules/Sources/Wrap/code";
struct Idle;
impl Host for Idle {
    fn snapshot(&self) -> Activity {
        Activity::default()
    }
}
struct Local {
    merged: u64,
    failed: AtomicBool,
}
impl Provider for Local {
    fn identify(&self, _: &Path) -> Result<Remote> {
        panic!("unexpected network setup")
    }
    fn check(&self, _: &Tree, _: &Remote, _: &str) -> Result<Merge> {
        if self.failed.load(Relaxed) {
            bail!("offline")
        }
        Ok(Merge {
            number: 42,
            merged: self.merged,
        })
    }
}
#[test]
fn first_run_keeps_checkout_and_branch() {
    let mut f = Fixture::new();
    f.site();
    let target = f.target();
    let log = maintenance::clean(&mut f.j, &[target], Method::Permanent, 3, &Idle, f.now).unwrap();
    assert!(log[0].contains("Removed"), "{log:?}");
    assert!(!f.tree.path.join("dist").exists());
    assert_eq!(f.tree.refresh().unwrap(), f.tree);
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    assert!(maintenance::restore(&mut f.j, "R000001", f.now).is_err());
}
#[test]
fn changed_plan_cannot_delete() {
    let mut f = Fixture::new();
    f.site();
    let t = f.target();
    f.put("dist/assets/app-1234abcd.js", "edited");
    maintenance::clean(&mut f.j, &[t], Method::Permanent, 3, &Idle, f.now).unwrap();
    assert!(f.tree.path.join("dist").exists());
    assert!(f.j.data.receipts.is_empty());
}
#[test]
fn hidden_local_files_and_locks_veto() {
    let f = Fixture::new();
    f.site();
    f.put("dist/.env.local", "fixture");
    assert!(f.inspect().outputs[0].target.is_none());
    f.put("scratch.txt", "local");
    assert!(f.inspect().reasons.contains(&"local_changes".into()));
    git(
        &f.tree.repo,
        &["worktree", "lock", f.tree.path.to_str().unwrap()],
    );
    assert!(f.tree.refresh().unwrap().locked);
}
#[test]
fn refuses_links_and_hardlinks() {
    let f = Fixture::new();
    f.site();
    let original = f.tree.path.join("package.json");
    let link = f.tree.path.join("dist/app.js");
    symlink(&original, &link).unwrap();
    assert!(f.inspect().outputs[0].target.is_none());
    fs::remove_file(&link).unwrap();
    fs::hard_link(original, link).unwrap();
    assert!(f.inspect().outputs[0].target.is_none());
}
#[test]
fn cache_requires_metadata_and_every_entry() {
    let f = Fixture::new();
    f.put(
        "node_modules/.vitest-cache/CACHEDIR.TAG",
        "Signature: 8a477f597d28d172789f06886806bc55",
    );
    f.put(
        "node_modules/.vitest-cache/_metadata.json",
        r#"{"lockfileHash":"abc"}"#,
    );
    f.put(
        "node_modules/.vitest-cache/0123456789012345678901234567890123456789",
        "cache",
    );
    assert_eq!(f.target().kind, Kind::Vitest);
    f.put("node_modules/.vitest-cache/.tmp-42-test", "unfinished");
    assert!(f.inspect().outputs.iter().any(|o| o.review.is_some()));
    f.put("node_modules/.vitest-cache/lock", "running");
    assert!(
        f.inspect()
            .outputs
            .iter()
            .all(|o| o.target.is_none() && o.review.is_none())
    );
}
#[test]
fn vite_checks_the_index() {
    let f = Fixture::new();
    f.put(
        "node_modules/.vite/deps/_metadata.json",
        r#"{"hash":"abc","optimized":{"app":{"file":"app.js"}}}"#,
    );
    f.put("node_modules/.vite/deps/app.js", "cache");
    assert_eq!(f.target().kind, Kind::Vite);
    f.put("node_modules/.vite/deps/notes.js", "new");
    assert!(f.inspect().outputs.iter().all(|o| o.target.is_none()));
}
/// Clean `dist`, but lose sight of open files right after it moves.
fn interrupted() -> Fixture {
    let mut f = Fixture::new();
    f.site();
    let t = f.target();
    interrupt(&mut f, t);
    f
}
/// The same for any folder.
fn interrupt(f: &mut Fixture, t: Target) {
    struct Race(Cell<u8>);
    impl Host for Race {
        fn snapshot(&self) -> Activity {
            self.0.set(self.0.get() + 1);
            let mut a = Activity::default();
            a.unavailable = self.0.get() >= 3;
            a
        }
    }
    let host = Race(Cell::new(0));
    maintenance::clean(&mut f.j, &[t], Method::Permanent, 3, &host, f.now).unwrap();
    assert_eq!(f.j.data.receipts[0].phase, Phase::Held);
}
#[test]
fn interrupted_output_restores_without_overwrite() {
    let mut f = interrupted();
    let path = f.tree.path.join("dist");
    fs::create_dir(&path).unwrap();
    assert!(maintenance::restore(&mut f.j, "R000001", f.now).is_err());
    fs::remove_dir(&path).unwrap();
    maintenance::restore(&mut f.j, "R000001", f.now).unwrap();
    assert!(path.join("index.html").is_file());
}
/// A history file with an entry about a type of folder that a later version
/// added, as after someone went back a version.
#[test]
fn an_entry_that_a_newer_botmop_wrote_stays_as_it_is() {
    let file = |f: &Fixture| f.j.dir.join("journal.json");
    let read = |f: &Fixture| -> serde_json::Value {
        serde_json::from_slice(&fs::read(file(f)).unwrap()).unwrap()
    };
    // Close the journal, change the file and open it again.
    let rewrite = |f: &mut Fixture, change: &dyn Fn(&mut serde_json::Value)| {
        f.j.save().unwrap();
        let mut saved = read(f);
        change(&mut saved);
        fs::write(file(f), saved.to_string()).unwrap();
        let aside = Journal::open(f.j.dir.with_file_name("aside")).unwrap();
        let dir = std::mem::replace(&mut f.j, aside).dir.clone();
        Journal::open(dir).map(|j| f.j = j)
    };
    let provider = Local {
        merged: 0,
        failed: AtomicBool::new(true),
    };
    let install = "Install Botmop 99.0.0 or newer";
    for phase in [
        "intent", "staged", "held", "removing", "trashed", "removed", "restored",
    ] {
        // The folder is set aside, and nothing is at its place.
        let mut f = interrupted();
        rewrite(&mut f, &|saved| {
            let entry = &mut saved["receipts"][0];
            assert_eq!(entry["version"], env!("CARGO_PKG_VERSION"));
            entry["version"] = "99.0.0".into();
            entry["output"]["kind"] = "later_type".into();
            entry["phase"] = phase.into();
            entry["wanted"] = true.into();
        })
        .unwrap();
        let (entry, all) = (read(&f)["receipts"][0].clone(), everything(&f.tree.repo));
        let aside = everything(&f.j.stage("R000001"));
        for hour in [0, 1, 2, 100] {
            let log = maintenance::run(&mut f.j, &Idle, &provider, f.now + hour * HOUR).unwrap();
            assert!(log.is_empty(), "{phase}: {log:?}");
        }
        let restored = maintenance::restore(&mut f.j, "R000001", f.now).map(drop);
        let closed = maintenance::discard(&mut f.j, "R000001", &Idle, f.now);
        for refused in [restored, closed] {
            let e = refused.unwrap_err().to_string();
            assert!(e.contains("doesn't know") && e.contains(install), "{e}");
        }
        assert!(f.j.mark(0, Phase::Removed, f.now).is_err());
        // Neither does a pause change it, nor a session in its worktree.
        for tree in [None, Some(f.tree.id())] {
            f.j.data.freeze(tree.as_deref());
        }
        f.j.save().unwrap();
        assert_eq!(read(&f)["receipts"][0], entry, "{phase}");
        assert!(everything(&f.j.stage("R000001")) == aside, "{phase}");
        assert!(everything(&f.tree.repo) == all && !f.tree.path.join("dist").exists());
        // The rest still works.
        let pending = !["trashed", "removed", "restored"].contains(&phase);
        assert_eq!(f.j.data.held(&f.tree), pending.then_some("staged"));
        if !pending {
            f.site();
            f.clean("dist");
            let new = &read(&f)["receipts"][1];
            assert_eq!(
                (&new["id"], &new["phase"]),
                (&"R000002".into(), &"removed".into())
            );
            assert_eq!(read(&f)["receipts"][0], entry, "{phase}");
        }

        // The commands say so too.
        let home = f.command_journal().dir.clone();
        fs::copy(file(&f), home.join("journal.json")).unwrap();
        for args in [
            &["history"][..],
            &["discard", "R000001"],
            &["restore", "R000001"],
        ] {
            let out = botmop(&f, args).output().unwrap();
            let text = String::from_utf8([out.stdout, out.stderr].concat()).unwrap();
            assert!(text.contains(install), "{args:?}: {text}");
            assert!(!text.contains("Put it back with"), "{text}");
        }
    }

    // A folder that waits for its apps keeps waiting for a newer Botmop, for
    // as long as any other approval lasts.
    let mut f = Fixture::new();
    f.site();
    let t = f.target();
    maintenance::queue(&mut f.j, vec![t], Method::Permanent, 3, f.now).unwrap();
    rewrite(&mut f, &|saved| {
        saved["queue"][0]["target"]["kind"] = "later_type".into();
    })
    .unwrap();
    let queued = read(&f)["queue"].clone();
    let mut check = |hours| {
        let log = maintenance::run(&mut f.j, &Idle, &provider, f.now + hours * HOUR).unwrap();
        assert!(f.tree.path.join("dist/index.html").is_file());
        (log, f.j.data.queue.len())
    };
    assert_eq!(check(1), (vec![], 1));
    let (log, left) = check(25);
    assert!(log[0].ends_with("Approval expired after 24 hours") && left == 0);
    assert_eq!(queued[0]["version"], env!("CARGO_PKG_VERSION"));

    // Anything else it has never heard of still stops it, with the reason.
    type Change = fn(&mut serde_json::Value);
    let unknown: [Change; 3] = [
        |saved| saved["receipts"][0]["phase"] = "later_phase".into(),
        |saved| saved["later_setting"] = true.into(),
        |saved| saved["version"] = 99.into(),
    ];
    for change in unknown {
        for (version, expected) in [
            (Some("99.0.0"), install),
            (Some(env!("CARGO_PKG_VERSION")), "journal"),
            (Some("\u{1b}[31m99"), "journal"),
            (None, "journal"),
        ] {
            let mut f = interrupted();
            let stopped = rewrite(&mut f, &|saved| {
                saved["receipts"][0]["version"] = version.into();
                change(saved);
            });
            let e = stopped.unwrap_err().to_string();
            assert!(e.contains(expected) && !e.contains('\u{1b}'), "{e}");
        }
    }
}
#[test]
fn queue_expires_without_deleting() {
    let mut f = Fixture::new();
    f.site();
    let t = f.target();
    maintenance::queue(&mut f.j, vec![t], Method::Permanent, 3, f.now).unwrap();
    let log = maintenance::run(
        &mut f.j,
        &Idle,
        &Local {
            merged: 0,
            failed: AtomicBool::new(true),
        },
        f.now + DAY,
    )
    .unwrap();
    assert!(
        log[0].ends_with("Approval expired after 24 hours"),
        "{log:?}"
    );
    assert!(f.j.data.queue.is_empty() && f.tree.path.join("dist").exists());
}
#[test]
fn pristine_refuses_even_ignored_extras() {
    let f = Fixture::new();
    f.tree.pristine(&Default::default()).unwrap();
    f.put(".env", "keep");
    assert!(f.tree.pristine(&Default::default()).is_err());
}
#[test]
fn merged_worktrees_take_verified_build_and_package_folders_along() {
    let Some(mut f) = Fixture::real("app", &["node_modules"]) else {
        return;
    };
    let dist = f.tree.path.join("dist/index.html");
    let link = f.tree.path.join("node_modules/.bin/vite");
    assert!(dist.is_file() && link.metadata().unwrap().is_file());
    let outside = f.tree.repo.join("package.json");
    let provider = f.retire();
    assert!(
        !f.j.data.receipts[0]
            .retirement
            .as_ref()
            .unwrap()
            .generated
            .is_empty()
    );

    // Undo brings back everything, ready to use.
    maintenance::restore(&mut f.j, "R000001", f.now + DAY).unwrap();
    assert!(dist.is_file() && link.metadata().unwrap().is_file());
    assert_eq!(f.tree.refresh().unwrap(), f.tree);

    f.j.data.pins.clear();
    let start = f.now + 2 * DAY;
    for i in 0..=26 {
        maintenance::run(&mut f.j, &Idle, &provider, start + i * HOUR).unwrap();
    }
    assert_eq!(f.j.data.receipts[1].phase, Phase::Removed);
    assert!(!f.j.stage("R000002").exists() && !f.tree.path.exists());
    assert!(outside.is_file());
    git(
        &f.tree.repo,
        &["rev-parse", "--verify", "refs/heads/agent/fix"],
    );
}
/// Follow an hourly merged rule for two days.
fn retired(f: &mut Fixture, generated: bool) -> bool {
    f.enroll(Action::Merged {
        remote: Remote {
            name: "test/app".into(),
            id: 1,
        },
        base: "main".into(),
        prefix: "agent/".into(),
        existing: true,
        generated,
        agents: None,
        local: false,
        ignored: false,
    });
    let provider = Local {
        merged: f.now,
        failed: AtomicBool::new(false),
    };
    for i in 0..=48 {
        maintenance::run(&mut f.j, &Idle, &provider, f.now + i * HOUR).unwrap();
    }
    assert_eq!(f.tree.path.exists(), f.j.data.receipts.is_empty());
    !f.tree.path.exists()
}
#[test]
fn merged_worktrees_stay_when_any_other_ignored_file_is_there() {
    let mut f = Fixture::new();
    f.site();
    assert!(retired(&mut f, true));
    for file in [".env", "dist/notes.html", "node_modules/left-behind.js"] {
        let mut f = Fixture::new();
        f.site();
        f.put(file, "keep");
        assert!(!retired(&mut f, true), "{file}");
        assert!(f.tree.path.join(file).is_file());
    }
}
#[test]
fn rules_approved_earlier_still_refuse_build_folders() {
    let mut f = Fixture::new();
    f.site();
    assert!(!retired(&mut f, false));
    let mut saved = serde_json::to_value(&f.j.data.rules[0].action).unwrap();
    saved.as_object_mut().unwrap().remove("generated").unwrap();
    let action: Action = serde_json::from_value(saved).unwrap();
    assert!(matches!(
        action,
        Action::Merged {
            generated: false,
            ..
        }
    ));
}
#[test]
fn a_changed_build_folder_holds_a_staged_worktree() {
    let mut f = Fixture::new();
    f.site();
    let provider = f.retire();
    let page = f.j.stage("R000001").join("dist/index.html");
    fs::write(&page, "edited").unwrap();
    maintenance::run(&mut f.j, &Idle, &provider, f.now + DAY + HOUR).unwrap();
    assert_eq!(f.j.data.receipts[0].phase, Phase::Held);
    assert_eq!(fs::read_to_string(page).unwrap(), "edited");
}
#[test]
fn staged_checkout_can_be_undone() {
    let mut f = Fixture::new();
    f.retire();
    maintenance::restore(&mut f.j, "R000001", f.now + DAY).unwrap();
    assert_eq!(f.tree.refresh().unwrap(), f.tree);
    assert!(f.j.data.pins.contains(&f.tree.id()));
}
#[test]
fn offline_provider_freezes_purge() {
    let mut f = Fixture::new();
    let provider = f.retire();
    provider.failed.store(true, Relaxed);
    maintenance::run(&mut f.j, &Idle, &provider, f.now + DAY + HOUR).unwrap();
    assert_eq!(f.j.data.receipts[0].phase, Phase::Held);
    assert!(f.j.stage("R000001").exists());
}
#[test]
fn removed_checkout_recovers_commit_on_separate_branch() {
    let mut f = Fixture::new();
    let provider = f.retire();
    let end = f.now + DAY + HOUR;
    let log = maintenance::run(&mut f.j, &Idle, &provider, end).unwrap();
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed, "{log:?}");
    git(
        &f.tree.repo,
        &["rev-parse", "--verify", "refs/heads/agent/fix"],
    );
    maintenance::restore(&mut f.j, "R000001", end).unwrap();
    assert_eq!(f.tree.refresh().unwrap().head, f.tree.head);
}
#[test]
fn rule_can_discard_only_its_selected_path_after_observation() {
    let mut f = Fixture::new();
    f.site();
    f.put(
        "node_modules/.vite/deps/_metadata.json",
        r#"{"hash":"abc","optimized":{}}"#,
    );
    f.enroll(Action::Outputs {
        paths: vec!["dist".into()],
        days: 3,
        method: Method::Permanent,
        downloads: false,
    });
    let provider = Local {
        merged: 0,
        failed: AtomicBool::new(true),
    };
    for i in 0..=36 {
        assert!(f.tree.path.join("dist").exists());
        let log = maintenance::run(&mut f.j, &Idle, &provider, f.now + i * 2 * HOUR).unwrap();
        assert!(log.is_empty() || log[0].contains("Removed"), "{log:?}");
    }
    assert!(!f.tree.path.join("dist").exists());
    assert!(f.tree.path.join("node_modules/.vite").exists());
}
#[test]
fn extra_file_before_purge_freezes_worktree() {
    let mut f = Fixture::new();
    let provider = f.retire();
    let note = f.j.stage("R000001").join(".env");
    fs::write(&note, "keep").unwrap();
    maintenance::run(&mut f.j, &Idle, &provider, f.now + DAY + HOUR).unwrap();
    assert!(note.exists());
    assert_eq!(f.j.data.receipts[0].phase, Phase::Held);
}
#[test]
fn a_late_ignored_write_during_scheduled_removal_keeps_the_checkout() {
    struct Writer(PathBuf, Cell<usize>);
    impl Host for Writer {
        fn snapshot(&self) -> Activity {
            self.1.set(self.1.get() + 1);
            // Initial observation, staged check, then the final check.
            if self.1.get() == 3 {
                fs::write(&self.0, "keep").unwrap();
            }
            Activity::default()
        }
    }
    let mut f = Fixture::new();
    let provider = f.retire();
    let writer = Writer(f.j.stage("R000001").join(".env"), Cell::new(0));
    maintenance::run(&mut f.j, &writer, &provider, f.now + DAY + HOUR).unwrap();
    // The removal had begun, so the worktree went back, and the file with it.
    assert_eq!(f.j.data.receipts[0].phase, Phase::Restored);
    let kept = fs::read_to_string(f.tree.path.join(".env")).unwrap();
    assert_eq!(kept, "keep");
}
#[test]
fn paused_undo_window_never_silently_restarts() {
    let mut f = Fixture::new();
    let provider = f.retire();
    f.j.data.freeze(None);
    maintenance::run(&mut f.j, &Idle, &provider, f.now + DAY + HOUR).unwrap();
    assert_eq!(f.j.data.receipts[0].phase, Phase::Held);
}
#[test]
fn unknown_build_files_block_all_of_dist() {
    let f = Fixture::new();
    f.site();
    f.put("dist/notes.html", "handwritten");
    assert!(f.inspect().outputs[0].target.is_none());
}
#[test]
fn output_permission_never_authorizes_checkout_removal() {
    let mut f = Fixture::new();
    f.site();
    let t = f.target();
    f.j.data.pins.insert(f.tree.id());
    maintenance::clean(&mut f.j, &[t], Method::Permanent, 3, &Idle, f.now).unwrap();
    assert!(f.tree.path.join("dist").is_dir());
    assert!(f.j.data.receipts.is_empty());
}
#[test]
fn cli_json_is_a_read_only_report() {
    let f = Fixture::new();
    f.site();
    let state = f.j.dir.join("app-state");
    let cmd = Command::new(env!("CARGO_BIN_EXE_botmop"))
        .env("XDG_STATE_HOME", &state)
        .args([
            "clean",
            "--delete",
            "--repo",
            f.tree.repo.to_str().unwrap(),
            "--json",
        ])
        .output()
        .unwrap();
    assert!(cmd.status.success());
    let value: serde_json::Value = serde_json::from_slice(&cmd.stdout).unwrap();
    assert_eq!(value["schema"], 1);
    assert_eq!(value["rows"][0]["id"], f.tree.id());
    assert_eq!(value["ready_bytes"], 0);
    assert_eq!(value["method"], "permanent");
    assert!(!state.exists());
}
#[test]
fn release_waits_for_every_recorded_consumer() {
    let mut f = Fixture::new();
    let t = &f.tree;
    f.j.data.session(t, "a".into(), true, f.now);
    f.j.data.session(t, "b".into(), true, f.now);
    f.j.data.session(t, "a".into(), false, f.now);
    assert_eq!(f.j.data.held(t), Some("session_open"));
    assert_eq!(f.j.data.release_time(t), None);
    f.j.data.session(t, "b".into(), false, f.now + 1);
    assert_eq!(f.j.data.release_time(t), Some(f.now + 1));
    let mut replacement = t.clone();
    replacement.root_id.ino += 1;
    assert_eq!(f.j.data.release_time(&replacement), None);
    f.j.data.session(t, "new".into(), true, f.now + 2);
    assert_eq!(f.j.data.release_time(t), None);

    // Two worktrees can have had the same path, such as one that is set aside
    // and one that someone made there since. Each keeps its own time.
    f.j.data.session(t, "new".into(), false, f.now + 3);
    let mut other = |start, at| {
        let s = &mut f.j.data;
        s.session(&replacement, "other".into(), start, f.now + at);
        [s.release_time(t), s.release_time(&replacement)].map(|at| at.map(|at| at - f.now))
    };
    assert_eq!(other(true, 4), [Some(3), None]);
    assert_eq!(other(false, 5), [Some(3), Some(5)]);
    f.j.data.session(t, "last".into(), true, f.now + 6);
    f.j.data.session(t, "last".into(), false, f.now + 7);
    assert_eq!(f.j.data.release_time(t), Some(f.now + 7));
    assert_eq!(f.j.data.release_time(&replacement), Some(f.now + 5));
    // An earlier version left only the path.
    f.j.data.released.retain(|key, _| *key == t.path);
    assert_eq!(f.j.data.release_time(t), Some(f.now + 7));
    f.j.data
        .session(&replacement, "late".into(), true, f.now + 8);
    assert_eq!(f.j.data.release_time(t), Some(f.now + 7));
}
#[test]
fn npm_requires_matching_tracked_lock_and_explicit_downloads() {
    let mut f = Fixture::new();
    let lock = r#"{"lockfileVersion":3,"packages":{"node_modules/demo":{"version":"1.0.0","integrity":"sha512-ZGVtbw==","resolved":"https://example.invalid/demo.tgz"}}}"#;
    f.put("package-lock.json", lock);
    git(&f.tree.path, &["add", "package-lock.json"]);
    git(&f.tree.path, &["commit", "-m", "Tracked package lock"]);
    f.tree = f.tree.refresh().unwrap();
    f.put("node_modules/demo/package.json", r#"{"version":"1.0.0"}"#);
    f.put("node_modules/.package-lock.json", lock);
    assert_eq!(f.inspect().outputs[0].reason, "downloads_off");
    let opts = Options {
        at: f.now,
        downloads: true,
        ..Default::default()
    };
    let candidate = || {
        inventory::inspect(&f.tree, &opts, &f.j.data, &Activity::default())
            .unwrap()
            .outputs[0]
            .target
            .clone()
    };
    assert_eq!(candidate().unwrap().kind, Kind::Npm);
    f.put(
        "node_modules/.package-lock.json",
        &lock.replace("1.0.0", "1.0.1"),
    );
    assert!(candidate().is_none());
}
#[test]
fn browser_consumers_block_removal() {
    let f = Fixture::new();
    f.put(
        "node_modules/playwright-core/browsers.json",
        r#"{"browsers":[{"name":"chromium","revision":"123"}]}"#,
    );
    f.put(
        "node_modules/.cache/playwright/chromium-123/INSTALLATION_COMPLETE",
        "",
    );
    let opts = Options {
        at: f.now,
        downloads: true,
        kinds: vec![Kind::Browsers],
        ..Default::default()
    };
    let candidate = || {
        inventory::inspect(&f.tree, &opts, &f.j.data, &Activity::default())
            .unwrap()
            .outputs[0]
            .target
            .clone()
    };
    assert!(candidate().is_some());
    // Playwright records the folder of each copy that uses these browsers.
    let ours = f.tree.path.join("node_modules/playwright-core");
    f.put(
        "node_modules/.cache/playwright/.links/3f1a",
        ours.to_str().unwrap(),
    );
    assert!(candidate().is_some());
    let app = f
        .tree
        .path
        .join("node_modules/.cache/playwright/chromium-123/App");
    fs::create_dir_all(app.join("Versions/1")).unwrap();
    symlink("1", app.join("Versions/Current")).unwrap();
    assert!(candidate().is_some());
    symlink("../../../../demo", app.join("Outside")).unwrap();
    assert!(candidate().is_none());
    fs::remove_file(app.join("Outside")).unwrap();
    f.put("node_modules/.cache/playwright/.links/consumer", "other");
    assert!(candidate().is_none());
}
/// A package can bring others in its own download, and npm records no checksum
/// for those.
#[test]
fn npm_accepts_packages_that_another_brings_in_its_download() {
    let lock = |place: &str, mark: &str| {
        format!(
            r#"{{"lockfileVersion":3,"packages":{{"node_modules/demo":{{"version":"1.0.0","integrity":"sha512-ZGVtbw==","resolved":"https://example.invalid/demo.tgz"}},"{place}":{{"version":"2.0.0"{mark}}}}}}}"#
        )
    };
    let inside = "node_modules/demo/node_modules/inner";
    let brought = r#","inBundle":true"#;
    for (place, tracked, installed, version, expected) in [
        (inside, brought, brought, "2.0.0", "ready"),
        (inside, brought, brought, "2.0.1", "installed_version"),
        (inside, brought, "", "2.0.0", "lock_mismatch"),
        (inside, "", brought, "2.0.0", "lock_mismatch"),
        (inside, "", "", "2.0.0", "lock_mismatch"),
        // Nothing around it has a checksum that covers it.
        (
            "node_modules/inner",
            brought,
            brought,
            "2.0.0",
            "lock_mismatch",
        ),
    ] {
        let mut f = Fixture::new();
        f.put("package-lock.json", &lock(place, tracked));
        git(&f.tree.path, &["add", "package-lock.json"]);
        git(&f.tree.path, &["commit", "-m", "Tracked package lock"]);
        f.tree = f.tree.refresh().unwrap();
        f.put("node_modules/demo/package.json", r#"{"version":"1.0.0"}"#);
        let package = format!(r#"{{"version":"{version}"}}"#);
        f.put(&format!("{place}/package.json"), &package);
        let record = lock(place, installed);
        f.put("node_modules/.package-lock.json", &record);
        let found = f.downloads().outputs[0].reason.clone();
        assert_eq!(found, expected, "{place} {tracked} {installed} {version}");
    }
}
#[test]
fn npm_accepts_its_own_links_and_caches_but_nothing_else() {
    let mut f = Fixture::new();
    let lock = r#"{"lockfileVersion":3,"packages":{"node_modules/demo":{"version":"1.0.0","integrity":"sha512-ZGVtbw==","resolved":"https://example.invalid/demo.tgz","bin":{"demo":"bin/demo.js"}}}}"#;
    f.put("package-lock.json", lock);
    git(&f.tree.path, &["add", "package-lock.json"]);
    git(&f.tree.path, &["commit", "-m", "Tracked package lock"]);
    f.tree = f.tree.refresh().unwrap();
    f.put("node_modules/demo/package.json", r#"{"version":"1.0.0"}"#);
    let program = f.put("node_modules/demo/bin/demo.js", "demo");
    f.put("node_modules/demo/other.js", "other");
    let root = f.tree.path.join("node_modules");
    fs::create_dir(root.join(".bin")).unwrap();
    symlink("../demo/bin/demo.js", root.join(".bin/demo")).unwrap();
    f.put("node_modules/.package-lock.json", lock);
    let reason = || f.downloads().outputs[0].reason.clone();
    assert_eq!(reason(), "ready");

    // Only the link npm recorded is accepted.
    for target in [
        "/etc/hosts",
        "../../package.json",
        "../demo/other.js",
        "../demo",
    ] {
        assert_eq!(f.reason_with_link(".bin/demo", target), "unsafe_entry");
    }
    assert_eq!(
        f.reason_with_link(".bin/mine", "../demo/bin/demo.js"),
        "unsafe_entry"
    );
    assert_eq!(
        f.reason_with_link("demo/linked.js", "bin/demo.js"),
        "unsafe_entry"
    );
    assert_eq!(reason(), "ready");

    around_the_end(&program, &root.join(".package-lock.json"), &reason);

    // A second name for the same file is fine only inside node_modules.
    fs::hard_link(&program, root.join("demo/bin/copy.js")).unwrap();
    assert_eq!(reason(), "ready");
    let outside = f.tree.repo.join("kept.js");
    fs::hard_link(&program, &outside).unwrap();
    assert_eq!(reason(), "unsafe_entry");
    fs::remove_file(&outside).unwrap();

    // A package can ship a sample of its settings. Real settings, a sample
    // anywhere else and one written after the install stay.
    for name in [".env.sample", ".env.example"] {
        let shipped = f.put(&format!("node_modules/demo/{name}"), "KEY=");
        let file = fs::File::options().write(true).open(&shipped).unwrap();
        file.set_modified(SystemTime::now() + Duration::from_secs(5))
            .unwrap();
        assert_eq!(reason(), "later_writes");
        came_with_package(&shipped);
        // Even in the same second.
        around_the_end(&shipped, &root.join(".package-lock.json"), &reason);
        fs::remove_file(shipped).unwrap();
        // A folder inside a package isn't one the install lists, even with a
        // package file of its own.
        age(&f.put("node_modules/demo/bin/package.json", "{}"));
        for file in [
            "node_modules/demo/.env".into(),
            "node_modules/demo/.env.local".into(),
            format!("node_modules/{name}"),
            format!("node_modules/demo/bin/{name}"),
            format!("node_modules/demo/{name}/key.pem"),
        ] {
            let found = f.install_reason_with("node_modules", &file, "KEY=mine");
            assert_eq!(found, "sensitive_file", "{file}");
        }
        fs::remove_file(root.join("demo/bin/package.json")).unwrap();
        fs::remove_dir(root.join("demo").join(name)).unwrap();
        let mine = format!("node_modules/mine/{name}");
        age(&f.put("node_modules/mine/package.json", "{}"));
        age(&f.put(&mine, "KEY=mine"));
        assert_eq!(reason(), "sensitive_file");
        fs::remove_dir_all(root.join("mine")).unwrap();
    }
    assert_eq!(reason(), "ready");

    // A package names its folders as it likes. The files in them are still
    // checked, and so is such a folder outside the packages.
    for (folder, file, expected) in [
        ("demo/Log", "read.js", "ready"),
        ("demo/bin/key", "read.js", "ready"),
        ("demo/Log", "notes.db", "sensitive_file"),
        ("demo/.aws", "config", "sensitive_file"),
        ("secrets", "notes.txt", "sensitive_file"),
        (".tmp/secrets", "notes.txt", "sensitive_file"),
    ] {
        let path = format!("node_modules/{folder}/{file}");
        let found = f.install_reason_with("node_modules", &path, "mine");
        assert_eq!(found, expected, "{path}");
        fs::remove_dir(root.join(folder)).unwrap();
    }
    let late = f.put("node_modules/demo/Log/read.js", "mine");
    let file = fs::File::options().write(true).open(&late).unwrap();
    file.set_modified(SystemTime::now() + Duration::from_secs(5))
        .unwrap();
    assert_eq!(reason(), "later_writes");
    fs::remove_dir_all(root.join("demo/Log")).unwrap();
    assert_eq!(reason(), "ready");

    // Caches are written after the install and follow their own rules.
    f.put(
        "node_modules/.tmp/tsconfig.app.tsbuildinfo",
        r#"{"root":["./src/main.ts"],"version":"5.9.3"}"#,
    );
    f.put(
        "node_modules/.vite/deps/_metadata.json",
        r#"{"hash":"a","optimized":{}}"#,
    );
    let row = f.downloads();
    assert_eq!(row.outputs.len(), 1, "{row:?}");
    assert_eq!(row.outputs[0].reason, "ready");
    assert_eq!(f.inspect().outputs.len(), 2);
    // Offered without --downloads, the install counts the cache inside it,
    // also when a filter keeps the cache out of the list.
    let offered = |kinds: Vec<Kind>| {
        let options = Options {
            at: f.now,
            kinds,
            ..Default::default()
        };
        let activity = Activity::default();
        let row = inventory::inspect(&f.tree, &options, &f.j.data, &activity).unwrap();
        let own = row.outputs.iter().find(|o| o.kind == Kind::Npm).unwrap();
        (
            row.outputs.len(),
            row.offers()[0].usage.estimate(),
            own.usage.estimate(),
        )
    };
    let whole = row.outputs[0].usage.estimate();
    let (listed, offer, own) = offered(vec![Kind::Npm]);
    assert_eq!((listed, offer), (1, whole));
    assert!(own < whole, "{own} {whole}");
    assert_eq!(offered(vec![]), (2, whole, own));
    let cache = |file: &str| {
        let path = f.put(file, "mine");
        age(&path);
        let reasons: Vec<_> = f
            .downloads()
            .outputs
            .into_iter()
            .map(|o| o.reason)
            .collect();
        fs::remove_file(path).unwrap();
        reasons
    };
    assert_eq!(
        cache("node_modules/.vite/deps/a.js"),
        ["unknown_cache_file"; 2]
    );
    assert_eq!(
        cache("node_modules/.tmp/notes.txt"),
        ["unknown_package", "ready"]
    );
    assert_eq!(reason(), "ready");
}
#[test]
fn ignored_file_is_not_enough_to_authorize_deletion() {
    let f = Fixture::new();
    f.put("dist/index.html", "<p>handwritten</p>");
    assert!(f.inspect().outputs[0].target.is_none());
}
#[test]
fn journal_rejects_two_writers() {
    let f = Fixture::new();
    assert!(Journal::open(f.j.dir.clone()).is_err());
}

/// Never touch a developer's real Trash. Model Finder's rename into another
/// directory on the same volume and return the final, potentially renamed URL.
struct Bin(PathBuf);
impl Host for Bin {
    fn snapshot(&self) -> Activity {
        Activity::default()
    }
    fn trash(&self, src: &Path) -> Result<PathBuf> {
        let to = self.0.join("R000001 2");
        fs::rename(src, &to)?;
        Ok(to)
    }
}
#[test]
fn trash_and_restore_preserve_the_exact_contents() {
    let mut f = Fixture::new();
    f.site();
    let t = f.target();
    let bin = Bin(f.tree.repo.clone());
    maintenance::clean(&mut f.j, &[t], Method::Trash, 3, &bin, f.now).unwrap();
    let r = &f.j.data.receipts[0];
    assert_eq!(r.phase, Phase::Trashed);
    assert_eq!(r.observed_delta, None);
    assert!(r.trash_path.as_ref().unwrap().join("index.html").is_file());
    let replacement = f.put("dist/index.html", "replacement");
    assert!(maintenance::restore(&mut f.j, "R000001", f.now).is_err());
    assert_eq!(fs::read_to_string(&replacement).unwrap(), "replacement");
    fs::remove_file(&replacement).unwrap();
    fs::remove_dir(replacement.parent().unwrap()).unwrap();
    maintenance::restore(&mut f.j, "R000001", f.now).unwrap();
    assert!(
        fs::read_to_string(&replacement)
            .unwrap()
            .contains("app-1234abcd.js")
    );
}
#[test]
fn finder_put_back_allows_retry_without_trash_access() {
    let mut f = Fixture::new();
    f.site();
    let t = f.target();
    let bin = Bin(f.tree.repo.clone());
    maintenance::clean(&mut f.j, &[t], Method::Trash, 3, &bin, f.now).unwrap();
    let path = f.j.data.receipts[0].trash_path.clone().unwrap();
    let held = path.with_file_name("aside");
    fs::rename(&path, &held).unwrap();
    fs::create_dir(&path).unwrap();
    let err = maintenance::restore(&mut f.j, "R000001", f.now).unwrap_err();
    assert!(err.to_string().contains("Finder"));
    assert!(path.is_dir());
    assert!(!f.tree.path.join("dist").exists());
    // Nothing came back, so nothing is kept.
    assert!(f.j.data.pins.is_empty());
    fs::rename(&held, f.j.stage("R000001")).unwrap();
    maintenance::restore(&mut f.j, "R000001", f.now).unwrap();
    assert!(f.tree.path.join("dist/index.html").is_file());
    assert_eq!(f.j.data.receipts[0].phase, Phase::Restored);
}
#[test]
fn unavailable_trash_never_falls_back_to_deletion() {
    let mut f = Fixture::new();
    f.site();
    let t = f.target();
    maintenance::clean(&mut f.j, &[t], Method::Trash, 3, &Idle, f.now).unwrap();
    assert_eq!(f.j.data.receipts[0].phase, Phase::Held);
    assert!(f.j.stage("R000001").join("index.html").exists());
    maintenance::restore(&mut f.j, "R000001", f.now).unwrap();
    assert!(f.tree.path.join("dist/index.html").exists());
}
#[test]
fn a_new_default_cannot_change_an_approved_queue() {
    let mut f = Fixture::new();
    f.site();
    let t = f.target();
    maintenance::queue(&mut f.j, vec![t], Method::Trash, 3, f.now).unwrap();
    f.j.data.default_method = Some(Method::Permanent);
    f.j.save().unwrap();
    let state = botmop::journal::load(&f.j.dir).unwrap();
    assert_eq!(state.queue[0].method, Method::Trash);
    let bin = Bin(f.tree.repo.clone());
    maintenance::run(
        &mut f.j,
        &bin,
        &Local {
            merged: 0,
            failed: AtomicBool::new(true),
        },
        f.now + 1,
    )
    .unwrap();
    assert_eq!(f.j.data.receipts[0].phase, Phase::Trashed);
}
#[test]
fn output_rule_keeps_its_own_method_and_age() {
    let mut f = Fixture::new();
    f.site();
    f.enroll(Action::Outputs {
        paths: vec!["dist".into()],
        method: Method::Trash,
        days: 5,
        downloads: false,
    });
    f.j.data.default_method = Some(Method::Permanent);
    let bin = Bin(f.tree.repo.clone());
    let provider = Local {
        merged: 0,
        failed: AtomicBool::new(true),
    };
    for hour in (0..=120).step_by(2) {
        assert!(f.tree.path.join("dist").exists());
        maintenance::run(&mut f.j, &bin, &provider, f.now + hour * HOUR).unwrap();
    }
    assert_eq!(f.j.data.receipts[0].phase, Phase::Trashed);
    assert_eq!(f.j.data.receipts[0].observed_delta, None);
}
#[test]
fn opposed_methods_are_rejected_by_the_cli() {
    disposable::check().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_botmop"))
        .args(["clean", "--trash", "--delete"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
}
#[test]
fn builds_accept_dashed_hashes_and_tracked_public_files() {
    let mut f = Fixture::new();
    for (name, content) in [
        ("public/404.html", "<p>Not found</p>"),
        ("public/_headers", "/*"),
        ("public/.nojekyll", ""),
        ("public/.config/site.txt", "site"),
    ] {
        f.put(name, content);
        f.put(&name.replace("public", "dist"), content);
    }
    git(&f.tree.path, &["add", "public"]);
    git(&f.tree.path, &["commit", "-m", "Public files"]);
    f.tree = f.tree.refresh().unwrap();
    f.put(
        "dist/index.html",
        "<script type=module src=/assets/index-BlUFRH9-.js></script>",
    );
    f.put(
        "dist/assets/index-BlUFRH9-.js",
        "import('./page-C-xkXlZU.js')",
    );
    f.put("dist/assets/page-C-xkXlZU.js", "export default 1");
    assert_eq!(f.reason("dist"), "ready");
    for (file, content) in [
        // An edited copy, and a copy whose original isn't tracked here.
        ("dist/404.html", "<p>Edited</p>"),
        ("dist/notes.txt", "handwritten"),
        // The end looks like a hash, but nothing in the build loads it.
        (
            "dist/assets/data-old-copy.js",
            "handwritten data-old-copy.js",
        ),
    ] {
        assert_eq!(
            f.reason_with("dist", file, content),
            "unexpected_build_entry",
            "{file}"
        );
    }
    assert_eq!(f.reason("dist"), "ready");
    f.put(
        "dist/assets/data-old-copy.js",
        "handwritten data-old-copy.js",
    );
    let row = f.inspect();
    let choice = row.outputs[0].review.as_ref().unwrap();
    assert!(choice.review.as_ref().unwrap().contains("data-old-copy.js"));
    assert!(row.outputs[0].target.is_none());
    f.put("dist/404.html", "<p>Edited</p>");
    assert!(f.inspect().outputs[0].review.is_none());
}
#[test]
fn vite_cache_may_hold_vitest_results_but_not_a_running_server() {
    let f = Fixture::new();
    let cache = "node_modules/.vite";
    let project = "node_modules/.vite/vitest/da39a3ee5e6b4b0d3255bfef95601890afd80709";
    f.put(
        &format!("{project}/results.json"),
        r#"{"version":1,"projects":{}}"#,
    );
    fs::create_dir(f.tree.path.join("node_modules/.vite/lock")).unwrap();
    assert_eq!(f.reason(cache), "ready");
    assert_eq!(
        f.reason_with(cache, "node_modules/.vite/lock/0123456789abcdef.json", "{}"),
        "cache_locked"
    );
    assert_eq!(
        f.reason_with(cache, &format!("{project}/notes.md"), "keep"),
        "unknown_cache_file"
    );
    assert_eq!(
        f.reason_with(cache, &format!("{project}/results.json"), "[]"),
        "cache_metadata"
    );
}
#[test]
fn real_vite_and_vitest_output_is_cleaned_without_touching_the_source() {
    let cache = "node_modules/.vite";
    let Some(mut f) = Fixture::real("app", &[cache]) else {
        return;
    };
    assert_eq!(f.reason("dist"), "ready");
    assert_eq!(f.reason(cache), "ready");
    assert_eq!(
        f.reason_with("dist", "dist/llms.txt", "# Edited"),
        "unexpected_build_entry"
    );
    assert_eq!(
        f.reason_with(cache, "node_modules/.vite/deps/notes.js", "keep"),
        "unknown_cache_file"
    );
    let targets: Vec<_> = f
        .inspect()
        .outputs
        .into_iter()
        .filter_map(|o| o.target)
        .collect();
    assert_eq!(targets.len(), 2);
    maintenance::clean(&mut f.j, &targets, Method::Permanent, 3, &Idle, f.now).unwrap();
    assert!(!f.tree.path.join("dist").exists());
    assert!(!f.tree.path.join(cache).exists());
    assert!(f.tree.path.join("public/llms.txt").is_file());
    f.tree.check().unwrap();
}
#[test]
fn real_npm_installs_are_restored_from_trash_and_then_cleaned() {
    for (project, program) in [("app", "vite"), ("docs", "esbuild")] {
        let Some(mut f) = Fixture::real(project, &["node_modules"]) else {
            return;
        };
        let root = f.tree.path.join("node_modules");
        let npm = |f: &Fixture| {
            let row = f.downloads();
            let found: Vec<_> = row
                .outputs
                .iter()
                .filter(|o| o.path.starts_with("node_modules"))
                .map(|o| (o.kind, o.reason.as_str()))
                .collect();
            assert_eq!(found, [(Kind::Npm, "ready")], "{project}");
            row.outputs
                .into_iter()
                .find_map(|o| o.target.filter(|t| t.kind == Kind::Npm))
                .unwrap()
        };
        npm(&f);
        if project == "docs" {
            use std::os::unix::fs::MetadataExt;
            let shared = root.join("esbuild/bin/esbuild").metadata().unwrap();
            assert_eq!(shared.nlink(), 2, "the install script did not run");
        }
        let link = format!(".bin/{program}");
        for target in ["/bin/sh", "../../package.json", "../nanoid/package.json"] {
            assert_eq!(f.reason_with_link(&link, target), "unsafe_entry");
        }

        // The links were replaced, so an earlier approval no longer counts.
        let target = npm(&f);
        let bin = Bin(f.tree.repo.clone());
        let log = maintenance::clean(&mut f.j, &[target], Method::Trash, 3, &bin, f.now).unwrap();
        assert!(!root.exists(), "{project}: {log:?}");
        maintenance::restore(&mut f.j, "R000001", f.now).unwrap();
        assert!(root.join(&link).metadata().unwrap().is_file());
        f.j.data.pins.clear();

        let target = npm(&f);
        let log =
            maintenance::clean(&mut f.j, &[target], Method::Permanent, 3, &Idle, f.now).unwrap();
        assert!(!root.exists(), "{project}: {log:?}");
        assert_eq!(f.j.data.receipts[1].phase, Phase::Removed);
        assert_eq!(f.tree.refresh().unwrap(), f.tree);
        f.tree.check().unwrap();
        assert!(f.tree.path.join("package-lock.json").is_file());
    }
}
/// A project's script links `node_modules/.cache` to a browser that all of its
/// checkouts share. Returns that shared folder.
fn linked_browser(f: &Fixture, install: &str) -> PathBuf {
    let shared = f.tree.repo.parent().unwrap().join("shared/ms-playwright");
    let browser = shared.join("chromium-1234");
    fs::create_dir_all(&browser).unwrap();
    fs::write(browser.join("INSTALLATION_COMPLETE"), "").unwrap();
    fs::write(browser.join("chrome"), "a browser").unwrap();
    let cache = f.tree.path.join(install).join(".cache");
    fs::create_dir_all(&cache).unwrap();
    symlink(&shared, cache.join("shared-playwright")).unwrap();
    shared
}
#[test]
fn a_finished_worktree_goes_with_its_link_to_a_shared_browser_folder() {
    let Some(mut f) = Fixture::real("app", &["node_modules"]) else {
        return;
    };
    let shared = linked_browser(&f, "node_modules");
    let before = everything(&shared);
    let link = f.tree.path.join("node_modules/.cache/shared-playwright");
    // The rule set it aside after its quiet period. Undo brings all of it back.
    let provider = f.retire();
    assert!(disk::vacant(&f.tree.path));
    maintenance::restore(&mut f.j, "R000001", f.now + DAY).unwrap();
    assert_eq!(fs::read_link(&link).unwrap(), shared);
    assert!(link.join("chromium-1234/chrome").is_file());
    f.j.data.pins.clear();
    assert_eq!(f.install_reason("node_modules"), "ready");

    let start = f.now + 2 * DAY;
    for i in 0..=26 {
        maintenance::run(&mut f.j, &Idle, &provider, start + i * HOUR).unwrap();
    }
    assert_eq!(f.j.data.receipts[1].phase, Phase::Removed);
    assert!(disk::vacant(&f.tree.path) && disk::vacant(&f.j.stage("R000002")));
    assert_eq!(everything(&shared), before);
    maintenance::restore(&mut f.j, "R000002", f.now + 5 * DAY).unwrap();
    assert!(f.tree.path.join("package-lock.json").is_file());

    // A person's own removal of a worktree leaves the shared folder too.
    let mut f = Fixture::real("app", &["node_modules"]).unwrap();
    let shared = linked_browser(&f, "node_modules");
    let base = ["update-ref", "refs/remotes/origin/main", "agent/fix"];
    git(&f.tree.repo, &base);
    let plan = f.review().unwrap();
    maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    assert!(disk::vacant(&f.tree.path));
    assert_eq!(everything(&shared).len(), before.len());
}
#[test]
fn cleaning_an_install_deletes_its_link_to_a_shared_browser_folder_only() {
    let clean = |f: &mut Fixture, install: &str, method| {
        let outputs = f.downloads().outputs.into_iter();
        let mut found = outputs.filter(|o| o.path == Path::new(install));
        let target = found.next().unwrap().target.unwrap();
        let bin = Bin(f.tree.repo.clone());
        maintenance::clean(&mut f.j, &[target], method, 3, &bin, f.now).unwrap()
    };
    let install = "packages/web/node_modules";
    for (fixture, install) in [
        (Fixture::real("app", &["node_modules"]), "node_modules"),
        (Fixture::pnpm(), install),
        (Fixture::shared(), install),
    ] {
        let Some(mut f) = fixture else {
            return;
        };
        let shared = linked_browser(&f, install);
        let before = everything(&shared);
        let root = f.tree.path.join(install);
        assert_eq!(f.install_reason(install), "ready");
        let log = clean(&mut f, install, Method::Trash);
        assert!(disk::vacant(&root), "{log:?}");
        maintenance::restore(&mut f.j, "R000001", f.now).unwrap();
        let link = root.join(".cache/shared-playwright");
        assert_eq!(fs::read_link(&link).unwrap(), shared);

        f.j.data.pins.clear();
        let log = clean(&mut f, install, Method::Permanent);
        assert!(disk::vacant(&root), "{log:?}");
        assert_eq!(everything(&shared), before);
    }
}
#[test]
fn a_link_that_leaves_an_install_from_any_other_place_still_keeps_it() {
    let web = "packages/web/node_modules";
    for (fixture, install, package) in [
        (
            Fixture::real("app", &["node_modules"]),
            "node_modules",
            "vite",
        ),
        (Fixture::pnpm(), "node_modules", ".pnpm"),
        (Fixture::pnpm(), web, ".bin"),
    ] {
        let Some(f) = fixture else {
            return;
        };
        let shared = linked_browser(&f, install);
        let root = f.tree.path.join(install);
        for place in [
            "shared-playwright".into(),
            ".bin/shared-playwright".into(),
            ".cache/deep/shared-playwright".into(),
            format!("{package}/.cache/shared-playwright"),
        ] {
            let link = root.join(&place);
            let above = link.parent().unwrap();
            let made = !above.exists();
            fs::create_dir_all(above).unwrap();
            for target in [&*shared, Path::new("../../../../../shared/ms-playwright")] {
                symlink(target, &link).unwrap();
                let reason = f.install_reason(install);
                assert_ne!(reason, "ready", "{install} {place}");
                fs::remove_file(&link).unwrap();
            }
            if made {
                fs::remove_dir(above).unwrap();
            }
        }
        assert_eq!(f.install_reason(install), "ready");
        // Names that mean credentials or local data stay, as anywhere else.
        symlink(&shared, root.join(".cache/secrets")).unwrap();
        assert_eq!(f.install_reason(install), "sensitive_file");
        fs::remove_file(root.join(".cache/secrets")).unwrap();
        // The whole folder can't be such a link.
        fs::remove_file(root.join(".cache/shared-playwright")).unwrap();
        fs::remove_dir(root.join(".cache")).unwrap();
        symlink(&shared, root.join(".cache")).unwrap();
        assert_ne!(f.install_reason(install), "ready");
    }
    // Only an install has such a place.
    let f = Fixture::new();
    f.site();
    assert_eq!(f.reason("dist"), "ready");
    fs::create_dir(f.tree.path.join("dist/.cache")).unwrap();
    symlink("/bin", f.tree.path.join("dist/.cache/shared")).unwrap();
    assert_eq!(f.reason("dist"), "unsafe_entry");
}
/// The installs in the sample pnpm workspace, with what their checks say.
fn pnpm_installs(f: &Fixture) -> Vec<(String, String)> {
    let row = f.downloads();
    let installs = row.outputs.iter().filter(|o| o.kind == Kind::Npm);
    let mut found: Vec<_> = installs
        .map(|o| (o.path.display().to_string(), o.reason.clone()))
        .collect();
    found.sort();
    found
}
/// Both installs of the sample pnpm workspace with the same verdict.
fn both(reason: &str) -> Vec<(String, String)> {
    ["node_modules", "packages/web/node_modules"]
        .map(|path| (path.to_string(), reason.to_string()))
        .to_vec()
}
/// Write a file in place, as an editor does, then put it back as it was.
fn edited(file: &Path, content: &str, check: impl FnOnce()) {
    let before = fs::read(file).unwrap();
    let time = file.metadata().unwrap().modified().unwrap();
    fs::write(file, content).unwrap();
    check();
    fs::write(file, before).unwrap();
    let file = fs::File::options().write(true).open(file).unwrap();
    file.set_modified(time).unwrap();
}
/// A finished agent worktree in a pnpm workspace goes with the workspace's
/// install and its project's, and its branch stays.
#[test]
fn a_rule_removes_a_finished_agent_worktree_with_its_pnpm_installs() {
    for home in [false, true] {
        let Some(f) = Fixture::pnpm() else {
            return;
        };
        finished_pnpm_worktree_goes(f, home);
    }
}
fn finished_pnpm_worktree_goes(f: Fixture, home: bool) {
    let (mut f, store) = finished_pnpm_worktree(f, home);
    let provider = Local {
        merged: f.now,
        failed: AtomicBool::new(false),
    };
    for hour in CHECKS {
        // Another checkout installs the same packages meanwhile.
        if let Some(store) = &store {
            linked_elsewhere(store, &format!("checkout-{hour}"));
        }
        maintenance::run(&mut f.j, &Idle, &provider, f.now + hour * HOUR).unwrap();
    }
    let r = &f.j.data.receipts[0];
    assert!(r.phase == Phase::Removed && r.unsure.is_empty());
    assert!(!f.tree.path.exists());
    assert!(store.is_none_or(|store| store.join("v11/index.db").is_file()));
    git(
        &f.tree.repo,
        &["rev-parse", "--verify", "refs/heads/agent/fix"],
    );
}
/// The sample pnpm workspace as an agent's finished worktree that a rule
/// covers, and the store when that is in the home folder.
fn finished_pnpm_worktree(mut f: Fixture, home: bool) -> (Fixture, Option<PathBuf>) {
    let from = f.tree.path.clone();
    move_to_agent(&mut f);
    f.store_moved(&from, &f.tree.path);
    let store = home.then(|| f.store_at_home());
    assert_eq!(pnpm_installs(&f), both("ready"));
    finish(&mut f);
    (f, store)
}
/// Move a sample project to an agent's worktree.
fn move_to_agent(f: &mut Fixture) {
    let path = f.tree.repo.join(".claude/worktrees/sample");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let (old, new) = (f.tree.path.to_str().unwrap(), path.to_str().unwrap());
    git(&f.tree.repo, &["worktree", "move", old, new]);
    f.tree = git::lookup(&f.tree.repo, &path).unwrap();
}
/// Have a rule cover the agent's worktree, and the agent be done with it.
fn finish(f: &mut Fixture) {
    f.enroll(merged_into_main(Some(3)));
    f.j.data.session(&f.tree, "one".into(), true, f.now);
    f.j.data.session(&f.tree, "one".into(), false, f.now);
}
/// A run also takes an install when pnpm's store couldn't confirm every file
/// in it. Someone's own file may be among them, so the run says so while they
/// can still undo it, and so does a restore after that.
#[test]
fn a_run_says_which_install_the_pnpm_store_could_not_confirm() {
    let Some(f) = Fixture::pnpm() else {
        return;
    };
    let (f, _) = finished_pnpm_worktree(f, false);
    fs::remove_dir_all(f.tree.path.join("node_modules/.pnpm-store")).unwrap();
    let own = f.put("node_modules/.pnpm/vue@3.5.22/node_modules/vue/mine", "");
    age(&own);
    the_run_says_it_could_not_confirm(f, &own, false);
}
/// Where Botmop can tell which package it was, `copied`, that one comes back.
fn the_run_says_it_could_not_confirm(mut f: Fixture, own: &Path, copied: bool) {
    let provider = Local {
        merged: f.now,
        failed: AtomicBool::new(false),
    };
    let unsure = [PathBuf::from("node_modules")];
    for (id, start) in [("R000001", 0), ("R000002", 200)] {
        let mut log = vec![];
        for hour in &CHECKS[..3] {
            let at = f.now + (start + hour) * HOUR;
            log = maintenance::run(&mut f.j, &Idle, &provider, at).unwrap();
        }
        let said = format!(
            "{id}  Staged {} · Botmop couldn't confirm every file in node_modules · undo with botmop restore {id}",
            f.tree.path.display()
        );
        assert!(log.contains(&said), "{log:?}");
        assert_eq!(f.j.data.receipts.last().unwrap().unsure, unsure);
        if start == 0 {
            // All of it is still there.
            let back = maintenance::restore(&mut f.j, id, f.now + 101 * HOUR).unwrap();
            assert!(back.unsure.is_empty() && own.exists());
            assert!(f.j.data.receipts[0].unsure.is_empty());
            f.j.data.pins.clear();
        }
    }
    maintenance::run(&mut f.j, &Idle, &provider, f.now + 302 * HOUR).unwrap();
    assert_eq!(f.j.data.receipts[1].phase, Phase::Removed);
    let back = maintenance::restore(&mut f.j, "R000002", f.now + 303 * HOUR).unwrap();
    assert!(back.branch.is_some());
    assert_eq!(own.exists(), copied);
    // The history goes on saying so as well.
    let lost = if copied { &[][..] } else { &unsure };
    assert_eq!(back.unsure, lost);
    assert_eq!(f.j.data.receipts[1].unsure, lost);
}
/// Install another package, as far as the packages that were there can tell. npm
/// writes its record again and leaves them alone.
fn installed_again(f: &Fixture) {
    let record = f.tree.path.join("node_modules/.package-lock.json");
    let text = fs::read(&record).unwrap();
    fs::write(&record, text).unwrap();
}
/// Edit a file as an editor does, which gives it a new date.
fn edit(f: &Fixture, file: &str) {
    let file = f.tree.path.join(file);
    let text = fs::read_to_string(&file).unwrap();
    fs::write(&file, format!("// mine\n{text}")).unwrap();
}
/// npm keeps no list of a package's files, and after another install its record
/// is newer than an edit. A file that came after the rest of its package still
/// shows.
#[test]
fn an_npm_package_that_someone_changed_keeps_its_worktree_after_another_install() {
    type Change = fn(&Fixture);
    let cases: [(&str, bool, Change); 5] = [
        ("as npm left it", false, |_| ()),
        ("a file that Finder left", false, |f| {
            f.put("node_modules/vue/.DS_Store", FINDER);
        }),
        ("an edit", true, |f| edit(f, "node_modules/vue/index.js")),
        ("a new file", true, |f| {
            f.put("node_modules/vue/mine.js", "mine");
        }),
        ("a file that kept its older date", true, |f| {
            age(&f.put("node_modules/vue/mine.js", "mine"));
        }),
    ];
    for (case, changed, change) in cases {
        let Some(mut f) = Fixture::real("app", &["node_modules"]) else {
            return;
        };
        move_to_agent(&mut f);
        change(&f);
        installed_again(&f);
        let expected = if changed { "changed_package" } else { "ready" };
        assert_eq!(f.install_reason("node_modules"), expected, "{case}");
        finish(&mut f);
        let provider = Local {
            merged: f.now,
            failed: AtomicBool::new(false),
        };
        for hour in CHECKS {
            let at = f.now + hour * HOUR;
            let log = maintenance::run(&mut f.j, &Idle, &provider, at).unwrap();
            let log = log.join("\n");
            let why = "Has a package file that was added or changed after the install";
            assert_eq!(log.ends_with(why), changed, "{case}: {log}");
            assert!(!log.contains("couldn't confirm"), "{case}: {log}");
        }
        assert_eq!(f.tree.path.exists(), changed, "{case}");
        assert_eq!(f.j.data.receipts.is_empty(), changed, "{case}");
        assert!(f.j.data.receipts.iter().all(|r| r.unsure.is_empty()));
    }
}
/// A package's own install script can write files long after npm wrote the rest,
/// so nothing tells an edit there from the script's work. A run takes the install,
/// says so and copies that package.
#[test]
fn a_run_says_which_npm_install_can_hold_an_edit_beside_a_script() {
    let Some(mut f) = Fixture::real("docs", &["node_modules"]) else {
        return;
    };
    let note = |f: &Fixture| {
        let row = f.downloads();
        let install = row.outputs.iter().find(|o| o.kind == Kind::Npm).unwrap();
        assert_eq!(install.reason, "ready");
        install.target.as_ref().unwrap().note
    };
    // The script itself ran in this one, as in every ordinary install.
    assert_eq!(note(&f), None);
    move_to_agent(&mut f);
    let own = f.put("node_modules/esbuild/lib/mine.js", "mine");
    installed_again(&f);
    let said =
        "A package file may have changed after the install. Reinstalling may need downloads.";
    assert_eq!(note(&f), Some(said));
    // Version 0.3.21 didn't tell whoever approved it there.
    let mut outputs = f.downloads().outputs.into_iter();
    let install = outputs.find(|o| o.kind == Kind::Npm).unwrap();
    let mut before = install.target.unwrap();
    before.note = None;
    let log = maintenance::clean(&mut f.j, &[before], Method::Permanent, 3, &Idle, f.now);
    let log = log.unwrap();
    let again = "Botmop can't confirm every file. Choose it again to clean it";
    assert!(
        log[0].starts_with("Held ") && log[0].ends_with(again),
        "{log:?}"
    );
    assert!(f.j.data.receipts.is_empty() && own.exists());
    finish(&mut f);
    the_run_says_it_could_not_confirm(f, &own, true);
}
/// The copy has the packages that can hold an edit. When that is most of the
/// install, nothing says which ones they are, so the install stays.
#[test]
fn an_npm_install_with_too_many_packages_in_question_stays() {
    let Some(f) = Fixture::real("docs", &["node_modules"]) else {
        return;
    };
    let folders = |dir: PathBuf| -> Vec<PathBuf> {
        let all = fs::read_dir(dir).unwrap().map(|e| e.unwrap().path());
        all.filter(|p| p.is_dir()).collect()
    };
    let top = folders(f.tree.path.join("node_modules")).into_iter();
    let packages = top.flat_map(|p| match p.file_name().unwrap().to_str().unwrap() {
        name if name.starts_with('@') => folders(p),
        _ => vec![p],
    });
    let packages: Vec<_> = packages
        .filter(|p| p.join("package.json").is_file())
        .collect();
    assert!(packages.len() > 40, "{}", packages.len());
    for (some, reason) in [(5, "ready"), (packages.len(), "unverified_packages")] {
        for p in &packages[..some] {
            let files = fs::read_dir(p).unwrap().map(|e| e.unwrap());
            let files = files.filter(|e| e.file_type().unwrap().is_file());
            let date = |p: &Path| p.metadata().unwrap().modified().unwrap();
            let last = files.map(|e| date(&e.path())).max().unwrap();
            fs::write(p.join("late.js"), "").unwrap();
            let file = fs::File::options().write(true).open(p.join("late.js"));
            // npm can stop for that long when it waits for a download.
            file.unwrap()
                .set_modified(last + Duration::from_secs(5))
                .unwrap();
        }
        installed_again(&f);
        assert_eq!(f.install_reason("node_modules"), reason);
    }
    // So does its worktree.
    let mut f = f;
    move_to_agent(&mut f);
    finish(&mut f);
    let provider = Local {
        merged: f.now,
        failed: AtomicBool::new(false),
    };
    for hour in CHECKS {
        let at = f.now + hour * HOUR;
        maintenance::run(&mut f.j, &Idle, &provider, at).unwrap();
    }
    assert!(f.tree.path.is_dir() && f.j.data.receipts.is_empty());
}
/// Remove the worktree as a person does, and bring it back.
fn there_and_back(f: &mut Fixture) -> maintenance::Back {
    let (back, warned) = there_and_back_warned(f);
    // The page says before what can only be said after a removal otherwise.
    assert_eq!(warned, !back.unsure.is_empty(), "{back:?}");
    back
}
/// The same, with whether the page warned that not everything may come back.
fn there_and_back_warned(f: &mut Fixture) -> (maintenance::Back, bool) {
    f.tree = f.tree.refresh().unwrap();
    let base = ["update-ref", "refs/remotes/origin/main", "agent/fix"];
    git(&f.tree.repo, &base);
    let warned = !f.page().left_out.is_empty();
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    assert!(disk::vacant(&f.tree.path));
    let unsure = f.j.data.receipts[0].unsure.clone();
    let back = maintenance::restore(&mut f.j, &id, f.now).unwrap();
    assert_eq!(back.unsure, unsure);
    (back, warned)
}
const ELECTRON: &str = "node_modules/electron";
const APP: &str = "node_modules/electron/dist/Electron.app/Contents";
const FFMPEG: &str = "Frameworks/Electron Framework.framework/Versions/A/Libraries/libffmpeg.dylib";
/// Electron downloads its program the first time it starts, after npm has
/// finished. The download is still in Electron's cache, so Botmop can tell that
/// nobody changed the program, and it goes with a finished worktree.
#[test]
fn a_finished_worktree_goes_with_the_program_that_electron_downloaded() {
    for again in [false, true] {
        let Some(mut f) = Fixture::real("electron", &["node_modules"]) else {
            return;
        };
        move_to_agent(&mut f);
        if again {
            installed_again(&f);
        }
        assert_eq!(f.install_reason("node_modules"), "ready");
        finish(&mut f);
        let provider = Local {
            merged: f.now,
            failed: AtomicBool::new(false),
        };
        for hour in CHECKS {
            let at = f.now + hour * HOUR;
            let log = maintenance::run(&mut f.j, &Idle, &provider, at).unwrap();
            let log = log.join("\n");
            assert!(!log.contains("couldn't confirm"), "{log}");
        }
        assert!(!f.tree.path.exists());
        assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
        assert!(f.j.data.receipts[0].unsure.is_empty());
    }
}
/// A download of Electron that only one test uses, in a folder of its own in the
/// cache. It goes when the test ends, however that ends.
struct Download(PathBuf);
impl Download {
    /// Copy the one that this worktree's Electron is from. The date of a file in
    /// there differs, which says nothing, so each has a checksum of its own.
    fn of(f: &Fixture) -> Self {
        use sha2::{Digest, Sha256};
        let read = |name: &str| -> BTreeMap<String, serde_json::Value> {
            let text = fs::read(f.tree.path.join(ELECTRON).join(name)).unwrap();
            serde_json::from_slice(&text).unwrap()
        };
        let version = read("package.json")["version"].as_str().unwrap().to_owned();
        let name = format!("electron-v{version}-darwin-arm64.zip");
        let cache = std::env::home_dir().unwrap().join(".cache/electron");
        let mut folders = fs::read_dir(&cache).unwrap().map(|e| e.unwrap().path());
        // Another test can delete its own at any moment.
        let zip = folders.find_map(|dir| {
            let theirs = dir.file_name()?.to_str()?.starts_with("test-");
            Some(dir.join(&name)).filter(|zip| !theirs && zip.is_file())
        });
        let mut bytes = fs::read(zip.unwrap()).unwrap();
        static NEXT: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(1);
        let next = NEXT.fetch_add(1, Relaxed);
        bytes[10] ^= next;
        let own = Self(cache.join(format!("test-{}-{next}", std::process::id())));
        fs::create_dir(&own.0).unwrap();
        fs::write(own.0.join(&name), &bytes).unwrap();
        let sum = Sha256::digest(&bytes);
        let sum: String = sum.iter().map(|b| format!("{b:02x}")).collect();
        let mut sums = read("checksums.json");
        *sums.get_mut(&name).unwrap() = sum.into();
        let sums = serde_json::to_string_pretty(&sums).unwrap();
        kept_time(&f.tree.path.join(ELECTRON).join("checksums.json"), &sums);
        own
    }
    fn goes(&self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}
impl Drop for Download {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}
/// The download can go from Electron's cache while the worktree is set aside, or
/// while Botmop deletes a build in it. Then nothing confirms the program any more,
/// so all of it stays.
#[test]
fn a_worktree_whose_electron_download_goes_before_it_does_stays() {
    for late in [false, true] {
        let Some(mut f) = Fixture::real("electron", &["node_modules"]) else {
            return;
        };
        move_to_agent(&mut f);
        let download = Download::of(&f);
        // This one goes before the install.
        let project = r#"{"scripts":{"build":"vite build"},"devDependencies":{"vite":"^7"}}"#;
        f.put("a/package.json", project);
        f.put("a/.gitignore", "dist/\n");
        git(&f.tree.path, &["add", "."]);
        git(&f.tree.path, &["commit", "-m", "Another project"]);
        f.tree = f.tree.refresh().unwrap();
        let index = "<script type=module src=/assets/app-1234abcd.js></script>";
        f.put("a/dist/index.html", index);
        f.put("a/dist/assets/app-1234abcd.js", "console.log(1)");
        assert_eq!(f.reason("a/dist"), "ready");
        assert_eq!(f.install_reason("node_modules"), "ready");
        finish(&mut f);
        let provider = Local {
            merged: f.now,
            failed: AtomicBool::new(false),
        };
        for hour in &CHECKS[..3] {
            let at = f.now + hour * HOUR;
            maintenance::run(&mut f.j, &Idle, &provider, at).unwrap();
        }
        assert_eq!(f.j.data.receipts[0].phase, Phase::Staged);
        if !late {
            download.goes();
        }
        // The third look is the one right before the build goes.
        let host = During {
            looks: Cell::new(0),
            at: if late { 3 } else { 0 },
            act: || download.goes(),
        };
        let at = f.now + CHECKS[3] * HOUR;
        let log = maintenance::run(&mut f.j, &host, &provider, at).unwrap();
        let line = log.iter().find(|line| line.starts_with("R000001"));
        let line = line.unwrap_or_else(|| panic!("{log:?}"));
        assert!(
            line.contains("Electron's download isn't in its cache"),
            "{line}"
        );
        // Once the removal has begun, Botmop puts the worktree back by itself.
        let phase = f.j.data.receipts[0].phase.clone();
        if late {
            assert_eq!(phase, Phase::Restored, "{line}");
        } else {
            assert_eq!(phase, Phase::Held, "{line}");
            assert!(line.contains("botmop restore R000001"), "{line}");
            maintenance::restore(&mut f.j, "R000001", at).unwrap();
        }
        assert_eq!(f.tree.path.join("a/dist").exists(), !late);
        assert!(f.tree.path.join(APP).join("Info.plist").is_file());
        assert!(f.tree.path.join("node_modules/is-odd").is_dir());
    }
}
/// The page had nothing to warn about, and then the download went. Nothing can tell
/// any more whether someone changed the program, so nothing may go before they
/// know that.
#[test]
fn a_removal_by_hand_stops_when_the_page_did_not_warn_of_what_it_finds() {
    /// The download goes when Botmop has looked at the programs that run so often.
    struct Goes<'a>(&'a Download, Cell<usize>);
    impl Host for Goes<'_> {
        fn snapshot(&self) -> Activity {
            if self.1.get() == 1 {
                self.0.goes();
            }
            self.1.set(self.1.get().saturating_sub(1));
            Activity::default()
        }
    }
    // The page goes by sizes, so it can't name a change that keeps the size.
    let same_size = |f: &Fixture| {
        let settings = f.tree.path.join(APP).join("Info.plist");
        let text = fs::read_to_string(&settings).unwrap();
        let other = text.replacen("Electron", "Changed!", 1);
        assert!(other != text && other.len() == text.len());
        kept_time(&settings, &other);
    };
    type Change<'a> = &'a dyn Fn(&Fixture);
    let changes: [(Change, bool, bool); 4] = [
        (&|_| (), false, false),
        (&other_library, true, false),
        (&same_size, false, false),
        // The page warned of another install, which says nothing about this one.
        (&same_size, false, true),
    ];
    // Before the removal looks at anything, and right before it makes the copy.
    let cases = changes.into_iter().flat_map(|c| [(c, 1), (c, 2)]);
    for ((change, shows, beside), looks) in cases {
        let Some(mut f) = Fixture::real("electron", &["node_modules"]) else {
            return;
        };
        let download = Download::of(&f);
        change(&f);
        let mut warned = vec![];
        if beside {
            let exclude = f.tree.repo.join(".git/info/exclude");
            fs::write(exclude, "node_modules/\nother/\n").unwrap();
            // This lockfile is from another install.
            f.put("other/yarn.lock", "is-odd@^3.0.1:\n  version \"3.0.1\"\n");
            age(&f.put("other/node_modules/mine/package.json", "{}"));
            warned.push(PathBuf::from("other/node_modules"));
        }
        let files = [FFMPEG, "Info.plist"].map(|name| f.tree.path.join(APP).join(name));
        let before = files.each_ref().map(|file| fs::read(file).unwrap());
        let base = ["update-ref", "refs/remotes/origin/main", "agent/fix"];
        git(&f.tree.repo, &base);
        let row = f.inspect();
        let named: &[PathBuf] = if shows { &["electron".into()] } else { &[] };
        assert_eq!(row.patches, named);
        assert_eq!(row.left_out, warned);
        let plan = f.review().unwrap();
        let host = Goes(&download, Cell::new(looks));
        let e = maintenance::remove_checkout(&mut f.j, plan, &host, f.now).unwrap_err();
        assert_eq!(host.1.get(), 0);
        let said = format!("{e:#}").to_lowercase();
        let why = if shows {
            "can't copy your changes to node_modules/electron"
        } else {
            "every file in node_modules"
        };
        for text in [why, "nothing was removed"] {
            assert!(said.contains(text), "{said}");
        }
        assert!(!said.contains("other/"), "{said}");
        let after = files.each_ref().map(|file| fs::read(file).unwrap());
        assert!(after == before);
        assert!(f.tree.path.join("node_modules/is-odd").is_dir());
        assert!(f.j.data.receipts.is_empty());
        assert!(copies::load(&f.j.dir, "R000001").unwrap().is_none());
        // The page warns the next time, and then the worktree can go.
        assert!(f.page().patches.is_empty());
        let back = there_and_back(&mut f);
        warned.insert(0, "node_modules".into());
        assert!(
            back.unsure == warned && back.packages.is_empty(),
            "{back:?}"
        );
    }
}
/// Give Electron another checksum for its download, which then isn't in the cache.
fn no_download(f: &Fixture) {
    let sums = f.tree.path.join(ELECTRON).join("checksums.json");
    let text = fs::read_to_string(&sums).unwrap();
    let mut all: BTreeMap<String, String> = serde_json::from_str(&text).unwrap();
    all.values_mut().for_each(|sum| *sum = "0".repeat(64));
    kept_time(&sums, &serde_json::to_string_pretty(&all).unwrap());
}
/// A person's removal has nothing to say about Electron's own program. One that
/// they changed comes back whole. Without the download, nothing can tell.
#[test]
fn a_removal_by_hand_brings_back_an_electron_that_someone_changed() {
    type Change = fn(&Fixture);
    let cases: [(&str, bool, bool, Change); 6] = [
        ("Electron's own", false, false, |_| ()),
        ("an edit", true, false, |f| {
            edit(f, &format!("{APP}/Info.plist"))
        }),
        ("another library", true, false, other_library),
        ("no download", false, true, no_download),
        // The one that is there isn't the one that the package asks for.
        ("another library and a damaged download", false, true, |f| {
            other_library(f);
            no_download(f);
        }),
        ("another computer's download", false, true, other_computer),
    ];
    for (case, changed, unsure, change) in cases {
        let Some(mut f) = Fixture::real("electron", &["node_modules"]) else {
            return;
        };
        change(&f);
        let named: &[PathBuf] = if changed { &["electron".into()] } else { &[] };
        assert_eq!(f.page().patches, named, "{case}");
        let read = |f: &Fixture, name: &str| fs::read(f.tree.path.join(APP).join(name)).ok();
        let before = [read(&f, "Info.plist"), read(&f, FFMPEG)];
        let back = there_and_back(&mut f);
        assert_eq!(!back.unsure.is_empty(), unsure, "{case}");
        let after = [read(&f, "Info.plist"), read(&f, FFMPEG)];
        assert_eq!(after, if changed { before } else { [None, None] }, "{case}");
        let framework = f.tree.path.join(APP).join("Frameworks/Mantle.framework");
        assert_eq!(framework.join("Versions/Current").is_symlink(), changed);
        assert!(!f.tree.path.join("node_modules/is-odd").exists());
    }
}
/// Have the program be for a Mac with another kind of processor. The download in
/// the cache then says nothing about it.
fn other_computer(f: &Fixture) {
    let program = f.tree.path.join(APP).join("MacOS/Electron");
    let date = program.metadata().unwrap().modified().unwrap();
    let mut bytes = fs::read(&program).unwrap();
    assert_eq!(bytes[..8], [0xcf, 0xfa, 0xed, 0xfe, 0x0c, 0, 0, 1]);
    bytes[4] = 0x07;
    fs::write(&program, bytes).unwrap();
    let program = fs::File::options().write(true).open(program).unwrap();
    program.set_modified(date).unwrap();
}
/// npm puts Electron inside the package that asks for another version than the
/// rest, and Bun's isolated installs keep every package in a folder of its own.
#[test]
fn electron_is_compared_with_its_download_wherever_it_is() {
    const INSIDE: &str = "node_modules/is-odd/node_modules/electron";
    const BUN: &str = "node_modules/.bun/electron@45.8.2/node_modules/electron";
    for (place, bun) in [(INSIDE, false), (BUN, true)] {
        for changed in [false, true] {
            let Some(mut f) = Fixture::real("electron", &["node_modules"]) else {
                return;
            };
            let at = |rel: &str| f.tree.path.join(rel);
            let electron = at(place);
            fs::create_dir_all(electron.parent().unwrap()).unwrap();
            fs::rename(at(ELECTRON), &electron).unwrap();
            let record = at("node_modules/.package-lock.json");
            if bun {
                symlink(
                    electron.strip_prefix(at("node_modules")).unwrap(),
                    at(ELECTRON),
                )
                .unwrap();
                let listed: serde_json::Value =
                    serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
                let names = listed["packages"].as_object().unwrap().keys();
                let names: Vec<_> = names
                    .filter_map(|p| p.rsplit("node_modules/").next())
                    .collect();
                fs::write(at("bun.lock"), names.join("\n")).unwrap();
                fs::remove_file(record).unwrap();
                fs::remove_file(at("package-lock.json")).unwrap();
            } else {
                let command = at("node_modules/is-odd/node_modules/.bin");
                fs::create_dir(&command).unwrap();
                for link in fs::read_dir(at("node_modules/.bin")).unwrap() {
                    let link = link.unwrap().path();
                    if fs::read_link(&link).unwrap().starts_with("../electron") {
                        fs::rename(&link, command.join(link.file_name().unwrap())).unwrap();
                    }
                }
                for lock in [record, at("package-lock.json")] {
                    let mut text = fs::read_to_string(&lock).unwrap();
                    // Electron can have packages of its own as well.
                    for end in ["\"", "/"] {
                        let was = format!("\"{ELECTRON}{end}");
                        text = text.replace(&was, &format!("\"{place}{end}"));
                    }
                    assert!(text.contains(place));
                    kept_time(&lock, &text);
                }
            }
            git(&f.tree.path, &["add", "."]);
            git(&f.tree.path, &["commit", "-m", "Move Electron"]);
            f.tree = f.tree.refresh().unwrap();
            let library = f
                .tree
                .path
                .join(place)
                .join("dist/Electron.app/Contents")
                .join(FFMPEG);
            if changed {
                kept_time(&library, "plays other formats");
            }
            let case = format!("{place}, changed: {changed}");
            if !bun {
                let reason = if changed { "changed_package" } else { "ready" };
                assert_eq!(f.install_reason("node_modules"), reason, "{case}");
            }
            let named: &[PathBuf] = if changed { &["electron".into()] } else { &[] };
            assert_eq!(f.page().patches, named, "{case}");
            let back = there_and_back(&mut f);
            assert!(back.unsure.is_empty(), "{case}");
            let packages: &[PathBuf] = if changed { &[place.into()] } else { &[] };
            assert_eq!(back.packages, packages, "{case}");
            assert_eq!(library.exists(), changed, "{case}");
            assert_eq!(f.tree.path.join("node_modules").exists(), changed, "{case}");
        }
    }
}
/// Electron offers this library with other formats as a download of its own, and
/// its files have the same date as those of the program.
fn other_library(f: &Fixture) {
    let library = f.tree.path.join(APP).join(FFMPEG);
    kept_time(&library, "plays other formats");
}
/// Only what the package itself puts there goes. Anything that someone changed
/// or added keeps the worktree, also after another install.
#[test]
fn a_change_in_electron_or_beside_it_keeps_the_worktree() {
    type Change = fn(&Fixture);
    let cases: [(&str, &str, Change); 17] = [
        ("the program's settings", "changed_package", |f| {
            edit(f, &format!("{APP}/Info.plist"));
        }),
        ("a new file in it", "changed_package", |f| {
            f.put(&format!("{APP}/Resources/mine.js"), "mine");
        }),
        ("an old file in it", "changed_package", |f| {
            age(&f.put(&format!("{APP}/Resources/mine.js"), "mine"));
        }),
        ("a new file beside it", "changed_package", |f| {
            f.put(&format!("{ELECTRON}/dist/mine.js"), "mine");
        }),
        ("another library", "changed_package", other_library),
        (
            "an edit that got its old date back",
            "changed_package",
            |f| {
                let plist = f.tree.path.join(APP).join("Info.plist");
                let text = fs::read_to_string(&plist).unwrap();
                kept_time(&plist, &text.replacen("Electron", "electroN", 1));
            },
        ),
        ("no download", "electron_download", no_download),
        (
            "another computer's download",
            "electron_download",
            other_computer,
        ),
        ("another version's program", "changed_package", |f| {
            let version = f.tree.path.join(ELECTRON).join("dist/version");
            let date = version.metadata().unwrap().modified().unwrap();
            fs::write(&version, "45.8.1").unwrap();
            let version = fs::File::options().write(true).open(version).unwrap();
            version.set_modified(date).unwrap();
        }),
        ("a way to another program", "changed_package", |f| {
            f.put(&format!("{ELECTRON}/path.txt"), "mine/electron");
        }),
        ("no program", "changed_package", |f| {
            fs::remove_file(f.tree.path.join(APP).join("MacOS/Electron")).unwrap();
        }),
        ("a new link in it", "changed_package", |f| {
            symlink("Info.plist", f.tree.path.join(APP).join("mine")).unwrap();
        }),
        ("a link that leads elsewhere", "changed_package", |f| {
            let mantle = f.tree.path.join(APP).join("Frameworks/Mantle.framework");
            fs::remove_file(mantle.join("Mantle")).unwrap();
            symlink("Versions/A/Mantle", mantle.join("Mantle")).unwrap();
        }),
        ("a file named like a key", "sensitive_file", |f| {
            f.put(&format!("{ELECTRON}/dist/mine.pem"), "mine");
        }),
        ("the package's own code", "changed_package", |f| {
            edit(f, &format!("{ELECTRON}/index.js"));
        }),
        ("a new file in the package", "changed_package", |f| {
            f.put(&format!("{ELECTRON}/mine.js"), "mine");
        }),
        ("another package", "changed_package", |f| {
            edit(f, "node_modules/is-odd/index.js");
        }),
    ];
    let mut wrong = vec![];
    for (case, expected, change) in cases {
        let Some(mut f) = Fixture::real("electron", &["node_modules"]) else {
            return;
        };
        move_to_agent(&mut f);
        change(&f);
        // Right after the change, its date alone can give another reason.
        let first = f.install_reason("node_modules");
        installed_again(&f);
        let then = f.install_reason("node_modules");
        if first == "ready" || then != expected {
            wrong.push(format!("{case}: {first}, then {then}, not {expected}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
/// A person's removal takes the install whatever is in it. What may be their own
/// comes back with the worktree, and the page names it when that is certain.
#[test]
fn a_removal_by_hand_brings_back_what_someone_changed_in_an_npm_install() {
    type Change = fn(&Fixture);
    const EDIT: &str = "vue/index.js";
    let cases: [(&str, &[&str], &str, Change); 11] = [
        ("as npm left it", &[], "", |_| ()),
        ("a tool's cache and Finder's file", &[], "", |f| {
            f.put("node_modules/.cache/tool/data", "cached");
            f.put("node_modules/@vue/.DS_Store", FINDER);
        }),
        ("the project asks for other packages by now", &[], "", |f| {
            let lock = f.tree.path.join("package-lock.json");
            let text = fs::read_to_string(&lock).unwrap();
            fs::write(&lock, text.replace("3.5.22", "3.5.23")).unwrap();
            git(&f.tree.path, &["commit", "-am", "Update vue"]);
        }),
        ("an edit", &["vue"], EDIT, |f| {
            edit(f, "node_modules/vue/index.js");
        }),
        ("an edit before another install", &["vue"], EDIT, |f| {
            edit(f, "node_modules/vue/index.js");
            installed_again(f);
        }),
        ("one that may be from a slow install", &[], EDIT, |f| {
            let file = f.tree.path.join("node_modules/vue/index.js");
            let date = file.metadata().unwrap().modified().unwrap();
            edit(f, "node_modules/vue/index.js");
            let file = fs::File::options().write(true).open(file).unwrap();
            file.set_modified(date + Duration::from_secs(5)).unwrap();
            installed_again(f);
        }),
        ("a link", &["vue"], "vue/mine.js", |f| {
            symlink("index.js", f.tree.path.join("node_modules/vue/mine.js")).unwrap();
        }),
        ("a folder", &["stub"], "stub/index.js", |f| {
            age(&f.put("node_modules/stub/index.js", "mine"));
        }),
        ("a package", &["@me/stub"], "@me/stub/package.json", |f| {
            age(&f.put("node_modules/@me/stub/package.json", "{}"));
        }),
        ("a file", &["notes.txt"], "notes.txt", |f| {
            age(&f.put("node_modules/notes.txt", "mine"));
        }),
        ("no record", &[], "", |f| {
            fs::write(f.tree.path.join("node_modules/.package-lock.json"), "").unwrap();
        }),
    ];
    for (case, named, own, change) in cases {
        let Some(mut f) = Fixture::real("app", &["node_modules"]) else {
            return;
        };
        change(&f);
        let named: Vec<_> = named.iter().map(PathBuf::from).collect();
        assert_eq!(f.page().patches, named, "{case}");
        let modules = f.tree.path.join("node_modules");
        let read = || {
            (
                fs::read(modules.join(own)).ok(),
                fs::read_link(modules.join(own)).ok(),
            )
        };
        let before = read();
        let back = there_and_back(&mut f);
        assert_eq!(read(), before, "{case}");
        // The next install brings everything else.
        assert_eq!(modules.exists(), !own.is_empty(), "{case}");
        assert!(!modules.join("vite").exists(), "{case}");
        // Botmop can't tell what is in an install it can't read.
        let install = [PathBuf::from("node_modules")];
        let unsure = if case == "no record" {
            &install[..]
        } else {
            &[]
        };
        assert_eq!(back.unsure, unsure, "{case}");
    }
}
/// npm keeps one record for a whole workspace, and another package manager can
/// keep one that Botmop doesn't know.
#[test]
fn a_removal_by_hand_looks_at_each_install_of_a_workspace() {
    let record = r#"{"packages":{"node_modules/web":{"link":true},"packages/web":{},"node_modules/vue":{},"packages/web/node_modules/vue":{}}}"#;
    let npm = ("node_modules/.package-lock.json", record);
    let pnpm = ("node_modules/.modules.yaml", "{}");
    let yarn = ("yarn.lock", "vue@3.5.22:\n  version \"3.5.22\"\n");
    let other = ("other.lock", "");
    let web = "packages/web/node_modules";
    // What is written there late, the name on the page and whether Botmop can
    // only say that there was something.
    for (case, (lock, text), late, named, unsure) in [
        ("npm", npm, "", "", false),
        ("npm", npm, "vue/index.js", "vue", false),
        ("npm", npm, "stub/index.js", "stub", false),
        ("Yarn", yarn, "", "", false),
        ("Yarn", yarn, "vue/index.js", "vue", false),
        ("Yarn", yarn, "stub/package.json", "stub", false),
        // This record is too short to read, so the packages stay unconfirmed.
        ("pnpm", pnpm, "stub/index.js", "stub", true),
        ("another", other, "", "", true),
    ] {
        let mut f = Fixture::new();
        f.put(".gitignore", "node_modules/\n.next/\n*.lock\n");
        f.put("packages/web/package.json", "{}");
        // A project's samples are in Git, and come back from there.
        f.put("tests/package.json", "{}");
        f.put("tests/node_modules/sample/index.js", "sample");
        git(&f.tree.path, &["add", "."]);
        let sample = "tests/node_modules/sample/index.js";
        git(&f.tree.path, &["add", "--force", sample]);
        git(&f.tree.path, &["commit", "-m", "Workspace"]);
        f.tree = f.tree.refresh().unwrap();
        for file in ["package.json", "index.js"] {
            // Links are all that pnpm puts there.
            if case != "pnpm" {
                age(&f.put(&format!("node_modules/vue/{file}"), "{}"));
                age(&f.put(&format!("{web}/vue/{file}"), "{}"));
            }
            // Next.js puts the packages it needs beside its own build.
            f.put(&format!(".next/standalone/node_modules/vue/{file}"), "{}");
        }
        f.put(".next/standalone/package.json", "{}");
        f.put(&format!("{web}/.cache/tool/data"), "cached");
        f.put(lock, text);
        if !late.is_empty() {
            f.put(&format!("{web}/{late}"), "{ }");
        }
        let named: Vec<_> = named.split_terminator(' ').map(PathBuf::from).collect();
        assert_eq!(f.page().patches, named, "{case} {late}");
        let back = there_and_back(&mut f);
        assert!(f.tree.path.join(sample).exists());
        assert_eq!(f.tree.path.join(web).exists(), !late.is_empty(), "{case}");
        if !late.is_empty() {
            assert!(f.tree.path.join(web).join(late).exists(), "{case} {late}");
        }
        assert!(!f.tree.path.join("node_modules/vue").exists());
        assert_eq!(!back.unsure.is_empty(), unsure, "{case}: {back:?}");
    }
}
/// Until someone saves a `pnpm patch`, their edits are only in `node_modules`.
/// They come back with a worktree that a person removed. Nothing else in there
/// does, because the next install brings it.
#[test]
fn a_pnpm_patch_comes_back_with_a_removed_worktree() {
    let Some(mut f) = Fixture::pnpm() else {
        return;
    };
    let web = "packages/web/node_modules/.pnpm_patches/is-odd@3.0.1/index.js";
    let edited = [
        ("node_modules/.pnpm_patches/state.json", "{}"),
        ("node_modules/.pnpm_patches/vue@3.5.22/index.js", "my fix"),
        (
            "node_modules/.pnpm_patches/@vue/shared@3.5.22/index.js",
            "mine too",
        ),
        // A package can bring others along, and people patch those as well.
        (
            "node_modules/.pnpm_patches/vue@3.5.22/node_modules/dep/index.js",
            "and this",
        ),
        // Nor does a tag make anything in a patch a cache.
        (
            "node_modules/.pnpm_patches/vue@3.5.22/dist/CACHEDIR.TAG",
            "Signature: 8a477f597d28d172789f06886806bc55",
        ),
        (web, "in one project"),
        // A folder that says it's a cache can hold a whole project.
        (
            "cache/app/node_modules/.pnpm_patches/vue@3.5.22/index.js",
            "beside a cache",
        ),
    ];
    for (path, text) in edited {
        age(&f.put(path, text));
    }
    let exclude = f.tree.repo.join(".git/info/exclude");
    fs::write(exclude, "cache/\n").unwrap();
    let tag = "Signature: 8a477f597d28d172789f06886806bc55";
    f.put("cache/CACHEDIR.TAG", tag);
    f.put("cache/app/index.js", "made again");
    f.put("cache/app/node_modules/vue/index.js", "installed again");
    // Only pnpm's own folder of patches counts.
    f.put("node_modules/.pnpm_patches-old/vue@3.5.22/index.js", "");
    f.put(
        "node_modules/.pnpm/mine/node_modules/.pnpm_patches/a@1/b",
        "",
    );
    let base = ["update-ref", "refs/remotes/origin/main", "agent/fix"];
    git(&f.tree.repo, &base);
    // Cleaning the install alone would lose them, so it stays.
    assert_eq!(f.install_reason("node_modules"), "unknown_package");

    // The page that asks names each package.
    let mut patches = f.page().patches;
    patches.sort();
    let named = [
        "@vue/shared@3.5.22",
        "is-odd@3.0.1",
        "vue@3.5.22",
        "vue@3.5.22",
    ];
    assert_eq!(patches, named.map(PathBuf::from));
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    assert!(disk::vacant(&f.tree.path));
    let saved = copies::load(&f.j.dir, &id).unwrap().unwrap();
    assert_eq!(saved.files(), edited.len());

    let back = maintenance::restore(&mut f.j, &id, f.now).unwrap();
    assert_eq!(back.files, edited.len());
    assert!(back.packages.is_empty());
    for (path, text) in edited {
        let now = fs::read_to_string(f.tree.path.join(path)).unwrap();
        assert_eq!(now, text, "{path}");
    }
    let names = |dir: &str| {
        let all = fs::read_dir(f.tree.path.join(dir)).unwrap();
        all.map(|e| e.unwrap().file_name()).collect::<Vec<_>>()
    };
    assert_eq!(names("node_modules"), [".pnpm_patches"]);
    assert_eq!(names("packages/web/node_modules"), [".pnpm_patches"]);
    assert_eq!(names("cache"), ["app"]);
    assert_eq!(names("cache/app"), ["node_modules"]);
    assert_eq!(names("cache/app/node_modules"), [".pnpm_patches"]);
}
/// `yarn unplug` unpacks a package so that people can edit it. Yarn puts it below
/// a folder named `node_modules`, which isn't an install.
#[test]
fn a_package_that_yarn_unplugged_comes_back_with_a_removed_worktree() {
    const ODD: &str = ".yarn/unplugged/is-odd-npm-3.0.1-93c3c3f41b";
    let mut f = Fixture::new();
    let exclude = f.tree.repo.join(".git/info/exclude");
    fs::write(exclude, ".yarn/\nnode_modules/\n").unwrap();
    let kept = [
        (format!("{ODD}/.ready"), ""),
        (format!("{ODD}/node_modules/is-odd/index.js"), "my fix"),
        // A package can bring others along, with a build of their own.
        (
            format!("{ODD}/node_modules/is-odd/node_modules/dep/dist/a.js"),
            "and this",
        ),
        (".yarn/install-state.gz".into(), "state"),
    ];
    for (path, text) in &kept {
        f.put(path, text);
    }
    // An ordinary install still isn't copied, also in another project here.
    for install in ["node_modules", "docs/node_modules", ".yarn/node_modules"] {
        f.put(&format!("{install}/is-odd/index.js"), "installed again");
    }
    let base = ["update-ref", "refs/remotes/origin/main", "agent/fix"];
    git(&f.tree.repo, &base);
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    assert!(disk::vacant(&f.tree.path));
    let back = maintenance::restore(&mut f.j, &id, f.now).unwrap();
    assert_eq!(back.files, kept.len());
    assert!(back.packages.is_empty());
    for (path, text) in &kept {
        let now = fs::read_to_string(f.tree.path.join(path)).unwrap();
        assert_eq!(now, *text, "{path}");
    }
    for install in ["node_modules", "docs/node_modules", ".yarn/node_modules"] {
        assert!(!f.tree.path.join(install).exists(), "{install}");
    }
}
/// `bun patch` has people edit a package in its own place, and leaves no mark.
/// Yarn has them do that too, before they save it with a tool. The edit is newer
/// than the rest of the package.
#[test]
fn a_package_that_someone_changed_in_a_bun_or_yarn_install_comes_back() {
    for (project, folder) in [
        ("bun", "node_modules/is-odd"),
        (
            "bun-isolated",
            "node_modules/.bun/is-odd@3.0.1/node_modules/is-odd",
        ),
        ("yarn", "node_modules/is-odd"),
    ] {
        let Some(mut f) = Fixture::real(project, &["node_modules"]) else {
            return;
        };
        // Nobody changed anything yet, so nothing would be lost.
        assert!(f.page().patches.is_empty());
        let file = format!("{folder}/index.js");
        edit(&f, &file);
        assert_eq!(f.page().patches, [PathBuf::from("is-odd")]);
        let edited = fs::read_to_string(f.tree.path.join(&file)).unwrap();

        let base = ["update-ref", "refs/remotes/origin/main", "agent/fix"];
        git(&f.tree.repo, &base);
        let plan = f.review().unwrap();
        let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
        assert!(disk::vacant(&f.tree.path));
        let back = maintenance::restore(&mut f.j, &id, f.now).unwrap();
        // The next install brings the rest, and Yarn's undoes the edit.
        assert_eq!(back.packages, [PathBuf::from(folder)]);
        let said = format!("Save any changes in {folder} first, because an install can undo them");
        assert_eq!(maintenance::undone(&back.packages), Some(said));
        let files = ["LICENSE", "README.md", "index.js", "package.json"];
        assert_eq!(back.files, files.len(), "{project}");
        for name in files {
            assert!(f.tree.path.join(folder).join(name).is_file(), "{name}");
        }
        let now = fs::read_to_string(f.tree.path.join(&file)).unwrap();
        assert!(now == edited && now.starts_with("// mine"));
    }
}
/// A script can edit a package right after `bun patch`. All of it is from the
/// same moment then, but it isn't like Bun's own copy any more.
#[test]
fn an_edit_right_after_bun_patch_comes_back_too() {
    let index = "node_modules/is-odd/index.js";
    let about = "node_modules/is-odd/package.json";
    type Change = fn(&Fixture);
    let cases: [(&str, bool, Change); 4] = [
        ("nothing", false, |_| ()),
        ("an edit", true, |f| edit(f, "node_modules/is-odd/index.js")),
        ("a new file", true, |f| {
            f.put("node_modules/is-odd/mine.js", "mine");
        }),
        ("one file less", true, |f| {
            fs::remove_file(f.tree.path.join("node_modules/is-odd/README.md")).unwrap();
        }),
    ];
    for (case, own, change) in cases {
        let Some(mut f) = Fixture::real("bun", &["node_modules"]) else {
            return;
        };
        change(&f);
        let folder = f.tree.path.join("node_modules/is-odd");
        let date = f.tree.path.join(about).metadata().unwrap().modified();
        for file in fs::read_dir(&folder).unwrap() {
            let file = fs::File::options().write(true).open(file.unwrap().path());
            file.unwrap().set_modified(*date.as_ref().unwrap()).unwrap();
        }
        let named: &[PathBuf] = if own { &["is-odd".into()] } else { &[] };
        assert_eq!(f.page().patches, named, "{case}");
        let before = fs::read(f.tree.path.join(index)).unwrap();
        there_and_back(&mut f);
        let after = fs::read(f.tree.path.join(index)).ok();
        assert_eq!(after, own.then_some(before), "{case}");
    }
}
/// Packages in Bun's cache that only one test uses. They go when it ends, however
/// that ends.
struct Packages(PathBuf, String);
impl Packages {
    fn new(test: &str) -> Self {
        let cache = std::env::home_dir().unwrap().join(".bun/install/cache");
        Self(cache, format!("{test}-{}-", std::process::id()))
    }
    fn place(&self, k: usize) -> String {
        format!("node_modules/{}{k}", self.1)
    }
    fn copy(&self, k: usize) -> PathBuf {
        self.0.join(format!("{}{k}@1.0.0@@@1", self.1))
    }
    /// Fill the cache and an install with so many packages. The first ones came
    /// last, and some aren't like Bun's copy any more.
    fn install(&self, f: &mut Fixture, all: usize, changed: impl Fn(usize) -> bool) {
        let mut listed = serde_json::Map::new();
        for k in 0..all {
            let name = format!("{}{k}", self.1);
            listed.insert(name.clone(), serde_json::json!([format!("{name}@1.0.0")]));
            let old = std::time::UNIX_EPOCH;
            let new = old + Duration::from_secs(2_000_000 - k as u64);
            let text = if changed(k) { "edited" } else { "theirs" };
            for (folder, date, text) in [
                (self.copy(k), old, "theirs"),
                (f.tree.path.join(self.place(k)), new, text),
            ] {
                fs::create_dir_all(&folder).unwrap();
                let about = r#"{"version":"1.0.0"}"#;
                for (file, text) in [("package.json", about), ("index.js", text)] {
                    fs::write(folder.join(file), text).unwrap();
                    let file = fs::File::options().write(true).open(folder.join(file));
                    file.unwrap().set_modified(date).unwrap();
                }
            }
        }
        let lock = serde_json::json!({ "packages": listed }).to_string();
        fs::write(f.tree.path.join("bun.lock"), lock).unwrap();
        git(&f.tree.path, &["commit", "-am", "Other packages"]);
        f.tree = f.tree.refresh().unwrap();
    }
}
impl Drop for Packages {
    fn drop(&mut self) {
        (0..50).for_each(|k| drop(fs::remove_dir_all(self.copy(k))));
    }
}
/// Bun writes every package again on another disk, and the page compares only
/// some of them. The copy has none of them when most of the install turns out to
/// differ, so the page names none until it knows, and says that edits can go.
#[test]
fn the_page_promises_no_bun_package_that_the_copy_can_leave_out() {
    // How many the page can look at first, how many of those and of the rest
    // someone or something changed, and what comes of it.
    for (all, first, rest, named, left_out, copied) in [
        (50, 5, 25, 0, true, 0),
        (50, 5, 0, 0, true, 5),
        (50, 0, 0, 0, true, 0),
        // It has looked at enough of these to know.
        (25, 5, 0, 5, false, 5),
        (20, 20, 0, 20, false, 20),
    ] {
        let case = format!("{first} and {rest} of {all}");
        let Some(mut f) = Fixture::real("bun", &[]) else {
            return;
        };
        let packages = Packages::new("most");
        // The page begins with the newest ones.
        let changed = |k| if k < 20 { k < first } else { k < 20 + rest };
        packages.install(&mut f, all, changed);
        let row = f.inspect();
        assert_eq!(row.patches.len(), named, "{case}");
        assert_eq!(!row.left_out.is_empty(), left_out, "{case}");
        let (back, _) = there_and_back_warned(&mut f);
        assert_eq!(back.packages.len(), copied, "{case}");
        // Botmop also says so afterwards when it left some out.
        assert_eq!(!back.unsure.is_empty(), first + rest > copied, "{case}");
    }
}
/// The page named a package that isn't like Bun's copy, and then the copy went.
/// The dates of its files don't show the change, so the removal doesn't find it.
/// Whoever agreed counts on it coming back, so nothing may go.
#[test]
fn a_removal_by_hand_stops_when_it_cannot_copy_what_the_page_named() {
    let Some(mut f) = Fixture::real("bun", &[]) else {
        return;
    };
    let packages = Packages::new("named");
    packages.install(&mut f, 3, |k| k == 1);
    let base = ["update-ref", "refs/remotes/origin/main", "agent/fix"];
    git(&f.tree.repo, &base);
    let row = f.inspect();
    let place = packages.place(1);
    assert_eq!(row.promised, [PathBuf::from(&place)]);
    assert!(row.left_out.is_empty());
    let plan = f.review().unwrap();
    fs::remove_dir_all(packages.copy(1)).unwrap();
    let e = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap_err();
    let said = format!("{e:#}");
    for text in ["Nothing was removed", &place, "somewhere else"] {
        assert!(said.contains(text), "{said}");
    }
    let kept = f.tree.path.join(&place).join("index.js");
    assert_eq!(fs::read_to_string(kept).unwrap(), "edited");
    assert!(f.j.data.receipts.is_empty());
    assert!(copies::load(&f.j.dir, "R000001").unwrap().is_none());
}
/// A folder with the name of a build can hold a project with an install of its own.
#[test]
fn a_removal_by_hand_looks_at_an_install_inside_a_build_folder() {
    let mut f = Fixture::new();
    f.put("dist/package.json", "{}");
    f.put("dist/yarn.lock", "vue@3.5.22:\n  version \"3.5.22\"\n");
    for file in ["package.json", "index.js"] {
        age(&f.put(&format!("dist/node_modules/vue/{file}"), "{}"));
    }
    f.put("dist/node_modules/vue/index.js", "mine");
    assert_eq!(f.page().patches, [PathBuf::from("vue")]);
    let back = there_and_back(&mut f);
    assert_eq!(back.packages, [PathBuf::from("dist/node_modules/vue")]);
    // Nothing says what is in this one, and the page knows that too.
    let mut f = Fixture::new();
    f.put("dist/node_modules/vue/index.js", "mine");
    assert!(f.page().patches.is_empty());
    let back = there_and_back(&mut f);
    assert_eq!(back.unsure, [PathBuf::from("dist/node_modules")]);
}
/// A package's own script can write files late as well. Botmop copies those too,
/// because it can't tell, but doesn't call them someone's changes.
#[test]
fn a_late_file_in_a_bun_package_with_a_script_is_copied_without_a_word() {
    let mut f = Fixture::new();
    let exclude = f.tree.repo.join(".git/info/exclude");
    fs::write(exclude, "bun.lock\nnode_modules/\n").unwrap();
    f.put("bun.lock", "{}");
    let script = r#"{"scripts":{"postinstall":"node build.js"}}"#;
    let packages = [
        ("node_modules/plain", "{}"),
        ("node_modules/built", script),
        ("node_modules/@me/fixed", "{}"),
        // It downloads its program the first time someone starts it.
        ("node_modules/electron", "{}"),
        // Not a package of its own, only a folder in one.
        ("node_modules/plain/lib", "{}"),
    ];
    for (folder, text) in packages {
        age(&f.put(&format!("{folder}/package.json"), text));
    }
    for late in ["built/out.node", "@me/fixed/index.js", "electron/dist/app"] {
        f.put(&format!("node_modules/{late}"), "late");
    }
    assert_eq!(f.page().patches, [PathBuf::from("@me/fixed")]);
    let base = ["update-ref", "refs/remotes/origin/main", "agent/fix"];
    git(&f.tree.repo, &base);
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    maintenance::restore(&mut f.j, &id, f.now).unwrap();
    let back = |path: &str| f.tree.path.join("node_modules").join(path).exists();
    assert!(back("built/out.node") && back("@me/fixed/index.js"));
    assert!(back("built/package.json") && back("@me/fixed/package.json"));
    assert!(!back("plain") && !back("electron"));
}
/// A package that the lockfile doesn't ask for isn't from the package manager,
/// whatever its date.
#[test]
fn a_package_that_the_lockfile_does_not_have_comes_back() {
    let bun = r#"{"packages":{"is-odd":["is-odd@3.0.1",{}],"@vue/shared":["@vue/shared@3.5.22",{}],"alias":["other@1.0.0",{}]}}"#;
    let yarn = "\"@vue/shared@^3.5.0\":\n  version \"3.5.22\"\nis-odd@^3.0.1:\n  version \"3.0.1\"\n\"alias@npm:other\":\n";
    for (lock, text) in [("bun.lock", bun), ("yarn.lock", yarn)] {
        let mut f = Fixture::new();
        let exclude = f.tree.repo.join(".git/info/exclude");
        fs::write(exclude, "*.lock\nnode_modules/\n").unwrap();
        f.put(lock, text);
        for name in [
            "is-odd",
            "@vue/shared",
            "alias",
            "odd",
            "is-odd/node_modules/dep",
        ] {
            age(&f.put(&format!("node_modules/{name}/package.json"), "{}"));
        }
        assert_eq!(f.page().patches, [PathBuf::from("odd")], "{lock}");
        there_and_back(&mut f);
        let back = |name: &str| f.tree.path.join("node_modules").join(name).exists();
        assert!(back("odd/package.json") && !back("is-odd") && !back("alias"));
    }
}
/// Only Bun can read the lockfile it wrote before version 1.2. Its cache still
/// says which packages are from Bun, so any other one is copied.
#[test]
fn a_package_that_bun_has_no_copy_of_comes_back_with_its_older_lockfile() {
    // How many packages there are, and how many of them Bun has no copy of.
    for (all, others) in [(5, 0), (5, 2), (30, 2), (30, 25)] {
        let case = format!("{others} of {all}");
        let Some(mut f) = Fixture::real("bun", &[]) else {
            return;
        };
        let packages = Packages::new("older");
        // Bun still has a copy of the one that someone edited. The page begins with
        // the newest of those.
        let edited = others;
        packages.install(&mut f, all, |k| k == edited);
        git(&f.tree.path, &["mv", "bun.lock", "bun.lockb"]);
        fs::write(f.tree.path.join("bun.lockb"), b"#!/usr/bin/env bun\n\0\xff").unwrap();
        git(&f.tree.path, &["commit", "-am", "An earlier Bun"]);
        for k in 0..others {
            fs::remove_dir_all(packages.copy(k)).unwrap();
        }
        // Nobody can tell whose these are, so the page names only the edit.
        f.tree = f.tree.refresh().unwrap();
        let base = ["update-ref", "refs/remotes/origin/main", "agent/fix"];
        git(&f.tree.repo, &base);
        let row = f.inspect();
        let named = packages.place(edited);
        assert_eq!(row.patches, [Path::new(&named[13..])], "{case}");
        let back = there_and_back(&mut f);
        // With so many of them, it's the cache that is gone.
        let copied = if others == 25 { 0 } else { others };
        assert_eq!(!back.unsure.is_empty(), others > copied, "{case}");
        let there = |k: &usize| f.tree.path.join(packages.place(*k)).exists();
        let there: Vec<_> = (0..all).filter(there).collect();
        let expected: Vec<_> = (0..copied).chain([edited]).collect();
        assert_eq!(there, expected, "{case}");
    }
}
/// Nothing says which packages belong in an install whose lockfile can't be read.
#[test]
fn a_removal_by_hand_warns_when_it_cannot_read_the_lockfile() {
    let mut f = Fixture::new();
    let exclude = f.tree.repo.join(".git/info/exclude");
    fs::write(exclude, "bun.lock\nnode_modules/\n").unwrap();
    age(&f.put("node_modules/mine/package.json", "{}"));
    // This is more than Botmop reads.
    let lock = fs::File::create(f.tree.path.join("bun.lock")).unwrap();
    lock.set_len(65 * 1024 * 1024).unwrap();
    assert!(f.page().patches.is_empty());
    let back = there_and_back(&mut f);
    assert_eq!(back.unsure, [PathBuf::from("node_modules")]);
}
/// A project can commit a package that it changed. Git brings that one back, and
/// for the rest of the install Botmop does what it does in any other.
#[test]
fn a_removal_by_hand_looks_at_an_install_that_git_has_a_part_of() {
    let commit = |f: &mut Fixture, files: &[&str]| {
        for file in files {
            f.put(file, "in Git");
            git(&f.tree.path, &["add", "--force", file]);
        }
        git(&f.tree.path, &["commit", "-m", "A package of our own"]);
        f.tree = f.tree.refresh().unwrap();
    };
    const RECORD: &str = r#"{"packages":{"node_modules/a":{},"node_modules/a/node_modules/b":{},"node_modules/c":{},"node_modules/c/node_modules/b":{}}}"#;
    const OURS: &str = "node_modules/ours/index.js";
    // Part of a package that is npm's can be in Git as well.
    const PART: &str = "node_modules/a/fixed.js";
    for (late, named) in [
        ("", &[][..]),
        ("a/index.js", &["a"]),
        ("a/node_modules/b/index.js", &["b"]),
        ("a/node_modules/b/mine.js", &["b"]),
        ("stub/index.js", &["stub"]),
        (
            ".pnpm_patches/a@1.0.0/node_modules/b/index.js",
            &["a@1.0.0"],
        ),
    ] {
        let mut f = Fixture::new();
        commit(&mut f, &[OURS, PART]);
        for place in ["a", "a/node_modules/b", "c", "c/node_modules/b"] {
            for file in ["package.json", "index.js"] {
                age(&f.put(&format!("node_modules/{place}/{file}"), "{}"));
            }
        }
        age(&f.put("node_modules/.package-lock.json", RECORD));
        if !late.is_empty() {
            f.put(&format!("node_modules/{late}"), "mine");
        }
        let row = f.inspect();
        let named: Vec<_> = named.iter().map(PathBuf::from).collect();
        assert_eq!(row.patches, named, "{late}");
        let back = there_and_back(&mut f);
        assert!(back.unsure.is_empty(), "{late}");
        let there = |path: &str| f.tree.path.join("node_modules").join(path);
        assert!(there("ours/index.js").exists() && there("a/fixed.js").exists());
        if !late.is_empty() {
            assert_eq!(fs::read_to_string(there(late)).unwrap(), "mine");
        }
        // The next install brings these.
        assert!(!there("c/node_modules").exists(), "{late}");
        let nested = there("a/node_modules").exists();
        assert_eq!(nested, late.starts_with("a/"), "{late}");
    }
    // A package that someone added comes back whole. That has a cache and a link
    // in it that the copy leaves out elsewhere.
    let mut f = Fixture::new();
    commit(&mut f, &[OURS]);
    age(&f.put("node_modules/.package-lock.json", RECORD));
    let mine = ["index.js", "target/CACHEDIR.TAG", "target/out.o"];
    let tag = "Signature: 8a477f597d28d172789f06886806bc55";
    for file in mine {
        f.put(&format!("node_modules/mine/{file}"), tag);
    }
    let folder = f.tree.path.join("node_modules/mine");
    std::os::unix::fs::symlink("../ours", folder.join("node_modules")).unwrap();
    assert_eq!(f.page().patches, [PathBuf::from("mine")]);
    let back = there_and_back(&mut f);
    assert!(back.unsure.is_empty());
    assert!(mine.iter().all(|file| folder.join(file).is_file()));
    assert_eq!(
        fs::read_link(folder.join("node_modules")).unwrap(),
        Path::new("../ours")
    );
    const VUE: &str = "node_modules/.pnpm/vue@3.5.22/node_modules/vue/mine.js";
    for (own, named, unsure) in [
        ("", &[][..], false),
        ("node_modules/stub/index.js", &["stub"], false),
        (VUE, &[], true),
    ] {
        let Some(mut f) = Fixture::pnpm() else {
            return;
        };
        commit(&mut f, &[OURS]);
        if !own.is_empty() {
            age(&f.put(own, "mine"));
        }
        let named: Vec<_> = named.iter().map(PathBuf::from).collect();
        assert_eq!(f.page().patches, named, "{own}");
        let back = there_and_back(&mut f);
        assert_eq!(!back.unsure.is_empty(), unsure, "{own}");
        assert!(f.tree.path.join(OURS).exists());
        if !named.is_empty() {
            assert!(f.tree.path.join(own).exists());
        }
    }
}
/// When the whole install looks changed, that isn't someone's work. Copying it
/// could take as much space as the install.
#[test]
fn an_install_that_differs_as_a_whole_is_not_copied() {
    const RECORD: &str = "node_modules/.package-lock.json";
    let name = |k: usize| format!("p{k}");
    let npm = |listed: usize| {
        let packages =
            (0..listed).map(|k| (format!("node_modules/{}", name(k)), serde_json::json!({})));
        serde_json::json!({ "packages": packages.collect::<serde_json::Map<_, _>>() }).to_string()
    };
    let pnpm: String = (0..30).map(|k| format!("  p{k}@1.0.0:\n")).collect();
    let pnpm = format!("lockfileVersion: '9.0'\npackages:\n{pnpm}");
    // Each as it came, and with an edit in one package and a folder beside them.
    for (case, own, unsure) in [
        ("npm, copied with new dates", false, false),
        ("npm, copied with new dates", true, false),
        ("npm, with a record from another install", false, true),
        ("pnpm with the packages themselves", false, true),
        ("pnpm with the packages themselves", true, true),
    ] {
        let mut f = Fixture::new();
        let exclude = f.tree.repo.join(".git/info/exclude");
        fs::write(exclude, "pnpm-lock.yaml\nnode_modules/\n").unwrap();
        for k in 0..30 {
            for file in ["package.json", "index.js"] {
                f.put(&format!("node_modules/{}/{file}", name(k)), "{}");
            }
        }
        if case.starts_with("pnpm") {
            f.put("pnpm-lock.yaml", &pnpm);
            f.put("node_modules/.pnpm/lock.yaml", &pnpm);
            let linker = r#"{ "layoutVersion": 5, "nodeLinker": "hoisted" }"#;
            f.put("node_modules/.modules.yaml", linker);
            // The store had this file since an earlier install.
            age(&f.tree.path.join("node_modules/p3/index.js"));
        } else {
            let listed = if unsure { 2 } else { 30 };
            age(&f.put(RECORD, &npm(listed)));
        }
        let mut named = vec![];
        if own {
            let file = f.put("node_modules/p7/index.js", "mine");
            let date = file.metadata().unwrap().modified().unwrap();
            let file = fs::File::options().write(true).open(file).unwrap();
            file.set_modified(date + Duration::from_secs(60)).unwrap();
            f.put("node_modules/stub/index.js", "mine");
            named = vec![PathBuf::from("p7"), "stub".into()];
        }
        assert_eq!(f.page().patches, named, "{case}");
        let back = there_and_back(&mut f);
        let modules = Path::new("node_modules");
        let places: Vec<_> = named.iter().map(|name| modules.join(name)).collect();
        assert_eq!(back.packages, places, "{case}");
        let there = |path: &str| fs::read(f.tree.path.join("node_modules").join(path)).ok();
        assert_eq!(there("p7/index.js"), own.then(|| b"mine".into()), "{case}");
        assert_eq!(there("stub/index.js").is_some(), own, "{case}");
        assert!(there("p0/index.js").is_none(), "{case}");
        assert_eq!(!back.unsure.is_empty(), unsure, "{case}");
    }
}
/// Nobody watches a scheduled run, so a worktree with a patch in it stays.
#[test]
fn a_run_keeps_a_worktree_with_a_pnpm_patch() {
    let Some(f) = Fixture::pnpm() else {
        return;
    };
    let (mut f, _) = finished_pnpm_worktree(f, false);
    let patch = f.put("node_modules/.pnpm_patches/vue@3.5.22/index.js", "my fix");
    age(&patch);
    let provider = Local {
        merged: f.now,
        failed: AtomicBool::new(false),
    };
    for hour in CHECKS {
        maintenance::run(&mut f.j, &Idle, &provider, f.now + hour * HOUR).unwrap();
    }
    assert!(f.j.data.receipts.is_empty());
    assert_eq!(fs::read_to_string(&patch).unwrap(), "my fix");
}
/// Give a file the date that another one has, moved by some seconds.
fn dated_from(file: &Path, other: &Path, seconds: i64) {
    let date = other.metadata().unwrap().modified().unwrap();
    let by = Duration::from_secs(seconds.unsigned_abs());
    let date = if seconds < 0 { date - by } else { date + by };
    let file = fs::File::options().write(true).open(file).unwrap();
    file.set_modified(date).unwrap();
}
/// Change a letter in a package's `index.js`, so many seconds after the package
/// came. An editor puts a new file in its place, so the store keeps its own.
fn same_size(package: &Path, seconds: i64) {
    let file = package.join("index.js");
    let text = fs::read_to_string(&file).unwrap();
    let other = text.replacen("'use strict'", "'use STRICT'", 1);
    assert!(text != other && text.len() == other.len());
    fs::remove_file(&file).unwrap();
    fs::write(&file, other).unwrap();
    dated_from(&file, &package.join("package.json"), seconds);
}
/// What each file in a folder holds.
fn held(folder: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let files = walkdir::WalkDir::new(folder).into_iter();
    let files = files
        .map(|e| e.unwrap().into_path())
        .filter(|p| p.is_file());
    files.map(|p| (p.clone(), fs::read(p).unwrap())).collect()
}
/// Add another package, as far as the ones that were there can tell. pnpm writes
/// its record again and leaves them alone.
fn installed_later(f: &Fixture) {
    for record in [".modules.yaml", ".pnpm/lock.yaml"] {
        let record = f.tree.path.join("node_modules").join(record);
        dated_from(&record, &record, 3600);
    }
}
/// What someone can do in a package, all before the last install.
type Edit = (&'static str, fn(&Path));
const EDITS: [Edit; 5] = [
    ("a letter", |package| same_size(package, 60)),
    ("a letter, with an old date", |package| {
        same_size(package, -9_000_000)
    }),
    ("a letter, with the date it had", |package| {
        let file = package.join("index.js");
        let had = file.metadata().unwrap().modified().unwrap();
        same_size(package, 0);
        let file = fs::File::options().write(true).open(file).unwrap();
        file.set_modified(had).unwrap();
    }),
    ("a line", |package| {
        let file = package.join("index.js");
        let text = fs::read_to_string(&file).unwrap();
        fs::remove_file(&file).unwrap();
        fs::write(&file, format!("{text}// mine\n")).unwrap();
        dated_from(&file, &package.join("package.json"), 60);
    }),
    ("a file", |package| {
        let file = package.join("mine.js");
        fs::write(&file, "mine").unwrap();
        dated_from(&file, &package.join("package.json"), 60);
    }),
];
/// The samples from pnpm 10.30.0 and from 10.28.2, which writes its record of the
/// install as YAML.
const PNPM_10: [&str; 2] = ["pnpm-ten", "pnpm-ten-yaml"];
/// pnpm 10 keeps its lists in a file for each package, and they say as much as the
/// database of later versions.
#[test]
fn an_edit_in_a_pnpm_10_install_keeps_it_and_a_removal_by_hand_warns() {
    const IS_ODD: &str = "node_modules/.pnpm/is-odd@3.0.1/node_modules/is-odd";
    const VUE: &str = "node_modules/.pnpm/vue@3.5.22/node_modules/vue";
    let projects = PNPM_10.map(|project| [(project, true), (project, false)]);
    for (project, sharing) in projects.into_iter().flatten() {
        let found = |f: &Fixture| {
            let mut outputs = f.downloads().outputs.into_iter();
            let one = outputs.find(|o| o.path == Path::new("node_modules"));
            let one = one.unwrap();
            let warned = !f.page().left_out.is_empty();
            (one.reason, one.target.and_then(|t| t.note), warned)
        };
        let Some(mut f) = Fixture::smaller(project, sharing) else {
            return;
        };
        let links = f.tree.path.join(VUE).join("index.js").metadata();
        assert_eq!(links.unwrap().nlink(), if sharing { 2 } else { 1 });
        let note = "Frees little, because its files stay in pnpm's store.";
        let ready = ("ready".to_string(), sharing.then_some(note), false);
        assert_eq!(found(&f), ready, "{project}");
        installed_later(&f);
        assert_eq!(found(&f), ready);
        assert!(there_and_back(&mut f).unsure.is_empty());
        for (edit, make) in EDITS {
            let mut f = Fixture::smaller(project, sharing).unwrap();
            make(&f.tree.path.join(IS_ODD));
            installed_later(&f);
            let changed = ("changed_package".to_string(), None, true);
            assert_eq!(found(&f), changed, "{project}: {edit} {sharing}");
            let back = there_and_back(&mut f);
            assert_eq!(
                back.unsure,
                [PathBuf::from("node_modules")],
                "{project}: {edit}"
            );
        }
        // Without the lists, nothing says so.
        let f = Fixture::smaller(project, sharing).unwrap();
        f.store_moved(Path::new("pnpm-ten-store"), Path::new("gone"));
        assert_eq!(found(&f), ("unconfirmed_packages".to_string(), None, true));
    }
}
/// Where pnpm copies its files, or another tool copies the whole folder, every
/// file has a date from that moment. A scan takes them as they are. The page that
/// asks, the removal and automatic cleanup read them first.
#[test]
fn an_edit_from_the_moment_of_a_large_copy_shows_before_anything_goes() {
    const IS_ODD: &str = "node_modules/.pnpm/is-odd@3.0.1/node_modules/is-odd";
    let projects = PNPM_10.map(|project| [(project, false), (project, true)]);
    for (project, edited) in projects.into_iter().flatten() {
        let Some(mut f) = Fixture::smaller(project, true) else {
            return;
        };
        if edited {
            same_size(&f.tree.path.join(IS_ODD), 0);
        }
        let modules = f.tree.path.join("node_modules");
        let at = std::time::SystemTime::now() - Duration::from_secs(60);
        for e in walkdir::WalkDir::new(modules.join(".pnpm")) {
            let e = e.unwrap();
            if e.file_type().is_file() {
                // A copy has names of its own.
                let copy = e.path().with_file_name("copy");
                fs::copy(e.path(), &copy).unwrap();
                fs::rename(&copy, e.path()).unwrap();
                let file = fs::File::options().write(true).open(e.path()).unwrap();
                file.set_modified(at).unwrap();
            }
        }
        installed_later(&f);
        let options = Options {
            at: f.now,
            downloads: true,
            ..Default::default()
        };
        let quick = inventory::inspect(&f.tree, &options, &f.j.data, &Activity::default());
        let quick = quick.unwrap();
        let install = [PathBuf::from("node_modules")];
        assert_eq!(
            (&quick.unread[..], &quick.left_out[..]),
            (&install[..], &[][..])
        );
        assert!(quick.outputs.iter().all(|o| o.reason == "ready"));
        let history = f.tree.history().unwrap().unwrap();
        assert!(maintenance::Checkout::review(&quick, &history, 3).is_none());

        assert_eq!(f.page().left_out, &install[..usize::from(edited)]);
        let verdict = if edited { "changed_package" } else { "ready" };
        assert_eq!(f.install_reason("node_modules"), verdict);
        let back = there_and_back(&mut f);
        assert_eq!(back.unsure, &install[..usize::from(edited)]);
    }
}
/// Nobody can say what is in a file that can't be read.
#[test]
fn a_package_file_that_cannot_be_read_warns_or_stops_a_removal() {
    for project in ["pnpm-ten", "pnpm-ten-yaml", "pnpm-hoisted"] {
        let Some(mut f) = Fixture::smaller(project, true) else {
            return;
        };
        let package = match project {
            "pnpm-hoisted" => "node_modules/is-odd",
            _ => "node_modules/.pnpm/is-odd@3.0.1/node_modules/is-odd",
        };
        let file = f.tree.path.join(package).join("index.js");
        fs::set_permissions(&file, fs::Permissions::from_mode(0o0)).unwrap();
        let base = ["update-ref", "refs/remotes/origin/main", "agent/fix"];
        git(&f.tree.repo, &base);
        assert_ne!(f.install_reason("node_modules"), "ready");
        let warned = !f.page().left_out.is_empty();
        assert_eq!(warned, project != "pnpm-hoisted");
        if !warned {
            // The copy would have it, and that is what stops here.
            let plan = f.review().unwrap();
            let stopped = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now);
            let stopped = format!("{:#}", stopped.unwrap_err());
            assert!(stopped.starts_with("Nothing was removed"), "{stopped}");
            assert!(file.exists() && f.j.data.receipts.is_empty());
        }
    }
}
/// The commands that versions such as 10.8 write begin in other words, and one
/// of their own files has another name. Botmop can't check those installs, and it
/// doesn't say that someone added or changed a file in them.
#[test]
fn an_install_from_an_earlier_pnpm_10_stays_without_blaming_anyone() {
    const LATER: &str = "    *CYGWIN*|*MINGW*|*MSYS*)
        if command -v cygpath > /dev/null 2>&1; then
            basedir=`cygpath -w \"$basedir\"`
        fi
    ;;
";
    const EARLIER: &str = "    *CYGWIN*) basedir=`cygpath -w \"$basedir\"`;;\n";
    let commands = |f: &Fixture| {
        for e in walkdir::WalkDir::new(f.tree.path.join("node_modules")) {
            let e = e.unwrap();
            let command = e.path().parent().unwrap().ends_with(".bin");
            if command && e.file_type().is_file() {
                let text = fs::read_to_string(e.path()).unwrap();
                assert!(text.contains(LATER), "{text}");
                kept_time(e.path(), &text.replace(LATER, EARLIER));
            }
        }
        // This install has none of its own in a package.
        let vue = f.tree.path.join("node_modules/vue");
        if vue.is_dir() {
            let start = "#!/bin/sh\nbasedir=$(dirname \"$0\")\n";
            let command = f.put("node_modules/vue/node_modules/.bin/parser", start);
            dated_from(&command, &vue.join("package.json"), 0);
        }
    };
    let state = |f: &Fixture| {
        let modules = f.tree.path.join("node_modules");
        let [later, earlier] = ["-v1", ""].map(|v| format!(".pnpm-workspace-state{v}.json"));
        fs::rename(modules.join(later), modules.join(earlier)).unwrap();
    };
    let record = |f: &Fixture| {
        let record = f.tree.path.join("node_modules/.modules.yaml");
        let text = fs::read_to_string(&record).unwrap();
        let earlier = text.replace(
            "\npackageManager: pnpm@10.28.2\n",
            "\npackageManager: pnpm@10.8.0\n",
        );
        assert_ne!(text, earlier);
        kept_time(&record, &earlier);
    };
    const BLAME: &str = "Has a package file that was added or changed after the install";
    for (case, earlier, verdict) in [
        (
            "commands",
            &commands as &dyn Fn(&Fixture),
            "unconfirmed_packages",
        ),
        ("state", &state, "unconfirmed_packages"),
        ("record", &record, "old_install_record"),
    ] {
        // Those versions write their record as YAML, as this one does.
        let Some(mut f) = Fixture::smaller("pnpm-ten-yaml", true) else {
            return;
        };
        move_to_agent(&mut f);
        earlier(&f);
        assert_eq!(f.install_reason("node_modules"), verdict, "{case}");
        finish(&mut f);
        let provider = Local {
            merged: f.now,
            failed: AtomicBool::new(false),
        };
        let log = maintenance::run(&mut f.j, &Idle, &provider, f.now).unwrap();
        assert!(log.join("\n").contains("Skipped"), "{case}: {log:?}");
        assert!(!log.join("\n").contains(BLAME), "{case}: {log:?}");
        assert!(f.j.data.receipts.is_empty(), "{case}");

        let f = Fixture::smaller("pnpm-ten-yaml-hoisted", false).unwrap();
        earlier(&f);
        assert!(f.page().patches.is_empty(), "{case}");
    }
}
/// pnpm's record of an install without the line that says where its store is.
fn without_store(text: &str) -> String {
    let store = |line: &&str| line.trim_start_matches([' ', '"']).starts_with("storeDir");
    text.split_inclusive('\n').filter(|l| !store(l)).collect()
}
/// Up to 10.28.2, pnpm writes its record as YAML. Botmop reads that only as pnpm
/// writes it, and only when all of it is there. Otherwise the install stays, and a
/// removal by hand warns.
#[test]
fn a_pnpm_record_that_is_cut_off_or_in_another_form_keeps_the_install() {
    type Change = fn(&str) -> String;
    let cases: [(&str, Change); 5] = [
        ("half of it", |text| text[..text.len() / 2].into()),
        ("without its last line", |text| {
            let end = text.trim_end().rfind('\n').unwrap() + 1;
            text[..end].into()
        }),
        ("with a comment", |text| format!("# mine\n{text}")),
        ("with a name twice", |text| {
            text.replace("\nstoreDir: ", "\nstoreDir: /gone\nstoreDir: ")
        }),
        ("without its store", without_store),
    ];
    for (case, change) in cases {
        for project in ["pnpm-ten-yaml", "pnpm-ten-yaml-hoisted"] {
            let Some(mut f) = Fixture::smaller(project, false) else {
                return;
            };
            assert!(f.page().left_out.is_empty(), "{project}");
            let record = f.tree.path.join("node_modules/.modules.yaml");
            let text = fs::read_to_string(&record).unwrap();
            let other = change(&text);
            assert_ne!(text, other);
            kept_time(&record, &other);
            let reason = f.install_reason("node_modules");
            assert_eq!(reason, "old_install_record", "{project}: {case}");
            assert!(!f.page().left_out.is_empty(), "{project}: {case}");
            // Each folder that has packages itself, as far as the record says so. When
            // it says where they are, the copy has all of a folder with only a few.
            let mut folders = vec![PathBuf::from("node_modules")];
            if other.contains("\nnodeLinker: hoisted\n") && case != "without its store" {
                folders.push("packages/web/node_modules".into());
            }
            let back = there_and_back(&mut f);
            assert_eq!(back.unsure, folders, "{project}: {case}");
        }
    }
}
/// `pnpm store prune` takes packages out of the lists. Then nothing can tell an edit
/// in one from what pnpm put there, once another install followed. So an install
/// whose record is YAML stays, as it did before Botmop could read that.
#[test]
fn a_package_without_a_list_keeps_an_install_with_a_yaml_record() {
    const PACKAGE: &str = "node_modules/.pnpm/is-number@6.0.0/node_modules/is-number";
    for edited in [false, true] {
        let Some(mut f) = Fixture::smaller("pnpm-ten-yaml", true) else {
            return;
        };
        move_to_agent(&mut f);
        // On a Mac, pnpm copies the files, so they aren't the store's own.
        let package = f.tree.path.join(PACKAGE);
        let copy = package.with_file_name("copy");
        shell("cp", &[Path::new("-a"), &package, &copy]);
        fs::remove_dir_all(&package).unwrap();
        fs::rename(&copy, &package).unwrap();
        assert_eq!(f.install_reason("node_modules"), "ready");
        assert!(f.page().left_out.is_empty());

        let store = f.tree.repo.with_file_name("both").join("pnpm-ten-store");
        let mut lists = walkdir::WalkDir::new(store.join("v10/index")).into_iter();
        let list = lists.find_map(|e| {
            let list = e.unwrap().into_path();
            list.to_str()?
                .ends_with("-is-number@6.0.0.json")
                .then_some(list)
        });
        fs::remove_file(list.unwrap()).unwrap();
        if edited {
            same_size(&package, -9_000_000);
        }
        let before = held(&package);
        assert_eq!(f.install_reason("node_modules"), "unconfirmed_packages");
        assert!(!f.page().left_out.is_empty());
        finish(&mut f);
        let provider = Local {
            merged: f.now,
            failed: AtomicBool::new(false),
        };
        for hour in CHECKS {
            maintenance::run(&mut f.j, &Idle, &provider, f.now + hour * HOUR).unwrap();
        }
        assert!(f.j.data.receipts.is_empty(), "{edited}");
        assert_eq!(held(&package), before, "{edited}");
    }
}
/// With `nodeLinker: hoisted`, pnpm puts the packages themselves in there. Its
/// store still has a list of what is in each, so the copy has the ones that
/// someone changed, and nobody hears about an install that is as pnpm left it.
#[test]
fn a_hoisted_pnpm_install_brings_back_what_someone_changed() {
    const NESTED: &str = "packages/web/node_modules/is-odd";
    for project in ["pnpm-hoisted", "pnpm-ten-hoisted", "pnpm-ten-yaml-hoisted"] {
        let Some(mut f) = Fixture::smaller(project, false) else {
            return;
        };
        let before = f.inspect();
        assert!(before.patches.is_empty(), "{project}: {:?}", before.patches);
        let back = there_and_back(&mut f);
        assert!(back.unsure.is_empty() && back.packages.is_empty());
        assert!(!f.tree.path.join("node_modules").exists(), "{project}");

        for (edit, make) in EDITS {
            for package in ["node_modules/vue", "node_modules/is-odd", NESTED] {
                let case = format!("{project}, {package}: {edit}");
                let mut f = Fixture::smaller(project, false).unwrap();
                let place = f.tree.path.join(package);
                make(&place);
                installed_later(&f);
                let changed = held(&place);
                let name = place.file_name().unwrap();
                assert_eq!(f.page().patches, [Path::new(name)], "{case}");
                let back = there_and_back(&mut f);
                assert!(back.unsure.is_empty(), "{case}: {back:?}");
                assert_eq!(back.packages, [Path::new(package)], "{case}");
                assert_eq!(held(&place), changed, "{case}");
                assert!(!f.tree.path.join("node_modules/nanoid").exists());
            }
        }
        // Python writes such a file by itself, so it comes back and isn't news.
        let mut f = Fixture::smaller(project, false).unwrap();
        let python = f.put("node_modules/vue/x.cpython-313.pyc", "mine");
        installed_later(&f);
        assert!(f.page().patches.is_empty(), "{project}");
        assert!(there_and_back(&mut f).unsure.is_empty(), "{project}");
        assert_eq!(fs::read(&python).unwrap(), b"mine", "{project}");
        // Without the store, nobody can tell, and the page warns. The record still says
        // where the packages are, so the copy has all of a folder with only a few. An
        // edit in there comes back whatever its date.
        let gone = |text: &str| {
            let text = text.replace("\"storeDir\": \"", "\"storeDir\": \"/gone");
            text.replace("\nstoreDir: ", "\nstoreDir: /gone")
        };
        for (case, change) in [
            ("gone", &gone as &dyn Fn(&str) -> _),
            ("no", &without_store),
        ] {
            let case = format!("{project}, {case} store");
            let stored = |f: &Fixture| {
                let record = f.tree.path.join("node_modules/.modules.yaml");
                let text = fs::read_to_string(&record).unwrap();
                let other = change(&text);
                assert_ne!(text, other);
                kept_time(&record, &other);
            };
            let mut f = Fixture::smaller(project, false).unwrap();
            stored(&f);
            let place = f.tree.path.join(NESTED);
            same_size(&place, -9_000_000);
            let changed = held(&place);
            let back = there_and_back(&mut f);
            assert_eq!(back.unsure, [PathBuf::from("node_modules")], "{case}");
            assert!(place.is_dir(), "{case}");
            assert_eq!(held(&place), changed, "{case}");

            // Nobody is there to read a warning, so automatic cleanup keeps it.
            let mut f = Fixture::smaller(project, false).unwrap();
            move_to_agent(&mut f);
            stored(&f);
            assert_eq!(f.install_reason("node_modules"), "old_install_record");
            finish(&mut f);
            let provider = Local {
                merged: f.now,
                failed: AtomicBool::new(false),
            };
            for hour in CHECKS {
                let at = f.now + hour * HOUR;
                maintenance::run(&mut f.j, &Idle, &provider, at).unwrap();
            }
            assert!(f.tree.path.join(NESTED).is_dir(), "{case}");
        }
    }
}
/// `pnpm patch-commit` saves a patch in the project and leaves the folder that
/// someone edited in the install. Once Git has the patch, that folder is no
/// reason to keep a finished worktree. Anything else in it is.
#[test]
fn a_run_takes_a_worktree_with_a_saved_pnpm_patch() {
    const PATCH: &str = "node_modules/.pnpm_patches/is-odd@3.0.1";
    const PACKAGE: &str = "node_modules/.pnpm/is-odd@3.0.1/node_modules/is-odd";
    const SAVED: &str = "patches/is-odd.patch";
    type Change = fn(&Fixture);
    let cases: [(&str, bool, Change); 14] = [
        ("as saved", true, |_| ()),
        ("a patch with the line endings of Windows", true, |f| {
            let patch = f.tree.path.join(SAVED);
            let text = fs::read_to_string(&patch).unwrap();
            fs::write(&patch, text.replace('\n', "\r\n")).unwrap();
            git(&f.tree.path, &["commit", "-am", "Other line endings"]);
        }),
        ("a file that Finder left", true, |f| {
            f.put(&format!("{PATCH}/.DS_Store"), FINDER);
        }),
        ("a package with a script", true, |f| {
            f.scripted("is-number@6.0.0")
        }),
        ("as saved, before another install", true, installed_later),
        ("nothing changed yet", true, |f| {
            let from = f.tree.path.join(PACKAGE).join("index.js");
            fs::copy(from, f.tree.path.join(PATCH).join("index.js")).unwrap();
        }),
        ("another line", false, |f| {
            edit(f, &format!("{PATCH}/index.js"));
        }),
        ("another letter", false, |f| {
            same_size(&f.tree.path.join(PATCH), 0);
        }),
        ("another file", false, |f| {
            f.put(&format!("{PATCH}/mine.js"), "mine");
        }),
        ("a link", false, |f| {
            let link = f.tree.path.join(PATCH).join("mine");
            symlink("../../.pnpm/is-odd@3.0.1/node_modules/is-odd", link).unwrap();
        }),
        ("a file less", false, |f| {
            fs::remove_file(f.tree.path.join(PATCH).join("README.md")).unwrap();
        }),
        ("a lockfile without the patch", false, |f| {
            let lock = f.tree.path.join("pnpm-lock.yaml");
            let text = fs::read_to_string(&lock).unwrap();
            let (before, rest) = text.split_once("patchedDependencies:\n").unwrap();
            let (_, after) = rest.split_once("\n\n").unwrap();
            fs::write(&lock, format!("{before}{after}")).unwrap();
            git(&f.tree.path, &["commit", "-am", "Another lockfile"]);
        }),
        ("a patch that Git doesn't have", false, |f| {
            git(&f.tree.path, &["rm", SAVED]);
            git(&f.tree.path, &["commit", "-m", "No patch"]);
        }),
        ("another patch in its place", false, |f| {
            fs::write(f.tree.path.join(SAVED), "another patch").unwrap();
            git(&f.tree.path, &["commit", "-am", "Another patch"]);
        }),
    ];
    for project in ["pnpm-patched", "pnpm-ten", "pnpm-ten-yaml"] {
        for (case, goes, change) in cases {
            let Some(mut f) = Fixture::smaller(project, true) else {
                return;
            };
            let from = f.tree.path.clone();
            move_to_agent(&mut f);
            if project == "pnpm-patched" {
                f.store_moved(&from, &f.tree.path);
            }
            change(&f);
            f.tree = f.tree.refresh().unwrap();
            let expected = if goes { "ready" } else { "pnpm_patch" };
            let found = f.install_reason("node_modules");
            assert_eq!(found, expected, "{project}: {case}");
            if goes {
                assert_eq!(pnpm_installs(&f), both("ready"), "{project}: {case}");
            }
            finish(&mut f);
            let provider = Local {
                merged: f.now,
                failed: AtomicBool::new(false),
            };
            let mut log = vec![];
            for hour in CHECKS {
                let at = f.now + hour * HOUR;
                log = maintenance::run(&mut f.j, &Idle, &provider, at).unwrap();
            }
            assert_eq!(!f.tree.path.exists(), goes, "{project}: {case}: {log:?}");
            if !goes {
                let why = "Has a pnpm patch that isn't saved. Save it with pnpm patch-commit.";
                assert!(log.join("\n").contains(why), "{log:?}");
                assert!(f.j.data.receipts.is_empty());
                continue;
            }
            let r = &f.j.data.receipts[0];
            assert!(r.phase == Phase::Removed && r.unsure.is_empty());
        }
    }
}
/// Whatever someone changed in a package before the last install keeps a finished
/// worktree, with each kind of list that pnpm has. The package can have an install
/// script that pnpm didn't run. Then nobody can say that the script did it.
#[test]
fn a_run_keeps_a_worktree_with_an_edit_in_a_pnpm_package() {
    const IS_NUMBER: &str = "node_modules/.pnpm/is-number@6.0.0/node_modules/is-number";
    let letters = EDITS
        .into_iter()
        .filter(|(edit, _)| edit.starts_with("a letter"));
    let cases = letters.map(|edit| (false, edit));
    let cases: Vec<_> = cases.chain(EDITS.map(|edit| (true, edit))).collect();
    for project in ["pnpm-patched", "pnpm-ten", "pnpm-ten-yaml"] {
        for &(script, (edit, make)) in &cases {
            let Some(mut f) = Fixture::smaller(project, true) else {
                return;
            };
            let from = f.tree.path.clone();
            move_to_agent(&mut f);
            if project == "pnpm-patched" {
                f.store_moved(&from, &f.tree.path);
            }
            if script {
                f.scripted("is-number@6.0.0");
            }
            let package = f.tree.path.join(IS_NUMBER);
            make(&package);
            let mine = held(&package);
            installed_later(&f);
            finish(&mut f);
            let provider = Local {
                merged: f.now,
                failed: AtomicBool::new(false),
            };
            let mut log = vec![];
            for hour in CHECKS {
                let at = f.now + hour * HOUR;
                log.extend(maintenance::run(&mut f.j, &Idle, &provider, at).unwrap());
            }
            let why = match script {
                false => "Has a package file that was added or changed after the install",
                true => "Has packages that Botmop can't confirm with pnpm's store",
            };
            let case = format!("{project}, script {script}: {edit}");
            assert!(log.join("\n").contains(why), "{case}: {log:?}");
            assert!(f.j.data.receipts.is_empty(), "{case}");
            assert_eq!(held(&package), mine, "{case}");
        }
    }
}
/// A letter with an accent can be one character or two. On a Mac, Git gives such a
/// name as one, and the disk keeps the two it was made with. The page and the copy
/// have to mean the same folder.
#[test]
fn a_removal_by_hand_finds_a_change_below_a_folder_with_an_accent_in_its_name() {
    const RECORD: &str = r#"{"packages":{"node_modules/a":{},"node_modules/b":{}}}"#;
    let folder = "cafe\u{301}";
    let mut f = Fixture::new();
    f.put(&format!("{folder}/package.json"), "{}");
    git(&f.tree.path, &["add", "."]);
    git(&f.tree.path, &["commit", "-m", "Another project"]);
    f.tree = f.tree.refresh().unwrap();
    let modules = format!("{folder}/node_modules");
    for file in ["a/package.json", "a/index.js", "b/package.json"] {
        age(&f.put(&format!("{modules}/{file}"), "{}"));
    }
    age(&f.put(&format!("{modules}/.package-lock.json"), RECORD));
    let mine = [format!("{modules}/a/mine.js"), "e\u{301}tude.env".into()];
    let exclude = f.tree.repo.join(".git/info/exclude");
    fs::write(exclude, "*.env\n").unwrap();
    for file in &mine {
        f.put(file, "mine");
    }
    assert_eq!(f.page().patches, [Path::new("a")]);
    let back = there_and_back(&mut f);
    assert!(back.unsure.is_empty(), "{back:?}");
    assert_eq!(back.packages, [Path::new(&modules).join("a")]);
    for file in &mine {
        let text = fs::read_to_string(f.tree.path.join(file));
        assert_eq!(text.unwrap(), "mine", "{file}");
    }
}
/// A `node_modules` that is only a link has nothing of this worktree's, so
/// the patches it leads to stay where they are, and no copy has them.
#[test]
fn a_patch_behind_a_link_to_another_checkout_stays_there() {
    let mut f = Fixture::new();
    let theirs = f.tree.repo.join("node_modules");
    let patch = theirs.join(".pnpm_patches/vue@3.5.22/index.js");
    fs::create_dir_all(patch.parent().unwrap()).unwrap();
    fs::write(&patch, "theirs").unwrap();
    symlink(&theirs, f.tree.path.join("node_modules")).unwrap();
    fs::write(f.tree.repo.join(".git/info/exclude"), "node_modules\n").unwrap();
    let base = ["update-ref", "refs/remotes/origin/main", "agent/fix"];
    git(&f.tree.repo, &base);
    assert!(f.page().patches.is_empty());
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    assert!(copies::load(&f.j.dir, &id).unwrap().is_none());
    assert_eq!(fs::read_to_string(&patch).unwrap(), "theirs");
}
/// A person can remove a worktree whatever is in its install. When a package in
/// it can have a file of their own, the history and a restore say so.
#[test]
fn a_removal_by_hand_says_which_install_can_have_had_someones_own_file() {
    const VUE: &str = "node_modules/.pnpm/vue@3.5.22/node_modules/vue";
    type Change = fn(&Fixture);
    let cases: [(&str, bool, Change); 14] = [
        ("as pnpm left it", false, |_| ()),
        ("a folder of their own, which comes back", false, |f| {
            age(&f.put("node_modules/stub/index.js", "mine"));
        }),
        (
            "a tool's cache and a finished patch beside it",
            false,
            |f| {
                f.put("node_modules/.cache/tool/data", "cached");
                f.put("node_modules/.pnpm_patches/vue@3.5.22/index.js", "");
            },
        ),
        ("the project asks for other packages by now", false, |f| {
            let lock = f.tree.path.join("pnpm-lock.yaml");
            let text = fs::read_to_string(&lock).unwrap();
            fs::write(&lock, text.replace("3.5.22", "3.5.23")).unwrap();
            git(&f.tree.path, &["commit", "-am", "Update vue"]);
        }),
        ("a file that the store doesn't list", true, |f| {
            age(&f.put(&format!("{VUE}/mine.js"), "mine"));
        }),
        ("a link in a package", true, |f| {
            symlink("index.js", f.tree.path.join(VUE).join("mine.js")).unwrap();
        }),
        ("a longer file, with a cache before it", true, |f| {
            f.put("node_modules/.cache/tool/data", "cached");
            let file = f.tree.path.join(VUE).join("index.js");
            let text = fs::read_to_string(&file).unwrap();
            kept_time(&file, &format!("{text}// mine"));
        }),
        ("an edit of the same size after the install", true, |f| {
            let file = f.tree.path.join(VUE).join("index.js");
            let text = fs::read_to_string(&file).unwrap();
            fs::write(&file, text.replacen('v', "V", 1)).unwrap();
        }),
        ("one of the same size before the last install", true, |f| {
            same_size(&f.tree.path.join(VUE), 60);
            installed_later(f);
        }),
        ("one of the same size with an old date", true, |f| {
            same_size(&f.tree.path.join(VUE), -9_000_000);
        }),
        (
            "another install, which changed no file",
            false,
            installed_later,
        ),
        ("no store to ask", true, |f| {
            fs::remove_dir_all(f.tree.path.join("node_modules/.pnpm-store")).unwrap();
        }),
        ("so many of their own that none are copied", true, |f| {
            for k in 0..300 {
                age(&f.put(&format!("node_modules/own{k}/index.js"), "mine"));
            }
        }),
        (
            "a patch, which comes back, and no store to ask",
            true,
            |f| {
                f.put("node_modules/.pnpm_patches/vue@3.5.22/index.js", "mine");
                fs::remove_dir_all(f.tree.path.join("node_modules/.pnpm-store")).unwrap();
            },
        ),
    ];
    let install = [PathBuf::from("node_modules")];
    for (case, own, change) in cases {
        let Some(mut f) = Fixture::pnpm() else {
            return;
        };
        change(&f);
        f.tree = f.tree.refresh().unwrap();
        let base = ["update-ref", "refs/remotes/origin/main", "agent/fix"];
        git(&f.tree.repo, &base);
        assert_eq!(!f.page().left_out.is_empty(), own, "{case}");
        let plan = f.review().unwrap();
        let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
        let unsure = if own { &install[..] } else { &[] };
        assert_eq!(f.j.data.receipts[0].unsure, unsure, "{case}");
        // The history has it on disk, and a restore says it as well.
        let saved = journal::load(&f.j.dir).unwrap();
        assert_eq!(saved.receipts[0].unsure, unsure, "{case}");
        let back = maintenance::restore(&mut f.j, &id, f.now);
        let back = back.unwrap_or_else(|e| panic!("{case}: {e:#}"));
        assert_eq!(back.unsure, unsure, "{case}");
        let stub = f.tree.path.join("node_modules/stub/index.js");
        assert_eq!(stub.exists(), case.starts_with("a folder"), "{case}");
        let said = maintenance::missing(&back.unsure, back.remade);
        assert_eq!(said.as_deref(), own.then_some(NO_COPY), "{case}");
        let patch = f.tree.path.join("node_modules/.pnpm_patches/vue@3.5.22");
        assert_eq!(patch.exists(), case.contains("patch"), "{case}");
    }
}
/// Nobody wrote down what was in the install, so a restore can't tell whether
/// the removal took someone's file before it stopped.
#[test]
fn a_removal_by_hand_that_stops_partway_still_says_which_install_it_was_in() {
    for deleting in [true, false] {
        let Some(mut f) = Fixture::pnpm() else {
            return;
        };
        let mine = "node_modules/.pnpm/vue@3.5.22/node_modules/vue/mine.js";
        age(&f.put(mine, "mine"));
        let base = ["update-ref", "refs/remotes/origin/main", "agent/fix"];
        git(&f.tree.repo, &base);
        let plan = f.review().unwrap();
        let taken = f.j.stage("R000001").join(mine);
        // The first file goes, and then the removal can't go on.
        let host = Looks(Bin(PathBuf::new()), &|| {
            fs::remove_file(&taken).ok();
        });
        maintenance::remove_checkout(&mut f.j, plan, &host, f.now).unwrap_err();
        assert!(f.j.stage("R000001").is_dir() && !taken.exists());
        let r = &mut f.j.data.receipts[0];
        assert_eq!(r.phase, Phase::Removing);
        if !deleting {
            r.phase = Phase::Held;
        }
        let back = maintenance::restore(&mut f.j, "R000001", f.now).unwrap();
        let install = [PathBuf::from("node_modules")];
        let unsure = if deleting { &install[..] } else { &[] };
        assert_eq!(back.unsure, unsure);
        assert_eq!(f.j.data.receipts[0].unsure, unsure);
        assert!(f.tree.path.join("node_modules/.modules.yaml").is_file());
    }
}
/// A pnpm install with a folder of someone's own beside the packages, which has a
/// copy, and their file in a package, which has none. Also a private folder for
/// the real command, and what a removal by hand takes.
fn with_their_own_in_pnpm() -> Option<(Fixture, Journal, maintenance::Checkout)> {
    let f = Fixture::pnpm()?;
    age(&f.put(STUB, "mine"));
    age(&f.put(IN_VUE, "mine"));
    let base = ["update-ref", "refs/remotes/origin/main", "agent/fix"];
    git(&f.tree.repo, &base);
    let (j, plan) = (f.command_journal(), f.review().unwrap());
    Some((f, j, plan))
}
const STUB: &str = "node_modules/stub/index.js";
const IN_VUE: &str = "node_modules/.pnpm/vue@3.5.22/node_modules/vue/mine.js";
/// Have the real command bring it back. This answers with what it said.
fn restored_by_command(f: &Fixture) -> (bool, String) {
    let out = botmop(f, &["restore", "R000001"]).output().unwrap();
    let said = [out.stdout, out.stderr].concat();
    (out.status.success(), String::from_utf8(said).unwrap())
}
const SAVE_FIRST: &str =
    "Save any changes in node_modules/stub first, because an install can undo them";
const NO_COPY: &str = "Botmop couldn't confirm every file in node_modules, so files you added or changed there don't come back unless Botmop copied them";
/// The same when nobody knows how far the removal came.
const PERHAPS: &str = "Botmop couldn't confirm every file in node_modules, so files you added or changed there may be gone";
/// Nobody wrote down which folders had begun to go, but the next install can
/// still undo what came back from the copy. A run that finishes the restore of
/// someone who was stopped says the same.
#[test]
fn a_removal_by_hand_that_stops_partway_says_what_to_save_before_the_next_install() {
    for run in [false, true] {
        let Some((f, mut j, plan)) = with_their_own_in_pnpm() else {
            return;
        };
        let taken = j.stage("R000001").join(IN_VUE);
        let host = Looks(Bin(PathBuf::new()), &|| {
            fs::remove_file(&taken).ok();
        });
        maintenance::remove_checkout(&mut j, plan, &host, f.now).unwrap_err();
        assert_eq!(j.data.receipts[0].phase, Phase::Removing);
        if run {
            j.data.receipts[0].wanted = true;
            j.save().unwrap();
            let provider = Local {
                merged: 0,
                failed: AtomicBool::new(true),
            };
            let log = maintenance::run(&mut j, &Idle, &provider, f.now + 1).unwrap();
            let at = f.tree.path.display();
            let said = format!("R000001  Brought back {at} · {SAVE_FIRST} · {PERHAPS}");
            assert_eq!(log[0], said);
        } else {
            drop(j);
            let (back, said) = restored_by_command(&f);
            // The removal hadn't come to that folder yet, so the copy isn't needed.
            let text = format!(
                "agent/fix. {SAVE_FIRST}. Install and build again. Botmop keeps it from now on. {PERHAPS}."
            );
            assert!(back && said.trim_end().ends_with(&text), "{said}");
        }
        assert!(f.tree.path.join(STUB).is_file());
    }
}
/// The first restore says only why it stopped, so the one that finishes it has
/// the rest to say.
#[test]
fn a_restore_that_finishes_another_says_what_to_save_before_the_next_install() {
    let Some((f, mut j, plan)) = with_their_own_in_pnpm() else {
        return;
    };
    maintenance::remove_checkout(&mut j, plan, &Idle, f.now).unwrap();
    let kept = copies::folder(&j.dir, "R000001").join("files").join(STUB);
    drop(j);
    let history = botmop(&f, &["history"]).output().unwrap().stdout;
    let history = String::from_utf8(history).unwrap();
    assert!(history.contains(NO_COPY), "{history}");
    chmod(&kept, 0o600);
    fs::write(&kept, "else").unwrap();
    let (back, said) = restored_by_command(&f);
    assert!(!back && said.contains("restore R000001 again"), "{said}");
    fs::write(&kept, "mine").unwrap();
    let (back, said) = restored_by_command(&f);
    let text = format!(
        " with 1 local file. {SAVE_FIRST}. Install and build again. Botmop keeps it from now on. {NO_COPY}."
    );
    assert!(back && said.trim_end().ends_with(&text), "{said}");
    assert!(f.tree.path.join(STUB).is_file());
}
/// pnpm's store may have a file of `node_modules` under another name, and each
/// checkout that installs it then moves its change time. A file that has all
/// its names in the worktree still shows an edit that kept its size and date.
#[test]
fn an_edit_after_the_review_keeps_the_worktree_also_in_a_file_with_two_names() {
    let mut f = Fixture::new();
    let file = f.put("node_modules/tool/index.js", "before");
    fs::hard_link(&file, file.with_file_name("again.js")).unwrap();
    let base = ["update-ref", "refs/remotes/origin/main", "agent/fix"];
    git(&f.tree.repo, &base);
    let plan = f.review().unwrap();
    let used = f.inspect().usage.latest;
    std::thread::sleep(Duration::from_millis(1100));
    kept_time(&file, "edited");
    // It also counts as the last use of the worktree.
    assert!(f.inspect().usage.latest > used);
    let gone = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now);
    assert_eq!(gone.unwrap_err().to_string(), "Files changed since review");
    assert!(file.exists() && f.j.data.receipts.is_empty());
}
/// Copy a file, or make a link to a folder.
fn symlink_or_copy(from: &Path, to: &Path) {
    match from.is_dir() {
        true => symlink(from, to).unwrap(),
        false => drop(fs::copy(from, to).unwrap()),
    }
}
/// Give every file of a store another name, as one more install does.
fn linked_elsewhere(store: &Path, name: &str) {
    let other = store.with_file_name(name);
    fs::create_dir(&other).unwrap();
    let mut n = 0;
    for folder in fs::read_dir(store.join("v11/files")).unwrap() {
        for file in fs::read_dir(folder.unwrap().path()).unwrap() {
            fs::hard_link(file.unwrap().path(), other.join(n.to_string())).unwrap();
            n += 1;
        }
    }
    assert!(n > 100, "{n}");
}
/// On most Linux computers the files of an install are the ones in pnpm's
/// store, under another name. Cleaning deletes only that name, and the size
/// says how little it frees.
#[test]
fn a_pnpm_install_linked_to_the_home_store_goes_and_the_store_stays() {
    let Some(mut f) = Fixture::pnpm() else {
        return;
    };
    let top = "node_modules";
    let home = f.store_at_home();
    let target = |f: &Fixture| -> Target {
        let mut outputs = f.downloads().outputs.into_iter();
        let one = outputs.find(|o| o.path == Path::new(top)).unwrap();
        one.target.unwrap_or_else(|| panic!("{}", one.reason))
    };
    let found = target(&f);
    assert_eq!(pnpm_installs(&f), both("ready"));
    let note = "Frees little, because its files stay in pnpm's store.";
    assert_eq!(found.note, Some(note));
    // Only the files that the store doesn't have count.
    let (mut own, mut linked) = ((0, 0), (0, 0));
    for e in disk::manifest(&f.tree.path.join(top)).unwrap().entries {
        let m = f.tree.path.join(top).join(&e.relative);
        let m = m.symlink_metadata().unwrap();
        if m.is_file() {
            let sum = if m.nlink() > 1 { &mut linked } else { &mut own };
            *sum = (sum.0 + 1, sum.1 + m.blocks() * 512);
        }
    }
    assert!(linked.0 > 500 && linked.1 > 10_000_000, "{linked:?}");
    assert_eq!(found.bytes, own.1, "{own:?}");
    // Another checkout that installs the same packages changes nothing here,
    // also not for someone who is about to remove the whole worktree.
    let seen = |f: &Fixture| (f.inspect().stamp.unwrap(), f.inspect().usage.latest);
    let before = seen(&f);
    linked_elsewhere(&home, "other");
    assert!(target(&f) == found);
    assert_eq!(seen(&f), before);

    // A file with a name anywhere else keeps the install.
    let tree = f.tree.path.clone();
    let index = "node_modules/.pnpm/vue@3.5.22/node_modules/vue/index.js";
    let index = f.tree.path.join(index);
    let aside = f.tree.repo.join("aside");
    fs::rename(&index, &aside).unwrap();
    let mine = f.tree.repo.join("mine.js");
    shell("cp", &[Path::new("-a"), &aside, &mine]);
    fs::hard_link(&mine, &index).unwrap();
    assert_eq!(f.install_reason(top), "shared_store");
    fs::remove_file(&index).unwrap();
    fs::rename(&aside, &index).unwrap();
    assert_eq!(f.install_reason(top), "ready");
    for file in ["node_modules/.modules.yaml", "node_modules/.bin/vite"] {
        let file = f.tree.path.join(file);
        if file.exists() {
            fs::hard_link(&file, &aside).unwrap();
            assert_eq!(f.install_reason(top), "unsafe_entry");
            fs::remove_file(&aside).unwrap();
        }
    }
    // A package's own script can give one of the store's files another name.
    let again = index.with_file_name("Index.js");
    fs::hard_link(&index, &again).unwrap();
    assert_eq!(f.install_reason(top), "ready");
    fs::remove_file(&again).unwrap();
    // The home folder can be behind a link.
    let real = home.with_file_name("real-home");
    fs::rename(&home, &real).unwrap();
    symlink(&real, &home).unwrap();
    assert_eq!(f.install_reason(top), "ready");
    fs::remove_file(&home).unwrap();
    fs::rename(&real, &home).unwrap();
    // Without the store's list nothing shows that they are its files.
    let list = home.join("v11/index.db");
    fs::rename(&list, &aside).unwrap();
    assert_eq!(f.install_reason(top), "shared_store");
    fs::rename(&aside, &list).unwrap();

    // It goes, also when the cleanup stopped partway and someone finishes it.
    let kept = || disk::manifest(&home).unwrap().digest;
    let before = kept();
    let found = target(&f);
    interrupt(&mut f, found);
    maintenance::restore(&mut f.j, "R000001", f.now).unwrap();
    f.j.data.pins.clear();
    assert_eq!(pnpm_installs(&f), both("ready"));
    let found = target(&f);
    maintenance::clean(&mut f.j, &[found], Method::Permanent, 3, &Idle, f.now).unwrap();
    assert_eq!(f.j.data.receipts[1].phase, Phase::Removed);
    assert!(!f.tree.path.join(top).exists());
    assert_eq!(kept(), before);

    let Some(mut f) = Fixture::pnpm() else {
        return;
    };
    // A store in the install goes with it, so it doesn't keep the file.
    let index = f.tree.path.join(index.strip_prefix(&tree).unwrap());
    let mine = f.tree.repo.join("mine.js");
    fs::hard_link(&index, &mine).unwrap();
    assert_eq!(f.install_reason(top), "shared_store");
    // Also when only a link outside leads to the store's files.
    let own = f.tree.path.join("node_modules/.pnpm-store");
    let outside = f.tree.repo.parent().unwrap().join("linked");
    fs::create_dir_all(outside.join("v11")).unwrap();
    for name in ["index.db", "index.db-wal", "files"] {
        let from = own.join("v11").join(name);
        if from.exists() {
            symlink_or_copy(&from, &outside.join("v11").join(name));
        }
    }
    f.store_moved(&own, &outside);
    assert_eq!(f.install_reason(top), "shared_store");
    f.store_moved(&outside, &own);
    fs::remove_file(&mine).unwrap();
    assert_eq!(f.install_reason(top), "ready");
    let home = f.store_at_home();
    let found = target(&f);
    interrupt(&mut f, found);
    maintenance::discard(&mut f.j, "R000001", &Idle, f.now).unwrap();
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    assert!(home.join("v11/index.db").is_file());
}
/// A pnpm install with anything that pnpm didn't leave there keeps the
/// worktree, and the check says why.
#[test]
fn a_changed_pnpm_install_keeps_its_worktree_and_says_why() {
    let Some(f) = Fixture::pnpm() else {
        return;
    };
    let (top, web) = ("node_modules", "packages/web/node_modules");
    let reason = |path: &str| {
        let installs = pnpm_installs(&f);
        let found = installs.into_iter().find(|(p, _)| p == path);
        found.unwrap_or_else(|| panic!("{path}")).1
    };
    assert_eq!(pnpm_installs(&f), both("ready"));
    // A package's file edited after the install.
    let vue = f
        .tree
        .path
        .join("node_modules/.pnpm/vue@3.5.22/node_modules/vue");
    edited(&vue.join("index.js"), "module.exports = {}", || {
        assert_eq!(reason(top), "later_writes")
    });
    // Files that pnpm doesn't make. They look old, so only their names and
    // places give them away.
    for (path, file) in [
        (top, "node_modules/notes.txt"),
        (top, "node_modules/.pnpm/notes.txt"),
        (web, "packages/web/node_modules/notes.txt"),
        (web, "packages/web/node_modules/vue-copy/index.js"),
    ] {
        age(&f.put(file, "mine"));
        assert_eq!(reason(path), "unknown_package", "{file}");
        fs::remove_file(f.tree.path.join(file)).unwrap();
    }
    // A package names its folders as it likes, such as `dist/db` for its
    // database code. A file named like local data still keeps the install.
    fs::create_dir(vue.join("dist/db")).unwrap();
    assert_eq!(reason(top), "ready");
    fs::remove_dir(vue.join("dist/db")).unwrap();
    let data = f.put(
        "node_modules/.pnpm/vue@3.5.22/node_modules/vue/dist/notes.db",
        "mine",
    );
    age(&data);
    assert_eq!(reason(top), "sensitive_file");
    fs::remove_file(&data).unwrap();
    // It can also ship a sample of its settings, which real ones aren't. The
    // store's index says that this package has none.
    let nested = "node_modules/.pnpm/vue@3.5.22/node_modules/vue/dist/package.json";
    let samples = |shipped: &str| {
        age(&f.put(nested, "{}"));
        for (name, expected) in [
            (".env.sample", shipped),
            (".env", "sensitive_file"),
            ("dist/.env.sample", "sensitive_file"),
            ("../.env.sample", "sensitive_file"),
        ] {
            let file = format!("node_modules/.pnpm/vue@3.5.22/node_modules/vue/{name}");
            let found = f.install_reason_with(top, &file, "KEY=");
            assert_eq!(found, expected, "{name}");
        }
        fs::remove_file(f.tree.path.join(nested)).unwrap();
    };
    samples("changed_package");
    // A write in the second the install ended, after pnpm's record.
    let index = vue.join("index.js");
    let lock = f.tree.path.join("node_modules/.pnpm/lock.yaml");
    let end = lock.metadata().unwrap().modified().unwrap();
    let before = index.metadata().unwrap().modified().unwrap();
    let set = |at: SystemTime| {
        let file = fs::File::options().write(true).open(&index).unwrap();
        file.set_modified(at).unwrap();
    };
    set(end + Duration::from_nanos(1));
    assert_eq!(reason(top), "later_writes");
    set(end);
    assert_eq!(reason(top), "ready");
    set(before);
    // A link to anything but a package of the install or a project of the
    // workspace.
    let link = f.tree.path.join("packages/web/node_modules/elsewhere");
    for target in [
        "../../../../outside",
        "../src",
        "/etc",
        "../../util/index.js",
    ] {
        symlink(target, &link).unwrap();
        assert_eq!(reason(web), "unsafe_entry", "{target}");
        fs::remove_file(&link).unwrap();
    }
    // A command that runs another file than the one its package names.
    let shim = f.tree.path.join("packages/web/node_modules/.bin/vite");
    let text = fs::read_to_string(&shim).unwrap();
    let other = text.replace("vite/bin/vite.js", "vite/package.json");
    assert_ne!(text, other);
    edited(&shim, &other, || assert_eq!(reason(web), "unsafe_entry"));

    // A package that pnpm installed with another download than the one the
    // lockfile Git tracks names. The copy pnpm keeps of what it installed
    // says so, as it would after an install from an older lockfile.
    let lock = f.tree.path.join("node_modules/.pnpm/lock.yaml");
    let text = fs::read_to_string(&lock).unwrap();
    let vue_line = "  vue@3.5.22:\n    resolution: {integrity: sha512-";
    let other = text.replace(vue_line, &format!("{vue_line}0"));
    assert_ne!(text, other);
    edited(&lock, &other, || {
        assert_eq!(pnpm_installs(&f), both("lock_mismatch"))
    });

    // Without pnpm's record nothing shows what the install holds.
    let record = f.tree.path.join("node_modules/.modules.yaml");
    let aside = f.tree.repo.join("aside");
    fs::rename(&record, &aside).unwrap();
    assert_eq!(pnpm_installs(&f), both("missing_install_record"));
    fs::rename(&aside, &record).unwrap();

    // The record can name a store in the home folder while an earlier install
    // left its own here.
    let text = fs::read_to_string(&record).unwrap();
    let store = f.tree.path.join("node_modules/.pnpm-store");
    let home = text.replace(store.to_str().unwrap(), "/home/dev/.local/share/pnpm/store");
    assert_ne!(text, home);
    kept_time(&record, &home);
    assert_eq!(pnpm_installs(&f), both("ready"));
    // That store isn't there, so nothing says what the package holds.
    samples("ready");
    // Only pnpm's own files count as such a store. One that other checkouts
    // link into notes where they are, and has to stay for them.
    for file in [
        "notes.txt",
        "v11/notes.txt",
        "v11/files/00/notes.txt",
        "v11/projects/2d953e471efed0cb732b74bb72fed43c",
        "mine/files/index.js",
    ] {
        let file = format!("node_modules/.pnpm-store/{file}");
        let reason = f.install_reason_with(top, &file, "mine");
        assert_eq!(reason, "unknown_package", "{file}");
    }
    fs::remove_dir_all(&store).unwrap();
    assert_eq!(pnpm_installs(&f), both("ready"));
}
/// The index of pnpm's store lists every file of a package. One that isn't
/// there keeps the install, however old it looks, and so does one of another
/// size. Without an answer from the store, place and time have to do, and the
/// person who chooses the install is told.
#[test]
fn a_file_that_the_pnpm_store_does_not_list_keeps_the_install() {
    let Some(mut f) = Fixture::pnpm() else {
        return;
    };
    let top = "node_modules";
    let vue = "node_modules/.pnpm/vue@3.5.22/node_modules/vue";
    // What the check says about the install, and what it couldn't tell.
    let found = || {
        let mut outputs = f.downloads().outputs.into_iter();
        let one = outputs.find(|o| o.path == Path::new(top)).unwrap();
        (one.reason, one.target.and_then(|t| t.note))
    };
    let ready = ("ready".to_string(), None);
    let changed = ("changed_package".to_string(), None);
    let unsure = Some("pnpm's store couldn't confirm every file. Reinstalling may need downloads.");
    // The version that the sample project asks for, which updates change.
    let about = fs::read(f.tree.path.join("node_modules/vite/package.json")).unwrap();
    let about: serde_json::Value = serde_json::from_slice(&about).unwrap();
    let vite = format!("vite@{}", about["version"].as_str().unwrap());
    let script = format!("node_modules/.pnpm/{vite}/node_modules/vite/bin/vite.js");
    let script = f.tree.path.join(script);
    // Someone's own file with an old date, and a listed one of another size.
    let refused = || {
        for (file, text) in [("notes.txt", "mine"), ("dist/mine/index.js", "mine")] {
            let file = f.put(&format!("{vue}/{file}"), text);
            age(&file);
            assert_eq!(found(), changed, "{}", file.display());
            fs::remove_file(&file).unwrap();
        }
        // Python writes one by itself, so nobody gets blamed for it.
        let python = f.put(&format!("{vue}/x.cpython-313.pyc"), "mine");
        age(&python);
        assert_eq!(found(), ("unconfirmed_packages".into(), None));
        fs::remove_file(&python).unwrap();
        let listed = f.tree.path.join(vue).join("index.js");
        let before = fs::read_to_string(&listed).unwrap();
        kept_time(&listed, &format!("{before}// mine\n"));
        assert_eq!(found(), changed);
        kept_time(&listed, &before);
        // One with a listed name in other letters, which is another file here.
        let other = f.put(&format!("{vue}/Index.js"), &"m".repeat(before.len()));
        age(&other);
        assert_eq!(found(), changed);
        fs::remove_file(&other).unwrap();
        // Commands are pnpm's own, once they look like it.
        let command = f.put(&format!("{vue}/node_modules/.bin/mine"), "mine");
        age(&command);
        assert_eq!(found(), changed);
        let shim = "#!/bin/sh\nexec node\n# cmd-shim-target=../../index.js\n";
        kept_time(&command, shim);
        assert_eq!(found(), ready);
        fs::remove_file(&command).unwrap();
        // A script that is a byte shorter than the store's.
        let before = fs::read_to_string(&script).unwrap();
        kept_time(&script, &before[..before.len() - 1]);
        assert_eq!(found(), changed);
        kept_time(&script, &before);
        assert_eq!(found(), ready);
    };
    // The store in the install.
    assert_eq!(found(), ready);
    refused();
    // Earlier versions of pnpm take the Windows line ending off a script's
    // first line, and the store keeps the script as it was.
    let before = fs::read_to_string(&script).unwrap();
    assert!(before.starts_with("#!"));
    let own = f.tree.path.join("node_modules/.pnpm-store");
    let files = walkdir::WalkDir::new(own.join("v11/files")).into_iter();
    let same = |p: &PathBuf| p.is_file() && fs::read(p).unwrap() == before.as_bytes();
    let kept = files.map(|e| e.unwrap().into_path()).find(same).unwrap();
    fs::remove_file(&kept).unwrap();
    let windows = before.replacen('\n', "\r\n", 1);
    fs::write(&kept, &windows[..before.len()]).unwrap();
    age(&kept);
    let shorter = &before[..before.len() - 1];
    kept_time(&script, shorter);
    assert_eq!(found(), ready);
    // Any other script of that size is someone's.
    kept_time(&script, &format!("#!{}", "x".repeat(shorter.len() - 2)));
    assert_eq!(found(), changed);
    kept_time(&script, &before);
    fs::remove_file(&kept).unwrap();
    fs::hard_link(&script, &kept).unwrap();
    assert_eq!(found(), ready);
    // A patch can explain a changed file only in the package that it is for. When
    // pnpm has no record of it, nobody can tell.
    let listed = f.tree.path.join(vue).join("index.js");
    let before = fs::read_to_string(&listed).unwrap();
    kept_time(&listed, &format!("{before}// patched\n"));
    let lock = f.tree.path.join("node_modules/.pnpm/lock.yaml");
    let text = fs::read_to_string(&lock).unwrap();
    for (package, expected) in [
        (&*vite, changed.clone()),
        ("vue@3.5.22", ("unconfirmed_packages".into(), None)),
    ] {
        let patch = format!("\n\npatchedDependencies:\n  {package}: 01ab\n");
        kept_time(&lock, &format!("{}{patch}", text.trim_end()));
        assert_eq!(found(), expected, "{package}");
    }
    kept_time(&lock, &text);
    kept_time(&listed, &before);
    assert_eq!(found(), ready);

    // The store in the home folder, where the check only reads it.
    let home = f.tree.repo.parent().unwrap().join("home");
    shell("cp", &[Path::new("-a"), &own, &home]);
    fs::remove_dir_all(&own).unwrap();
    let record = f.tree.path.join("node_modules/.modules.yaml");
    let text = fs::read_to_string(&record).unwrap();
    let moved = text.replace(own.to_str().unwrap(), home.to_str().unwrap());
    assert_ne!(text, moved);
    kept_time(&record, &moved);
    let store = || disk::manifest(&home).unwrap().digest;
    let before = store();
    assert_eq!(found(), ready);
    refused();
    assert_eq!(store(), before);

    // An index that can't be read, or that is gone.
    let index = home.join("v11/index.db");
    kept_time(&index, "not a database");
    assert_eq!(found(), ("ready".into(), unsure));
    fs::remove_dir_all(&home).unwrap();
    assert_eq!(found(), ("ready".into(), unsure));
    let old = f.put(&format!("{vue}/notes.txt"), "mine");
    age(&old);
    assert_eq!(found(), ("ready".into(), unsure));
    // What cleaning it leaves behind says so too.
    let mut outputs = f.downloads().outputs.into_iter();
    let one = outputs.find(|o| o.path == Path::new(top)).unwrap();
    let target = one.target.unwrap();
    // Whoever approved it while the store could still confirm every file didn't
    // agree to that. They can choose it again.
    let mut before = target.clone();
    before.note = None;
    let again = "Botmop can't confirm every file. Choose it again to clean it";
    let approved = std::slice::from_ref(&before);
    let log = maintenance::clean(&mut f.j, approved, Method::Permanent, 3, &Idle, f.now).unwrap();
    assert!(
        log[0].starts_with("Held ") && log[0].ends_with(again),
        "{log:?}"
    );
    let provider = Local {
        merged: 0,
        failed: AtomicBool::new(true),
    };
    let said = "node_modules · Botmop couldn't confirm every file in node_modules";
    // The same for one that waits for its apps, also in a later run.
    for (one, said) in [(before, again), (target, said)] {
        assert!(f.j.data.receipts.is_empty());
        maintenance::queue(&mut f.j, vec![one], Method::Permanent, 3, f.now).unwrap();
        f.j.data = journal::load(&f.j.dir).unwrap();
        let log = maintenance::run(&mut f.j, &Idle, &provider, f.now).unwrap();
        assert!(log[0].ends_with(said), "{log:?}");
        assert!(f.j.data.queue.is_empty());
    }
    assert_eq!(f.j.data.receipts[0].unsure, [PathBuf::from(top)]);
}
/// pnpm leaves the packages of earlier installs in place for a while, and
/// neither lockfile lists them. They go with the install, unless the project
/// still uses one or someone changed one.
#[test]
fn packages_from_an_earlier_pnpm_install_go_with_the_newer_one() {
    let Some(mut f) = Fixture::pnpm_at("pnpm-earlier") else {
        return;
    };
    let (top, web) = ("node_modules", "packages/web/node_modules");
    let earlier = "node_modules/.pnpm/vue@3.5.21/node_modules/vue";
    let stored = "node_modules/.pnpm-store/v11/links/@/vue/3.5.21";
    let lock = f.tree.path.join("node_modules/.pnpm/lock.yaml");
    let text = fs::read_to_string(&lock).unwrap();
    assert!(text.contains("vue@3.5.22:") && !text.contains("vue@3.5.21"));
    for left in [earlier, stored] {
        assert!(f.tree.path.join(left).is_dir(), "{left}");
    }
    assert_eq!(pnpm_installs(&f), both("ready"));

    // Someone's file beside or in an earlier package.
    let hash = fs::read_dir(f.tree.path.join(stored)).unwrap().next();
    let hash = hash.unwrap().unwrap().file_name().into_string().unwrap();
    for file in [
        "node_modules/.pnpm/vue@3.5.21/notes.txt".into(),
        "node_modules/.pnpm/vue@3.5.21/node_modules/notes.txt".into(),
        "node_modules/.pnpm/mine@1.0.0/notes.txt".into(),
        format!("{stored}/notes.txt"),
        format!("{stored}/{hash}/notes.txt"),
        format!("{stored}/{hash}/node_modules/mine/index.js"),
    ] {
        let reason = f.install_reason_with(top, &file, "mine");
        assert_eq!(reason, "unknown_package", "{file}");
    }
    for package in [
        earlier.to_string(),
        format!("{stored}/{hash}/node_modules/vue"),
    ] {
        let reason = f.install_reason_with(top, &format!("{package}/notes.txt"), "mine");
        assert_eq!(reason, "changed_package", "{package}");
    }
    for file in [
        format!("{earlier}/index.js"),
        format!("{stored}/{hash}/node_modules/vue/index.js"),
    ] {
        edited(&f.tree.path.join(&file), "mine", || {
            assert_eq!(f.install_reason(top), "later_writes", "{file}")
        });
    }
    // A link in the store to anything but a package there.
    let link = f
        .tree
        .path
        .join(stored)
        .join(&hash)
        .join("node_modules/other");
    for to in ["../../../../../../../../../packages/util", "/elsewhere"] {
        symlink(to, &link).unwrap();
        assert_eq!(f.install_reason(top), "unsafe_entry", "{to}");
        fs::remove_file(&link).unwrap();
    }
    // A folder that holds another package than its name says.
    let package = f.tree.path.join(earlier).join("package.json");
    let before = fs::read_to_string(&package).unwrap();
    let other = before.replace(r#""version": "3.5.21""#, r#""version": "3.5.20""#);
    assert_ne!(before, other);
    kept_time(&package, &other);
    assert_eq!(f.install_reason(top), "installed_version");
    kept_time(&package, &before);

    // A project that still uses an earlier package isn't up to date, and
    // neither is a command that runs one.
    let link = f.tree.path.join(web).join("vue");
    let to = fs::read_link(&link).unwrap();
    let old = to.to_str().unwrap().replace("vue@3.5.22", "vue@3.5.21");
    assert_ne!(to, Path::new(&old));
    fs::remove_file(&link).unwrap();
    symlink(&old, &link).unwrap();
    assert_eq!(f.install_reason(web), "lock_mismatch");
    fs::remove_file(&link).unwrap();
    symlink(&to, &link).unwrap();
    let hoisted = f.tree.path.join("node_modules/.pnpm/node_modules/mine");
    symlink("../vue@3.5.21/node_modules/vue", &hoisted).unwrap();
    assert_eq!(f.install_reason(top), "lock_mismatch");
    fs::remove_file(&hoisted).unwrap();

    // Only one of the lockfiles lists it, so the install isn't the one that
    // the project asks for.
    let entry = "packages:\n\n  vue@3.5.21:\n    resolution: {integrity: sha512-AAAA}\n";
    let listed = text.replacen("packages:\n", entry, 1);
    assert_ne!(text, listed);
    let tracked = f.tree.path.join("pnpm-lock.yaml");
    let ours = fs::read_to_string(&tracked).unwrap();
    kept_time(&lock, &listed);
    assert_eq!(f.install_reason(top), "lock_mismatch");
    kept_time(&lock, &text);
    kept_time(&tracked, &ours.replacen("packages:\n", entry, 1));
    git(&f.tree.path, &["commit", "-am", "List an earlier package"]);
    f.tree = f.tree.refresh().unwrap();
    assert_eq!(f.install_reason(top), "lock_mismatch");
}
/// A project's install holds links to the workspace's packages and to its
/// other projects. Cleaning it removes the links and nothing they lead to.
#[test]
fn cleaning_a_pnpm_install_leaves_what_its_links_lead_to() {
    let Some(mut f) = Fixture::pnpm() else {
        return;
    };
    let targets = |f: &Fixture, rel: &str| -> Vec<Target> {
        let row = f.downloads();
        let found = row.outputs.into_iter().filter_map(|o| o.target);
        found.filter(|t| t.rel == Path::new(rel)).collect()
    };
    let web = targets(&f, "packages/web/node_modules");
    let log = maintenance::clean(&mut f.j, &web, Method::Permanent, 3, &Idle, f.now).unwrap();
    assert!(log[0].contains("Removed"), "{log:?}");
    assert!(!f.tree.path.join("packages/web/node_modules").exists());
    assert!(f.tree.path.join("packages/util/index.js").is_file());
    let vue = "node_modules/.pnpm/vue@3.5.22/node_modules/vue/package.json";
    assert!(f.tree.path.join(vue).is_file());

    let top = targets(&f, "node_modules");
    let log = maintenance::clean(&mut f.j, &top, Method::Permanent, 3, &Idle, f.now).unwrap();
    assert!(log[0].contains("Removed"), "{log:?}");
    assert!(!f.tree.path.join("node_modules").exists());
    assert!(f.tree.path.join("packages/util/index.js").is_file());
    assert!(f.tree.path.join("pnpm-lock.yaml").is_file());
    f.tree.check().unwrap();

    // Chosen together, the workspace's install comes first in a list sorted
    // by size. The project's still goes first, while its check can read the
    // workspace's record.
    let Some(mut f) = Fixture::pnpm() else {
        return;
    };
    let mut chosen = targets(&f, "node_modules");
    chosen.extend(targets(&f, "packages/web/node_modules"));
    let log = maintenance::clean(&mut f.j, &chosen, Method::Permanent, 3, &Idle, f.now).unwrap();
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(log[0].contains("Removed") && log[0].ends_with("packages/web/node_modules"));
    assert!(log[1].contains("Removed") && log[1].ends_with("/node_modules"));
    assert!(!f.tree.path.join("node_modules").exists());
    assert!(!f.tree.path.join("packages/web/node_modules").exists());
    f.tree.check().unwrap();
}
/// pnpm's record of the scripts it ran across the workspace goes with the
/// install. Anything else in its folder keeps the install.
#[test]
fn pnpm_records_of_script_runs_go_with_the_install() {
    let Some(f) = Fixture::pnpm() else {
        return;
    };
    let runs = "node_modules/.pnpm-task-run-state-v1";
    let names: Vec<String> = fs::read_dir(f.tree.path.join(runs))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    // A run that finished, one that stopped, and the last of them.
    for ending in ["latest.json", ".finished", ".jsonl", ".published"] {
        assert!(names.iter().any(|n| n.ends_with(ending)), "{names:?}");
    }
    assert_eq!(pnpm_installs(&f), both("ready"));
    let stopped = names.iter().find(|n| n.ends_with(".jsonl")).unwrap();
    let record = fs::read_to_string(f.tree.path.join(runs).join(stopped)).unwrap();
    assert_eq!(record.lines().count(), 2, "{record}");
    let finished = names.iter().find(|n| n.ends_with(".finished")).unwrap();
    let other = stopped.replace(".jsonl", ".lock");
    for (name, content) in [
        ("notes.txt", "mine"),
        ("latest.json", r#"{"version":2}"#),
        (finished.as_str(), "mine"),
        (stopped.as_str(), &format!("{record}mine\n")),
        (
            stopped.as_str(),
            &record.replace(r#""version":1"#, r#""version":2"#),
        ),
        (other.as_str(), ""),
    ] {
        let file = format!("{runs}/{name}");
        let reason = f.install_reason_with("node_modules", &file, content);
        assert_eq!(reason, "unknown_package", "{name}");
    }
    assert_eq!(pnpm_installs(&f), both("ready"));
}
/// What Miniflare saves from Cloudflare about where a request comes from,
/// shaped as it writes it.
const CF: &str = r#"{"httpProtocol":"HTTP/1.1","colo":"DFW","asn":395747,"country":"US","city":"Austin","timezone":"America/Chicago","tlsVersion":"TLSv1.3","clientTcpRtt":0}"#;
/// The copy of a config file that Vite bundles and then deletes.
const VITE_CONFIG: &str = "vite.config.ts.timestamp-1794327793457-fe66f43231c428.mjs";
/// Files that Vite and Miniflare leave in an install after it go with it,
/// in a project that lists the tool. Anything else there keeps it.
#[test]
fn files_vite_and_miniflare_leave_in_an_install_go_with_it() {
    let Some(mut f) = Fixture::pnpm() else {
        return;
    };
    for path in ["node_modules", "packages/web/node_modules"] {
        // Written after the install, and empty, as when Vite stopped while
        // writing it.
        let left = f.put(&format!("{path}/.vite-temp/{VITE_CONFIG}"), "");
        assert_eq!(f.install_reason(path), "ready", "{path}");
        for other in [
            "notes.mjs",
            "vite.config.ts.mjs",
            "app.ts.timestamp-1-a.mjs",
        ] {
            let file = format!("{path}/.vite-temp/{other}");
            let reason = f.install_reason_with(path, &file, "");
            assert_eq!(reason, "unknown_package", "{other}");
        }
        fs::remove_file(left).unwrap();
    }
    // Miniflare's file needs a project that lists it or Wrangler.
    let cf = "node_modules/.mf/cf.json";
    assert_eq!(
        f.install_reason_with("node_modules", cf, CF),
        "unknown_producer"
    );
    f.put(
        "packages/worker/package.json",
        r#"{"name":"@sample/worker","private":true,"devDependencies":{"wrangler":"4.0.0"}}"#,
    );
    git(&f.tree.path, &["add", "packages/worker"]);
    git(&f.tree.path, &["commit", "-m", "A worker"]);
    f.tree = f.tree.refresh().unwrap();
    f.put(cf, CF);
    assert_eq!(f.install_reason("node_modules"), "ready");
    for (file, content) in [
        (cf, r#"{"colo":"DFW"}"#),
        (cf, "mine"),
        ("node_modules/.mf/notes.json", "{}"),
    ] {
        let reason = f.install_reason_with("node_modules", file, content);
        assert!(
            ["unknown_cache_file", "unknown_package"].contains(&reason.as_str()),
            "{file}: {reason}"
        );
    }
    // Cleaning the install takes them with it.
    f.put(&format!("node_modules/.vite-temp/{VITE_CONFIG}"), "");
    let row = f.downloads();
    let top = row.outputs.into_iter().filter_map(|o| o.target);
    let top: Vec<_> = top.filter(|t| t.rel == Path::new("node_modules")).collect();
    let log = maintenance::clean(&mut f.j, &top, Method::Permanent, 3, &Idle, f.now).unwrap();
    assert!(log[0].contains("Removed"), "{log:?}");
    assert!(!f.tree.path.join("node_modules").exists());

    // npm installs, the same way.
    let Some(f) = Fixture::real("app", &["node_modules"]) else {
        return;
    };
    let config = format!(
        "node_modules/.vite-temp/{}",
        VITE_CONFIG.replace(".ts.", ".js.")
    );
    f.put(&config, "export default {}");
    assert_eq!(f.install_reason("node_modules"), "ready");
    let other = "node_modules/.vite-temp/notes.mjs";
    assert_eq!(
        f.install_reason_with("node_modules", other, ""),
        "unknown_package"
    );
    assert_eq!(
        f.install_reason_with("node_modules", cf, CF),
        "unknown_producer"
    );
    // The docs sample lists only VitePress, which brings its own Vite.
    let Some(f) = Fixture::real("docs", &["node_modules"]) else {
        return;
    };
    assert_eq!(
        f.install_reason_with("node_modules", &config, ""),
        "unknown_producer"
    );
}
/// An install whose packages are in a store that checkouts share holds only
/// links into it. It goes when they lead to packages that both lockfiles
/// list, and the store stays as it was.
#[test]
fn a_pnpm_install_with_a_shared_store_goes_and_the_store_stays() {
    let Some(mut f) = Fixture::shared() else {
        return;
    };
    let (top, web) = ("node_modules", "packages/web/node_modules");
    assert_eq!(pnpm_installs(&f), both("ready"));
    let store = f.tree.repo.join(".pnpm-store/v11/links");
    let vue = fs::read_link(f.tree.path.join(web).join("vue")).unwrap();
    let vue = vue.to_str().unwrap().to_string();
    assert!(
        vue.contains("/.pnpm-store/v11/links/@/vue/3.5.22/"),
        "{vue}"
    );

    // A package in the store that the lockfiles don't list.
    let hash = "0".repeat(64);
    let unlisted = store.join(format!("@/left-pad/1.3.0/{hash}/node_modules/left-pad"));
    fs::create_dir_all(&unlisted).unwrap();
    fs::write(
        unlisted.join("package.json"),
        r#"{"name":"left-pad","version":"1.3.0"}"#,
    )
    .unwrap();
    let up = "../../../../../app/.pnpm-store/v11/links";
    for (target, reason) in [
        (
            format!("{up}/@/left-pad/1.3.0/{hash}/node_modules/left-pad"),
            "lock_mismatch",
        ),
        // A place in the store where it has no package.
        (
            format!("{up}/@/vue/3.5.22/{hash}/node_modules/vue"),
            "shared_store",
        ),
        (format!("{up}/@/left-pad/1.3.0/{hash}"), "unsafe_entry"),
        (format!("{up}/../files"), "unsafe_entry"),
    ] {
        let link = f.tree.path.join(web).join("extra");
        symlink(&target, &link).unwrap();
        assert_eq!(f.install_reason(web), reason, "{target}");
        fs::remove_file(&link).unwrap();
    }
    fs::remove_dir_all(store.join("@/left-pad")).unwrap();
    // A command that runs a file elsewhere.
    let shim = f.tree.path.join(web).join(".bin/vite");
    let text = fs::read_to_string(&shim).unwrap();
    let line = text.lines().last().unwrap();
    let other = text.replace(line, "# cmd-shim-target=/usr/bin/env");
    edited(&shim, &other, || {
        assert_eq!(f.install_reason(web), "unsafe_entry")
    });
    // A record that names the store's packages somewhere else.
    let record = f.tree.path.join("node_modules/.modules.yaml");
    let text = fs::read_to_string(&record).unwrap();
    let moved = text.replace("v11/links", "v11/elsewhere");
    assert_ne!(text, moved);
    edited(&record, &moved, || {
        assert_eq!(pnpm_installs(&f), both("shared_store"))
    });

    // Cleaning both removes only the links, commands and records.
    let listing = |dir: &Path| -> Vec<(PathBuf, i64)> {
        let mut found = vec![];
        for e in walkdir::WalkDir::new(dir).sort_by_file_name() {
            let e = e.unwrap();
            let m = e.path().symlink_metadata().unwrap();
            found.push((e.path().to_owned(), m.mtime()));
        }
        found
    };
    let before = listing(&store);
    assert!(before.len() > 100, "{}", before.len());
    let row = f.downloads();
    let targets: Vec<_> = row.outputs.into_iter().filter_map(|o| o.target).collect();
    let targets: Vec<_> = targets
        .into_iter()
        .filter(|t| t.kind == Kind::Npm)
        .collect();
    assert_eq!(targets.len(), 2, "{targets:?}");
    let log = maintenance::clean(&mut f.j, &targets, Method::Permanent, 3, &Idle, f.now).unwrap();
    assert!(log.iter().all(|l| l.contains("Removed")), "{log:?}");
    assert!(!f.tree.path.join(top).exists());
    assert!(!f.tree.path.join(web).exists());
    assert_eq!(listing(&store), before);
    f.tree.check().unwrap();
}
/// A browser folder copied from the main checkout names that checkout's
/// Playwright. It goes when the main checkout has its own folder in the same
/// place that names it too, and stays while that checkout may use the copy.
#[test]
fn a_browser_folder_copied_from_another_checkout_can_go() {
    let mut f = Fixture::new();
    let main = f.tree.repo.clone();
    let cache = "node_modules/.cache/playwright";
    let entry = format!("{cache}/.links/7c2e");
    let done = format!("{cache}/chromium-123/INSTALLATION_COMPLETE");
    let index = "node_modules/playwright-core/browsers.json";
    let named = |core: &str| main.join(core).to_str().unwrap().to_string();
    let copy = |core: &str| {
        for root in [&f.tree.path, &main] {
            fs::create_dir_all(root.join(&entry).parent().unwrap()).unwrap();
            fs::write(root.join(&entry), named(core)).unwrap();
        }
    };
    for root in [&f.tree.path, &main] {
        let browser = r#"{"browsers":[{"name":"chromium","revision":"123"}]}"#;
        for (file, content) in [(index, browser), (done.as_str(), "")] {
            fs::create_dir_all(root.join(file).parent().unwrap()).unwrap();
            fs::write(root.join(file), content).unwrap();
        }
    }
    copy("node_modules/playwright-core");
    let opts = Options {
        at: f.now,
        downloads: true,
        kinds: vec![Kind::Browsers],
        ..Default::default()
    };
    let check = |f: &Fixture| {
        let row = inventory::inspect(&f.tree, &opts, &f.j.data, &Activity::default()).unwrap();
        row.outputs[0].clone()
    };
    assert_eq!(check(&f).reason, "ready");
    // The main checkout's Playwright uses a browser that this folder holds
    // and its own folder has no complete copy of.
    let aside = main.join("aside");
    fs::rename(main.join(&done), &aside).unwrap();
    assert_eq!(check(&f).reason, "browser_consumers");
    fs::rename(&aside, main.join(&done)).unwrap();
    // Without its own entry there, the main checkout may use the copy.
    fs::rename(main.join(&entry), &aside).unwrap();
    assert_eq!(check(&f).reason, "browser_consumers");
    fs::rename(&aside, main.join(&entry)).unwrap();
    // An entry for a checkout that has no folder in that place.
    let elsewhere = "/elsewhere/node_modules/playwright-core";
    let stray = f.put(&format!("{cache}/.links/9d1b"), elsewhere);
    assert_eq!(check(&f).reason, "browser_consumers");
    fs::remove_file(stray).unwrap();
    // The main checkout's folder is this one under another name.
    let folder = main.join(cache);
    fs::rename(&folder, &aside).unwrap();
    symlink(f.tree.path.join(cache), &folder).unwrap();
    assert_eq!(check(&f).reason, "browser_consumers");
    fs::remove_file(&folder).unwrap();
    fs::rename(&aside, &folder).unwrap();

    // A worktree that never ran Playwright has none of its own. Then each
    // browser has to be complete in the other folder.
    let core = f.tree.path.join("node_modules/playwright-core");
    let core_aside = f.tree.repo.join("core-aside");
    fs::rename(&core, &core_aside).unwrap();
    assert_eq!(check(&f).reason, "ready");
    // A list of its own that Botmop can't read still keeps the folder.
    let unnamed = r#"{"browsers":[{"revision":"123"}]}"#;
    for list in [unnamed, "not a list"] {
        f.put(index, list);
        assert_eq!(check(&f).reason, "missing_browser_index", "{list}");
    }
    fs::remove_dir_all(&core).unwrap();
    // One that pnpm links to is read where the link leads. This one uses a
    // browser that the main checkout doesn't have.
    let own =
        r#"{"browsers":[{"name":"chromium","revision":"123"},{"name":"firefox","revision":"9"}]}"#;
    let firefox = f.put(&format!("{cache}/firefox-9/INSTALLATION_COMPLETE"), "");
    let packages = f.tree.path.join("node_modules/.pnpm");
    let list =
        "node_modules/.pnpm/playwright-core@1.0.0/node_modules/playwright-core/browsers.json";
    f.put(list, own);
    f.put("node_modules/elsewhere/playwright-core/browsers.json", own);
    let whole = f.tree.path.join(list);
    for (target, reason) in [
        (
            ".pnpm/playwright-core@1.0.0/node_modules/playwright-core",
            "ready",
        ),
        ("elsewhere/playwright-core", "missing_browser_index"),
        (
            whole.parent().unwrap().to_str().unwrap(),
            "missing_browser_index",
        ),
        // pnpm's own place, but nothing is there, so it uses no browser.
        (
            ".pnpm/playwright-core@2.0.0/node_modules/playwright-core",
            "unknown_browser",
        ),
    ] {
        symlink(target, &core).unwrap();
        assert_eq!(check(&f).reason, reason, "{target}");
        fs::remove_file(&core).unwrap();
    }
    symlink(
        ".pnpm/playwright-core@1.0.0/node_modules/playwright-core",
        &core,
    )
    .unwrap();
    f.put(list, "not a list");
    assert_eq!(check(&f).reason, "missing_browser_index");
    fs::remove_file(&core).unwrap();
    fs::remove_dir_all(&packages).unwrap();
    fs::remove_dir_all(f.tree.path.join("node_modules/elsewhere")).unwrap();
    fs::remove_dir_all(firefox.parent().unwrap()).unwrap();
    fs::rename(main.join(&done), &aside).unwrap();
    assert_eq!(check(&f).reason, "browser_consumers");
    fs::rename(&aside, main.join(&done)).unwrap();
    // pnpm keeps Playwright in its own folder of packages. The copy of it
    // that the entry names is gone from the main checkout, so it uses none
    // of these browsers.
    let pnpm_core = "node_modules/.pnpm/playwright-core@1.0.0/node_modules/playwright-core";
    copy(pnpm_core);
    assert_eq!(check(&f).reason, "ready");
    fs::rename(main.join(&done), &aside).unwrap();
    assert_eq!(check(&f).reason, "unknown_browser");
    fs::rename(&aside, main.join(&done)).unwrap();
    // The other folder's browser is a link to this one's.
    let theirs = main.join(cache).join("chromium-123");
    fs::rename(&theirs, &aside).unwrap();
    symlink(f.tree.path.join(cache).join("chromium-123"), &theirs).unwrap();
    assert_eq!(check(&f).reason, "unknown_browser");
    fs::remove_file(&theirs).unwrap();
    fs::rename(&aside, &theirs).unwrap();
    copy("node_modules/.pnpm/playwright-core@1.0.0/node_modules/other");
    assert_eq!(check(&f).reason, "browser_consumers");
    copy(pnpm_core);
    // This worktree's own Playwright, installed with pnpm, uses a browser
    // that the main checkout doesn't have. Botmop reads its list where its
    // entry says, not through the link pnpm makes to it.
    f.put(&format!("{cache}/firefox-9/INSTALLATION_COMPLETE"), "");
    assert_eq!(check(&f).reason, "unknown_browser");
    f.put(&format!("{pnpm_core}/browsers.json"), own);
    symlink(
        ".pnpm/playwright-core@1.0.0/node_modules/playwright-core",
        &core,
    )
    .unwrap();
    let ours = f.tree.path.join(pnpm_core);
    f.put(&format!("{cache}/.links/a1b2"), ours.to_str().unwrap());
    assert_eq!(check(&f).reason, "ready");
    // A list with a browser that has no name.
    let list = ours.join("browsers.json");
    edited(&list, r#"{"browsers":[{"revision":"9"}]}"#, || {
        assert_eq!(check(&f).reason, "missing_browser_index")
    });
    // Playwright names the folder of a browser built for one kind of
    // computer after that kind.
    f.put(
        &format!("{cache}/webkit_mac13_arm64_special-8/INSTALLATION_COMPLETE"),
        "",
    );
    assert_eq!(check(&f).reason, "unknown_browser");
    let special = r#"{"browsers":[{"name":"chromium","revision":"123"},{"name":"firefox","revision":"9"},
        {"name":"webkit","revision":"7","revisionOverrides":{"mac13-arm64":"8"}}]}"#;
    f.put(&format!("{pnpm_core}/browsers.json"), special);
    assert_eq!(check(&f).reason, "ready");
    // The main checkout's Playwright is back. It may use a browser that its
    // own folder has, but not one built for one kind of computer that only
    // this folder has. A list there that Botmop can't read keeps the folder
    // too, with its own reason.
    let theirs = main.join(pnpm_core).join("browsers.json");
    fs::create_dir_all(theirs.parent().unwrap()).unwrap();
    let plain = r#"{"browsers":[{"name":"chromium","revision":"123"}]}"#;
    let needs = r#"{"browsers":[{"name":"chromium","revision":"123"},
        {"name":"webkit","revision":"7","revisionOverrides":{"mac13-arm64":"8"}}]}"#;
    for (list, reason) in [
        (plain, "ready"),
        (needs, "browser_consumers"),
        (unnamed, "missing_browser_index"),
        ("not a list", "missing_browser_index"),
    ] {
        fs::write(&theirs, list).unwrap();
        assert_eq!(check(&f).reason, reason);
    }
    fs::remove_dir_all(main.join("node_modules/.pnpm")).unwrap();

    let target = check(&f).target.unwrap();
    maintenance::clean(&mut f.j, &[target], Method::Permanent, 3, &Idle, f.now).unwrap();
    assert!(!f.tree.path.join(cache).exists());
    assert!(main.join(&done).is_file() && main.join(&entry).is_file());
}
/// The Codex app's own files, and the notes Git leaves when a merge or
/// rebase stops for help, keep a finished worktree, by a rule and by hand,
/// until they are gone.
#[test]
fn codex_files_and_merge_notes_keep_a_finished_worktree() {
    let codex = "The Codex app still manages this worktree";
    let notes = "Git left notes from a merge or rebase that may not be finished";
    for (name, reason) in [
        ("codex-thread.json", codex),
        ("codex-synced-branch.json", codex),
        ("AUTO_MERGE", notes),
        ("MERGE_MSG", notes),
        ("REBASE_HEAD", notes),
    ] {
        let mut f = finished(CODEX);
        let note = f.tree.admin.join(name);
        fs::write(&note, "{}").unwrap();
        for hour in CHECKS {
            let log = check_at(&mut f, &Idle, hour);
            assert!(log.ends_with(reason), "{name}: {log}");
        }
        assert!(f.tree.path.exists() && f.j.data.receipts.is_empty());
        fs::remove_file(&note).unwrap();
        for hour in CHECKS {
            check_at(&mut f, &Idle, 200 + hour);
        }
        assert!(!f.tree.path.exists(), "{name}");

        let mut f = Fixture::new();
        f.site();
        let base = ["update-ref", "refs/remotes/origin/main", "agent/fix"];
        git(&f.tree.repo, &base);
        let plan = f.review().unwrap();
        let note = f.tree.admin.join(name);
        fs::write(&note, "{}").unwrap();
        assert!(f.review().is_none());
        assert_eq!(f.inspect().reasons, [policy_code(reason)]);
        // A file new in Git's folder already makes the review stale.
        let error = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap_err();
        let refused = [reason, "Worktree changed since review"];
        assert!(
            refused.contains(&error.to_string().as_str()),
            "{name}: {error}"
        );
        assert!(
            f.tree.path.exists() && f.j.data.receipts.is_empty(),
            "{name}"
        );
        fs::remove_file(&note).unwrap();
        let plan = f.review().unwrap();
        maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
        assert!(!f.tree.path.exists(), "{name}");
    }
}
/// The code a screen shows as one of these sentences.
fn policy_code(reason: &str) -> &'static str {
    if reason.starts_with("The Codex app") {
        "codex_app"
    } else {
        "git_notes"
    }
}
#[test]
fn real_offline_app_builds_are_cleaned_but_handwritten_workers_are_not() {
    let Some(mut f) = Fixture::real("offline", &[]) else {
        return;
    };
    let read = |file: &str| fs::read_to_string(f.tree.path.join(file)).unwrap();
    for dist in ["dist", "dist-test"] {
        assert_eq!(f.reason(dist), "ready", "{dist}");
        let worker = read(&format!("{dist}/sw.js"));
        let start = read(&format!("{dist}/registerSW.js"));
        let index = read(&format!("{dist}/index.html"));
        let bundle = index.split('"').find(|s| s.starts_with("/assets/"));
        let bundle = bundle.unwrap().trim_start_matches('/');
        for (file, content) in [
            (
                "sw.js",
                "self.addEventListener('fetch', () => {})".to_owned(),
            ),
            ("sw.js", format!("const files = ['{bundle}']")),
            // A real one from an earlier build.
            ("sw.js", worker.replace(bundle, "assets/index-0ldBu1ld.js")),
            (
                "sw.js",
                format!(r#"{worker}[{{url:"assets/gone-0ldBu1ld.js",revision:null}}]"#),
            ),
            ("sw.js.map", "notes".into()),
            ("registerSW.js", format!("{start}\nnotes()")),
            ("registerSW.js", start.replace("/sw.js", "/mine.js")),
            ("workbox-a.js", "define([], () => 'workbox:core:')".into()),
            (
                "workbox-0123abcd.js",
                "define([], () => 'workbox:core:')".into(),
            ),
            ("notes.js", "notes()".into()),
            ("notes.js.map", r#"{"version":3,"mappings":""}"#.into()),
            ("extra/sw.js", worker.clone()),
        ] {
            let path = format!("{dist}/{file}");
            assert_eq!(
                f.reason_with(dist, &path, &content),
                "unexpected_build_entry",
                "{path}: {content:.80}"
            );
            let _ = fs::remove_dir(f.tree.path.join(dist).join("extra"));
        }
        assert_eq!(f.reason(dist), "ready", "{dist}");
    }

    let worker = read("dist/sw.js");
    let runtime = worker.split("./").nth(1).unwrap();
    let runtime = format!("{}.js", runtime.split('"').next().unwrap());
    let link = format!("//# sourceMappingURL={runtime}.map");
    assert!(read(&format!("dist/{runtime}")).contains(&link));
    assert_eq!(
        f.reason_with(
            "dist",
            &format!("dist/{runtime}"),
            &format!("define([], notes)\n{link}")
        ),
        "unexpected_build_entry"
    );

    let page = f.tree.path.join("dist/index.html");
    let last = f.tree.path.join("dist/sw.js");
    around_the_end(&page, &last, &|| f.reason("dist"));
    fs::write(&page, read("dist/index.html")).unwrap();
    assert_eq!(f.reason("dist"), "later_writes");
    let extra = f.put("dist/extra/notes.txt", "extra");
    assert_eq!(f.reason("dist"), "later_writes");
    fs::remove_file(extra).unwrap();
    assert!(
        f.inspect()
            .outputs
            .iter()
            .find(|o| o.path == Path::new("dist"))
            .unwrap()
            .review
            .is_none()
    );
    age(&page);

    // Without the plugin, nothing explains the same files.
    let package = read("package.json");
    let plain = package.replace("vite-plugin-pwa", "another-plugin");
    f.put("package.json", &plain);
    git(&f.tree.path, &["commit", "-am", "Remove the plugin"]);
    f.tree = f.tree.refresh().unwrap();
    assert_eq!(f.reason("dist"), "unexpected_build_entry");
    f.put("package.json", &package);
    git(&f.tree.path, &["commit", "-am", "Add the plugin"]);
    f.tree = f.tree.refresh().unwrap();

    // A worker that differs from a tracked original in `public` is an edited
    // copy of that file. The files it lists don't make it the plugin's.
    f.put("public/sw.js", "self.addEventListener('fetch', () => {})");
    git(&f.tree.path, &["add", "public"]);
    git(&f.tree.path, &["commit", "-m", "Add a worker"]);
    f.tree = f.tree.refresh().unwrap();
    for dist in ["dist", "dist-test"] {
        assert_eq!(f.reason(dist), "unexpected_build_entry", "{dist}");
    }
    git(&f.tree.path, &["rm", "-q", "public/sw.js"]);
    git(&f.tree.path, &["commit", "-m", "Remove the worker"]);
    f.tree = f.tree.refresh().unwrap();
    for dist in ["dist", "dist-test"] {
        assert_eq!(f.reason(dist), "ready", "{dist}");
    }

    let outputs = f.inspect().outputs.into_iter();
    let targets: Vec<_> = outputs.filter_map(|o| o.target).collect();
    assert_eq!(targets.len(), 2);
    maintenance::clean(&mut f.j, &targets, Method::Permanent, 3, &Idle, f.now).unwrap();
    assert!(!f.tree.path.join("dist").exists());
    assert!(!f.tree.path.join("dist-test").exists());
    assert!(f.tree.path.join("src/sw.js").is_file());
    f.tree.check().unwrap();
}
#[test]
fn real_vitepress_output_is_cleaned_without_touching_the_source() {
    let Some(mut f) = Fixture::real("docs", &[]) else {
        return;
    };
    let dist = "docs/.vitepress/dist";
    assert_eq!(f.reason(dist), "ready");
    for file in [
        "guide/Draft.html",
        "humans.txt",
        "assets/chunks/notes.abcd1234.js",
    ] {
        let path = format!("{dist}/{file}");
        assert_eq!(
            f.reason_with(dist, &path, "keep"),
            "unexpected_build_entry",
            "{file}"
        );
    }
    let copy = f.tree.path.join(dist).join("humans.txt");
    let last = f.tree.path.join(dist).join("hashmap.json");
    around_the_end(&copy, &last, &|| f.reason(dist));
    fs::write(&copy, fs::read(&copy).unwrap()).unwrap();
    assert_eq!(f.reason(dist), "later_writes");
    age(&copy);
    let target = f.target();
    maintenance::clean(&mut f.j, &[target], Method::Permanent, 3, &Idle, f.now).unwrap();
    assert!(!f.tree.path.join(dist).exists());
    assert!(f.tree.path.join("docs/guide/Start.md").is_file());
    f.tree.check().unwrap();
}
/// What `swift build`, `swift test` and `swift run` leave beside a package
/// that has a dependency, a prebuilt tool and a build plugin.
#[test]
fn real_swift_build_folder_is_cleaned_without_touching_the_source() {
    // Swift 6.4's build system, the one before it, and a build that keeps
    // SwiftPM's cache and the compiler's inside the folder.
    let caches = [
        "PackageCache/manifests/manifest.db",
        "ModuleCache/modules.timestamp",
    ];
    for (project, built) in [
        ("swift", &["out"][..]),
        ("swift-native", &["build.db"]),
        ("swift-caches", &caches),
    ] {
        let Some(f) = Fixture::swift(project) else {
            return;
        };
        for made in built {
            let made = f.tree.path.join(".build").join(made);
            assert!(made.exists(), "{project} was built another way");
        }
        swift_build_folder_is_cleaned(f);
    }
}
/// A build can keep two caches in the folder: the modules a compiler has
/// compiled, and SwiftPM's database and copies of repositories.
#[test]
fn swift_build_folder_takes_only_cache_files_in_a_cache() {
    let Some(f) = Fixture::swift("swift-caches") else {
        return;
    };
    let build = f.tree.path.join(".build");
    assert_eq!(f.reason(".build"), "ready");
    let copy = build.join("PackageCache/repositories");
    let copied = fs::read_dir(&copy).unwrap().count();
    assert_eq!(copied, 2, "a dependency did not come through the cache");
    // Any other file makes the folder something Botmop doesn't know, also
    // one named like SwiftPM's own database.
    for file in [
        ".build/ModuleCache/notes.txt",
        ".build/ModuleCache/notes.timestamp",
        ".build/ModuleCache/notes.sqlite",
        ".build/PackageCache/notes.txt",
        ".build/PackageCache/manifests/notes.db",
        ".build/PackageCache/repositories/notes.txt",
    ] {
        let reason = f.reason_with(".build", file, "kept");
        assert_eq!(reason, "unexpected_build_entry", "{file}");
    }
    // SwiftPM's database is its own only in its cache.
    let elsewhere = ".build/out/manifests/manifest.db";
    assert_eq!(f.reason_with(".build", elsewhere, "kept"), "sensitive_file");
    assert_eq!(f.reason(".build"), "ready");
    // A compiled module is a file, one folder down at most.
    let deeper = build.join("ModuleCache/ABC123/deeper");
    fs::create_dir_all(&deeper).unwrap();
    assert_eq!(f.reason(".build"), "unexpected_build_entry");
    fs::remove_dir(&deeper).unwrap();
    assert_eq!(f.reason(".build"), "ready");
    // SwiftPM's copy of a dependency's repository holds what Git keeps in
    // one, and nothing else.
    let names = fs::read_dir(&copy).unwrap();
    let mut names = names.map(|name| name.unwrap().file_name().into_string().unwrap());
    let name = names.find(|name| name.starts_with("swift-dep-")).unwrap();
    for file in ["notes.txt", "secrets.json", "refs/heads/notes"] {
        let file = format!(".build/PackageCache/repositories/{name}/{file}");
        let reason = f.reason_with(".build", &file, "kept");
        assert_eq!(reason, "unexpected_build_entry", "{file}");
    }
    // It has the name of the copy the dependency uses, and the name alone
    // doesn't make it that dependency's. It has to match the other, file for
    // file: no file of its own and none with other contents, also where the
    // name and the size are those of a file of commits in the other.
    let commit = git_output(&build.join("checkouts/swift-dep"), &["rev-parse", "HEAD"]);
    let packs = fs::read_dir(copy.join(&name).join("objects/pack")).unwrap();
    let packs = packs.map(|pack| pack.unwrap().file_name().into_string().unwrap());
    let pack = { packs }.find(|pack| pack.ends_with(".pack")).unwrap();
    let pack = format!("objects/pack/{pack}");
    let size = fs::metadata(copy.join(&name).join(&pack)).unwrap().len();
    let filler = "x".repeat(size as usize);
    for (file, content) in [
        ("description", "Notes that someone keeps here.\n"),
        ("refs/heads/extra", commit.as_str()),
        (pack.as_str(), filler.as_str()),
    ] {
        let file = format!(".build/PackageCache/repositories/{name}/{file}");
        let reason = f.reason_with(".build", &file, content);
        assert_eq!(reason, "unexpected_build_entry", "{file}");
    }
    // Another repository under that name is not the dependency's either.
    let (cached, aside) = (copy.join(&name), f.tree.repo.join("cached"));
    shell("mv", &[&cached, &aside]);
    git(&copy, &["init", "--quiet", "--bare", &name]);
    age_all(&cached);
    assert_eq!(f.reason(".build"), "unexpected_build_entry");
    fs::remove_dir_all(&cached).unwrap();
    shell("mv", &[&aside, &cached]);
    assert_eq!(f.reason(".build"), "ready");
    // A second copy with a name of the same kind is no dependency's, and
    // neither is a repository that the record doesn't name.
    let twin = copy.join("swift-dep-deadbeef");
    shell("cp", &[Path::new("-a"), &copy.join(&name), &twin]);
    assert_eq!(f.reason(".build"), "unexpected_build_entry");
    fs::remove_dir_all(&twin).unwrap();
    assert_eq!(f.reason(".build"), "ready");
    age(&f.put(
        ".build/PackageCache/repositories/mine-0a1b2c3d/HEAD",
        "ref: refs/heads/main",
    ));
    assert_eq!(f.reason(".build"), "unexpected_build_entry");
}
/// Git answers for a dependency's files. Its own folders there hold only what
/// Git keeps in a repository, and only a copy that a dependency uses counts.
#[test]
fn swift_dependency_repositories_hold_only_what_git_keeps() {
    let Some(f) = Fixture::swift("swift") else {
        return;
    };
    let build = f.tree.path.join(".build");
    assert_eq!(f.reason(".build"), "ready");
    let line = fs::read_to_string(f.tree.path.join(SWIFT_LENDER)).unwrap();
    let copy = Path::new(line.trim_end()).parent().unwrap();
    assert_eq!(copy.parent(), Some(&*build.join("repositories")));
    let name = copy.file_name().unwrap().to_str().unwrap();
    let checkout = ".build/checkouts/swift-dep/.git";
    let repository = format!(".build/repositories/{name}");
    for file in [
        // Not a name Git uses.
        format!("{checkout}/secrets.json"),
        format!("{checkout}/notes.txt"),
        format!("{repository}/notes.txt"),
        format!("{repository}/secrets.json"),
        format!("{repository}/objects/pack/notes.txt"),
        // A hook that is switched on, a file that is named like one that is
        // switched off, and settings Git reads from there.
        format!("{checkout}/hooks/pre-commit"),
        format!("{checkout}/hooks/secrets.json.sample"),
        format!("{repository}/hooks/notes.sample"),
        format!("{checkout}/info/attributes"),
        // Git's own note of the commit that is checked out holds its name.
        format!("{checkout}/HEAD"),
        format!("{repository}/HEAD"),
        // Not a branch or its log: the file holds no commit's name.
        format!("{checkout}/refs/heads/notes"),
        format!("{checkout}/logs/refs/heads/notes"),
        format!("{repository}/refs/heads/notes"),
        // A copy has no files checked out, so no list of them, and it
        // borrows no commits.
        format!("{repository}/index"),
        format!("{repository}/objects/info/alternates"),
    ] {
        let reason = f.reason_with(".build", &file, "kept");
        assert_eq!(reason, "unexpected_build_entry", "{file}");
    }
    // A branch is a file that holds a commit's name.
    let commit = git_output(&build.join("checkouts/swift-dep"), &["rev-parse", "HEAD"]);
    let branch = format!("{repository}/refs/heads/extra");
    assert_eq!(f.reason_with(".build", &branch, &commit), "ready");

    // A second copy with a name of the same kind is no dependency's: no
    // checkout borrows from it.
    let twin = build.join("repositories/swift-dep-deadbeef");
    shell("cp", &[Path::new("-a"), copy, &twin]);
    assert_eq!(f.reason(".build"), "unexpected_build_entry");
    // Nor is the copy it was built with, once the checkout borrows from the
    // other one or from outside the folder.
    let lender = f.tree.path.join(SWIFT_LENDER);
    rewrite(&lender, &format!("{}/objects\n", twin.display()));
    assert_eq!(f.reason(".build"), "unexpected_build_entry");
    let outside = f.tree.repo.join("elsewhere");
    shell("mv", &[&twin, &outside]);
    rewrite(&lender, &format!("{}/objects\n", outside.display()));
    assert_eq!(f.reason(".build"), "changed_checkout");
    rewrite(&lender, &line);
    assert_eq!(f.reason(".build"), "ready");
}
/// A submodule is a repository of its own inside a dependency, and stores its
/// own commits. It gets the checks the dependency gets, so whatever someone
/// does in it keeps the folder, also once SwiftPM has run again.
#[test]
fn swift_dependency_submodule_holds_the_folder_once_it_is_changed() {
    let Some(f) = Fixture::swift("swift") else {
        return;
    };
    let build = f.tree.path.join(".build");
    let wrap = build.join("checkouts/swift-wrap");
    let code = wrap.join(SWIFT_SUBMODULE);
    let inner = code.join("deps/inner");
    let store = wrap.join(SWIFT_SUBMODULE_STORE);
    assert!(inner.join("inner.h").is_file(), "not fetched");
    // SwiftPM updated the submodule, which stored its new commits as files of
    // their own. Its own submodule was fetched without its history.
    let own = |name: &str| name.len() == 2;
    let stored = fs::read_dir(store.join("objects")).unwrap();
    let mut stored = stored.map(|e| e.unwrap().file_name().into_string().unwrap());
    assert!(stored.any(|name| own(&name)), "no update");
    assert!(store.join("modules/deps/inner/shallow").is_file());
    let pin = git_output(&code, &["rev-parse", "HEAD"]).trim().to_owned();
    let tagged = git_output(&code, &["branch", "--all", "--contains", "1.0.1"]);
    assert_eq!(tagged, "", "the patch is on a branch");
    // Git had to ask the server for that one's commit by its name.
    let named = git_output(&inner, &["branch", "--remotes", "--contains", "HEAD"]);
    assert_eq!(named, "", "the commit is on a branch");
    assert_eq!(f.reason(".build"), "ready");

    // SwiftPM leaves these files read-only. Whoever works in them changes that.
    shell("chmod", &[Path::new("-R"), Path::new("u+w"), &wrap]);
    let write = |path: &Path, content: &str| fs::write(path, content).unwrap();
    let commit = |dir: &Path| git(dir, &["commit", "--quiet", "--all", "-m", "Local work"]);
    let back = |dir: &Path, to: &str| git(dir, &["checkout", "--quiet", "--detach", to]);
    // Without the message Git keeps of it, only Git's logs name such a commit.
    let forget = |store: &Path| fs::remove_file(store.join("COMMIT_EDITMSG")).unwrap();
    let leave_out = |inner: &Path| {
        fs::remove_dir_all(store.join("modules")).unwrap();
        fs::remove_dir_all(inner).unwrap();
        fs::create_dir(inner).unwrap();
    };
    let mine = f.tree.repo.join("mine");
    git(&f.tree.repo, &["init", "--quiet", "mine"]);
    git(&mine, &["commit", "--quiet", "--allow-empty", "-m", "Mine"]);
    git(&mine, &["tag", "mine"]);
    let changes: [(&str, &str, &dyn Fn()); 30] = [
        ("nothing", "ready", &|| {}),
        ("a file added", "changed_checkout", &|| {
            write(&code.join("notes.txt"), "kept")
        }),
        ("a file edited", "changed_checkout", &|| {
            write(&code.join("code.c"), "int wrapped(void) { return 3; }")
        }),
        ("a file deleted", "changed_checkout", &|| {
            fs::remove_file(code.join("code.c")).unwrap()
        }),
        ("a file added one deeper", "changed_checkout", &|| {
            write(&inner.join("notes.txt"), "kept")
        }),
        ("a commit", "changed_checkout", &|| {
            write(&code.join("code.c"), "int wrapped(void) { return 3; }");
            commit(&code);
        }),
        // The files are as SwiftPM left them. The commit is still there.
        ("a commit left behind", "changed_checkout", &|| {
            write(&code.join("code.c"), "int wrapped(void) { return 3; }");
            commit(&code);
            back(&code, &pin);
            forget(&store);
        }),
        (
            "a commit left behind with a tag",
            "changed_checkout",
            &|| {
                write(&code.join("code.c"), "int wrapped(void) { return 3; }");
                commit(&code);
                git(&code, &["tag", "mine"]);
                back(&code, &pin);
                git(&code, &["gc", "--quiet"]);
                forget(&store);
            },
        ),
        (
            "a commit left behind one deeper",
            "changed_checkout",
            &|| {
                let was = git_output(&inner, &["rev-parse", "HEAD"]);
                write(&inner.join("inner.h"), "#define WRAPPED 3");
                commit(&inner);
                back(&inner, was.trim());
                git(&inner, &["gc", "--quiet"]);
                forget(&store.join("modules/deps/inner"));
            },
        ),
        ("a stash", "changed_checkout", &|| {
            write(&code.join("code.c"), "int wrapped(void) { return 3; }");
            git(&code, &["stash", "--quiet"]);
        }),
        ("a file staged once", "changed_checkout", &|| {
            write(&code.join("notes.txt"), "kept");
            git(&code, &["add", "notes.txt"]);
            git(&code, &["reset", "--quiet"]);
            fs::remove_file(code.join("notes.txt")).unwrap();
        }),
        // This tidies up tags and leaves the branches where they are.
        ("a commit under a packed tag", "changed_checkout", &|| {
            write(&code.join("code.c"), "int wrapped(void) { return 3; }");
            commit(&code);
            git(&code, &["tag", "mine"]);
            back(&code, &pin);
            git(&code, &["pack-refs"]);
            // This writes a file that the clone wrote after the list.
            git(&code, &["remote", "set-head", "origin", "main"]);
            forget(&store);
        }),
        ("a file kept under a tag", "changed_checkout", &|| {
            let notes = f.tree.repo.join("notes.txt");
            write(&notes, "kept");
            let store = ["hash-object", "-w", notes.to_str().unwrap()];
            let id = git_output(&code, &store);
            git(&code, &["tag", "mine", id.trim()]);
        }),
        // Git moves what was staged into a pack when it tidies up.
        ("a file staged once and packed", "changed_checkout", &|| {
            write(&code.join("notes.txt"), "kept");
            git(&code, &["add", "notes.txt"]);
            git(&code, &["repack", "-a", "-d", "--quiet"]);
            git(&code, &["reset", "--quiet"]);
            fs::remove_file(code.join("notes.txt")).unwrap();
        }),
        // The server's branch went back, so it may not have the commit in use.
        ("a commit the server dropped", "changed_checkout", &|| {
            let main = "refs/remotes/origin/main";
            let fetched = ["update-ref", "-m", "fetch origin: forced-update"];
            git(&code, &[&fetched[..], &[main, "1.0.0^{commit}"]].concat());
        }),
        (
            "a commit with no word from the server",
            "changed_checkout",
            &|| fs::remove_file(store.join("modules/deps/inner/FETCH_HEAD")).unwrap(),
        ),
        // Work that was fetched, but not from the submodule's server.
        ("a branch from another place", "changed_checkout", &|| {
            git(&code, &["remote", "add", "mine", mine.to_str().unwrap()]);
            git(&code, &["fetch", "--quiet", "--no-tags", "mine"]);
        }),
        (
            "another place's branch as the server's",
            "changed_checkout",
            &|| {
                let branch = "+HEAD:refs/remotes/origin/mine";
                git(&code, &["fetch", "--quiet", mine.to_str().unwrap(), branch]);
            },
        ),
        (
            "a branch that fetches from another place",
            "changed_checkout",
            &|| {
                let into = "+refs/heads/*:refs/remotes/origin/mine/*";
                git(&code, &["checkout", "--quiet", "-B", "main"]);
                git(
                    &code,
                    &["config", "remote.mine.url", mine.to_str().unwrap()],
                );
                git(&code, &["config", "remote.mine.fetch", into]);
                git(&code, &["config", "branch.main.remote", "mine"]);
                git(&code, &["fetch", "--quiet"]);
            },
        ),
        ("a tag from another place", "changed_checkout", &|| {
            let tag = "refs/tags/mine:refs/tags/mine";
            git(&code, &["fetch", "--quiet", mine.to_str().unwrap(), tag]);
        }),
        ("another address", "changed_checkout", &|| {
            let origin = ["config", "remote.origin.url", mine.to_str().unwrap()];
            git(&code, &origin)
        }),
        // The dependency's own commit names another one.
        ("another commit", "changed_checkout", &|| {
            back(&code, "1.0.0")
        }),
        // An edit that Git was told not to look for.
        ("a hidden edit", "changed_checkout", &|| {
            git(&code, &["update-index", "--skip-worktree", "code.c"]);
            write(&code.join("code.c"), "int wrapped(void) { return 3; }");
        }),
        ("a filter", "changed_checkout", &|| {
            git(&code, &["config", "filter.sample.clean", "cat"])
        }),
        ("a file in Git's folder", "unexpected_build_entry", &|| {
            write(&store.join("notes.txt"), "kept")
        }),
        ("a hook", "unexpected_build_entry", &|| {
            write(&store.join("modules/deps/inner/hooks/pre-commit"), "true")
        }),
        // A place for a submodule that has none.
        ("a file beside it", "unexpected_build_entry", &|| {
            write(&wrap.join(".git/modules/notes.txt"), "kept")
        }),
        // A dependency can say that a submodule is not to be fetched. Its
        // folder is empty then, and Git doesn't mention a file put there.
        ("a submodule left out", "ready", &|| leave_out(&inner)),
        ("a file in its place", "changed_checkout", &|| {
            leave_out(&inner);
            write(&inner.join("notes.txt"), "kept");
        }),
        // Git doesn't mention a repository among the files either.
        ("a repository", "unexpected_build_entry", &|| {
            git(&code.join("deps"), &["init", "--quiet"])
        }),
    ];
    let aside = f.tree.repo.join("aside");
    let marker = build.join("CACHEDIR.TAG");
    let written = fs::read(&marker).unwrap();
    for (change, reason, make) in changes {
        shell("cp", &[Path::new("-a"), &wrap, &aside]);
        make();
        // SwiftPM runs again and rewrites its marker.
        fs::write(&marker, &written).unwrap();
        assert_eq!(f.reason(".build"), reason, "{change}");
        fs::remove_dir_all(&wrap).unwrap();
        shell("mv", &[&aside, &wrap]);
        assert_eq!(f.reason(".build"), "ready", "{change}, undone");
    }
}
/// Git doesn't mention a repository that someone made in one of a dependency's
/// own folders, and the commits in it are nowhere else.
#[test]
fn swift_dependency_with_a_repository_in_one_of_its_folders_stays() {
    let Some(f) = Fixture::swift("swift") else {
        return;
    };
    let checkout = f.tree.path.join(".build/checkouts/swift-dep");
    let sources = checkout.join("Sources");
    git(&sources, &["init", "--quiet"]);
    git(&sources, &["add", "."]);
    git(&sources, &["commit", "--quiet", "-m", "Local work"]);
    age_all_locked(&sources.join(".git"));
    let listed = ["--no-optional-locks", "status", "--porcelain", "--ignored"];
    assert_eq!(git_output(&checkout, &listed), "", "Git mentions it");
    assert_eq!(f.reason(".build"), "unexpected_build_entry");
}
/// Git is asked whether a dependency is unchanged. Its repository's own
/// settings can't make Git look away from an edit or start a program.
#[test]
fn swift_dependency_cannot_hide_an_edit_or_start_a_program() {
    let Some(f) = Fixture::swift("swift") else {
        return;
    };
    let checkout = f.tree.path.join(".build/checkouts/swift-dep");
    let (settings, index) = (checkout.join(".git/config"), checkout.join(".git/index"));
    let clean = |checkout: &Path| {
        let listed = git_output(checkout, &["--no-optional-locks", "status", "--porcelain"]);
        listed.is_empty()
    };
    assert_eq!(f.reason(".build"), "ready");

    // The dependency names a filter for its notes. Someone sets one up in
    // the checkout, and Git would run it to read a file that looks changed.
    let notes = checkout.join("NOTES.txt");
    let ran = f.tree.repo.join("ran");
    let filter = format!("sh -c 'touch {}; cat'", ran.display());
    git(&checkout, &["config", "filter.sample.clean", &filter]);
    age_locked(&settings);
    age_locked(&notes);
    assert_eq!(f.reason(".build"), "changed_checkout");
    assert!(!ran.exists(), "Botmop ran the dependency's filter");
    // Git itself does run it.
    assert!(clean(&checkout) && ran.exists());
    git(&checkout, &["config", "--unset", "filter.sample.clean"]);
    age_locked(&settings);
    age_locked(&index);
    assert_eq!(f.reason(".build"), "ready");

    // Git can be told not to look at a file again. An edit to it then
    // passes as no change.
    let source = checkout.join("Sources/Dep/Dep.swift");
    let written = fs::read_to_string(&source).unwrap();
    for (hide, show) in [
        ("--assume-unchanged", "--no-assume-unchanged"),
        ("--skip-worktree", "--no-skip-worktree"),
    ] {
        git(&checkout, &["update-index", hide, "Sources/Dep/Dep.swift"]);
        age_locked(&index);
        rewrite(&source, "public func greeting() -> String { \"edited\" }\n");
        assert!(clean(&checkout), "{hide}: Git reports the edit");
        assert_eq!(f.reason(".build"), "changed_checkout", "{hide}");
        rewrite(&source, &written);
        git(&checkout, &["update-index", show, "Sources/Dep/Dep.swift"]);
        age_locked(&index);
        assert_eq!(f.reason(".build"), "ready", "{hide}");
    }

    // The checkout's settings can also have Git compare less.
    let written = swapped(&checkout, "Sources/Dep/Dep.swift");
    age_locked(&settings);
    age_locked(&index);
    assert!(clean(&checkout), "Git reports the edit");
    assert_eq!(f.reason(".build"), "changed_checkout");
    rewrite(&source, &written);
    assert_eq!(f.reason(".build"), "ready");
}
#[test]
fn git_settings_that_compare_less_hide_no_edit() {
    let f = Fixture::new();
    let status = ["--no-optional-locks", "status", "--porcelain"];
    f.tree.check().unwrap();
    let written = swapped(&f.tree.path, ".gitignore");
    assert_eq!(git_output(&f.tree.path, &status), "");
    let error = f.tree.check().unwrap_err();
    assert_eq!(error.to_string(), "local_changes");
    // The settings alone keep nothing.
    rewrite(&f.tree.path.join(".gitignore"), &written);
    f.tree.check().unwrap();
}
/// A dependency's repository counts as part of the build folder only while
/// that folder passes as SwiftPM's. Otherwise it is a repository Botmop can't
/// see into, and it holds the worktree's other folders back too.
#[test]
fn swift_dependency_holds_the_worktree_while_its_build_folder_does_not_pass() {
    let Some(f) = Fixture::swift("swift") else {
        return;
    };
    // The same whether or not a filter leaves the build folder out.
    let others = |f: &Fixture| {
        let options = Options {
            at: f.now,
            kinds: vec![Kind::Vite],
            ..Default::default()
        };
        let row = inventory::inspect(&f.tree, &options, &f.j.data, &Activity::default());
        row.unwrap().reasons
    };
    assert!(f.inspect().reasons.is_empty());
    assert!(others(&f).is_empty());

    let late = f.put(".build/out/Products/notes.txt", "kept");
    assert_eq!(f.inspect().reasons, [NESTED]);
    assert_eq!(others(&f), [NESTED]);
    // The folder's own row still says what keeps it.
    assert_eq!(f.reason(".build"), "later_writes");
    fs::remove_file(late).unwrap();
    assert!(f.inspect().reasons.is_empty());

    // A copy of a built worktree borrows from the one it was copied from.
    let Some(copied) = Fixture::real("swift", &[]) else {
        return;
    };
    assert_eq!(copied.reason(".build"), "changed_checkout");
    assert_eq!(copied.inspect().reasons, [NESTED]);
}
/// Make a bare repository with one commit that is in no other repository.
/// Every file in it looks older than any build or install.
fn bare_repository(at: &Path) -> String {
    fs::create_dir_all(at.parent().unwrap()).unwrap();
    let place = at.to_str().unwrap();
    git(at.parent().unwrap(), &["init", "--quiet", "--bare", place]);
    let tree = git_output(at, &["hash-object", "-t", "tree", "-w", "/dev/null"]);
    let by = [
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=f@example.invalid",
    ];
    let write = ["commit-tree", tree.trim(), "-m", "Only here"];
    let commit = git_output(at, &[&by[..], &write].concat());
    let commit = commit.trim().to_owned();
    git(at, &["update-ref", "refs/heads/main", &commit]);
    age_all_locked(at);
    commit
}
const NESTED: &str = "nested_repository";
/// A repository needs no `.git` around it. Its commits can be nowhere else, so
/// it keeps the worktree and says the same as one with a `.git` folder.
#[test]
fn a_bare_repository_anywhere_inside_keeps_the_worktree() {
    let mut f = Fixture::new();
    let exclude = f.tree.repo.join(".git/info/exclude");
    fs::write(exclude, "cache/\n").unwrap();
    f.site();
    f.put("cache/notes.txt", "made again by a script");
    assert!(f.inspect().reasons.is_empty() && f.review().is_some());

    let clone = f.put("cache/clone/.git/HEAD", "ref: refs/heads/main");
    assert_eq!(f.inspect().reasons, [NESTED]);
    assert_eq!(f.reason("dist"), NESTED);
    fs::remove_dir_all(clone.ancestors().nth(2).unwrap()).unwrap();

    // In an ignored folder, in a build folder and right at the top.
    for place in ["cache/mirror", "cache", "dist/assets/mirror", "dist"] {
        let plan = f.review().unwrap_or_else(|| panic!("before {place}"));
        let target = f.target();
        let mirror = f.tree.path.join(place);
        let aside = f.tree.repo.join("aside");
        if mirror.exists() {
            fs::rename(&mirror, &aside).unwrap();
        }
        let commit = bare_repository(&mirror);
        assert_eq!(f.inspect().reasons, [NESTED], "{place}");
        assert_eq!(f.reason("dist"), NESTED, "{place}");
        assert!(f.review().is_none(), "{place}");
        // It can also come after the review.
        let gone = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now);
        assert!(gone.is_err(), "{place}");
        if place.starts_with("dist") {
            let log = maintenance::clean(&mut f.j, &[target], Method::Permanent, 3, &Idle, f.now);
            assert!(log.unwrap()[0].contains("Skipped"), "{place}");
        }
        assert!(f.j.data.receipts.is_empty());
        let kept = git_output(&mirror, &["log", "--format=%H %s", "main"]);
        assert_eq!(kept.trim(), format!("{commit} Only here"), "{place}");
        fs::remove_dir_all(&mirror).unwrap();
        if aside.exists() {
            fs::rename(&aside, &mirror).unwrap();
        }
    }
    assert!(f.review().is_some());
}
/// An install can be made again, but a repository that someone made in it
/// can't, however old it is. That goes for each package manager.
#[test]
fn a_bare_repository_in_an_install_keeps_it() {
    let npm = || Fixture::real("app", &["node_modules"]);
    let vue = "node_modules/.pnpm/vue@3.5.22/node_modules/vue";
    for (f, package) in [(npm(), "node_modules/vite"), (Fixture::pnpm(), vue)] {
        let Some(f) = f else { return };
        let package = f.tree.path.join(package);
        assert!(package.is_dir());
        assert_eq!(f.install_reason("node_modules"), "ready");
        for mirror in ["mirror", "dist/mirror"] {
            let mirror = package.join(mirror);
            bare_repository(&mirror);
            assert_eq!(f.install_reason("node_modules"), NESTED);
            // The check of the folder alone says so too. Cleaning runs it
            // again right before anything moves.
            let folder = Path::new("node_modules");
            let e = artifact::verify(&f.tree, folder, Kind::Npm).unwrap_err();
            assert_eq!(e.to_string(), NESTED);
            fs::remove_dir_all(&mirror).unwrap();
        }
        assert_eq!(f.install_reason("node_modules"), "ready");
    }
}
/// The sample package in a worktree whose work is on the base branch.
fn finished_swift() -> Option<Fixture> {
    let f = Fixture::swift("swift")?;
    let base = ["update-ref", "refs/remotes/origin/main", "agent/fix"];
    git(&f.tree.repo, &base);
    Some(f)
}
/// A Swift dependency's repository is part of a build folder that passes, so
/// a finished worktree goes whole with it, after one confirmation.
#[test]
fn a_finished_worktree_goes_whole_with_its_swift_build_folder() {
    let Some(mut f) = finished_swift() else {
        return;
    };
    let row = f.inspect();
    assert!(row.reasons.is_empty(), "{:?}", row.reasons);
    assert!(row.finished(&f.tree.history().unwrap().unwrap()));
    assert!(f.tree.path.join(SWIFT_WRAP_LENDER).is_file());

    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    assert!(!f.tree.path.exists() && !f.j.stage(&id).exists());
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    // The next build makes the folder again, so Botmop keeps no copy of it.
    assert!(!f.j.dir.join("copies").join(&id).exists());
    maintenance::restore(&mut f.j, &id, f.now).unwrap();
    assert!(f.tree.path.join("Package.swift").is_file());
    assert!(!f.tree.path.join(".build").exists());
}
/// Whatever keeps the build folder keeps the worktree, and so does a
/// repository anywhere else. Nothing moves, whether it was there at the review
/// or came after it.
#[test]
fn a_finished_worktree_stays_while_its_swift_build_folder_does_not_pass() {
    let Some(mut f) = finished_swift() else {
        return;
    };
    let source = ".build/checkouts/swift-dep/Sources/Dep/Dep.swift";
    let written = fs::read_to_string(f.tree.path.join(source)).unwrap();
    let stray: &[&str] = &[
        // A file SwiftPM doesn't know, one it could have built, and one in a
        // dependency's repository.
        ".build/notes.txt",
        ".build/out/Products/notes.txt",
        ".build/checkouts/swift-dep/.git/notes.txt",
        // A repository outside the folders SwiftPM fetches into, and outside
        // the build folder.
        ".build/out/.git/HEAD",
        "vendor/mine/.git/HEAD",
        source,
    ];
    for file in stray {
        let plan = f.review().unwrap_or_else(|| panic!("before {file}"));
        rewritten(&f.tree.path.join(file), "kept");
        assert!(f.review().is_none(), "{file} at the review");
        let gone = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now);
        assert!(gone.is_err(), "{file} after the review");
        assert!(f.j.data.receipts.is_empty() && f.tree.path.is_dir());
        let path = f.tree.path.join(file);
        match *file == source {
            true => rewrite(&path, &written),
            false => fs::remove_file(&path).unwrap(),
        }
        for folder in [".build/out/.git", "vendor"] {
            fs::remove_dir_all(f.tree.path.join(folder)).ok();
        }
    }
    assert!(f.review().is_some());
}
/// The last look comes once the worktree has moved aside. A dependency still
/// names the old place then, so the build folder can't be checked again as
/// SwiftPM's. Every file in it is compared with the review instead.
#[test]
fn a_change_in_a_swift_build_folder_during_removal_keeps_the_worktree() {
    let dependency = ".build/checkouts/swift-dep";
    for file in [
        ".build/out/Products/notes.txt",
        &format!("{dependency}/Sources/Dep/Dep.swift"),
        &format!("{dependency}/.git/refs/heads/mine"),
        ".build/mine/.git/HEAD",
    ] {
        let Some(mut f) = finished_swift() else {
            return;
        };
        let plan = f.review().unwrap();
        let id = f.j.new_id();
        let staged = f.j.stage(&id);
        let host = During {
            looks: Cell::new(0),
            at: 3,
            act: || rewritten(&staged.join(file), "kept"),
        };
        let e = maintenance::remove_checkout(&mut f.j, plan, &host, f.now).unwrap_err();
        let said = format!("{e:#}");
        assert!(said.contains(&format!("botmop restore {id}")), "{said}");
        assert!(staged.join(file).is_file() && !f.tree.path.exists());

        maintenance::restore(&mut f.j, &id, f.now).unwrap();
        let back = fs::read_to_string(f.tree.path.join(file)).unwrap();
        assert_eq!(back, "kept", "{file}");
        assert!(f.tree.path.join(SWIFT_LENDER).is_file());
    }
}
/// Write a file as someone would, also over a read-only one.
fn rewritten(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::remove_file(path).ok();
    fs::write(path, content).unwrap();
}
fn swift_build_folder_is_cleaned(mut f: Fixture) {
    let row = f.inspect();
    // The dependency's repository inside the folder is checked with it, so
    // the worktree holds no repository Botmop can't see.
    assert!(row.reasons.is_empty(), "{:?}", row.reasons);
    let [output] = &row.outputs[..] else {
        panic!("{row:?}")
    };
    assert_eq!(output.path, Path::new(".build"));
    assert_eq!(
        (output.kind, output.reason.as_str()),
        (Kind::Swift, "ready")
    );
    assert!(output.usage.files > 100, "{:?}", output.usage);
    assert!(output.usage.allocated > 1_000_000, "{:?}", output.usage);
    let fetched = f.tree.path.join(".build/checkouts/swift-dep/.git");
    assert!(fetched.is_dir(), "the dependency was not fetched");
    let submodule = ".build/checkouts/swift-wrap/Sources/Wrap/code/.git";
    assert!(f.tree.path.join(submodule).is_file(), "no submodule");
    // The package's certificate is named like local data. Its copies go.
    assert!(!swift_copies(&f, "cert.pem").is_empty(), "no copy");

    f.clean(".build");
    for kept in [
        "Package.swift",
        "Package.resolved",
        "Sources/Lib/Lib.swift",
        "Sources/Lib/cert.pem",
        "Tool.artifactbundle.zip",
    ] {
        assert!(f.tree.path.join(kept).is_file(), "{kept}");
    }
    f.tree.check().unwrap();
}
/// Where the build system put its copies of one of the package's resources,
/// relative to the worktree.
fn swift_copies(f: &Fixture, name: &str) -> Vec<String> {
    let build = f.tree.path.join(".build");
    let walk = walkdir::WalkDir::new(&build).into_iter();
    let copies = walk.map(Result::unwrap).filter(|e| {
        e.file_type().is_file()
            && e.file_name() == name
            && !e.path().starts_with(build.join("checkouts"))
    });
    let relative = |e: walkdir::DirEntry| {
        let p = e.path().strip_prefix(&f.tree.path).unwrap();
        p.to_str().unwrap().to_owned()
    };
    copies.map(relative).collect()
}
/// A package's resource named like local data goes with the build folder
/// only as an unchanged copy of an original that Git tracks.
#[test]
fn swift_build_folder_takes_a_resource_named_like_local_data_only_as_a_copy() {
    for project in ["swift", "swift-native"] {
        let Some(mut f) = Fixture::swift(project) else {
            return;
        };
        assert_eq!(f.reason(".build"), "ready", "{project}");
        let copies = swift_copies(&f, "cert.pem");
        let [copy, ..] = &copies[..] else {
            panic!("{project}: no copy")
        };
        // An edit that keeps the size, and one that doesn't.
        let original = fs::read_to_string(f.tree.path.join("Sources/Lib/cert.pem")).unwrap();
        let same_size = original.replacen("real", "fake", 1);
        assert_eq!(same_size.len(), original.len());
        for edit in [same_size.as_str(), "edited"] {
            assert_eq!(
                f.reason_with(".build", copy, edit),
                "sensitive_file",
                "{project}: {edit}"
            );
        }
        // A file under such a name that the package has no original for,
        // even with the same contents as one it has.
        let beside = Path::new(copy).with_file_name("fixtures.sqlite");
        let beside = beside.to_str().unwrap();
        assert_eq!(
            f.reason_with(".build", beside, &original),
            "sensitive_file",
            "{project}"
        );
        // Once Git tracks the original under another name, the copy has none.
        let renamed = ["Sources/Lib/cert.pem", "Sources/Lib/cert.txt"];
        git(&f.tree.path, &["mv", renamed[0], renamed[1]]);
        git(&f.tree.path, &["commit", "--quiet", "-m", "Rename"]);
        f.tree = f.tree.refresh().unwrap();
        assert_eq!(f.reason(".build"), "sensitive_file", "{project}");
    }
}
#[test]
fn swift_build_folder_stays_when_a_file_in_it_is_not_from_swiftpm() {
    let Some(f) = Fixture::swift("swift") else {
        return;
    };
    let build = f.tree.path.join(".build");
    assert_eq!(f.reason(".build"), "ready");
    for (file, reason) in [
        // A name SwiftPM doesn't use, and files its record doesn't name.
        (".build/notes.txt", "unexpected_build_entry"),
        (".build/artifacts/notes.txt", "unexpected_build_entry"),
        (".build/checkouts/notes.txt", "unexpected_build_entry"),
        (".build/repositories/notes.txt", "unexpected_build_entry"),
        // Git answers for a dependency: a file added to it or edited in it.
        (".build/checkouts/swift-dep/notes.txt", "changed_checkout"),
        (
            ".build/checkouts/swift-dep/Sources/Dep/Dep.swift",
            "changed_checkout",
        ),
        // Local data, even where the build system writes what it likes.
        (".build/out/Products/app.sqlite", "sensitive_file"),
        (".build/out/.env", "sensitive_file"),
    ] {
        assert_eq!(f.reason_with(".build", file, "kept"), reason, "{file}");
    }
    // Another tool's marker says nothing about SwiftPM.
    let marker = "Signature: 8a477f597d28d172789f06886806bc55\n";
    assert_eq!(
        f.reason_with(".build", ".build/CACHEDIR.TAG", marker),
        "cache_signature"
    );

    // The record says what SwiftPM fetched. Without one nothing is known,
    // one that names no dependency disowns the checkout, and one that names
    // another commit no longer matches it.
    let record = ".build/workspace-state.json";
    let written = fs::read_to_string(f.tree.path.join(record)).unwrap();
    let commit = git_output(&build.join("checkouts/swift-dep"), &["rev-parse", "HEAD"]);
    assert!(written.contains(commit.trim()), "{written}");
    let another = written.replace(commit.trim(), &"0".repeat(40));
    for (content, reason) in [
        ("{}", "no_swift_record"),
        (
            r#"{"object":{"dependencies":[],"artifacts":[]}}"#,
            "unexpected_build_entry",
        ),
        (another.as_str(), "changed_checkout"),
    ] {
        assert_eq!(
            f.reason_with(".build", record, content),
            reason,
            "{content}"
        );
    }

    // A repository SwiftPM didn't fetch, where it keeps the ones it did.
    age(&f.put(".build/checkouts/mine/.git/HEAD", "ref: refs/heads/main"));
    assert_eq!(f.reason(".build"), "unexpected_build_entry");
    fs::remove_dir_all(build.join("checkouts/mine")).unwrap();
    // Anywhere else, a repository is work Botmop can't see into.
    f.put(".build/out/.git/HEAD", "ref: refs/heads/main");
    assert_eq!(f.reason(".build"), NESTED);
    fs::remove_dir_all(build.join("out/.git")).unwrap();
    assert_eq!(f.reason(".build"), "ready");
    // One without that name too, also when it is older than the build.
    let aside = f.tree.repo.join("aside");
    for mine in ["out/mine", "out"] {
        let place = build.join(mine);
        if place.exists() {
            fs::rename(&place, &aside).unwrap();
        }
        git(&build, &["init", "--quiet", "--bare", mine]);
        age_all_locked(&place);
        assert_eq!(f.reason(".build"), "unexpected_build_entry", "{mine}");
        fs::remove_dir_all(&place).unwrap();
        if aside.exists() {
            fs::rename(&aside, &place).unwrap();
        }
        assert_eq!(f.reason(".build"), "ready", "{mine}");
    }

    // A file written after SwiftPM last ran is not from a build, whatever
    // its name. The next SwiftPM command rewrites the marker.
    let late = f.put(".build/out/Products/notes.txt", "kept");
    assert_eq!(f.reason(".build"), "later_writes");
    fs::remove_file(late).unwrap();
    assert_eq!(f.reason(".build"), "ready");
    let marker = build.join("CACHEDIR.TAG");
    fs::write(&marker, fs::read(&marker).unwrap()).unwrap();
    let state = build.join("workspace-state.json");
    around_the_end(&state, &marker, &|| f.reason(".build"));

    // What someone commits or stashes inside a dependency is stored in that
    // checkout alone, and stays there once the files are back as they were
    // and SwiftPM has run again.
    let checkout = build.join("checkouts/swift-dep");
    let work = f.tree.repo.join("work.txt");
    fs::write(&work, "local work").unwrap();
    git(&checkout, &["hash-object", "-w", work.to_str().unwrap()]);
    assert_eq!(f.reason(".build"), "later_writes");
    fs::write(&marker, fs::read(&marker).unwrap()).unwrap();
    assert_eq!(f.reason(".build"), "changed_checkout");
}
#[test]
fn swift_build_folder_keeps_its_links_inside() {
    let Some(f) = Fixture::swift("swift") else {
        return;
    };
    let build = f.tree.path.join(".build");
    let link = build.join("debug");
    let made = fs::read_link(&link).unwrap();
    assert!(made.starts_with("out/Products"), "{made:?}");
    // SwiftPM points `debug` at the latest build. Anywhere else, it is not
    // SwiftPM's link.
    for (target, reason) in [
        ("../Sources", "unsafe_entry"),
        ("/bin", "unsafe_entry"),
        ("checkouts/swift-dep", "unexpected_build_entry"),
    ] {
        fs::remove_file(&link).unwrap();
        symlink(target, &link).unwrap();
        assert_eq!(f.reason(".build"), reason, "{target}");
    }
    fs::remove_file(&link).unwrap();
    symlink(&made, &link).unwrap();
    assert_eq!(f.reason(".build"), "ready");

    // A second name outside the folder keeps a file's contents alive after
    // the folder is gone, so the space isn't the folder's to free.
    let outside = f.tree.repo.join("manifest.pif");
    fs::hard_link(build.join("manifest.pif"), &outside).unwrap();
    assert_eq!(f.reason(".build"), "unsafe_entry");
    fs::remove_file(outside).unwrap();
    assert_eq!(f.reason(".build"), "ready");
}
#[test]
fn swift_build_folder_needs_a_tracked_package_and_an_ignore_rule() {
    let Some(mut f) = Fixture::swift("swift") else {
        return;
    };
    let commit = |f: &mut Fixture, message: &str| {
        git(&f.tree.path, &["commit", "--all", "-m", message]);
        f.tree = f.tree.refresh().unwrap();
    };
    let refusal = |f: &Fixture| {
        let checked = artifact::verify(&f.tree, Path::new(".build"), Kind::Swift);
        checked.unwrap_err().to_string()
    };

    // A file that Git tracks is part of the project.
    git(&f.tree.path, &["add", "--force", ".build/CACHEDIR.TAG"]);
    commit(&mut f, "Keep the marker");
    assert_eq!(f.reason(".build"), "tracked_output");
    git(&f.tree.path, &["rm", "--cached", ".build/CACHEDIR.TAG"]);
    commit(&mut f, "Drop the marker");
    assert_eq!(f.reason(".build"), "ready");

    // Only the project can say that the folder is generated. Until it does,
    // the folder is files nobody has committed.
    f.put(".gitignore", "");
    commit(&mut f, "Stop ignoring the build folder");
    assert_eq!(f.reason(".build"), "local_changes");
    assert_eq!(refusal(&f), "not_ignored");
    f.put(".gitignore", ".build/\n");
    commit(&mut f, "Ignore the build folder");
    assert_eq!(f.reason(".build"), "ready");

    // SwiftPM builds beside a Package.swift. Any other `.build` is unknown.
    git(&f.tree.path, &["mv", "Package.swift", "Manifest.swift"]);
    commit(&mut f, "Rename the package file");
    assert_eq!(f.reason(".build"), "no_swift_package");
    assert_eq!(refusal(&f), "no_swift_package");
}
/// One test, because a program named after an agent is visible to every check
/// that runs at the same time.
#[cfg(target_os = "linux")]
#[test]
fn real_linux_processes_hold_only_the_worktree_they_use() {
    use botmop::git::Owner;
    use std::{
        os::unix::fs::PermissionsExt,
        process::{Child, Stdio},
    };
    /// Tests share one process. When another test starts a program, Linux first
    /// makes a copy of the process, with every file it has open, and the copy
    /// lets go of them once the program starts. A cleanup that has just read a
    /// folder can see such a copy holding it. So look once no copy is left. A
    /// copy made after that holds nothing of this test's, which is only
    /// looking, and a program that stays, such as cat, is seen as before.
    struct Real;
    impl Real {
        fn look() -> Activity {
            // A copy runs this program with the same arguments. A test that
            // starts this program again gives it others.
            let own = fs::read_link("/proc/self/exe").unwrap();
            let args = fs::read("/proc/self/cmdline").unwrap();
            let me = std::process::id();
            let copies = || {
                let mut all = fs::read_dir("/proc").unwrap().filter_map(Result::ok);
                all.any(|e| {
                    let pid: Option<u32> = e.file_name().to_str().and_then(|s| s.parse().ok());
                    pid.is_some_and(|pid| pid != me)
                        && fs::read_link(e.path().join("exe")).is_ok_and(|exe| exe == own)
                        && fs::read(e.path().join("cmdline")).is_ok_and(|a| a == args)
                })
            };
            // A copy is gone in a moment, so this ends long before the limit.
            for _ in 0..10_000 {
                if !copies() {
                    break;
                }
            }
            Activity::observe()
        }
    }
    impl Host for Real {
        fn snapshot(&self) -> Activity {
            Self::look()
        }
    }
    // cat waits for input, so it stays open until the test stops it.
    fn start(program: &Path, dir: &Path, out: Stdio) -> Child {
        Command::new(program)
            .env_clear()
            .current_dir(dir)
            .stdin(Stdio::piped())
            .stdout(out)
            .spawn()
            .unwrap()
    }
    fn stop(mut child: Child) {
        child.kill().unwrap();
        child.wait().unwrap();
    }
    let mut f = Fixture::new();
    f.site();
    let target = f.target();
    let home = f.tree.repo.parent().unwrap().to_owned();
    let cat = Path::new("/bin/cat");
    let busy = f.tree.path.clone();
    let idle = home.join("workers/fi");
    let reason = |path: &Path, owner| Real::look().reason(path, owner);
    // What a scan and a cleanup that a person approved go by.
    let relaxed = |path: &Path, owner| Real::look().without_apps().reason(path, owner);
    let accented = home.join("café 工作");
    fs::create_dir(&accented).unwrap();

    assert_eq!(reason(&busy, Owner::Git), None);
    let child = start(cat, &accented, Stdio::null());
    assert_eq!(reason(&accented, Owner::Git), Some("in_use"));
    assert_eq!(reason(&busy, Owner::Git), None);
    stop(child);

    // An open file counts even when the program runs somewhere else.
    let log = fs::File::create(f.tree.path.join("dist/assets/open.css")).unwrap();
    let child = start(cat, &home, log.into());
    fs::remove_file(f.tree.path.join("dist/assets/open.css")).unwrap();
    assert_eq!(reason(&busy, Owner::Git), Some("in_use"));
    assert_eq!(relaxed(&busy, Owner::Claude), Some("in_use"));
    assert_eq!(reason(&idle, Owner::Git), None);
    stop(child);

    // Copy it in another process. A test that starts a program while this one
    // holds the file open for writing would make Linux refuse to run it.
    let agent = home.join("claude");
    let copied = Command::new("cp").arg(cat).arg(&agent).status().unwrap();
    assert!(copied.success());
    let child = start(&agent, &home, Stdio::null());
    assert_eq!(reason(&busy, Owner::Claude), Some("app_open"));
    assert_eq!(relaxed(&busy, Owner::Claude), None);
    assert_eq!(reason(&busy, Owner::Git), None);
    stop(child);

    // Linux hides the files of a program its user can't read.
    fs::set_permissions(&agent, fs::Permissions::from_mode(0o111)).unwrap();
    let child = start(&agent, &busy, Stdio::null());
    assert_eq!(reason(&busy, Owner::Git), Some("app_open"));
    assert_eq!(relaxed(&idle, Owner::Claude), Some("app_open"));
    stop(child);

    let target = Target {
        digest: f.target().digest,
        ..target
    };
    let batch = [target];
    let child = start(cat, &f.tree.path.join("dist"), Stdio::null());
    maintenance::clean(&mut f.j, &batch, Method::Permanent, 3, &Real, f.now).unwrap();
    assert!(f.tree.path.join("dist/index.html").is_file());
    assert!(f.j.data.receipts.is_empty());
    stop(child);
    maintenance::clean(&mut f.j, &batch, Method::Permanent, 3, &Real, f.now).unwrap();
    assert!(!f.tree.path.join("dist").exists());
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);

    // Claude Code runs, but not in its worktree. A scan calls the worktree
    // ready, and the cleanup a person approves from that scan goes ahead.
    let path = f.tree.repo.join(".claude/worktrees/fix");
    let add = ["worktree", "add", "-b", "claude", path.to_str().unwrap()];
    git(&f.tree.repo, &add);
    f.tree = git::lookup(&f.tree.repo, &path).unwrap();
    f.site();
    fs::set_permissions(&agent, fs::Permissions::from_mode(0o755)).unwrap();
    let child = start(&agent, &home, Stdio::null());
    assert_eq!(reason(&path, f.tree.owner), Some("app_open"));
    let options = Options {
        at: f.now,
        ..Default::default()
    };
    let repos = [f.tree.repo.clone()].into();
    let find = |_: &mut dyn FnMut(usize)| {
        Ok(botmop::projects::Found {
            repos,
            ..Default::default()
        })
    };
    let quit = AtomicBool::new(false);
    let mut tally = inventory::Tally::default();
    let warnings = inventory::stream(find, &options, &f.j.data, &quit, &mut |event| {
        tally.accept(event).unwrap();
    });
    tally.accept(inventory::Event::Finished(warnings)).unwrap();
    let report = tally.report(&options);
    let row = report.rows.iter().find(|r| r.tree.path == path).unwrap();
    assert_eq!(row.outputs[0].reason, "ready", "{:?}", row.reasons);
    let batch = [row.outputs[0].target.clone().unwrap()];
    let look_past = maintenance::WithoutApps(&Real);
    let method = Method::Permanent;
    // A program that works in the worktree still holds it.
    let worker = start(cat, &path.join("dist"), Stdio::null());
    maintenance::clean(&mut f.j, &batch, method, 3, &look_past, f.now).unwrap();
    assert!(path.join("dist/index.html").is_file());
    stop(worker);
    maintenance::clean(&mut f.j, &batch, method, 3, &look_past, f.now).unwrap();
    assert!(!path.join("dist").exists());
    assert_eq!(f.j.data.receipts[1].phase, Phase::Removed);

    // The same for a rule that removes an agent's whole worktree. Claude Code
    // is open throughout. A second one that nobody recorded waits inside.
    let mut f = finished(CLAUDE);
    let unrecorded = start(&agent, &f.tree.path, Stdio::null());
    for hour in CHECKS {
        let log = check_at(&mut f, &Real, hour);
        assert!(log.ends_with("Open file or working directory"), "{log}");
    }
    stop(unrecorded);
    let logs = CHECKS.map(|hour| check_at(&mut f, &Real, 200 + hour));
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed, "{logs:?}");
    assert!(!f.tree.path.exists());
    stop(child);
}
#[cfg(target_os = "linux")]
#[test]
fn linux_schedule_runs_this_executable_every_hour() {
    disposable::check().unwrap();
    let botmop = env!("CARGO_BIN_EXE_botmop");
    let print = |args: &[&str]| {
        let out = Command::new(botmop).args(args).output().unwrap();
        // This one is in a build folder, which can go away.
        let warned = String::from_utf8_lossy(&out.stderr).contains("a build folder");
        assert_eq!(warned, out.status.success());
        (out.status.success(), String::from_utf8(out.stdout).unwrap())
    };
    let (ok, service) = print(&["systemd", "service"]);
    assert!(ok && service.contains(&format!("ExecStart=\"{botmop}\" run\n")));
    let (ok, timer) = print(&["systemd", "timer"]);
    assert!(ok && timer.contains("OnCalendar=hourly\n"));
    assert!(!print(&["launchd"]).0);
}
/// Sees the same running programs at every look.
struct At(Activity);
impl Host for At {
    fn snapshot(&self) -> Activity {
        self.0.clone()
    }
}
/// Run the hourly check for up to ten days and return the hour that cleaned
/// `dist`. `host` returns None while the computer is asleep.
fn cleaned_after(f: &mut Fixture, host: impl Fn(u64) -> Option<Activity>) -> Option<u64> {
    let provider = Local {
        merged: 0,
        failed: AtomicBool::new(true),
    };
    (0..240).find(|hour| {
        if let Some(activity) = host(*hour) {
            let now = f.now + hour * HOUR;
            maintenance::run(&mut f.j, &At(activity), &provider, now).unwrap();
        }
        !f.tree.path.join("dist").exists()
    })
}
fn three_day_rule(f: &mut Fixture) {
    f.enroll(Action::Outputs {
        paths: vec!["dist".into()],
        days: 3,
        method: Method::Permanent,
        downloads: false,
    });
}
#[test]
fn sleeping_every_night_does_not_prevent_cleanup() {
    let mut f = Fixture::new();
    f.site();
    three_day_rule(&mut f);
    let awake = |hour: u64| (hour % 24 < 16).then(Activity::default);
    let hour = cleaned_after(&mut f, awake).unwrap();
    assert!((72..96).contains(&hour), "{hour}");
}
#[test]
fn cleanup_waits_for_a_second_check_after_a_long_absence() {
    let mut f = Fixture::new();
    f.site();
    three_day_rule(&mut f);
    let away = |hour: u64| (hour == 0 || hour >= 100).then(Activity::default);
    assert_eq!(cleaned_after(&mut f, away), Some(101));
}
/// A Claude Code worktree with a build and a three-day rule.
fn claude_worktree() -> Fixture {
    let mut f = Fixture::new();
    let path = f.tree.repo.join(".claude/worktrees/fix");
    git(
        &f.tree.repo,
        &["worktree", "add", "-b", "claude", path.to_str().unwrap()],
    );
    f.tree = git::lookup(&f.tree.repo, &path).unwrap();
    f.site();
    three_day_rule(&mut f);
    f
}
fn claude_open(_: u64) -> Option<Activity> {
    let mut a = Activity::default();
    a.claude = true;
    Some(a)
}
#[test]
fn an_open_app_protects_worktrees_until_their_sessions_end() {
    let mut f = claude_worktree();
    assert_eq!(cleaned_after(&mut f, claude_open), None);

    let mut f = claude_worktree();
    for id in ["one", "two"] {
        f.j.data.session(&f.tree, id.into(), true, f.now);
    }
    f.j.data.session(&f.tree, "one".into(), false, f.now);
    assert_eq!(cleaned_after(&mut f, claude_open), None);

    let mut f = claude_worktree();
    f.j.data.session(&f.tree, "one".into(), true, f.now);
    f.j.data.session(&f.tree, "one".into(), false, f.now);
    assert_eq!(cleaned_after(&mut f, claude_open), Some(72));

    // The record must be newer than the rule.
    let mut f = claude_worktree();
    f.j.data.session(&f.tree, "one".into(), true, f.now - 1);
    f.j.data.session(&f.tree, "one".into(), false, f.now - 1);
    assert_eq!(cleaned_after(&mut f, claude_open), None);
}
#[test]
fn an_approved_cleanup_looks_past_an_agent_app_that_is_only_open() {
    use maintenance::WithoutApps;
    let open = At(claude_open(0).unwrap());
    let method = Method::Permanent;

    let mut f = claude_worktree();
    let dist = f.tree.path.join("dist");
    let batch = [f.target()];
    let options = Options {
        at: f.now,
        ..Default::default()
    };
    let seen = |activity: &Activity| {
        let row = inventory::inspect(&f.tree, &options, &f.j.data, activity).unwrap();
        row.outputs[0].reason.clone()
    };
    // A scheduled rule sees the app. A scan a person reviews looks past it.
    assert_eq!(seen(&open.snapshot()), "app_open");
    assert_eq!(seen(&open.snapshot().without_apps()), "ready");

    maintenance::clean(&mut f.j, &batch, method, 3, &open, f.now).unwrap();
    assert!(dist.exists() && f.j.data.receipts.is_empty());
    maintenance::clean(&mut f.j, &batch, method, 3, &WithoutApps(&open), f.now).unwrap();
    assert!(!dist.exists());
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);

    // A session recorded as open still holds its worktree.
    let mut f = claude_worktree();
    let batch = [f.target()];
    f.j.data.session(&f.tree, "one".into(), true, f.now);
    maintenance::clean(&mut f.j, &batch, method, 3, &WithoutApps(&open), f.now).unwrap();
    assert!(f.tree.path.join("dist").exists() && f.j.data.receipts.is_empty());

    // So does not knowing what runs.
    let mut f = claude_worktree();
    let batch = [f.target()];
    let mut blind = Activity::default();
    blind.unavailable = true;
    let blind = At(blind);
    maintenance::clean(&mut f.j, &batch, method, 3, &WithoutApps(&blind), f.now).unwrap();
    assert!(f.tree.path.join("dist").exists() && f.j.data.receipts.is_empty());

    // Folders queued to wait for an app still wait for it to quit.
    let mut f = claude_worktree();
    let target = f.target();
    maintenance::queue(&mut f.j, vec![target], method, 3, f.now).unwrap();
    let provider = Local {
        merged: 0,
        failed: AtomicBool::new(true),
    };
    maintenance::run(&mut f.j, &open, &provider, f.now + 1).unwrap();
    assert!(f.tree.path.join("dist").exists());
    assert_eq!(f.j.data.queue.len(), 1);
    let log = maintenance::run(&mut f.j, &Idle, &provider, f.now + 2).unwrap();
    assert!(!f.tree.path.join("dist").exists(), "{log:?}");
}
/// Asks for a stop at the given look at what runs.
struct Stops(Arc<Progress>, Cell<usize>);
impl Host for Stops {
    fn snapshot(&self) -> Activity {
        self.1.set(self.1.get().saturating_sub(1));
        if self.1.get() == 0 {
            self.0.stop.store(true, Relaxed);
        }
        let mut a = Activity::default();
        // The programs that would tell are cut off then.
        a.unavailable = progress::look_on().is_err();
        a
    }
}
#[test]
fn stopping_a_run_lets_a_rule_finish_what_it_moves() {
    let mut partway = [0; 2];
    for look in 1.. {
        let mut f = Fixture::new();
        f.enroll(Action::Merged {
            remote: Remote {
                name: "test/app".into(),
                id: 1,
            },
            base: "main".into(),
            prefix: "agent/".into(),
            existing: true,
            generated: true,
            agents: None,
            local: false,
            ignored: false,
        });
        let provider = Local {
            merged: f.now,
            failed: AtomicBool::new(false),
        };
        for hour in 0..24 {
            maintenance::run(&mut f.j, &Idle, &provider, f.now + hour * HOUR).unwrap();
        }
        let progress: Arc<Progress> = Arc::default();
        let shown = progress::show(&progress);
        let host = Stops(progress.clone(), Cell::new(look));
        let now = f.now + 24 * HOUR;
        let run = maintenance::check(&mut f.j, &host, &provider, now).unwrap();
        drop(shown);
        // It's either still in its place or safely aside.
        let staged = !f.tree.path.exists();
        partway[usize::from(staged)] += usize::from(run.stopped);
        assert_eq!(
            staged,
            !f.j.data.receipts.is_empty(),
            "look {look}: {run:?}"
        );
        // The days it was quiet still count.
        maintenance::run(&mut f.j, &Idle, &provider, now + 60).unwrap();
        assert_eq!(f.j.data.receipts[0].phase, Phase::Staged, "look {look}");
        if !run.stopped {
            break;
        }
    }
    assert!(partway.iter().all(|n| *n > 0), "{partway:?}");
}
#[test]
fn stopping_a_run_keeps_what_was_approved() {
    let provider = Local {
        merged: 0,
        failed: AtomicBool::new(true),
    };
    let mut partway = 0;
    for look in 1.. {
        let mut f = Fixture::new();
        f.site();
        f.caches();
        let targets: Vec<_> = f.inspect().outputs.into_iter().collect();
        let targets: Vec<_> = targets.into_iter().filter_map(|o| o.target).collect();
        assert!(targets.len() > 1);
        maintenance::queue(&mut f.j, targets.clone(), Method::Permanent, 3, f.now).unwrap();
        let progress: Arc<Progress> = Arc::default();
        let shown = progress::show(&progress);
        let host = Stops(progress.clone(), Cell::new(look));
        let run = maintenance::check(&mut f.j, &host, &provider, f.now + 1).unwrap();
        drop(shown);
        let there = |t: &&Target| t.path().exists();
        let mut left: Vec<_> = targets.iter().filter(there).cloned().collect();
        left.sort_by_key(|t| t.path());
        let queue = journal::load(&f.j.dir).unwrap().queue;
        let mut queue: Vec<_> = queue.into_iter().map(|item| item.target).collect();
        queue.sort_by_key(|t| t.path());
        assert_eq!(queue, left, "stopped at look {look}: {run:?}");
        // Only a whole check counts as one.
        assert_eq!(run.stopped, f.j.data.last_run.is_none());
        let stopped = run.stopped;
        let mut check = job::check(&f.j.dir, f.now + 1, &Ok(run));
        job::finish(&f.j.dir, &mut check, |_| false).unwrap();
        let log = fs::read_to_string(f.j.dir.join("log.txt")).unwrap();
        assert_eq!(log.contains("Stopped before everything"), stopped);
        assert!(!log.contains("Nothing to remove"), "{log}");
        partway += usize::from(!left.is_empty() && left.len() < targets.len());
        maintenance::run(&mut f.j, &Idle, &provider, f.now + 2).unwrap();
        assert!(!targets.iter().any(|t| t.path().exists()));
        assert!(f.j.data.queue.is_empty() && f.j.data.last_run == Some(f.now + 2));
        if !stopped {
            break;
        }
    }
    assert!(partway > 0);
}
/// Can't see what runs once this folder is there, such as one just set aside.
struct BlindTo(PathBuf);
impl Host for BlindTo {
    fn snapshot(&self) -> Activity {
        let mut a = Activity::default();
        a.unavailable = self.0.exists();
        a
    }
}
/// One folder that can't be finished doesn't cost the approval of the others.
#[test]
fn a_folder_that_cannot_be_finished_leaves_the_rest_queued() {
    let provider = Local {
        merged: 0,
        failed: AtomicBool::new(true),
    };
    let mut f = Fixture::new();
    f.site();
    f.caches();
    let outputs = f.inspect().outputs.into_iter();
    let targets: Vec<_> = outputs.filter_map(|o| o.target).collect();
    let rest = targets.len() - 1;
    assert!(rest > 1);
    let there = |targets: &[Target]| targets.iter().filter(|t| t.path().exists()).count();
    maintenance::queue(&mut f.j, targets.clone(), Method::Permanent, 3, f.now).unwrap();
    let host = BlindTo(f.j.stage("R000001"));
    let log = maintenance::run(&mut f.j, &host, &provider, f.now + 1).unwrap();
    assert_eq!(f.j.data.receipts[0].phase, Phase::Held, "{log:?}");
    let said = format!("{rest} folders stay queued for a later run.");
    assert_eq!(log.last(), Some(&said), "{log:?}");
    let queued = |f: &Fixture| journal::load(&f.j.dir).unwrap().queue.len();
    assert_eq!((queued(&f), there(&targets)), (rest, rest));
    // They wait until someone has looked at the first one.
    let log = maintenance::run(&mut f.j, &Idle, &provider, f.now + 2).unwrap();
    assert!(log.is_empty(), "{log:?}");
    assert_eq!((queued(&f), there(&targets)), (rest, rest));
    maintenance::discard(&mut f.j, "R000001", &Idle, f.now + 3).unwrap();
    let log = maintenance::run(&mut f.j, &Idle, &provider, f.now + 4).unwrap();
    assert_eq!((queued(&f), there(&targets)), (0, 0), "{log:?}");
}
#[test]
fn unreadable_processes_only_delay_cleanup() {
    let mut f = Fixture::new();
    f.site();
    three_day_rule(&mut f);
    let host = |hour: u64| {
        let mut a = Activity::default();
        a.unavailable = hour.is_multiple_of(24);
        Some(a)
    };
    // Hour 72 is due, but Botmop can't see open files then.
    assert_eq!(cleaned_after(&mut f, host), Some(73));
}
#[test]
fn a_session_that_starts_during_cleanup_stops_it() {
    /// Starts a session at the given look at running programs.
    struct Starts {
        dir: PathBuf,
        tree: Tree,
        looks: Cell<u32>,
        at: u32,
    }
    impl Host for Starts {
        fn snapshot(&self) -> Activity {
            self.looks.set(self.looks.get() + 1);
            if self.looks.get() == self.at {
                let event = Event {
                    tree: self.tree.clone(),
                    session: "new".into(),
                    start: true,
                    at: 0,
                };
                journal::record(&self.dir, &event).unwrap();
            }
            claude_open(0).unwrap()
        }
    }
    let provider = Local {
        merged: 0,
        failed: AtomicBool::new(true),
    };
    let mut stopped = [0, 0];
    for at in 1..=4 {
        let mut f = claude_worktree();
        f.j.data.session(&f.tree, "one".into(), true, f.now);
        f.j.data.session(&f.tree, "one".into(), false, f.now);
        let quiet = |hour: u64| (hour < 72).then(|| claude_open(0).unwrap());
        assert_eq!(cleaned_after(&mut f, quiet), None);
        let host = Starts {
            dir: f.j.dir.clone(),
            tree: f.tree.clone(),
            looks: Cell::new(0),
            at,
        };
        let now = f.now + 72 * HOUR;
        f.j.data.last_run = Some(now - HOUR);
        for w in f.j.data.watches.values_mut() {
            w.last = now - HOUR;
        }
        let log = maintenance::run(&mut f.j, &host, &provider, now).unwrap();
        let dist = f.tree.path.join("dist");
        match f.j.data.receipts.first() {
            // Nothing moved yet.
            None => {
                stopped[0] += 1;
                assert!(dist.exists(), "look {at}: {log:?}");
            }
            // The folder had moved, so it waits for a person to restore it.
            Some(r) if r.phase == Phase::Held => {
                stopped[1] += 1;
                maintenance::restore(&mut f.j, "R000001", now).unwrap();
                assert!(dist.join("index.html").exists(), "look {at}: {log:?}");
            }
            Some(r) => panic!("look {at} did not stop cleanup: {:?}, {log:?}", r.phase),
        }
    }
    assert_eq!(stopped, [3, 1]);
}
const CLAUDE: &str = "app/.claude/worktrees/done";
const CODEX: &str = ".codex/worktrees/1a2b/app";
/// A finished worktree where an agent tool puts it, with a build, an ended
/// session and a rule that removes it after three quiet days.
fn finished(path: &str) -> Fixture {
    let mut f = unfinished(path, Some(3));
    f.j.data.session(&f.tree, "one".into(), true, f.now);
    f.j.data.session(&f.tree, "one".into(), false, f.now);
    f
}
/// As `finished`, without any session on record.
fn unfinished(path: &str, agent_days: Option<u64>) -> Fixture {
    let mut f = Fixture::new();
    let dir = f.tree.repo.parent().unwrap().to_owned();
    let path = dir.join(path);
    let add = [
        "worktree",
        "add",
        "-b",
        "agent/done",
        path.to_str().unwrap(),
    ];
    git(&f.tree.repo, &add);
    f.tree = git::lookup(&f.tree.repo, &path).unwrap();
    f.site();
    let root = path.ancestors().find(|p| p.ends_with("worktrees"));
    let root = root.unwrap_or(path.parent().unwrap()).to_owned();
    f.enroll_at(root, merged_into_main(agent_days));
    f
}
fn merged_into_main(agent_days: Option<u64>) -> Action {
    Action::Merged {
        remote: Remote {
            name: "test/app".into(),
            id: 1,
        },
        base: "main".into(),
        prefix: if agent_days.is_some() { "" } else { "agent/" }.into(),
        existing: true,
        generated: true,
        agents: agent_days.map(|days| Agents {
            prefix: "agent/".into(),
            days,
        }),
        local: false,
        ignored: false,
    }
}
/// Something that happens at the given look at running programs.
struct During<F: Fn()> {
    looks: Cell<u32>,
    at: u32,
    act: F,
}
impl<F: Fn()> Host for During<F> {
    fn snapshot(&self) -> Activity {
        self.looks.set(self.looks.get() + 1);
        if self.looks.get() == self.at {
            (self.act)()
        }
        Activity::default()
    }
}
/// GitHub merged exactly this commit and nothing else.
struct MergedAt(String, u64);
impl Provider for MergedAt {
    fn identify(&self, _: &Path) -> Result<Remote> {
        panic!("unexpected network setup")
    }
    fn check(&self, t: &Tree, _: &Remote, _: &str) -> Result<Merge> {
        if t.head != self.0 {
            bail!("no exact merged PR")
        }
        Ok(Merge {
            number: 42,
            merged: self.1,
        })
    }
}
/// The check at one hour after the rule was approved.
fn check_at(f: &mut Fixture, host: &dyn Host, hour: u64) -> String {
    let main = git_output(&f.tree.repo, &["rev-parse", "main"]);
    let provider = MergedAt(main.trim().into(), f.now);
    let now = f.now + hour * HOUR;
    let log = maintenance::run(&mut f.j, host, &provider, now).unwrap();
    log.join("\n")
}
/// Checks that remove a finished worktree: one to start the quiet period, one
/// after it, one to confirm and one when the undo hour is over.
const CHECKS: [u64; 4] = [0, 100, 101, 102];
#[test]
fn a_rule_removes_finished_claude_and_codex_worktrees_and_keeps_branches() {
    for path in [CLAUDE, CODEX] {
        let mut f = finished(path);
        for hour in (0..72).step_by(2) {
            let log = check_at(&mut f, &Idle, hour);
            let quiet = format!("Waiting · Quiet for {} of 3 days", hour / 24);
            assert!(log.ends_with(&quiet), "{path}: {log}");
            assert!(f.tree.path.join("dist/index.html").is_file());
        }
        let log = check_at(&mut f, &Idle, 72);
        assert!(log.contains("undo with botmop restore R000001"), "{log}");
        assert!(!f.tree.path.exists() && f.j.stage("R000001").exists());

        let log = check_at(&mut f, &Idle, 73);
        assert!(log.contains("Removed checkout · branch kept"), "{log}");
        assert!(!f.j.stage("R000001").exists());
        let branch = git_output(&f.tree.repo, &["rev-parse", "refs/heads/agent/done"]);
        assert_eq!(branch.trim(), f.tree.head);
        // The main checkout and the other worktree aren't part of it.
        assert!(f.tree.repo.join("package.json").is_file());
        let other = f.tree.repo.parent().unwrap().join("workers/fix");
        assert!(other.join("package.json").is_file());

        // The commit is still there, so the worktree can come back later.
        maintenance::restore(&mut f.j, "R000001", f.now + 4 * DAY).unwrap();
        let back = git::lookup(&f.tree.repo, &f.tree.path).unwrap();
        assert_eq!(back.head, f.tree.head);
    }
}
#[test]
fn a_removed_agent_worktree_can_be_undone_for_an_hour() {
    for path in [CLAUDE, CODEX] {
        let mut f = finished(path);
        for hour in &CHECKS[..3] {
            check_at(&mut f, &Idle, *hour);
        }
        assert!(!f.tree.path.exists());
        maintenance::restore(&mut f.j, "R000001", f.now + 101 * HOUR).unwrap();
        assert_eq!(f.tree.refresh().unwrap(), f.tree);
        assert!(f.tree.path.join("dist/index.html").is_file());
        // Someone wanted it back, so the rule leaves it alone from now on.
        for hour in [102, 202, 203, 204] {
            let log = check_at(&mut f, &Idle, hour);
            assert!(log.contains("Pinned in Botmop"), "{log}");
        }
        assert!(f.tree.path.exists());
    }
}
#[test]
fn unfinished_agent_worktrees_stay_and_say_why() {
    let put = |f: &Fixture, file: &str| drop(f.put(file, "keep"));
    let ignore = |f: &Fixture, rule: &str| {
        let exclude = f.tree.repo.join(".git/info/exclude");
        fs::write(exclude, rule).unwrap();
    };
    type Setup<'a> = &'a dyn Fn(&mut Fixture);
    let cases: &[(&str, Setup)] = &[
        ("no exact merged PR", &|f| {
            put(f, "feature.js");
            git(&f.tree.path, &["add", "."]);
            git(&f.tree.path, &["commit", "-m", "Not merged"]);
        }),
        ("Local changes or untracked files", &|f| {
            put(f, "package.json")
        }),
        ("Local changes or untracked files", &|f| put(f, "notes.md")),
        ("Extra files or directories", &|f| put(f, ".env")),
        ("Extra files or directories", &|f| {
            put(f, "dist/notes.html");
        }),
        ("Extra files or directories", &|f| {
            ignore(f, ".claude/\n");
            put(f, ".claude/plan.md");
        }),
        ("Extra files or directories", &|f| {
            ignore(f, ".claude/\n");
            put(f, ".claude/.cc-writes/plan.md");
        }),
        ("A recorded session is still open", &|f| {
            f.j.data.session(&f.tree, "two".into(), true, f.now);
        }),
        ("no recorded session end", &|f| f.j.data.released.clear()),
        ("no recorded session end", &|f| {
            // Only a session before the rule was approved.
            f.j.data.released.clear();
            f.j.data.session(&f.tree, "one".into(), true, f.now - 1);
            f.j.data.session(&f.tree, "one".into(), false, f.now - 1);
        }),
        ("Locked in Git", &|f| {
            let path = f.tree.path.to_str().unwrap();
            git(&f.tree.repo, &["worktree", "lock", path]);
        }),
        ("No branch checked out", &|f| {
            git(&f.tree.path, &["checkout", "--detach"]);
        }),
        ("Pinned in Botmop", &|f| {
            f.j.data.pins.insert(f.tree.id());
        }),
    ];
    for path in [CLAUDE, CODEX] {
        for (reason, setup) in cases {
            let mut f = finished(path);
            setup(&mut f);
            // Both apps are open, so each reason has to hold by itself.
            for hour in CHECKS {
                let log = check_at(&mut f, &apps_open(), hour);
                assert!(log.ends_with(reason), "{path}, {reason}: {log}");
            }
            assert!(f.tree.path.join("dist/index.html").is_file(), "{reason}");
            assert!(f.j.data.receipts.is_empty(), "{reason}");
        }
    }
}
/// Codex and Claude Code are running, but not in any worktree.
fn apps_open() -> At {
    let mut a = Activity::default();
    a.codex = true;
    a.claude = true;
    At(a)
}
#[test]
fn an_open_app_does_not_keep_a_worktree_whose_sessions_ended() {
    for path in [CLAUDE, CODEX] {
        let mut f = finished(path);
        for hour in CHECKS {
            check_at(&mut f, &apps_open(), hour);
        }
        assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
        assert!(!f.tree.path.exists() && !f.j.stage("R000001").exists());
    }
}
#[test]
fn a_session_in_the_undo_hour_keeps_an_agent_worktree() {
    for path in [CLAUDE, CODEX] {
        let mut f = finished(path);
        for hour in &CHECKS[..3] {
            check_at(&mut f, &apps_open(), *hour);
        }
        assert_eq!(f.j.data.receipts[0].phase, Phase::Staged);
        // Not seeing what runs only makes it wait.
        let mut blind = Activity::default();
        blind.unavailable = true;
        let log = check_at(&mut f, &At(blind), 102);
        assert!(log.contains("Waiting · Cannot verify"), "{log}");
        assert_eq!(f.j.data.receipts[0].phase, Phase::Staged);

        f.j.data.session(&f.tree, "two".into(), true, f.now);
        for hour in [103, 203, 204] {
            check_at(&mut f, &apps_open(), hour);
            assert_eq!(f.j.data.receipts[0].phase, Phase::Held);
        }
        maintenance::restore(&mut f.j, "R000001", f.now + 204 * HOUR).unwrap();
        assert!(f.tree.path.join("dist/index.html").is_file());
    }
}
#[test]
fn the_undo_hour_starts_when_the_worktree_has_moved() {
    /// A check that gets to this worktree 20 minutes after it began.
    struct Slow;
    impl Host for Slow {
        fn snapshot(&self) -> Activity {
            Activity::default()
        }
        fn now(&self, began: u64) -> u64 {
            began + HOUR / 3
        }
    }
    for (path, agent_days) in [(CLAUDE, Some(3)), ("mine/a", None)] {
        let mut f = unfinished(path, agent_days);
        f.j.data.session(&f.tree, "one".into(), true, f.now);
        f.j.data.session(&f.tree, "one".into(), false, f.now);
        for hour in &CHECKS[..3] {
            check_at(&mut f, &Slow, *hour);
        }
        // Only 40 minutes have passed at the next check.
        check_at(&mut f, &Slow, 102);
        assert_eq!(f.j.data.receipts[0].phase, Phase::Staged);
        check_at(&mut f, &Slow, 103);
        assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    }
    // Outside tests it's the real time, also behind the wrapper.
    let system = maintenance::System;
    assert!(maintenance::WithoutApps(&system).now(0) >= botmop::now() - 5);
    assert_eq!(system.now(u64::MAX), u64::MAX);
}
/// Nobody can undo while the computer sleeps.
#[test]
fn sleep_does_not_use_up_the_undo_hour() {
    /// A computer that has slept for so many seconds.
    struct Slept(AgentRecords<'static>, u64);
    impl Host for Slept {
        fn snapshot(&self) -> Activity {
            self.0.snapshot()
        }
        fn chats(&self) -> Chats {
            self.0.chats()
        }
        fn awake(&self, now: u64) -> Awake {
            up(now - self.1)
        }
    }
    fn up(seconds: u64) -> Awake {
        let boot = "one".into();
        Awake { boot, seconds }
    }
    const MINUTE: u64 = 60;
    let (mut f, hub) = automatic(CLAUDE);
    let mut host = Slept(quiet_chats(&f), 0);
    let set = f.now;
    let run = maintenance::check(&mut f.j, &host, &hub, set).unwrap();
    assert!(run.log[0].contains("Staged"), "{run:?}");
    // It slept for 80 minutes right after that.
    host.1 = 80 * MINUTE;
    for minutes in [90, 139] {
        let run = maintenance::check(&mut f.j, &host, &hub, set + minutes * MINUTE).unwrap();
        assert_eq!(f.j.data.receipts[0].phase, Phase::Staged, "{run:?}");
    }
    // The job waits for the last seconds of the hour, not of the clock's.
    let at = set + 140 * MINUTE - 20;
    let wait = |now: u64| job::wait(&f.j.data, now, &host.awake(now));
    assert_eq!(
        (wait(set + 60 * MINUTE), wait(at), wait(at + 20)),
        (0, 20, 0)
    );
    // A restart counts from zero again, and an earlier Botmop noted nothing.
    let r = &f.j.data.receipts[0];
    let boot = "two".into();
    let restarted = Awake { boot, seconds: 600 };
    assert_eq!(r.due(at, &restarted), at + HOUR - 600);
    let mut earlier = r.clone();
    earlier.awake = None;
    assert_eq!(earlier.due(at, &restarted), set + HOUR);

    let run = maintenance::check(&mut f.j, &host, &hub, at + 20).unwrap();
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed, "{run:?}");
    // Outside tests it's the real time, also behind the wrapper.
    let system = maintenance::System;
    let (before, real) = (Awake::now(), maintenance::WithoutApps(&system).awake(0));
    assert!(real.boot == before.boot && real.seconds - before.seconds < 60);
}
#[test]
fn a_program_in_the_moved_folder_stops_the_removal() {
    /// A program opens a file there before the given look.
    struct Opens(Cell<u32>, u32, PathBuf);
    impl Host for Opens {
        fn snapshot(&self) -> Activity {
            self.0.set(self.0.get() + 1);
            let mut a = Activity::default();
            if self.0.get() >= self.1 {
                a.paths.insert(self.2.clone());
            }
            a
        }
    }
    // Every look until the copied settings go.
    for at in 1..=4 {
        let mut f = with_copies(CLAUDE);
        for hour in &CHECKS[..3] {
            check_at(&mut f, &Idle, *hour);
        }
        let staged = f.j.stage("R000001").join(SETTINGS);
        let host = Opens(Cell::new(0), at, staged.clone());
        let log = check_at(&mut f, &host, 102);
        assert!(log.contains("Open file or working directory"), "{log}");
        if at <= 2 {
            // Nothing had gone, so it stays aside for a person.
            let command = "Put it back with botmop restore R000001";
            assert!(log.contains("  Held · ") && log.contains(command), "{log}");
            assert!(staged.is_file());
        } else {
            assert!(log.contains("  Put back "), "{at}: {log}");
            assert!(f.tree.path.join(SETTINGS).is_file(), "{at}");
        }
    }
}
#[test]
fn a_short_session_while_the_files_go_stops_the_removal() {
    /// A session starts and ends in the moved folder before the given look, and
    /// so does one of each other worktree here after that.
    struct Brief(Cell<u32>, u32, PathBuf, Vec<Tree>);
    impl Host for Brief {
        fn snapshot(&self) -> Activity {
            self.0.set(self.0.get() + 1);
            if self.0.get() == self.1 {
                let all = self.3.iter();
                for (tree, start) in all.flat_map(|t| [(t, true), (t, false)]) {
                    let event = Event {
                        tree: tree.clone(),
                        session: "two".into(),
                        start,
                        at: botmop::now(),
                    };
                    journal::record(&self.2, &event).unwrap();
                }
            }
            Activity::default()
        }
    }
    // Every look, also the last one before Git removes the worktree.
    for (at, late) in (1..=5).flat_map(|at| [(at, false), (at, true)]) {
        let mut f = with_copies(CLAUDE);
        for hour in &CHECKS[..3] {
            check_at(&mut f, &Idle, *hour);
        }
        let mut trees = vec![f.tree.clone()];
        if late {
            // An earlier worktree with this path reports only now. That mustn't
            // hide the session, also when it was the first one on record.
            let mut earlier = f.j.data.receipts[0].clone();
            earlier.id = "R000009".into();
            earlier.phase = Phase::Removed;
            earlier.tree.root_id.ino += 1;
            trees.push(earlier.tree.clone());
            f.j.data.receipts.push(earlier);
            f.j.data.released.clear();
            f.j.save().unwrap();
        }
        let host = Brief(Cell::new(0), at, f.j.dir.clone(), trees);
        let log = check_at(&mut f, &host, 102);
        // Once files had begun to go, the worktree comes back.
        let (said, place) = match at {
            1 | 2 => ("  Held · ", f.j.stage("R000001")),
            _ => ("  Put back ", f.tree.path.clone()),
        };
        assert!(log.contains(said), "{at}: {log}");
        assert_ne!(f.j.data.receipts[0].phase, Phase::Removed, "{at}");
        assert!(place.join(".git").is_file(), "{at}");
    }
}
#[test]
fn a_session_inside_the_moved_folder_stops_the_removal() {
    let mut f = finished(CLAUDE);
    let mut j = f.command_journal();
    j.data = f.j.data.clone();
    f.j = j;
    for hour in &CHECKS[..3] {
        check_at(&mut f, &Idle, *hour);
    }
    assert_eq!(f.j.data.receipts[0].phase, Phase::Staged);
    let sent = |child: std::process::Child| {
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    let inside = f.j.stage("R000001").join("dist");
    sent(session_event(&f, "SessionStart", "two", &inside));
    check_at(&mut f, &Idle, 102);
    assert_eq!(f.j.data.receipts[0].phase, Phase::Held);

    // It counts for the same worktree once a person brings it back.
    maintenance::restore(&mut f.j, "R000001", f.now + 102 * HOUR).unwrap();
    assert!(f.j.data.active(&f.tree));
    sent(session_event(&f, "SessionEnd", "two", &f.tree.path));
    f.j.receive().unwrap();
    assert!(!f.j.data.active(&f.tree));
}
/// An agent starts a session in a worktree that is set aside just as the next
/// check removes it. Nobody can tell Botmop when that one ends.
#[test]
fn the_last_session_of_a_removed_worktree_does_not_hold_the_next_one() {
    let mut f = finished(CLAUDE);
    // Linux can give the numbers of deleted folders to the next ones. While
    // these are open it can't, so the next worktree doesn't pass for this one.
    let _numbers = [&f.tree.path, &f.tree.admin].map(|p| fs::File::open(p).unwrap());
    let removed = f.tree.clone();
    for hour in CHECKS {
        check_at(&mut f, &Idle, hour);
    }
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    f.j.data.session(&removed, "late".into(), true, f.now);
    let path = removed.path.to_str().unwrap();
    let again = ["worktree", "add", path, "agent/done"];
    git(&f.tree.repo, &again);
    f.tree = git::lookup(&f.tree.repo, &removed.path).unwrap();
    assert!(f.tree.id() == removed.id() && !f.tree.same(&removed));
    assert!(!f.j.data.active(&f.tree));
    assert_eq!(f.j.data.held(&f.tree), None);

    // One that starts in the new worktree does, until it ends.
    f.j.data.session(&f.tree, "new".into(), true, f.now);
    assert_eq!(f.j.data.held(&f.tree), Some("session_open"));
    assert_eq!(f.j.data.release_time(&f.tree), None);
    f.j.data.session(&f.tree, "new".into(), false, f.now + 1);
    assert_eq!(f.j.data.held(&f.tree), None);
    assert_eq!(f.j.data.release_time(&f.tree), Some(f.now + 1));

    // An earlier version looks only for any session at the path, so it waits.
    assert!(!f.j.data.sessions[&f.tree.path].is_empty());
    // One that such a version recorded counts, as nothing says where it was.
    let sessions = f.j.data.sessions.get_mut(&f.tree.path).unwrap();
    sessions.insert("earlier".into());
    assert!(f.j.data.active(&f.tree));
    f.j.data
        .session(&f.tree, "earlier".into(), false, f.now + 2);
    assert!(!f.j.data.active(&f.tree));

    // The removed one can still report late. That says nothing about when the
    // last session of the new one ended.
    for (id, start) in [("later", true), ("later", false), ("late", false)] {
        f.j.data.session(&removed, id.into(), start, f.now + 3);
        assert_eq!(f.j.data.release_time(&f.tree), Some(f.now + 2), "{id}");
        assert_eq!(f.j.data.held(&f.tree), None, "{id}");
    }
    assert!(f.j.data.sessions[&f.tree.path].is_empty());
}
/// Only a removed worktree's sessions are over. Botmop knows of no reason to
/// ignore any other, such as one from a worktree that someone else removed or
/// whose build folder Botmop cleaned.
#[test]
fn a_session_counts_until_its_own_worktree_is_removed() {
    let mut f = finished(CLAUDE);
    let mut other = f.tree.clone();
    other.root_id.ino += 1;
    f.j.data.session(&other, "one".into(), true, f.now);
    assert!(f.j.data.active(&f.tree));
    f.j.data.clear_sessions(&f.tree, f.now);

    for hour in &CHECKS[..3] {
        check_at(&mut f, &Idle, *hour);
    }
    let tree = f.tree.clone();
    f.j.data.session(&tree, "two".into(), true, f.now);
    let mut next = tree.clone();
    next.root_id.ino += 1;
    let mut counts = |phase, output, remade| {
        let r = &mut f.j.data.receipts[0];
        (r.phase, r.remade) = (phase, remade);
        r.output = output;
        [f.j.data.active(&next), f.j.data.active(&tree)]
    };
    let made = Some((next.root_id.clone(), next.admin_id.clone()));
    assert_eq!(counts(Phase::Staged, None, None), [true, true]);
    assert_eq!(counts(Phase::Removing, None, None), [true, true]);
    assert_eq!(counts(Phase::Restored, None, None), [true, true]);
    // It always counts for a worktree with its own numbers.
    assert_eq!(counts(Phase::Removed, None, None), [false, true]);
    assert_eq!(counts(Phase::Restored, None, made), [false, true]);
}
/// A rule takes a Swift build folder along with a finished worktree, as a
/// person does. While the folder doesn't pass, the worktree stays and the check
/// says what is wrong with it.
#[test]
fn a_rule_removes_a_worktree_with_its_swift_build_folder_once_that_passes() {
    for agent_days in [None, Some(3)] {
        let Some(mut f) = Fixture::swift("swift") else {
            return;
        };
        if agent_days.is_some() {
            let path = f.tree.repo.join(".claude/worktrees/swift");
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let (from, to) = (f.tree.path.to_str().unwrap(), path.to_str().unwrap());
            git(&f.tree.repo, &["worktree", "move", from, to]);
            f.checkouts_moved(&f.tree.path, &path);
            f.tree = git::lookup(&f.tree.repo, &path).unwrap();
        }
        assert_eq!(f.reason(".build"), "ready");
        f.enroll(merged_into_main(agent_days));
        f.j.data.session(&f.tree, "one".into(), true, f.now);
        f.j.data.session(&f.tree, "one".into(), false, f.now);
        let provider = Local {
            merged: f.now,
            failed: AtomicBool::new(false),
        };
        let check = |f: &mut Fixture, hour| {
            let now = f.now + hour * HOUR;
            maintenance::run(&mut f.j, &Idle, &provider, now).unwrap()
        };
        let notes = f.tree.path.join(".build/checkouts/swift-dep/notes.txt");
        fs::write(&notes, "kept").unwrap();
        age(&notes);
        for hour in CHECKS {
            let log = check(&mut f, hour);
            let changed = "A dependency was changed after SwiftPM fetched it";
            assert!(log[0].ends_with(changed), "{log:?}");
        }
        assert!(notes.is_file() && f.j.data.receipts.is_empty());

        // The quiet period starts again once the folder is as it was.
        fs::remove_file(&notes).unwrap();
        f.now += 200 * HOUR;
        for hour in CHECKS {
            check(&mut f, hour);
        }
        assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
        assert!(!f.tree.path.exists());
    }
}
#[test]
fn work_in_an_agent_worktree_starts_the_quiet_period_again() {
    let changes: [&dyn Fn(&mut Fixture); 3] = [
        &|f| drop(f.put("dist/assets/app-1234abcd.js", "console.log(2)")),
        // The same contents written again still mean that someone was here.
        &|f| f.site(),
        &|f| {
            let later = f.now + 50 * HOUR;
            f.j.data.session(&f.tree, "two".into(), true, later);
            f.j.data.session(&f.tree, "two".into(), false, later);
        },
    ];
    for (i, change) in changes.iter().enumerate() {
        let mut f = finished(CLAUDE);
        // File times come from the real clock, so start from there.
        f.now = botmop::now() + HOUR;
        f.j.data.rules[0].created = f.now;
        f.j.data.released.values_mut().for_each(|r| r.1 = f.now);
        check_at(&mut f, &Idle, 0);
        std::thread::sleep(Duration::from_millis(1100));
        change(&mut f);
        let mut removed = None;
        for hour in (50..=124).step_by(2) {
            let log = check_at(&mut f, &Idle, hour);
            if !f.tree.path.exists() {
                removed = Some(hour);
                break;
            }
            assert!(log.contains("Waiting · Quiet"), "change {i}: {log}");
        }
        assert_eq!(removed, Some(122), "change {i}");
    }
}
/// What an agent tool copies from the main checkout into a new worktree.
fn with_copies(path: &str) -> Fixture {
    let f = finished(path);
    let repo = f.tree.repo.clone();
    fs::create_dir_all(repo.join(".claude")).unwrap();
    fs::write(repo.join(SETTINGS), r#"{"permissions":{}}"#).unwrap();
    fs::create_dir(repo.join("node_modules")).unwrap();
    fs::write(repo.join("node_modules/package.js"), "main").unwrap();
    f.put(SETTINGS, r#"{"permissions":{}}"#);
    fs::create_dir(f.tree.path.join(".claude/.cc-writes")).unwrap();
    symlink(repo.join("node_modules"), f.tree.path.join("node_modules")).unwrap();
    f
}
const SETTINGS: &str = ".claude/settings.local.json";
#[test]
fn copies_from_the_main_checkout_go_with_an_agent_worktree() {
    let ignored = [
        "",
        ".claude/settings.local.json\nnode_modules\n",
        ".claude/\nnode_modules\n",
    ];
    for path in [CLAUDE, CODEX] {
        for (ignored, copies) in ignored.iter().flat_map(|i| [(i, false), (i, true)]) {
            let mut f = with_copies(path);
            copy_ignored(&mut f, copies);
            fs::write(f.tree.repo.join(".git/info/exclude"), ignored).unwrap();
            // The rule can take another file from the same folder along.
            let other = ".claude/run/notes.json";
            let more = copies && ignored.starts_with(".claude/\n");
            if more {
                f.put(other, "notes");
            }
            for hour in &CHECKS[..3] {
                check_at(&mut f, &Idle, *hour);
            }
            assert_eq!(f.j.data.receipts[0].phase, Phase::Staged);
            // Undo brings them back too.
            maintenance::restore(&mut f.j, "R000001", f.now + 101 * HOUR).unwrap();
            assert!(f.tree.path.join(SETTINGS).is_file());
            assert!(f.tree.path.join("node_modules/package.js").is_file());

            f.j.data.pins.clear();
            for hour in CHECKS {
                check_at(&mut f, &Idle, 200 + hour);
            }
            assert_eq!(f.j.data.receipts[1].phase, Phase::Removed);
            assert!(!f.tree.path.exists() && !f.j.stage("R000002").exists());
            let packages = f.tree.repo.join("node_modules/package.js");
            assert_eq!(fs::read_to_string(packages).unwrap(), "main");
            assert!(f.tree.repo.join(SETTINGS).is_file());
            // So does restore, long after the undo hour. The main checkout
            // may have other settings by then.
            fs::write(f.tree.repo.join(SETTINGS), "changed").unwrap();
            let now = f.now + 9999 * HOUR;
            let back = maintenance::restore(&mut f.j, "R000002", now).unwrap();
            assert_eq!(back.files, 1 + usize::from(more));
            let settings = fs::read_to_string(f.tree.path.join(SETTINGS)).unwrap();
            assert_eq!(settings, r#"{"permissions":{}}"#);
            assert_eq!(f.tree.path.join(other).is_file(), more);
        }
    }
}
/// An update can come between the two steps of a removal. 0.3.6 noted the
/// folders that hold these files too, and the worktree has to match its note.
#[test]
fn copies_from_the_main_checkout_read_as_they_did_in_0_3_6() {
    use std::os::unix::fs::MetadataExt;
    let f = with_copies(CLAUDE);
    let places = [".claude", ".claude/.cc-writes", SETTINGS, "node_modules"];
    let seen = places.map(|rel| {
        let path = f.tree.path.join(rel);
        let m = path.symlink_metadata().unwrap();
        let digest = m.is_file().then(|| disk::digest(&path).unwrap());
        let link = path.read_link().ok();
        let digest = digest.unwrap_or_default();
        (rel, disk::Identity::from(&m), m.mtime(), link, digest)
    });
    let noted = botmop::id(&serde_json::to_vec(&seen).unwrap());
    assert_eq!(botmop::carried::find(&f.tree).unwrap().digest, noted);
}
/// An agent tool leaves empty folders where it worked. They hold nothing, so
/// they never keep a finished worktree. A file in one does.
#[test]
fn an_empty_folder_goes_with_a_finished_worktree() {
    for path in [CLAUDE, CODEX] {
        let mut f = finished(path);
        fs::write(f.tree.repo.join(".git/info/exclude"), ".claude/\n").unwrap();
        let writes = f.tree.path.join("src/.claude/.cc-writes");
        fs::create_dir_all(&writes).unwrap();
        fs::create_dir_all(f.tree.path.join(".wrangler/state")).unwrap();
        let note = f.put("src/.claude/.cc-writes/note", "mine");
        for hour in CHECKS {
            let log = check_at(&mut f, &Idle, hour);
            assert!(log.ends_with("Extra files or directories"), "{log}");
        }
        fs::remove_file(note).unwrap();
        for hour in CHECKS {
            check_at(&mut f, &Idle, 200 + hour);
        }
        assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
        assert!(!f.tree.path.exists());
    }
}
/// Finder starts the file it leaves in a folder like this.
const FINDER: &str = "\0\0\0\x01Bud1\0\0\x10\0\0\0\x08\0";
const FINDER_FILE: &str = ".claude/.DS_Store";
/// Let the project ignore Finder's files, or only a personal list.
fn ignore_finder(f: &Fixture, personal: bool) {
    if !personal {
        let list = f.tree.repo.join(".git/info/exclude");
        return fs::write(list, ".DS_Store\n").unwrap();
    }
    let list = f.tree.repo.with_file_name("personal");
    fs::write(&list, ".DS_Store\n").unwrap();
    let set = ["config", "core.excludesFile", list.to_str().unwrap()];
    git(&f.tree.repo, &set);
}
/// Finder's file goes with a finished worktree, whether the project or only a
/// personal list ignores it. Another file with its name keeps the worktree.
#[test]
fn a_finder_file_goes_with_a_finished_worktree() {
    for path in [CLAUDE, CODEX] {
        for (personal, copies) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut f = finished(path);
            ignore_finder(&f, personal);
            copy_ignored(&mut f, copies);
            let file = f.put(FINDER_FILE, "notes");
            // A rule that copies every file the project ignores takes this too.
            if personal || !copies {
                for hour in CHECKS {
                    let log = check_at(&mut f, &Idle, hour);
                    assert!(log.ends_with("Extra files or directories"), "{log}");
                }
                assert_eq!(fs::read_to_string(&file).unwrap(), "notes");
            }
            fs::write(&file, FINDER).unwrap();
            for hour in CHECKS {
                check_at(&mut f, &Idle, 200 + hour);
            }
            let phase = &f.j.data.receipts[0].phase;
            assert_eq!(*phase, Phase::Removed, "{path} {personal} {copies}");
            assert!(!f.tree.path.exists() && !f.j.stage("R000001").exists());
            // Like any local file, it comes back with the commit.
            let back = undo_at(&mut f, 9999);
            assert_eq!(back.files, 1);
            assert_eq!(fs::read_to_string(&file).unwrap(), FINDER);
        }
    }
    // A link isn't Finder's, even when it leads to such a file.
    let mut f = finished(CLAUDE);
    ignore_finder(&f, false);
    let outside = f.tree.repo.with_file_name("outside");
    fs::write(&outside, FINDER).unwrap();
    symlink(&outside, f.tree.path.join(".DS_Store")).unwrap();
    for hour in CHECKS {
        check_at(&mut f, &Idle, hour);
    }
    assert!(f.tree.path.exists() && f.j.data.receipts.is_empty());

    // A copy leaves out every install. One that Botmop can't verify keeps the
    // worktree in its place, also when it holds nothing but Finder's file.
    for (copies, why) in [
        (false, "Extra files or directories"),
        (true, "Has packages that Botmop can't verify"),
    ] {
        let mut f = finished(CLAUDE);
        copy_ignored(&mut f, copies);
        f.put("node_modules/.DS_Store", FINDER);
        for hour in CHECKS {
            let log = check_at(&mut f, &Idle, hour);
            assert!(log.ends_with(why), "{log}");
        }
        assert!(f.tree.path.exists() && f.j.data.receipts.is_empty());
    }

    // The same goes for a worktree of your own, unless its rule is from 0.1.0
    // and takes nothing that is ignored.
    for generated in [true, false] {
        let mut f = Fixture::new();
        ignore_finder(&f, false);
        let file = f.put(FINDER_FILE, "notes");
        assert!(!retired(&mut f, generated));
        fs::write(&file, FINDER).unwrap();
        f.j.data.rules.clear();
        f.now += 3 * DAY;
        assert_eq!(retired(&mut f, generated), generated);
    }

    // Git names the file itself when it keeps something else in the install.
    let mut f = Fixture::new();
    ignore_finder(&f, false);
    f.put("node_modules/keep.txt", "in Git");
    git(&f.tree.path, &["add", "--force", "node_modules/keep.txt"]);
    git(&f.tree.path, &["commit", "-m", "Keep a file there"]);
    f.tree = f.tree.refresh().unwrap();
    let file = f.put("node_modules/.DS_Store", FINDER);
    assert!(!retired(&mut f, true));
    fs::rename(&file, f.tree.path.join(".DS_Store")).unwrap();
    f.j.data.rules.clear();
    f.now += 3 * DAY;
    assert!(retired(&mut f, true));
}
fn undo_at(f: &mut Fixture, hour: u64) -> maintenance::Back {
    let now = f.now + hour * HOUR;
    maintenance::restore(&mut f.j, "R000001", now).unwrap()
}
/// Someone who opens a repository in Finder leaves the file there too. The
/// repository keeps the worktree, also when it comes in the undo hour.
#[test]
fn a_repository_with_finder_files_keeps_a_finished_worktree() {
    const LEFT: [&str; 3] = [".DS_Store", "cache/.DS_Store", "cache/mirror/.DS_Store"];
    let mirror = "cache/mirror";
    let fill = |f: &Fixture| {
        let commit = bare_repository(&f.tree.path.join(mirror));
        for file in LEFT {
            f.put(file, FINDER);
        }
        commit
    };
    let has = |tree: &Path, commit: &str| {
        let log = git_output(&tree.join(mirror), &["log", "--format=%H", "main"]);
        assert_eq!(log.trim(), commit);
        for file in LEFT {
            assert_eq!(fs::read_to_string(tree.join(file)).unwrap(), FINDER);
        }
    };
    let apart = |f: &Fixture| f.tree.repo.with_file_name("apart");
    let ignore = |f: &Fixture| {
        ignore_finder(f, true);
        fs::write(f.tree.repo.join(".git/info/exclude"), "cache/\n").unwrap();
    };
    for copies in [false, true] {
        let mut f = finished(CLAUDE);
        ignore(&f);
        copy_ignored(&mut f, copies);
        let commit = fill(&f);
        for hour in CHECKS {
            let log = check_at(&mut f, &Idle, hour);
            assert!(log.ends_with("Holds another Git repository"), "{log}");
        }
        assert!(f.j.data.receipts.is_empty());
        has(&f.tree.path, &commit);

        // Only the repository kept it.
        fs::rename(f.tree.path.join(mirror), apart(&f)).unwrap();
        for hour in &CHECKS[..3] {
            check_at(&mut f, &Idle, 200 + hour);
        }
        let staged = f.j.stage("R000001");
        assert!(!f.tree.path.exists() && staged.exists(), "{copies}");
        fs::rename(apart(&f), staged.join(mirror)).unwrap();
        let log = check_at(&mut f, &Idle, 302);
        assert!(!log.contains("Removed"), "{log}");
        has(&staged, &commit);
        undo_at(&mut f, 303);
        has(&f.tree.path, &commit);
    }

    let (mut f, hub) = automatic(CLAUDE);
    ignore(&f);
    let agents = quiet_chats(&f);
    let commit = fill(&f);
    let run = hourly(&mut f, &agents, &hub, 0);
    assert_eq!(waits(&run).0, NESTED);
    assert!(f.j.data.receipts.is_empty());
    has(&f.tree.path, &commit);
    fs::rename(f.tree.path.join(mirror), apart(&f)).unwrap();
    let run = hourly(&mut f, &agents, &hub, 1);
    assert!(run.log[0].contains("Staged"), "{run:?}");
    let staged = f.j.stage("R000001");
    fs::rename(apart(&f), staged.join(mirror)).unwrap();
    let run = hourly(&mut f, &agents, &hub, 2);
    assert!(run.log[0].contains("Put back"), "{run:?}");
    has(&f.tree.path, &commit);
}
/// A worktree that is chosen and then moved has to have the same Finder files
/// both times. One without any keeps the record that earlier versions made.
#[test]
fn a_record_of_the_files_covers_what_finder_left() {
    let f = Fixture::new();
    ignore_finder(&f, true);
    let record = || {
        let none = disk::Manifest::default;
        let found = carried::finder(&f.tree, &BTreeMap::new(), &none(), none()).unwrap();
        (found.entries.len(), found.outline, found.digest)
    };
    assert_eq!(record(), (0, String::new(), String::new()));
    let file = f.put(FINDER_FILE, "notes");
    assert_eq!(record(), (0, String::new(), String::new()));
    fs::write(&file, FINDER).unwrap();
    let first = record();
    assert!(first.0 == 1 && first == record());
    kept_time(&file, &FINDER.replace("Bud1\0", "Bud1\u{1}"));
    let second = record();
    assert!(second.0 == 1 && second.1 != first.1 && second.2 != first.2);
}
/// Ignored files that Botmop can't verify: an extra page in a build, a build
/// that no tool of its own names, a file a script writes, and what Wrangler
/// writes beside its local databases.
const UNVERIFIED: [&str; 5] = [
    "dist/notes.html",
    "tools/dist/lib/bin.js",
    "src/versions.generated.json",
    "app/.wrangler/tmp/bundle-1/index.js",
    "app/.wrangler/deploy/config.json",
];
/// A finished worktree with those files, and a rule that copies them first
/// or doesn't.
fn with_unverified(path: &str, copies: bool) -> Fixture {
    let mut f = finished(path);
    let exclude = f.tree.repo.join(".git/info/exclude");
    fs::write(exclude, "*.generated.json\ncache/\n.wrangler/\n").unwrap();
    for file in UNVERIFIED {
        f.put(file, file);
    }
    copy_ignored(&mut f, copies);
    f
}
/// Whether the fixture's rule copies ignored files and takes them along.
fn copy_ignored(f: &mut Fixture, copies: bool) {
    let Action::Merged { ignored, .. } = &mut f.j.data.rules[0].action else {
        panic!("another rule")
    };
    *ignored = copies;
    f.j.save().unwrap();
}
#[test]
fn a_rule_can_copy_ignored_files_and_then_remove_the_worktree() {
    // Without the option they keep the worktree.
    let mut f = with_unverified(CLAUDE, false);
    for hour in CHECKS {
        let log = check_at(&mut f, &Idle, hour);
        assert!(log.ends_with("Extra files or directories"), "{log}");
    }
    assert!(f.tree.path.exists() && f.j.data.receipts.is_empty());

    for path in [CLAUDE, CODEX] {
        let mut f = with_unverified(path, true);
        // A cache that says so is made again, so it goes without a copy.
        f.put(
            "cache/CACHEDIR.TAG",
            "Signature: 8a477f597d28d172789f06886806bc55",
        );
        f.put("cache/part", "again");
        // An empty folder holds nothing, whatever its name.
        fs::create_dir_all(f.tree.path.join("tools/dist/node_modules/none")).unwrap();
        for hour in &CHECKS[..3] {
            check_at(&mut f, &Idle, *hour);
        }
        assert_eq!(f.j.data.receipts[0].phase, Phase::Staged);
        // Undo needs no copy, because nothing is gone yet.
        maintenance::restore(&mut f.j, "R000001", f.now + 101 * HOUR).unwrap();
        for file in UNVERIFIED {
            let text = fs::read_to_string(f.tree.path.join(file)).unwrap();
            assert_eq!(text, file);
        }
        f.j.data.pins.clear();
        for hour in CHECKS {
            check_at(&mut f, &Idle, 200 + hour);
        }
        assert_eq!(f.j.data.receipts[1].phase, Phase::Removed);
        assert!(!f.tree.path.exists() && !f.j.stage("R000002").exists());
        // The copy brings them back with the commit, long after the undo hour.
        let now = f.now + 9999 * HOUR;
        maintenance::restore(&mut f.j, "R000002", now).unwrap();
        for file in UNVERIFIED {
            let text = fs::read_to_string(f.tree.path.join(file)).unwrap();
            assert_eq!(text, file);
        }
        assert!(!f.tree.path.join("cache").exists());
    }
}
#[test]
fn a_rule_that_copies_ignored_files_still_keeps_what_it_must_not_take() {
    let data = "Local data or credentials inside";
    let packages = "Has packages that Botmop can't verify";
    let nested = "Holds another Git repository";
    for (file, reason) in [
        (".env", data),
        ("tools/dist/notes.db", data),
        ("tools/dist/secrets/key.txt", data),
        ("app/.wrangler/state/v3/d1/notes.txt", data),
        ("app/.wrangler/state/.wrangler/tmp/notes.txt", data),
        ("app/.wrangler/tmp/notes.sqlite", data),
        ("app/.wrangler/deploy/notes.txt", data),
        ("app/.wrangler/notes.txt", data),
        ("tools/dist/clone/.git/HEAD", nested),
        ("notes.txt", "Local changes or untracked files"),
        ("node_modules/left-behind.js", packages),
        ("tools/dist/node_modules/left/index.js", packages),
    ] {
        let mut f = with_unverified(CLAUDE, true);
        f.put(file, "mine");
        for hour in CHECKS {
            let log = check_at(&mut f, &Idle, hour);
            assert!(log.ends_with(reason), "{file}: {log}");
        }
        assert!(f.j.data.receipts.is_empty());
        let kept = fs::read_to_string(f.tree.path.join(file)).unwrap();
        assert_eq!(kept, "mine");
    }
    // A repository needs no `.git` around it, and a cache can hold one too.
    for parent in ["tools/dist", "cache"] {
        let mut f = with_unverified(CLAUDE, true);
        let parent = f.tree.path.join(parent);
        fs::create_dir_all(&parent).unwrap();
        git(&parent, &["init", "--quiet", "--bare", "mirror"]);
        for hour in CHECKS {
            let log = check_at(&mut f, &Idle, hour);
            assert!(log.ends_with(nested), "{log}");
        }
        assert!(f.j.data.receipts.is_empty());
        assert!(parent.join("mirror/HEAD").exists());
    }
    // A link in place of a file is copied as a link, and what it leads to
    // stays.
    let mut f = with_unverified(CLAUDE, true);
    let outside = f.tree.repo.parent().unwrap().join("outside.txt");
    fs::write(&outside, "theirs").unwrap();
    symlink(&outside, f.tree.path.join("tools/dist/link")).unwrap();
    for hour in CHECKS {
        check_at(&mut f, &Idle, hour);
    }
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    assert_eq!(fs::read_to_string(&outside).unwrap(), "theirs");
}
/// Someone writes to such a file, or adds one, while the worktree is checked
/// for the last time. Whatever they wrote is still there afterwards.
#[test]
fn a_change_to_a_copied_file_stops_the_removal() {
    let mut held = 0;
    for at in 1..=5 {
        for name in ["tools/dist/lib/bin.js", "tools/dist/lib/new.js"] {
            let mut f = with_unverified(CLAUDE, true);
            for hour in &CHECKS[..3] {
                check_at(&mut f, &Idle, *hour);
            }
            let file = f.j.stage("R000001").join(name);
            let looks = Cell::new(0);
            let host = During {
                looks,
                at,
                act: || {
                    if file.parent().unwrap().is_dir() {
                        fs::write(&file, "changed").unwrap();
                    }
                },
            };
            let log = check_at(&mut f, &host, 102);
            if f.j.data.receipts[0].phase == Phase::Removed {
                // Its folder had gone, so there was nothing to change.
                assert!(at > 3, "{at} {name}: {log}");
                continue;
            }
            held += 1;
            // One that had begun to go is back in its place already.
            let place = match f.j.data.receipts[0].phase {
                Phase::Held => f.j.stage("R000001"),
                // With their version there, the cleanup stays open.
                Phase::Restored | Phase::Removing => f.tree.path.clone(),
                ref phase => panic!("{at} {name}: {phase:?}"),
            };
            assert_eq!(fs::read_to_string(place.join(name)).unwrap(), "changed");
            // Undo brings back what had gone and leaves their version alone.
            // It says so when the copy has another one.
            let back = maintenance::restore(&mut f.j, "R000001", f.now + 103 * HOUR);
            let text = |name: &str| fs::read_to_string(f.tree.path.join(name)).unwrap();
            assert_eq!(text(name), "changed", "{at} {name}: {back:?}");
            for other in UNVERIFIED.iter().filter(|other| **other != name) {
                assert_eq!(text(other), *other, "{at} {name}: {back:?}");
            }
        }
    }
    assert!(held >= 6, "{held}");
}
/// A check fails before any folder goes, between two of them, after both or
/// after the copied files. Nothing more goes, and the worktree comes back with
/// what is left and its local files.
#[test]
fn a_removal_that_stops_partway_puts_the_worktree_back() {
    let caches = ["node_modules/.vite", "node_modules/.vitest-cache"];
    let inside = |root: &Path| {
        let all = everything(root).into_iter();
        let below = |(path, what): (PathBuf, _)| (path.strip_prefix(root).unwrap().into(), what);
        all.map(below).collect::<BTreeMap<PathBuf, _>>()
    };
    let mut seen = vec![];
    for at in 1.. {
        let mut f = with_unverified(CLAUDE, true);
        f.caches();
        let before = inside(&f.tree.path);
        for hour in &CHECKS[..3] {
            check_at(&mut f, &Idle, *hour);
        }
        let staged = f.j.stage("R000001");
        assert!(caches.iter().all(|c| staged.join(c).is_dir()));
        let left = RefCell::new(None);
        let (dir, tree, now) = (f.j.dir.clone(), f.tree.clone(), f.now + 102 * HOUR);
        let host = During {
            looks: Cell::new(0),
            at,
            act: || {
                left.replace(Some(inside(&staged)));
                let session = "new".into();
                let (start, tree) = (true, tree.clone());
                let event = Event {
                    tree,
                    session,
                    start,
                    at: now,
                };
                journal::record(&dir, &event).unwrap();
            },
        };
        let log = check_at(&mut f, &host, 102);
        // The very last look is only for chats, not for recorded sessions.
        let gone = f.j.data.receipts[0].phase == Phase::Removed;
        let Some(left) = left.take().filter(|_| !gone) else {
            assert!(log.contains("Removed checkout"), "{at}: {log}");
            break;
        };
        assert!(log.contains("A recorded session is still open"), "{log}");
        if f.j.data.receipts[0].phase == Phase::Held {
            assert!(at <= 2 && inside(&staged) == left, "{at}: {log}");
            continue;
        }
        assert_eq!(f.j.data.receipts[0].phase, Phase::Restored, "{at}: {log}");
        assert!(!staged.exists() && !log.contains("Held"), "{at}: {log}");
        assert!(log.contains("  Put back "), "{at}: {log}");
        let back = inside(&f.tree.path);
        for (path, was) in &before {
            // Git writes this file again when the worktree moves.
            if path.ends_with(".git") {
                continue;
            }
            // Only the caches were in there, so it can go with them.
            let cache = path.starts_with("node_modules");
            // The copy has every other file that had gone.
            let expected = (!cache || left.contains_key(path)).then_some(was);
            assert_eq!(back.get(path), expected, "{at}: {}", path.display());
        }
        let gone = caches.map(|c| !left.contains_key(Path::new(c)));
        let named = caches.map(|c| log.contains(c));
        assert_eq!(gone, named, "{at}: {log}");
        seen.push(gone);
        // It isn't kept for good, and its quiet days start again.
        assert!(f.j.data.pins.is_empty() && f.j.data.watches.is_empty());
        f.j.data.session(&tree, "new".into(), false, now);
        let log = check_at(&mut f, &Idle, 103);
        assert!(log.ends_with("Waiting · Quiet for 0 of 3 days"), "{log}");
    }
    let (none, first, both) = ([false; 2], [true, false], [true; 2]);
    assert_eq!(seen, [none, first, both, both]);
}
/// As above, but someone made another folder where the worktree was.
#[test]
fn a_removal_that_stops_partway_names_the_command_when_its_place_is_taken() {
    let mut f = finished(CLAUDE);
    let mut j = f.command_journal();
    j.data = f.j.data.clone();
    f.j = j;
    for hour in &CHECKS[..3] {
        check_at(&mut f, &Idle, *hour);
    }
    let place = f.tree.path.clone();
    let host = During {
        looks: Cell::new(0),
        at: 3,
        act: || fs::create_dir(&place).unwrap(),
    };
    let log = check_at(&mut f, &host, 102);
    let stopped = |log: &str| {
        let taken = format!("Something else is at {} now", place.display());
        assert!(log.starts_with("R000001  Stopped partway · "), "{log}");
        assert!(log.contains(&taken) && !log.contains("Held"), "{log}");
        assert!(log.ends_with("then run botmop restore R000001"), "{log}");
    };
    stopped(&log);
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removing);
    let status = |f: &Fixture| {
        let out = botmop(f, &["status"]).output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    let said = status(&f);
    for text in [
        "Its removal had begun",
        "Something else is at ",
        "Put it back with botmop restore R000001",
    ] {
        assert!(said.contains(text), "{text}: {said}");
    }
    stopped(&check_at(&mut f, &Idle, 103));

    // The next run brings it back once its place is free.
    fs::remove_dir(&place).unwrap();
    let log = check_at(&mut f, &Idle, 104);
    assert!(log.contains("R000001  Put back "), "{log}");
    assert!(place.join("package.json").is_file());
    assert_eq!(f.j.data.receipts[0].phase, Phase::Restored);
    assert!(!status(&f).contains("R000001"));
}
/// Botmop stopped right after Git moved such a worktree back. The next run
/// finishes that. When someone's file is in the way of a copied one, the cleanup
/// stays open. That keeps the worktree, and the copy past its time limit, until
/// the file is gone or a person decides.
#[test]
fn a_run_finishes_a_return_that_was_cut_off() {
    let (none, leaves, person, closes, at_once, deletes, early) = (0, 1, 2, 3, 4, 5, 6);
    let unsure = 7;
    for conflict in [
        none, leaves, person, closes, at_once, deletes, early, unsure,
    ] {
        let mut f = with_unverified(CLAUDE, true);
        let mut j = f.command_journal();
        j.data = f.j.data.clone();
        f.j = j;
        for hour in &CHECKS[..3] {
            check_at(&mut f, &Idle, *hour);
        }
        let (staged, place) = (f.j.stage("R000001"), f.tree.path.clone());
        let (dir, tree, now) = (f.j.dir.clone(), f.tree.clone(), f.now + 102 * HOUR);
        let local = UNVERIFIED[2];
        // The copied files are gone by then.
        let host = During {
            looks: Cell::new(0),
            at: 4,
            act: || {
                assert!(!staged.join(local).exists());
                fs::create_dir(&place).unwrap();
                let (tree, session) = (tree.clone(), "new".into());
                let event = Event {
                    tree,
                    session,
                    start: true,
                    at: now,
                };
                journal::record(&dir, &event).unwrap();
            },
        };
        let log = check_at(&mut f, &host, 102);
        assert!(log.contains("  Stopped partway · "), "{log}");
        fs::remove_dir(&place).unwrap();
        let [from, to] = [&staged, &place].map(|p| p.to_str().unwrap());
        git(&f.tree.repo, &["worktree", "move", from, to]);
        assert_eq!(f.j.data.receipts[0].phase, Phase::Removing);
        assert!(!place.join(local).exists());
        let folder = place.join("dist");
        if conflict == unsure {
            // Botmop can put files into this one, but can't read it to make sure
            // that the disk keeps their names.
            fs::create_dir_all(&folder).unwrap();
            chmod(&folder, 0o300);
        } else if conflict != none {
            f.put(local, "someone's");
        }
        // The copy still has the file itself, not only its record.
        let whole = |f: &Fixture| {
            let copy = copies::folder(&f.j.dir, "R000001");
            assert!(copies::load(&f.j.dir, "R000001").unwrap().is_some());
            let saved = fs::read_to_string(copy.join("files").join(local));
            assert_eq!(saved.unwrap(), local);
        };
        f.j.data.session(&tree, "new".into(), false, now);
        if conflict == early {
            // Someone deletes it before Botmop could note anything more.
            git(&f.tree.repo, &["worktree", "remove", "--force", to]);
            f.j.data = journal::load(&f.j.dir).unwrap();
            assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
            check_at(&mut f, &Idle, 103 + 60 * 24);
            whole(&f);
            continue;
        }
        if conflict == at_once {
            // Whoever closes it before the next run can still get the file.
            let now = f.now + 103 * HOUR;
            maintenance::discard(&mut f.j, "R000001", &Idle, now).unwrap();
            assert_eq!(f.j.data.receipts[0].phase, Phase::Restored);
            fs::remove_file(place.join(local)).unwrap();
            maintenance::restore(&mut f.j, "R000001", now + HOUR).unwrap();
            assert_eq!(fs::read_to_string(place.join(local)).unwrap(), local);
            continue;
        }

        let log = check_at(&mut f, &Idle, 103);
        // Nobody asked to keep it.
        assert!(f.j.data.pins.is_empty());
        let phase = |f: &Fixture| f.j.data.receipts[0].phase.clone();
        let text = |name: &str| fs::read_to_string(place.join(name)).unwrap();
        for name in UNVERIFIED.iter().filter(|name| **name != local) {
            assert_eq!(text(name), *name);
        }
        let copy = copies::folder(&f.j.dir, "R000001");
        let undecided = |f: &Fixture| {
            let saved = copies::load(&f.j.dir, "R000001").unwrap().unwrap();
            saved.undecided()
        };
        if conflict == none {
            assert!(log.contains("R000001  Put back "), "{log}");
            assert!(phase(&f) == Phase::Restored && text(local) == local);
            assert!(!copy.exists());
            continue;
        }
        if conflict == unsure {
            // Every file is back, so the copy only stays for its usual time.
            assert!(log.contains("R000001  Put back "), "{log}");
            assert!(phase(&f) == Phase::Restored && text(local) == local);
            whole(&f);
            assert!(!undecided(&f));
            check_at(&mut f, &Idle, 103 + 29 * 24);
            assert!(copy.exists());
            check_at(&mut f, &Idle, 103 + 31 * 24);
            assert!(!copy.exists());
            chmod(&folder, 0o700);
            continue;
        }
        // A year goes by.
        let year = 103 + 365 * 24;
        for hour in [104, 180, 300, year - 1, year] {
            let log = check_at(&mut f, &Idle, hour);
            assert!(log.contains("R000001  Stopped partway · "), "{log}");
            assert!(log.contains("1 local files there are different"), "{log}");
            assert!(log.contains("Run botmop restore R000001 again"), "{log}");
        }
        assert!(f.j.data.receipts.len() == 1 && phase(&f) == Phase::Removing);
        assert!(text(local) == "someone's" && copy.exists() && undecided(&f));
        let out = botmop(&f, &["status"]).output().unwrap();
        let said = String::from_utf8(out.stdout).unwrap();
        for text in [
            "kept until this cleanup ends",
            "The worktree is back in its folder, but not all of its local files are",
            "Put back the rest with botmop restore R000001",
            "If you don't need the rest, close this with botmop discard R000001",
            "The copy then goes at its time limit",
        ] {
            assert!(said.contains(text), "{text}: {said}");
        }
        assert!(!said.contains("Finish the cleanup"), "{said}");

        if conflict == person {
            // Whoever asks for it hears about the file. From then on the copy
            // has its usual time.
            let now = f.now + (year + 1) * HOUR;
            let e = maintenance::restore(&mut f.j, "R000001", now).unwrap_err();
            assert!(format!("{e:#}").contains("are different"), "{e:#}");
            assert!(phase(&f) == Phase::Restored && !undecided(&f));
            check_at(&mut f, &Idle, year + 29 * 24);
            assert!(copy.exists());
            check_at(&mut f, &Idle, year + 32 * 24);
            assert!(text(local) == "someone's" && !copy.exists());
            continue;
        }
        if conflict == closes {
            // No check ran for longer than the time limit.
            let closed = year + 60 * 24;
            maintenance::discard(&mut f.j, "R000001", &Idle, f.now + closed * HOUR).unwrap();
            assert!(phase(&f) == Phase::Restored && text(local) == "someone's");
            check_at(&mut f, &Idle, closed + 29 * 24);
            assert!(copy.exists());
            check_at(&mut f, &Idle, closed + 31 * 24);
            assert!(!copy.exists());
            continue;
        }
        if conflict == deletes {
            // That ends the cleanup. Nobody has decided about the copy yet, and
            // no check ran for longer than the time limit.
            let path = place.to_str().unwrap();
            git(&f.tree.repo, &["worktree", "remove", "--force", path]);
            f.j.data = journal::load(&f.j.dir).unwrap();
            assert_eq!(phase(&f), Phase::Removed);
            for days in [60, 400] {
                check_at(&mut f, &Idle, year + days * 24);
                whole(&f);
            }
            let out = botmop(&f, &["status"]).output().unwrap();
            let said = String::from_utf8(out.stdout).unwrap();
            for text in [
                "not all of them went back  ·  kept until you decide",
                "Get them with botmop restore R000001",
                "Delete the copy with botmop discard R000001",
            ] {
                assert!(said.contains(text), "{text}: {said}");
            }
            // The worktree that Botmop makes again gets all of them.
            let now = f.now + (year + 401 * 24) * HOUR;
            maintenance::restore(&mut f.j, "R000001", now).unwrap();
            for name in UNVERIFIED {
                assert_eq!(text(name), name);
            }
            assert!(!copy.exists());
            continue;
        }
        // The next run finishes once that file is out of the way.
        fs::remove_file(place.join(local)).unwrap();
        let log = check_at(&mut f, &Idle, year + 1);
        assert!(log.contains("R000001  Put back "), "{log}");
        assert!(phase(&f) == Phase::Restored && text(local) == local);
        assert!(f.j.data.pins.is_empty() && !copy.exists());
    }
}
/// Someone's program writes to such a file while Botmop copies it, then puts
/// the old contents and time back. The copy has the other version then, so
/// the file has to stay.
#[test]
fn a_file_goes_only_when_the_copy_has_the_same_version() {
    struct Swaps {
        file: PathBuf,
        other: &'static str,
        looks: Cell<u32>,
        at: u32,
    }
    impl Host for Swaps {
        fn snapshot(&self) -> Activity {
            self.looks.set(self.looks.get() + 1);
            if self.file.exists() {
                let other = self.looks.get() == self.at;
                kept_time(&self.file, if other { self.other } else { "mine" });
            }
            Activity::default()
        }
    }
    // The tag of a cache says that its folder needs no copy, so another
    // version of that can't count either.
    let tag = "Signature: 8a477f597d28d172789f06886806bc55";
    let notes = "cache/notes.txt";
    for (name, other) in [
        ("tools/dist/lib/bin.js", "other"),
        ("cache/CACHEDIR.TAG", tag),
    ] {
        let mut held = 0;
        for at in 1..=5 {
            let mut f = with_unverified(CLAUDE, true);
            f.put(name, "mine");
            f.put(notes, "mine");
            for hour in &CHECKS[..3] {
                check_at(&mut f, &Idle, *hour);
            }
            assert_eq!(f.j.data.receipts[0].phase, Phase::Staged);
            let file = f.j.stage("R000001").join(name);
            let host = Swaps {
                file: file.clone(),
                other,
                looks: Cell::new(0),
                at,
            };
            let log = check_at(&mut f, &host, 102);
            if f.j.data.receipts[0].phase != Phase::Removed {
                held += 1;
            }
            // The program puts it back as it was. A removal that had begun has
            // put the worktree in its place already.
            for file in [&file, &f.tree.path.join(name)] {
                if file.exists() {
                    kept_time(file, "mine");
                }
            }
            // Whatever happened, the versions that were there come back.
            maintenance::restore(&mut f.j, "R000001", f.now + 103 * HOUR).unwrap();
            for file in [name, notes] {
                let back = fs::read_to_string(f.tree.path.join(file)).unwrap();
                assert_eq!(back, "mine", "{name} {at} {file}: {log}");
            }
        }
        assert!(held > 0, "{name}");
    }
}
#[test]
fn a_copy_that_differs_from_the_main_checkout_keeps_the_worktree() {
    let link = |f: &Fixture, target: &Path| {
        let path = f.tree.path.join("node_modules");
        fs::remove_file(&path).unwrap();
        symlink(target, path).unwrap();
    };
    type Change<'a> = &'a dyn Fn(&Fixture);
    let (extra, unusual) = (
        "Extra files or directories",
        "Link, mount, unusual file or different owner",
    );
    let changes: [(&str, Change); 5] = [
        (extra, &|f| drop(f.put(SETTINGS, "mine"))),
        (extra, &|f| {
            fs::remove_file(f.tree.repo.join(SETTINGS)).unwrap();
        }),
        (unusual, &|f| {
            link(f, &f.tree.repo.parent().unwrap().join("workers"));
        }),
        (unusual, &|f| link(f, Path::new("missing"))),
        (unusual, &|f| {
            let path = f.tree.path.join(SETTINGS);
            fs::remove_file(&path).unwrap();
            symlink(f.tree.repo.join(SETTINGS), path).unwrap();
        }),
    ];
    for (i, (hidden, change)) in changes.iter().enumerate() {
        for (ignored, reason) in [
            ("", "Local changes or untracked files"),
            (".claude/\nnode_modules\n", *hidden),
        ] {
            let mut f = with_copies(CLAUDE);
            fs::write(f.tree.repo.join(".git/info/exclude"), ignored).unwrap();
            change(&f);
            for hour in CHECKS {
                let log = check_at(&mut f, &Idle, hour);
                assert!(log.ends_with(reason), "change {i}: {log}");
            }
            assert!(f.tree.path.exists() && f.j.data.receipts.is_empty());
        }
    }

    // After the move, a change to either side keeps the files for a person.
    for mine in [true, false] {
        let mut f = with_copies(CLAUDE);
        for hour in &CHECKS[..3] {
            check_at(&mut f, &Idle, *hour);
        }
        let staged = f.j.stage("R000001");
        let side = if mine { &staged } else { &f.tree.repo };
        fs::write(side.join(SETTINGS), "changed").unwrap();
        check_at(&mut f, &Idle, 102);
        assert_eq!(f.j.data.receipts[0].phase, Phase::Held);
        maintenance::restore(&mut f.j, "R000001", f.now + 102 * HOUR).unwrap();
        assert!(f.tree.path.join(SETTINGS).is_file());
        assert!(f.tree.path.join("dist/index.html").is_file());
    }
}
#[test]
fn rules_keep_to_the_worktrees_they_were_approved_for() {
    // A rule without quiet days for agents, as every earlier version saved it.
    for path in [CLAUDE, CODEX] {
        let mut f = unfinished(path, None);
        f.j.data.session(&f.tree, "one".into(), true, f.now);
        f.j.data.session(&f.tree, "one".into(), false, f.now);
        let saved = serde_json::to_string(&f.j.data.rules[0].action).unwrap();
        assert!(!saved.contains("agents"), "{saved}");
        f.j.data.rules[0].action = serde_json::from_str(&saved).unwrap();
        for hour in CHECKS {
            let log = check_at(&mut f, &Idle, hour);
            assert!(log.contains("Skipped · Agent worktree"), "{log}");
        }
        assert!(f.tree.path.exists() && f.j.data.receipts.is_empty());
    }

    // A rule for agents leaves a worktree that a person made alone.
    let mut f = unfinished("workers/mine", Some(3));
    f.j.data.session(&f.tree, "one".into(), true, f.now);
    f.j.data.session(&f.tree, "one".into(), false, f.now);
    for hour in CHECKS {
        let log = check_at(&mut f, &Idle, hour);
        assert!(log.contains("Skipped · Not recognized as"), "{log}");
    }
    assert!(f.tree.path.exists());

    // An earlier Botmop reads and saves that rule without its agent part. It
    // must not pass for a rule about ordinary worktrees then.
    let mut f = unfinished("workers/mine", Some(3));
    let mut saved = serde_json::to_value(&f.j.data.rules[0].action).unwrap();
    saved.as_object_mut().unwrap().remove("agents").unwrap();
    assert_eq!(saved["prefix"], "");
    f.j.data.rules[0].action = serde_json::from_value(saved).unwrap();
    for hour in CHECKS {
        let log = check_at(&mut f, &Idle, hour);
        assert!(log.contains("saved only part of this rule"), "{log}");
    }
    assert!(f.tree.path.exists() && f.j.data.receipts.is_empty());
    // A person who looks at the rule sees that too, also without a worktree.
    let mut j = f.command_journal();
    j.data.rules = f.j.data.rules.clone();
    j.save().unwrap();
    let out = botmop(&f, &["status"]).output().unwrap();
    let status = String::from_utf8(out.stdout).unwrap();
    assert!(
        status.contains("Disable it and add it again") && !status.contains("* →"),
        "{status}"
    );

    // Nor may a rule about this computer pass for one about GitHub.
    let mut f = worked(CLAUDE, Some(3));
    on_main(&f, 0, &MERGE);
    let mut saved = serde_json::to_value(&f.j.data.rules[0].action).unwrap();
    saved.as_object_mut().unwrap().remove("local").unwrap();
    f.j.data.rules[0].action = serde_json::from_value(saved).unwrap();
    assert!(f.j.data.rules[0].incomplete());
    for hour in CHECKS {
        let log = check_here(&mut f, &Idle, hour);
        assert!(log.contains("saved only part of this rule"), "{log}");
    }
    assert!(f.tree.path.exists());
}
/// GitHub has no part in a merge on this computer.
struct NoGithub;
impl Provider for NoGithub {
    fn identify(&self, _: &Path) -> Result<Remote> {
        panic!("asked GitHub")
    }
    fn check(&self, _: &Tree, _: &Remote, _: &str) -> Result<Merge> {
        panic!("asked GitHub")
    }
}
fn check_here(f: &mut Fixture, host: &dyn Host, hour: u64) -> String {
    let now = f.now + hour * HOUR;
    maintenance::run(&mut f.j, host, &NoGithub, now)
        .unwrap()
        .join("\n")
}
/// As `finished`, with a commit of its own, under a rule for work that is
/// merged on this computer.
fn worked(path: &str, agent_days: Option<u64>) -> Fixture {
    let mut f = unfinished(path, agent_days);
    f.put("feature.js", "work");
    git(&f.tree.path, &["add", "."]);
    git(&f.tree.path, &["commit", "-m", "Feature"]);
    f.tree = f.tree.refresh().unwrap();
    f.j.data.session(&f.tree, "one".into(), true, f.now);
    f.j.data.session(&f.tree, "one".into(), false, f.now);
    if let Action::Merged { remote, local, .. } = &mut f.j.data.rules[0].action {
        *remote = Remote::default();
        *local = true;
    }
    f
}
/// Change the main checkout's branch at one hour after the rule was approved.
fn on_main(f: &Fixture, hour: u64, args: &[&str]) {
    git_at(&f.tree.repo, f.now + hour * HOUR, args);
}
const MERGE: [&str; 4] = ["merge", "--no-ff", "--no-edit", "agent/done"];
const FORWARD: [&str; 3] = ["merge", "--ff-only", "agent/done"];
#[test]
fn work_merged_on_this_computer_goes_without_github() {
    for (path, agent_days) in [(CLAUDE, Some(3)), (CODEX, Some(3)), ("mine/a", None)] {
        for (merge, pushed) in [(&MERGE[..], true), (&FORWARD[..], false)] {
            let mut f = worked(path, agent_days);
            on_main(&f, 0, merge);
            if pushed {
                let remote = f.tree.repo.parent().unwrap().join("remote.git");
                let remote = remote.to_str().unwrap();
                git(&f.tree.repo, &["init", "--bare", remote]);
                git(&f.tree.repo, &["remote", "add", "origin", remote]);
                git(&f.tree.repo, &["push", "origin", "main"]);
            }
            check_here(&mut f, &Idle, 0);
            // Other work goes into main meanwhile, also in the undo hour.
            on_main(&f, 50, &["commit", "--allow-empty", "-m", "Next"]);
            check_here(&mut f, &Idle, 100);
            let log = check_here(&mut f, &Idle, 101);
            assert!(log.contains("undo with botmop restore"), "{path}: {log}");
            on_main(&f, 101, &["commit", "--allow-empty", "-m", "Later"]);
            let log = check_here(&mut f, &Idle, 102);
            assert!(log.contains("Removed checkout · branch kept"), "{log}");
            assert!(!f.tree.path.exists() && !f.j.stage("R000001").exists());
            let branch = git_output(&f.tree.repo, &["rev-parse", "refs/heads/agent/done"]);
            assert_eq!(branch.trim(), f.tree.head);
            assert!(f.tree.repo.join("feature.js").is_file());
        }
    }
}
#[test]
fn work_has_to_stay_in_the_local_branch_for_three_days() {
    // An ordinary worktree is quiet after a day, so only the merge is new.
    let mut f = worked("mine/a", None);
    on_main(&f, 0, &MERGE);
    for hour in 0..72 {
        let log = check_here(&mut f, &Idle, hour);
        let waits = format!("Waiting · In main for {} of 3 days", hour / 24);
        assert!(hour < 24 || log.ends_with(&waits), "{hour}: {log}");
        assert!(f.tree.path.exists());
    }
    assert!(check_here(&mut f, &Idle, 72).contains("Staged"));

    // A merge that was undone and made again counts from the second time.
    let mut f = worked(CLAUDE, Some(3));
    on_main(&f, 0, &FORWARD);
    check_here(&mut f, &Idle, 0);
    on_main(&f, 40, &["reset", "--hard", "HEAD~1"]);
    on_main(&f, 41, &FORWARD);
    check_here(&mut f, &Idle, 100);
    let log = check_here(&mut f, &Idle, 101);
    assert!(log.ends_with("Waiting · In main for 2 of 3 days"), "{log}");
    check_here(&mut f, &Idle, 112);
    assert!(check_here(&mut f, &Idle, 113).contains("Staged"));
}
#[test]
fn unclear_or_undone_local_merges_keep_the_worktree() {
    let main_log = |f: &Fixture| f.tree.repo.join(".git/logs/refs/heads/main");
    let rewrite_log = |f: &Fixture, keep: &dyn Fn(usize) -> bool| {
        let text = fs::read_to_string(main_log(f)).unwrap();
        let lines = text.lines().enumerate().filter(|(i, _)| keep(*i));
        let kept: String = lines.map(|(_, line)| format!("{line}\n")).collect();
        fs::write(main_log(f), kept).unwrap();
    };
    let missing = "Its last commit isn't in the target branch on this computer";
    let unclear = "Git's log doesn't show when the target branch got this work";
    type Story<'a> = (&'a str, &'a dyn Fn(&mut Fixture));
    let stories: [Story; 12] = [
        (missing, &|_| {}),
        (missing, &|f| {
            on_main(f, 0, &["merge", "--squash", "agent/done"]);
            on_main(f, 0, &["commit", "-m", "Squashed"]);
        }),
        // Only part of the work is in.
        (missing, &|f| {
            on_main(f, 0, &MERGE);
            f.put("more.js", "more");
            git(&f.tree.path, &["add", "."]);
            git(&f.tree.path, &["commit", "-m", "More"]);
        }),
        (missing, &|f| {
            on_main(f, 0, &MERGE);
            on_main(f, 0, &["reset", "--hard", "HEAD~1"]);
        }),
        ("The target branch reverted this work", &|f| {
            on_main(f, 0, &MERGE);
            on_main(f, 0, &["revert", "--no-edit", "-m", "1", "HEAD"]);
        }),
        ("The target branch reverted this work", &|f| {
            on_main(f, 0, &FORWARD);
            on_main(f, 0, &["revert", "--no-edit", "HEAD"]);
        }),
        ("Git has no log of when this branch changed", &|f| {
            on_main(f, 0, &MERGE);
            fs::remove_file(main_log(f)).unwrap();
        }),
        // The line before the merge is gone, then one after it.
        (unclear, &|f| {
            on_main(f, 0, &MERGE);
            rewrite_log(f, &|i| i > 0);
        }),
        (unclear, &|f| {
            on_main(f, 0, &MERGE);
            on_main(f, 0, &["commit", "--allow-empty", "-m", "Next"]);
            on_main(f, 0, &["commit", "--allow-empty", "-m", "Later"]);
            rewrite_log(f, &|i| i != 2);
        }),
        (unclear, &|f| {
            on_main(f, 0, &MERGE);
            rewrite_log(f, &|i| i == 0);
        }),
        ("The target branch isn't on this computer", &|f| {
            if let Action::Merged { base, .. } = &mut f.j.data.rules[0].action {
                *base = "release".into();
            }
        }),
        ("branch reused since merge", &|f| {
            on_main(f, 0, &MERGE);
            on_main(f, 0, &["commit", "--allow-empty", "-m", "Next"]);
            git_at(&f.tree.path, f.now + HOUR, &["merge", "--ff-only", "main"]);
        }),
    ];
    for (i, (reason, story)) in stories.iter().enumerate() {
        let mut f = worked(CLAUDE, Some(3));
        story(&mut f);
        for hour in CHECKS {
            let log = check_here(&mut f, &Idle, hour);
            assert!(log.ends_with(reason), "story {i}: {log}");
        }
        assert!(f.tree.path.join("feature.js").is_file());
        assert!(f.j.data.receipts.is_empty());
    }

    // A new worktree starts at a commit that main has. Nobody worked there.
    let mut f = worked(CLAUDE, Some(3));
    git(&f.tree.path, &["reset", "--hard", "main"]);
    let log = f.tree.repo.join(".git/logs/refs/heads/agent/done");
    let head = f.tree.admin.join("logs/HEAD");
    for path in [log, head] {
        let first = fs::read_to_string(&path).unwrap();
        fs::write(path, first.lines().next().unwrap().to_owned() + "\n").unwrap();
    }
    for hour in CHECKS {
        let log = check_here(&mut f, &Idle, hour);
        assert!(log.ends_with("No commits were made here yet"), "{log}");
    }
}
#[test]
fn a_local_merge_undone_in_the_undo_hour_brings_the_worktree_back() {
    // Before the last check, and at each look at running programs until the
    // last one before Git removes the worktree. The merge can also leave and
    // come back, which starts its wait again.
    for back in [false, true] {
        for at in 0..=4 {
            let mut f = worked(CLAUDE, Some(3));
            on_main(&f, 0, &MERGE);
            for hour in &CHECKS[..3] {
                check_here(&mut f, &Idle, *hour);
            }
            assert_eq!(f.j.data.receipts[0].phase, Phase::Staged);
            let (repo, now) = (f.tree.repo.clone(), f.now + 102 * HOUR);
            let undo = || {
                git_at(&repo, now, &["reset", "--hard", "HEAD~1"]);
                if back {
                    git_at(&repo, now, &["reset", "--hard", "HEAD@{1}"]);
                }
            };
            if at == 0 {
                undo();
            }
            let host = During {
                looks: Cell::new(0),
                at,
                act: undo,
            };
            let log = check_here(&mut f, &host, 102);
            let why = if back { "" } else { "Its last commit isn't in" };
            assert!(log.contains(why), "{back} {at}: {log}");
            // The last look comes once files had begun to go.
            let said = if at < 3 { "  Held · " } else { "  Put back " };
            assert!(log.contains(said), "{back} {at}: {log}");
            maintenance::restore(&mut f.j, "R000001", now).unwrap();
            assert!(f.tree.path.join("feature.js").is_file(), "{back} {at}");
            // The last look comes after the build folder went.
            let built = f.tree.path.join("dist/index.html").is_file();
            assert_eq!(built, at < 4, "{back} {at}");
        }
    }
}
#[test]
fn a_local_merge_undone_while_the_worktree_is_moved_aside_keeps_it() {
    // At each look at running programs in the hour that moves it aside.
    for at in 1..=3 {
        let mut f = worked(CLAUDE, Some(3));
        on_main(&f, 0, &MERGE);
        for hour in &CHECKS[..2] {
            check_here(&mut f, &Idle, *hour);
        }
        let (repo, now) = (f.tree.repo.clone(), f.now + CHECKS[2] * HOUR);
        let host = During {
            looks: Cell::new(0),
            at,
            act: || git_at(&repo, now, &["reset", "--hard", "HEAD~1"]),
        };
        let log = check_here(&mut f, &host, CHECKS[2]);
        assert!(host.looks.get() >= at, "{at}: {log}");
        let staged = f.j.data.receipts.iter().any(|r| r.phase == Phase::Staged);
        assert!(!staged, "{at}: {log}");
        // The last look comes after the move. Then it waits aside for restore.
        let aside = at == 3;
        assert_eq!(!f.tree.path.exists(), aside, "{at}: {log}");
        if aside {
            assert_eq!(f.j.data.receipts[0].phase, Phase::Intent, "{log}");
            maintenance::restore(&mut f.j, "R000001", now).unwrap();
        }
        assert!(f.tree.path.join("feature.js").is_file(), "{at}: {log}");
    }
}
#[test]
fn a_restore_that_stopped_after_git_moved_the_worktree_back_finishes() {
    // The journal reads a cleanup whose staging is empty as finished.
    for removed in [false, true] {
        let mut f = worked(CLAUDE, Some(3));
        on_main(&f, 0, &MERGE);
        for hour in &CHECKS[..3] {
            check_here(&mut f, &Idle, *hour);
        }
        assert_eq!(f.j.data.receipts[0].phase, Phase::Staged);
        // Botmop stopped after Git moved it back, before noting that.
        let staged = f.j.stage("R000001");
        let (from, to) = (staged.to_str().unwrap(), f.tree.path.to_str().unwrap());
        git(&f.tree.repo, &["worktree", "move", "--", from, to]);
        if removed {
            f.j.data.receipts[0].phase = Phase::Removed;
        }
        maintenance::restore(&mut f.j, "R000001", f.now).unwrap();
        assert_eq!(f.j.data.receipts[0].phase, Phase::Restored, "{removed}");
        assert!(f.tree.path.join("feature.js").is_file(), "{removed}");
    }
}
/// Links in Git to a file beside them, to one outside and to nothing.
fn with_links(path: &str, agent_days: Option<u64>) -> (Fixture, PathBuf) {
    let mut f = worked(path, agent_days);
    let outside = f.tree.repo.parent().unwrap().join("shared.md");
    fs::write(&outside, "shared").unwrap();
    f.put("AGENTS.md", "rules");
    for (link, target) in [
        ("CLAUDE.md", Path::new("AGENTS.md")),
        ("shared.md", &outside),
        ("later.md", Path::new("../not here")),
    ] {
        symlink(target, f.tree.path.join(link)).unwrap();
    }
    git(&f.tree.path, &["add", "."]);
    git(&f.tree.path, &["commit", "-m", "Links"]);
    f.tree = f.tree.refresh().unwrap();
    on_main(&f, 0, &MERGE);
    (f, outside)
}
#[test]
fn tracked_links_go_and_what_they_point_to_stays() {
    for (path, agent_days) in [(CLAUDE, Some(3)), ("mine/a", None)] {
        let (mut f, outside) = with_links(path, agent_days);
        for hour in &CHECKS[..3] {
            check_here(&mut f, &Idle, *hour);
        }
        assert_eq!(f.j.data.receipts[0].phase, Phase::Staged);
        maintenance::restore(&mut f.j, "R000001", f.now + 101 * HOUR).unwrap();
        let link = |name: &str| fs::read_link(f.tree.path.join(name)).unwrap();
        assert_eq!(link("CLAUDE.md"), Path::new("AGENTS.md"));
        assert_eq!(link("shared.md"), outside);
        assert_eq!(link("later.md"), Path::new("../not here"));

        f.j.data.pins.clear();
        for hour in CHECKS {
            check_here(&mut f, &Idle, 200 + hour);
        }
        assert_eq!(f.j.data.receipts[1].phase, Phase::Removed);
        assert!(!f.tree.path.exists() && !f.j.stage("R000002").exists());
        assert_eq!(fs::read_to_string(outside).unwrap(), "shared");
    }
}
#[test]
fn changed_and_unknown_links_keep_the_worktree() {
    let local = "Local changes or untracked files";
    type Change<'a> = (&'a str, &'a dyn Fn(&Fixture));
    let changes: [Change; 5] = [
        (local, &|f| {
            fs::remove_file(f.tree.path.join("CLAUDE.md")).unwrap();
            symlink("package.json", f.tree.path.join("CLAUDE.md")).unwrap();
        }),
        // The same words in a file instead of a link.
        (local, &|f| {
            fs::remove_file(f.tree.path.join("CLAUDE.md")).unwrap();
            f.put("CLAUDE.md", "AGENTS.md");
        }),
        (local, &|f| {
            symlink("AGENTS.md", f.tree.path.join("NOTES.md")).unwrap();
        }),
        ("Link, mount, unusual file or different owner", &|f| {
            symlink("AGENTS.md", f.tree.path.join(".env")).unwrap();
        }),
        ("Hidden index changes or submodule", &|f| {
            let entry = format!("160000,{},vendored", f.tree.head);
            let add = ["update-index", "--add", "--cacheinfo", &entry];
            git(&f.tree.path, &add);
        }),
    ];
    for (i, (reason, change)) in changes.iter().enumerate() {
        let (mut f, _) = with_links(CLAUDE, Some(3));
        change(&f);
        for hour in CHECKS {
            let log = check_here(&mut f, &Idle, hour);
            assert!(log.ends_with(reason), "change {i}: {log}");
        }
        assert!(f.tree.path.exists() && f.j.data.receipts.is_empty());
    }
}
/// A project can ask Git for Windows line endings, so a file on disk differs
/// from the one Git keeps. It still goes, and comes back the same.
#[test]
fn a_file_that_git_writes_with_windows_line_endings_goes() {
    let calendar = "BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n";
    let with_calendar = |content: &str, ending: &str, ignores: &str| {
        let mut f = worked(CLAUDE, Some(3));
        fs::write(f.tree.repo.join(".git/info/exclude"), ignores).unwrap();
        f.put(".gitattributes", &format!("*.ics text eol={ending}\n"));
        f.put("launch.ics", content);
        git(&f.tree.path, &["add", "."]);
        git(&f.tree.path, &["commit", "-m", "Calendar"]);
        f.tree = f.tree.refresh().unwrap();
        on_main(&f, 0, &MERGE);
        let kept = git_output(&f.tree.path, &["show", "HEAD:launch.ics"]);
        assert_eq!(kept, calendar.replace('\r', ""));
        f
    };
    let mut f = with_calendar(calendar, "crlf", "");
    for hour in CHECKS {
        check_here(&mut f, &Idle, hour);
    }
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    assert!(!f.tree.path.exists());
    maintenance::restore(&mut f.j, "R000001", f.now + 9999 * HOUR).unwrap();
    let back = fs::read_to_string(f.tree.path.join("launch.ics")).unwrap();
    assert_eq!(back, calendar);

    // Git calls these unchanged too, but a new checkout would have another
    // file: one kind of line ending in place of two, or the other kind.
    let mixed = "BEGIN:VCALENDAR\r\nEND:VCALENDAR\n";
    for (content, ending) in [(mixed, "crlf"), (calendar, "lf")] {
        let mut f = with_calendar(content, ending, "");
        for hour in CHECKS {
            let log = check_here(&mut f, &Idle, hour);
            assert!(log.ends_with("Tracked files changed"), "{ending}: {log}");
        }
        assert!(f.tree.path.exists());
    }
    // Attributes that Git ignores would go with the worktree, and a new
    // checkout wouldn't have them.
    let mut f = with_calendar(calendar, "crlf", ".gitattributes\n");
    copy_ignored(&mut f, true);
    for hour in CHECKS {
        let log = check_here(&mut f, &Idle, hour);
        assert!(log.ends_with("Tracked files changed"), "{log}");
    }
    assert!(f.tree.path.exists() && f.j.data.receipts.is_empty());
    // An edit keeps the worktree as in any other file.
    let mut f = with_calendar(calendar, "crlf", "");
    f.put("launch.ics", &calendar.replace("END", "MINE"));
    for hour in CHECKS {
        let log = check_here(&mut f, &Idle, hour);
        assert!(log.ends_with("Local changes or untracked files"), "{log}");
    }
    assert!(f.tree.path.exists() && f.j.data.receipts.is_empty());
}
/// Let the fixture's rule for agent worktrees take every branch.
fn every_branch(f: &mut Fixture) {
    if let Action::Merged {
        agents: Some(agents),
        ..
    } = &mut f.j.data.rules[0].action
    {
        agents.prefix.clear()
    }
}
/// Another worktree beside the fixture's, with a build and an ended session.
fn another(f: &mut Fixture, name: &str, add: &[&str]) -> Tree {
    let path = f.tree.path.with_file_name(name);
    let start = [&["worktree", "add", path.to_str().unwrap()], add].concat();
    git(&f.tree.repo, &start);
    let tree = git::lookup(&f.tree.repo, &path).unwrap();
    let first = std::mem::replace(&mut f.tree, tree.clone());
    f.site();
    f.tree = first;
    f.j.data.session(&tree, "one".into(), true, f.now);
    f.j.data.session(&tree, "one".into(), false, f.now);
    tree
}
#[test]
fn one_rule_can_cover_agent_worktrees_on_every_branch() {
    for every in [true, false] {
        let mut f = finished(CLAUDE);
        if every {
            every_branch(&mut f);
        }
        let branches = ["feat/one", "worktree-two", "fix"];
        let others = branches.map(|b| another(&mut f, &b.replace('/', "-"), &["-b", b]));
        for hour in CHECKS {
            let log = check_at(&mut f, &Idle, hour);
            // A rule with a prefix is only about branches that start with it.
            assert_eq!(log.lines().count(), if every { 4 } else { 1 }, "{log}");
        }
        assert!(!f.tree.path.exists());
        for (tree, branch) in others.iter().zip(branches) {
            assert_eq!(tree.path.exists(), !every, "{branch}");
            let kept = git_output(
                &f.tree.repo,
                &["rev-parse", &format!("refs/heads/{branch}")],
            );
            assert_eq!(kept.trim(), tree.head);
        }
    }
}
#[test]
fn a_rule_for_every_branch_keeps_the_target_and_unmerged_work() {
    let mut f = finished(CLAUDE);
    every_branch(&mut f);
    git(&f.tree.repo, &["switch", "-c", "elsewhere"]);
    let target = another(&mut f, "target", &["main"]);
    let detached = another(&mut f, "detached", &["--detach", "main"]);
    let unmerged = another(&mut f, "unmerged", &["-b", "feat/open"]);
    git(&unmerged.path, &["commit", "--allow-empty", "-m", "Open"]);
    for hour in CHECKS {
        let log = check_at(&mut f, &Idle, hour);
        for (tree, reason) in [
            (&target, "On the branch that others merge into"),
            (&detached, "No branch checked out"),
            (&unmerged, "no exact merged PR"),
        ] {
            let line = format!("{}  Skipped · {reason}", tree.id());
            assert!(log.contains(&line), "{log}");
            assert!(tree.path.join("dist/index.html").is_file());
        }
    }
    assert!(!f.tree.path.exists());
}
#[test]
fn a_short_session_while_a_worktree_is_checked_restarts_its_quiet_period() {
    for (path, agent_days) in [(CLAUDE, Some(3)), (CODEX, Some(3)), ("mine/a", None)] {
        // The session starts and ends before the first check, before the move
        // or after it.
        for at in 1..=3 {
            let mut f = unfinished(path, agent_days);
            f.j.data.session(&f.tree, "one".into(), true, f.now);
            f.j.data.session(&f.tree, "one".into(), false, f.now);
            check_at(&mut f, &Idle, 0);
            check_at(&mut f, &Idle, 100);
            let (dir, tree, now) = (f.j.dir.clone(), f.tree.clone(), f.now + 101 * HOUR);
            let host = During {
                looks: Cell::new(0),
                at,
                act: || {
                    for start in [true, false] {
                        let event = Event {
                            tree: tree.clone(),
                            session: "brief".into(),
                            start,
                            at: now,
                        };
                        journal::record(&dir, &event).unwrap();
                    }
                },
            };
            let log = check_at(&mut f, &host, 101);
            assert!(log.contains("Skipped · A session just ran"), "{at}: {log}");
            if at == 3 {
                // It had already moved, so a person has to bring it back.
                assert_eq!(f.j.data.receipts[0].phase, Phase::Intent);
                maintenance::restore(&mut f.j, "R000001", now).unwrap();
            } else {
                assert!(f.j.data.receipts.is_empty(), "{at}: {log}");
            }
            assert!(f.tree.path.join("dist/index.html").is_file());
            let log = check_at(&mut f, &Idle, 102);
            assert!(!log.contains("Staged") && f.tree.path.exists(), "{log}");
        }
    }
}
#[test]
fn a_main_checkout_that_changes_during_removal_leaves_the_last_copy() {
    // While the build folder is deleted, and just before the copy goes.
    for at in [3, 4] {
        let mut f = with_copies(CLAUDE);
        for hour in &CHECKS[..3] {
            check_at(&mut f, &Idle, *hour);
        }
        let main = f.tree.repo.join(SETTINGS);
        let host = During {
            looks: Cell::new(0),
            at,
            act: || fs::write(&main, "changed").unwrap(),
        };
        let log = check_at(&mut f, &host, 102);
        assert!(log.contains("no longer matches"), "{at}: {log}");
        maintenance::restore(&mut f.j, "R000001", f.now + 102 * HOUR).unwrap();
        let copy = fs::read_to_string(f.tree.path.join(SETTINGS)).unwrap();
        assert_eq!(copy, r#"{"permissions":{}}"#);
    }
}
#[test]
fn agent_worktrees_need_their_own_approval_on_the_command_line() {
    let f = unfinished(CLAUDE, Some(3));
    let origin = "https://github.com/example/app.git";
    git(&f.tree.repo, &["remote", "add", "origin", origin]);
    let root = f.tree.path.parent().unwrap().to_str().unwrap();
    let preview = |more: &[&str]| {
        let args = ["auto", "merged", "--root", root, "--base", "main"];
        let out = botmop(&f, &[&args, more].concat()).output().unwrap();
        let text = [out.stdout, out.stderr].concat();
        (out.status.success(), String::from_utf8(text).unwrap())
    };
    let (ok, text) = preview(&["--prefix", "agent/"]);
    assert!(!ok && text.contains("add --agents"), "{text}");
    let (ok, text) = preview(&["--prefix", "agent/", "--days", "7"]);
    assert!(!ok && text.contains("--agents"), "{text}");
    let (ok, text) = preview(&["--prefix", "agent/", "--agents", "--days", "2"]);
    assert!(!ok && text.contains("3..=3650"), "{text}");
    let (ok, text) = preview(&["--prefix", "worktree", "--agents"]);
    assert!(!ok && text.contains("ending in / or -"), "{text}");

    let (ok, text) = preview(&["--prefix", "worktree-", "--agents"]);
    assert!(ok && text.contains("3 quiet days"), "{text}");
    let (ok, text) = preview(&["--prefix", "agent/", "--agents", "--days", "7"]);
    assert!(ok && text.contains("7 quiet days"), "{text}");
    assert!(text.contains("Codex and Claude Code worktrees for agent/*"));
    assert!(text.contains("1 hour to undo  ·  branches kept"), "{text}");

    // Other ignored files keep a worktree unless the rule copies them first.
    assert!(
        text.contains("Any other ignored file blocks removal"),
        "{text}"
    );
    for more in [&["--agents", "--copy-ignored"][..], &["--agents"]] {
        let (ok, text) = preview(&[&["--prefix", "agent/"], more].concat());
        let copies = text.contains("once Botmop has copied it. The copy stays for 30 days");
        assert!(ok && copies == (more.len() == 2), "{text}");
    }

    // Every branch has to be asked for, and only agent worktrees can have it.
    let (ok, text) = preview(&["--agents", "--any-branch"]);
    assert!(
        ok && text.contains("for every branch merged into main"),
        "{text}"
    );
    for (more, reason) in [
        (&["--agents"][..], "--prefix"),
        (&["--any-branch"], "--agents"),
        (&["--agents", "--prefix", ""], "ending in / or -"),
        (
            &["--agents", "--any-branch", "--prefix", "a/"],
            "cannot be used",
        ),
    ] {
        let (ok, text) = preview(more);
        assert!(!ok && text.contains(reason), "{more:?}: {text}");
    }

    // Merges on this computer need no remote, only a branch to look at.
    git(&f.tree.repo, &["remote", "remove", "origin"]);
    let (ok, text) = preview(&["--agents", "--any-branch", "--local"]);
    assert!(ok && text.contains("GitHub isn't asked"), "{text}");
    let (ok, text) = preview(&["--agents", "--any-branch"]);
    assert!(
        !ok && text.contains("origin on github.com") && !text.contains("git config"),
        "{text}"
    );
    let args = ["auto", "merged", "--local", "--agents", "--any-branch"];
    let more = ["--root", root, "--base", "release"];
    let out = botmop(&f, &[&args[..], &more].concat()).output().unwrap();
    let text = String::from_utf8(out.stderr).unwrap();
    assert!(
        text.contains("target branch isn't on this computer"),
        "{text}"
    );
    git(&f.tree.repo, &["remote", "add", "origin", origin]);

    // Codex can keep its worktrees elsewhere, and none has to be there yet.
    let home = f.tree.repo.parent().unwrap().join("other");
    let root = home.join("worktrees");
    fs::create_dir_all(&root).unwrap();
    let args = ["auto", "merged", "--prefix", "codex/", "--root"];
    let mut preview = botmop(&f, &[&args[..], &[root.to_str().unwrap()]].concat());
    assert!(preview.output().unwrap().status.success());
    let out = preview.env("CODEX_HOME", &home).output().unwrap();
    let text = String::from_utf8(out.stderr).unwrap();
    assert!(text.contains("add --agents"), "{text}");
}
/// Run the real command against a private folder of its own.
fn botmop(f: &Fixture, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_botmop"));
    c.args(args)
        .current_dir(&f.tree.repo)
        .env("XDG_STATE_HOME", f.tree.repo.parent().unwrap().join("xdg"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    c
}
/// Tell Botmop about a session as an agent does.
fn session_event(f: &Fixture, event: &str, id: &str, cwd: &Path) -> std::process::Child {
    let mut child = botmop(f, &["hook"]).spawn().unwrap();
    let body = serde_json::json!({
        "hook_event_name": event,
        "session_id": id,
        "cwd": cwd,
    });
    let mut input = child.stdin.take().unwrap();
    input.write_all(body.to_string().as_bytes()).unwrap();
    child
}
/// A home folder with nothing but the projects a test adds.
struct Home(Fixture, PathBuf);
impl Home {
    fn new() -> Self {
        let f = Fixture::new();
        let home = f.tree.repo.parent().unwrap().join("home");
        fs::create_dir(&home).unwrap();
        Self(f, home)
    }
    /// Add a repository with one linked worktree outside the projects folder.
    fn project(&self, path: &str) -> PathBuf {
        let repo = self.1.join(path);
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-b", "main"]);
        fs::write(
            repo.join("package.json"),
            r#"{"scripts":{"build":"vite build"}}"#,
        )
        .unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "Fixture"]);
        let tree = self.1.join("trees").join(path);
        git(
            &repo,
            &["worktree", "add", "-b", "fix", tree.to_str().unwrap()],
        );
        tree
    }
    fn run(&self, args: &[&str]) -> (bool, String) {
        let mut c = botmop(&self.0, args);
        c.current_dir(&self.1).env("HOME", &self.1);
        for name in [
            "CLAUDE_CONFIG_DIR",
            "CODEX_HOME",
            "XDG_CONFIG_HOME",
            "GIT_CONFIG_GLOBAL",
        ] {
            c.env_remove(name);
        }
        let out = c.output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let errors = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.success(), text + &errors)
    }
    /// Scan without naming a repository.
    fn scan(&self) -> (Vec<serde_json::Value>, String) {
        let (ok, text) = self.run(&["scan", "--json"]);
        assert!(ok, "{text}");
        let report: serde_json::Value = serde_json::from_str(&text).unwrap();
        let rows = report["rows"].as_array().unwrap().clone();
        (rows, report["warnings"].to_string())
    }
}
#[test]
fn saved_project_folders_are_scanned() {
    let home = Home::new();
    let tree = home.project("Code/team/app");
    let code = home.1.join("Code");
    let code = code.to_str().unwrap();
    assert!(home.scan().0.is_empty());
    let hint = "botmop config folders ~/Code";
    let (_, text) = home.run(&["scan"]);
    assert!(text.contains(hint), "{text}");

    // The home folder holds far more than projects.
    let (ok, text) = home.run(&["config", "folders", home.1.to_str().unwrap()]);
    assert!(!ok && text.contains("not your whole home folder"), "{text}");
    let (ok, text) = home.run(&["config", "folders", code]);
    assert!(
        ok && text.contains("  ~/Code") && !text.contains(hint),
        "{text}"
    );
    let (rows, warnings) = home.scan();
    assert_eq!(rows.len(), 1, "{warnings}");
    assert_eq!(rows[0]["tree"]["path"], tree.to_str().unwrap());

    // A missing folder doesn't hide the others, and can still be removed.
    let gone = home.1.join("gone");
    fs::create_dir(&gone).unwrap();
    assert!(home.run(&["config", "folders", gone.to_str().unwrap()]).0);
    fs::remove_dir(&gone).unwrap();
    let (rows, warnings) = home.scan();
    assert!(rows.len() == 1 && warnings.contains("gone"), "{warnings}");
    let remove = |path: &str| home.run(&["config", "folders", "--remove", path]);
    assert!(remove(gone.to_str().unwrap()).0);
    assert!(remove(code).0 && !remove(code).0);
    assert!(home.scan().0.is_empty());
    // They know about the folder and took it out.
    let (_, text) = home.run(&["scan"]);
    assert!(!text.contains(hint), "{text}");
}
#[test]
fn one_unreadable_project_does_not_hide_the_others() {
    use std::os::unix::fs::PermissionsExt;
    let home = Home::new();
    let tree = home.project("dev/app");
    fs::create_dir_all(home.1.join("dev/broken/.git/worktrees")).unwrap();
    fs::create_dir_all(home.1.join("dev/group/private")).unwrap();
    fs::create_dir(home.1.join("dev/locked")).unwrap();
    let closed = [home.1.join("dev/locked"), home.1.join("dev/group/private")];
    let allow = |mode| {
        for dir in &closed {
            fs::set_permissions(dir, fs::Permissions::from_mode(mode)).unwrap();
        }
    };
    allow(0o000);
    let (rows, warnings) = home.scan();
    allow(0o700);
    assert_eq!(rows.len(), 1, "{warnings}");
    assert_eq!(rows[0]["tree"]["path"], tree.to_str().unwrap());
    for name in ["dev/broken", "dev/locked", "dev/group/private"] {
        assert_eq!(warnings.matches(name).count(), 1, "{name}: {warnings}");
    }

    let folders = home.0.tree.repo.parent().unwrap().join("xdg/botmop");
    assert!(
        home.run(&["config", "folders", closed[0].to_str().unwrap()])
            .0
    );
    fs::write(folders.join("folders.json"), "damaged").unwrap();
    let (rows, warnings) = home.scan();
    assert!(
        rows.len() == 1 && warnings.contains("folders.json"),
        "{warnings}"
    );
}
#[test]
fn personally_ignored_files_are_not_local_changes() {
    let home = Home::new();
    let tree = home.project("dev/app");
    let blocked = |code: &str| home.scan().0[0]["reasons"].to_string().contains(code);
    assert!(!blocked("local_changes"));
    fs::write(tree.join(".DS_Store"), "Finder").unwrap();
    assert!(blocked("local_changes"));
    fs::create_dir_all(home.1.join(".config/git")).unwrap();
    fs::write(home.1.join(".config/git/ignore"), ".DS_Store\n").unwrap();
    assert!(!blocked("local_changes"));
    fs::write(tree.join("notes.txt"), "mine").unwrap();
    assert!(blocked("local_changes"));
    fs::remove_file(tree.join("notes.txt")).unwrap();

    // A file named in the settings replaces the usual one.
    fs::write(home.1.join("mine"), "nothing\n").unwrap();
    let settings = "[core]\n\texcludesFile = ~/mine\n";
    fs::write(home.1.join(".gitconfig"), settings).unwrap();
    assert!(blocked("local_changes"));
    fs::write(home.1.join("mine"), ".DS_Store\n").unwrap();
    assert!(!blocked("local_changes"));
    // The repository's setting replaces the personal file in both directions.
    git(&tree, &["config", "core.excludesFile", "/dev/null"]);
    assert!(blocked("local_changes"));
    fs::write(home.1.join("project"), ".DS_Store\nnotes.txt\n").unwrap();
    git(&tree, &["config", "core.excludesFile", "~/project"]);
    fs::write(tree.join("notes.txt"), "project cache").unwrap();
    assert!(!blocked("local_changes"));
}
/// Run in a separate process with its own home and personal ignore file.
#[test]
fn personal_ignores_never_allow_a_deletion() {
    let name = "personal_ignores_never_allow_a_deletion";
    if std::env::var_os("BOTMOP_PERSONAL_IGNORES").is_none() {
        let home = disposable::folder().unwrap();
        fs::create_dir_all(home.path().join(".config/git")).unwrap();
        fs::write(home.path().join(".config/git/ignore"), ".DS_Store\ndist/\n").unwrap();
        let out = Command::new(std::env::current_exe().unwrap())
            .args([name, "--exact"])
            .env("BOTMOP_PERSONAL_IGNORES", "1")
            .env("HOME", home.path())
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("GIT_CONFIG_GLOBAL")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
        assert!(out.status.success() && text.contains("1 passed"), "{text}");
        return;
    }
    let mut f = Fixture::new();
    f.site();
    assert_eq!(f.reason("dist"), "ready");
    // Only the project can say that a folder is generated.
    f.put(".gitignore", "node_modules/\n");
    git(&f.tree.path, &["commit", "-am", "Keep dist"]);
    f.tree = f.tree.refresh().unwrap();
    assert!(f.tree.check().is_ok());
    assert_eq!(f.reason("dist"), "not_ignored");
    // Git would delete an extra file along with the worktree.
    fs::remove_dir_all(f.tree.path.join("dist")).unwrap();
    assert!(f.tree.pristine(&Default::default()).is_ok());
    f.put(".DS_Store", "Finder");
    assert!(f.tree.check().is_ok());
    let error = f.tree.pristine(&Default::default()).unwrap_err();
    assert_eq!(error.to_string(), "extra_files");
    // An unmerged change still wins over a personal ignore.
    assert!(f.review().is_none());
    git(&f.tree.repo, &["merge", "--ff-only", "agent/fix"]);
    // Whole worktree removal includes personally ignored files.
    let plan = f.review().unwrap();
    maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    assert!(!f.tree.path.exists());
}
#[test]
fn a_deleted_worktree_does_not_stop_setup() {
    let home = Home::new();
    let tree = home.project("dev/app");
    let repo = home.1.join("dev/app");
    let gone = home.1.join("trees/dev/gone");
    git(
        &repo,
        &["worktree", "add", "-b", "gone", gone.to_str().unwrap()],
    );
    fs::remove_dir_all(&gone).unwrap();
    let (ok, text) = home.run(&["init", "--preview", "--repo", repo.to_str().unwrap()]);
    assert!(ok && text.contains("trees/dev"), "{text}");
    assert!(text.contains("Skipped") && tree.exists(), "{text}");
}
#[test]
fn every_session_is_recorded_while_a_cleanup_runs() {
    let mut f = Fixture::new();
    three_day_rule(&mut f);
    // An open journal is what a running cleanup holds.
    let dir = f.tree.repo.parent().unwrap().join("xdg/botmop");
    let mut running = Journal::open(dir.clone()).unwrap();
    running.data = f.j.data.clone();
    running.save().unwrap();
    let send = |event: &str| {
        let hooks: Vec<_> = (0..8)
            .map(|id| session_event(&f, event, &format!("s{id}"), &f.tree.path))
            .collect();
        for hook in hooks {
            let out = hook.wait_with_output().unwrap();
            assert!(out.status.success(), "{out:?}");
        }
    };
    let show = |args: &[&str]| {
        let out = botmop(&f, args).output().unwrap();
        String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned()
    };
    send("SessionStart");
    // Commands that only read see them before the journal does.
    assert_eq!(journal::load(&dir).unwrap().sessions[&f.tree.path].len(), 8);
    assert!(running.data.sessions.is_empty());
    running.receive().unwrap();
    assert_eq!(running.data.sessions[&f.tree.path].len(), 8);
    let status = show(&["status"]);
    assert!(status.contains("Open session"), "{status}");
    let clear = format!("clear-sessions {}", f.tree.id());
    assert!(status.contains(&clear), "{status}");

    send("SessionEnd");
    running.receive().unwrap();
    assert_eq!(running.data.held(&f.tree), None);
    assert!(running.data.release_time(&f.tree).is_some());
    running.receive().unwrap();
    assert_eq!(fs::read(dir.join("sessions.jsonl")).unwrap(), b"");
    assert!(!show(&["status"]).contains("Open session"));

    // Only a person at a terminal can clear one that never ended.
    send("SessionStart");
    drop(running);
    let refused = show(&["clear-sessions", &f.tree.id()]);
    assert!(refused.contains("requires a terminal"), "{refused}");
    let mut j = Journal::open(dir).unwrap();
    assert_eq!(j.data.held(&f.tree), Some("session_open"));
    j.data.clear_sessions(&f.tree, f.now);
    assert_eq!(j.data.held(&f.tree), None);
    assert_eq!(j.data.release_time(&f.tree), Some(f.now));
}
#[test]
fn a_damaged_session_event_makes_every_worktree_wait_again() {
    let mut f = claude_worktree();
    f.j.data.session(&f.tree, "one".into(), true, f.now);
    f.j.data.session(&f.tree, "one".into(), false, f.now);
    fs::write(f.j.dir.join("sessions.jsonl"), "{\"tree\":").unwrap();
    f.j.receive().unwrap();
    assert_eq!(f.j.data.release_time(&f.tree), None);
}
#[test]
fn changes_sessions_and_pins_still_stop_a_scheduled_cleanup() {
    let mut f = Fixture::new();
    f.site();
    three_day_rule(&mut f);
    let dist = f.tree.path.join("dist/assets/app-1234abcd.js");
    let edit = |hour: u64| {
        if hour == 50 {
            fs::write(&dist, "console.log(2)").unwrap();
        }
        Some(Activity::default())
    };
    assert_eq!(cleaned_after(&mut f, edit), Some(122));

    let mut f = Fixture::new();
    f.site();
    three_day_rule(&mut f);
    f.j.data.session(&f.tree, "open".into(), true, f.now);
    assert_eq!(cleaned_after(&mut f, |_| Some(Activity::default())), None);

    let mut f = Fixture::new();
    f.site();
    three_day_rule(&mut f);
    f.j.data.pins.insert(f.tree.id());
    assert_eq!(cleaned_after(&mut f, |_| Some(Activity::default())), None);
}
#[test]
fn cleaning_one_folder_leaves_the_others_ready() {
    let mut f = Fixture::new();
    f.site();
    f.caches();
    // The newest file is one that stays. Otherwise the latest change goes with
    // a folder whose last file was written a second after the folder was made.
    let stays = f.tree.path.join("package.json");
    fs::write(&stays, fs::read(&stays).unwrap()).unwrap();
    f.just_idle();
    let before = f.inspect().usage.latest;
    f.clean("dist");
    f.clean("node_modules/.vite");
    // The next command reads the saved journal.
    f.j.data = journal::load(&f.j.dir).unwrap();
    f.clean("node_modules/.vitest-cache");
    assert_eq!(f.inspect().usage.latest, before);
}
#[test]
fn someone_elses_change_after_a_cleanup_still_counts() {
    for folder in ["", "node_modules"] {
        let mut f = Fixture::new();
        f.site();
        f.caches();
        f.just_idle();
        f.clean("dist");
        f.clean("node_modules/.vite");
        assert_eq!(f.reason("node_modules/.vitest-cache"), "ready");
        // Only the folder's own timestamps show that a file came and went.
        let notes = f.tree.path.join(folder).join("notes.txt");
        fs::write(&notes, "").unwrap();
        fs::remove_file(notes).unwrap();
        assert_eq!(f.reason("node_modules/.vitest-cache"), "recent");
    }
}
#[test]
fn one_rule_does_not_make_another_wait_longer() {
    let mut f = Fixture::new();
    f.site();
    f.caches();
    three_day_rule(&mut f);
    f.enroll(Action::Outputs {
        paths: vec!["node_modules/.vite".into()],
        days: 5,
        method: Method::Permanent,
        downloads: false,
    });
    f.j.data.rules[1].id = "A2".into();
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let provider = Local {
        merged: 0,
        failed: AtomicBool::new(true),
    };
    let cache = f.tree.path.join("node_modules/.vite");
    for hour in (0..=120).step_by(2) {
        assert!(cache.exists(), "{hour}");
        maintenance::run(&mut f.j, &Idle, &provider, f.now + hour * HOUR).unwrap();
    }
    assert!(!cache.exists() && !f.tree.path.join("dist").exists());
}
#[test]
fn a_new_size_estimate_does_not_block_an_approved_folder() {
    let mut f = Fixture::new();
    f.site();
    let mut target = f.target();
    target.bytes += 4096;
    maintenance::clean(&mut f.j, &[target], Method::Permanent, 3, &Idle, f.now).unwrap();
    assert!(!f.tree.path.join("dist").exists());

    let mut f = Fixture::new();
    f.site();
    let mut target = f.target();
    target.bytes += 4096;
    maintenance::queue(&mut f.j, vec![target], Method::Permanent, 3, f.now).unwrap();
    let provider = Local {
        merged: 0,
        failed: AtomicBool::new(true),
    };
    maintenance::run(&mut f.j, &Idle, &provider, f.now + 1).unwrap();
    assert!(!f.tree.path.join("dist").exists());
}
/// On APFS, deleting one copy changes the size estimate of the other.
#[cfg(target_os = "macos")]
fn share(from: &Path, to: &Path) {
    let mut copy = Command::new("cp");
    assert!(copy.arg("-cR").args([from, to]).status().unwrap().success());
}
/// A second worktree whose build shares disk space with the first one's.
#[cfg(target_os = "macos")]
fn shared_build(f: &Fixture) -> (Tree, String) {
    f.site();
    let script = "console.log(1)\n".repeat(100_000);
    f.put("dist/assets/app-1234abcd.js", &script);
    let path = f.tree.path.with_file_name("other");
    git(
        &f.tree.repo,
        &["worktree", "add", "-b", "other", path.to_str().unwrap()],
    );
    share(&f.tree.path.join("dist"), &path);
    (git::lookup(&f.tree.repo, &path).unwrap(), script)
}
#[cfg(target_os = "macos")]
#[test]
fn shared_copies_count_when_all_of_them_are_selected() {
    let f = Fixture::new();
    let (other, script) = shared_build(&f);
    let size = script.len() as u64;
    let options = Options {
        at: f.now,
        ..Default::default()
    };
    let report = || {
        let inspect = |t| inventory::inspect(t, &options, &f.j.data, &Activity::default()).unwrap();
        inventory::Report::new([&f.tree, &other].map(inspect).to_vec(), vec![], &options)
    };
    let found = report();
    let targets = found.targets("ready");
    assert_eq!(targets.len(), 2);
    for t in &targets {
        assert!(t.bytes < size && t.copies.waiting() >= size, "{t:?}");
    }
    let total = Target::together(&targets);
    assert!((size..size * 3 / 2).contains(&total), "{total}");
    assert_eq!(found.ready_bytes, total);
    assert!(Target::together(&targets[..1]) < size);

    // Botmop can't clean this copy, so the space stays in use.
    let kept = f.tree.repo.join("kept.js");
    share(&other.path.join("dist/assets/app-1234abcd.js"), &kept);
    let found = report();
    assert_eq!(found.targets("ready").len(), 2);
    assert!(found.ready_bytes < size, "{}", found.ready_bytes);
}
#[cfg(target_os = "macos")]
#[test]
fn copies_that_share_space_are_cleaned_together() {
    for scheduled in [false, true] {
        let mut f = Fixture::new();
        let (other, script) = shared_build(&f);
        let options = Options {
            at: f.now,
            ..Default::default()
        };
        let targets = [&f.tree, &other].map(|t| {
            let row = inventory::inspect(t, &options, &f.j.data, &Activity::default()).unwrap();
            row.outputs[0].target.clone().unwrap()
        });
        for t in &targets {
            assert!(t.bytes < script.len() as u64, "not shared: {}", t.bytes);
        }
        if scheduled {
            three_day_rule(&mut f);
            let idle = |_| Some(Activity::default());
            assert_eq!(cleaned_after(&mut f, idle), Some(72));
        } else {
            maintenance::clean(&mut f.j, &targets, Method::Permanent, 3, &Idle, f.now).unwrap();
        }
        assert!(targets.iter().all(|t| !t.path().exists()), "{scheduled}");
    }
}
#[test]
fn an_unwanted_held_folder_can_be_discarded() {
    struct Blind;
    impl Host for Blind {
        fn snapshot(&self) -> Activity {
            let mut a = Activity::default();
            a.unavailable = true;
            a
        }
    }
    let mut f = interrupted();
    let staged = f.j.stage("R000001");
    f.site();
    assert_eq!(f.j.data.held(&f.tree), Some("staged"));
    assert!(maintenance::discard(&mut f.j, "R000001", &Blind, f.now).is_err());
    // Another folder with the same name isn't the one that was set aside.
    let aside = f.tree.repo.join("aside");
    fs::rename(&staged, &aside).unwrap();
    fs::create_dir(&staged).unwrap();
    assert!(maintenance::discard(&mut f.j, "R000001", &Idle, f.now).is_err());
    fs::remove_dir(&staged).unwrap();
    fs::rename(&aside, &staged).unwrap();
    // A link to somewhere else could be anything, so a person should look.
    for to in [f.tree.repo.clone(), PathBuf::from("../../elsewhere")] {
        symlink(&to, staged.join("elsewhere")).unwrap();
        let error = maintenance::discard(&mut f.j, "R000001", &Idle, f.now).unwrap_err();
        assert!(error.to_string().contains("yourself"), "{to:?}: {error:#}");
        assert!(staged.join("index.html").exists());
        assert_eq!(f.j.data.receipts[0].phase, Phase::Held);
        fs::remove_file(staged.join("elsewhere")).unwrap();
    }

    fs::write(staged.join("index.html"), "edited").unwrap();
    maintenance::discard(&mut f.j, "R000001", &Idle, f.now).unwrap();
    assert!(!staged.exists() && f.tree.path.join("dist/index.html").exists());
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    assert_eq!(f.j.data.held(&f.tree), None);
    assert!(maintenance::discard(&mut f.j, "R000001", &Idle, f.now).is_err());

    // Botmop stopped after the move to Trash, so only the record is left.
    let mut f = interrupted();
    let trash = f.tree.repo.join("trash");
    fs::rename(f.j.stage("R000001"), &trash).unwrap();
    maintenance::discard(&mut f.j, "R000001", &Idle, f.now).unwrap();
    assert!(trash.join("index.html").exists());
    assert_eq!(f.j.data.held(&f.tree), None);
}
/// A cleanup that stopped before its folder moved holds the worktree until
/// someone closes it. A commit in the meantime changes nothing about that.
#[test]
fn a_cleanup_that_moved_nothing_can_be_closed() {
    let commit = |f: &Fixture| git(&f.tree.path, &["commit", "--allow-empty", "-m", "Later"]);
    let stopped = || {
        let mut f = interrupted();
        fs::rename(f.j.stage("R000001"), f.tree.path.join("dist")).unwrap();
        f.j.data.receipts[0].phase = Phase::Intent;
        f.j.save().unwrap();
        f
    };
    for (committed, replaced) in [(false, false), (true, false), (true, true)] {
        let case = format!("committed {committed}, replaced {replaced}");
        for restores in [true, false] {
            let mut f = stopped();
            if committed {
                commit(&f);
            }
            if replaced {
                fs::rename(f.tree.path.join("dist"), f.tree.repo.join("aside")).unwrap();
                f.site();
            }
            assert_eq!(f.j.data.held(&f.tree), Some("staged"), "{case}");
            let before = everything(&f.tree.path);
            if restores {
                let back = maintenance::restore(&mut f.j, "R000001", f.now);
                assert_eq!(back.is_err(), replaced, "{case}: {back:?}");
                if let Err(e) = back {
                    let e = e.to_string();
                    assert!(e.contains("botmop discard R000001"), "{e}");
                    assert!(f.j.data.receipts[0].pending() && f.j.data.pins.is_empty());
                    continue;
                }
                assert!(f.j.data.pins.contains(&f.tree.id()), "{case}");
            } else {
                maintenance::discard(&mut f.j, "R000001", &Idle, f.now).unwrap();
                assert_eq!(f.j.data.held(&f.tree), None, "{case}");
            }
            assert_eq!(f.j.data.receipts[0].phase, Phase::Restored, "{case}");
            assert_eq!(everything(&f.tree.path), before, "{case}");
        }
    }

    // The commands say so before they ask.
    let f = stopped();
    let home = f.command_journal().dir.clone();
    fs::copy(f.j.dir.join("journal.json"), home.join("journal.json")).unwrap();
    let show = |args: &[&str]| {
        let out = botmop(&f, args).output().unwrap();
        String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned()
    };
    let history = show(&["history"]);
    let close = "Nothing was moved. Close it with botmop discard R000001";
    assert!(history.contains(close), "{history}");
    let asked = show(&["discard", "R000001"]);
    let closes = "Nothing was moved. This only closes R000001.";
    assert!(asked.contains(closes), "{asked}");
}
/// The same for a whole worktree. Its copy of the local files goes only when
/// the worktree that has them is still there.
/// A removal that stopped after it copied the local files and before it moved
/// the worktree.
fn removal_that_moved_nothing() -> Fixture {
    let mut f = Fixture::new();
    f.retire();
    move_worktree(&f, &f.j.stage("R000001"), &f.tree.path);
    f.put(".env", "TOKEN=hunter2");
    let dir = f.j.dir.clone();
    copies::save(&dir, "R000001", &f.tree, &|_| false, f.now, &mut || Ok(())).unwrap();
    f.j.data.receipts[0].phase = Phase::Intent;
    f.j.save().unwrap();
    f
}
fn move_worktree(f: &Fixture, from: &Path, to: &Path) {
    let [from, to] = [from, to].map(|p| p.to_str().unwrap());
    git(&f.tree.repo, &["worktree", "move", from, to]);
}
#[test]
fn closing_a_removal_that_moved_nothing_keeps_the_only_copy() {
    for (replaced, deleted) in [(false, false), (true, false), (false, true)] {
        let mut f = removal_that_moved_nothing();
        let (dir, place, now) = (f.j.dir.clone(), f.tree.path.clone(), f.now);
        if replaced {
            move_worktree(&f, &place, &place.with_file_name("elsewhere"));
            let at = place.to_str().unwrap();
            git(&f.tree.repo, &["worktree", "add", "--detach", at]);
        }
        if deleted {
            fs::remove_file(place.join(".env")).unwrap();
        }
        maintenance::discard(&mut f.j, "R000001", &Idle, now).unwrap();
        let case = format!("replaced {replaced}, deleted {deleted}");
        assert!(!f.j.data.receipts[0].pending(), "{case}");
        assert!(place.join("package.json").is_file(), "{case}");
        let copy = copies::load(&dir, "R000001").unwrap();
        assert_eq!(copy.is_some(), replaced || deleted, "{case}");
        if deleted {
            // Restore puts back the one that is missing.
            let back = maintenance::restore(&mut f.j, "R000001", now).unwrap();
            assert_eq!(back.files, 1);
            let file = fs::read_to_string(place.join(".env")).unwrap();
            assert_eq!(file, "TOKEN=hunter2");
            assert!(copies::load(&dir, "R000001").unwrap().is_none());
        }
    }
}
#[test]
fn restoring_a_removal_that_moved_nothing_puts_back_a_missing_file() {
    for now_there in [Some("TOKEN=hunter2"), None, Some("TOKEN=newer")] {
        let mut f = removal_that_moved_nothing();
        let env = f.tree.path.join(".env");
        match now_there {
            Some(text) => fs::write(&env, text).unwrap(),
            None => fs::remove_file(&env).unwrap(),
        }
        let back = maintenance::restore(&mut f.j, "R000001", f.now);
        let kept = copies::load(&f.j.dir, "R000001").unwrap().is_some();
        let text = fs::read_to_string(&env).unwrap();
        assert_eq!(f.j.data.receipts[0].phase, Phase::Restored);
        if now_there == Some("TOKEN=newer") {
            // Nobody says it's all back while the copy has something else.
            let e = format!("{:#}", back.unwrap_err());
            assert!(e.contains("1 local files there are different"), "{e}");
            assert!(kept && text == "TOKEN=newer", "{text}");
        } else {
            assert_eq!(back.unwrap().files, usize::from(now_there.is_none()));
            assert!(!kept && text == "TOKEN=hunter2", "{text}");
        }
    }
}
/// Someone who agreed to close a record didn't agree to delete the folder that
/// a cleanup set aside in the meantime.
#[test]
fn a_discard_does_only_what_the_person_saw() {
    let mut f = interrupted();
    let (staged, place) = (f.j.stage("R000001"), f.tree.path.join("dist"));
    fs::rename(&staged, &place).unwrap();
    f.j.data.receipts[0].phase = Phase::Intent;
    let shown = f.j.data.receipts[0].clone();
    let left = maintenance::leftover(&f.j.dir, &shown).unwrap();
    let agreed = |r: &journal::Receipt| maintenance::agreed(&f.j.dir, &shown, left, r).unwrap();
    assert!(!left && agreed(&shown));
    let mut wanted = shown.clone();
    wanted.wanted = true;
    assert!(!agreed(&wanted));
    fs::rename(&place, &staged).unwrap();
    assert!(!agreed(&shown));
    let mut held = shown.clone();
    held.phase = Phase::Held;
    assert!(!agreed(&held));
}
/// The folder belongs to its worktree, whatever is checked out there now.
#[test]
fn a_set_aside_folder_comes_back_after_a_commit_or_a_branch_change() {
    for args in [
        &["commit", "--allow-empty", "-m", "Later"][..],
        &["switch", "-c", "another"],
    ] {
        let mut f = interrupted();
        git(&f.tree.path, args);
        assert_ne!(f.tree.refresh().unwrap(), f.tree);
        maintenance::restore(&mut f.j, "R000001", f.now).unwrap();
        assert!(f.tree.path.join("dist/index.html").is_file(), "{args:?}");
        assert_eq!(f.j.data.receipts[0].phase, Phase::Restored, "{args:?}");
    }
    // Another worktree in that place gets nothing.
    let mut f = interrupted();
    let (place, repo) = (f.tree.path.to_str().unwrap(), &f.tree.repo);
    let away = f.tree.path.with_file_name("elsewhere");
    git(repo, &["worktree", "move", place, away.to_str().unwrap()]);
    git(repo, &["worktree", "add", "--detach", place]);
    let e = maintenance::restore(&mut f.j, "R000001", f.now).unwrap_err();
    assert!(e.to_string().contains("checkout changed"), "{e:#}");
    assert!(!f.tree.path.join("dist").exists() && f.j.stage("R000001").exists());
}
#[test]
fn a_held_worktree_is_never_discarded() {
    let mut f = Fixture::new();
    f.retire();
    let staged = f.j.stage("R000001");
    for phase in [Phase::Staged, Phase::Held, Phase::Removing] {
        f.j.data.receipts[0].phase = phase;
        let error = maintenance::discard(&mut f.j, "R000001", &Idle, f.now).unwrap_err();
        assert!(error.to_string().contains("whole worktree"), "{error:#}");
        assert!(staged.join("package.json").exists());
    }
}
#[test]
fn stopping_after_the_last_deletion_does_not_block_the_worktree() {
    let mut f = Fixture::new();
    f.site();
    f.clean("dist");
    f.j.data.receipts[0].phase = Phase::Removing;
    f.j.save().unwrap();
    let state = journal::load(&f.j.dir).unwrap();
    assert_eq!(state.receipts[0].phase, Phase::Removed);
    assert_eq!(state.held(&f.tree), None);
    // Anything left over still needs a person.
    fs::create_dir(f.j.stage("R000001")).unwrap();
    let state = journal::load(&f.j.dir).unwrap();
    assert_eq!(state.receipts[0].phase, Phase::Removing);
    assert_eq!(state.held(&f.tree), Some("staged"));

    let mut f = Fixture::new();
    let provider = f.retire();
    let later = f.now + 26 * HOUR;
    maintenance::run(&mut f.j, &Idle, &provider, later).unwrap();
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    f.j.data.receipts[0].phase = Phase::Removing;
    f.j.save().unwrap();
    f.j.data = journal::load(&f.j.dir).unwrap();
    maintenance::restore(&mut f.j, "R000001", later).unwrap();
    assert!(f.tree.path.join("package.json").exists());
}
/// Do something at the moment a program starts. This process has been copied
/// for it then, with every file that is open here, and the program doesn't run
/// yet. A test that runs beside others can be at any point then.
fn while_a_program_starts<T>(work: impl FnOnce() -> T) -> T {
    let (mut here, copied) = std::io::pipe().unwrap();
    let (go, mut waits) = std::io::pipe().map(|(r, w)| (w, r)).unwrap();
    let mut program = Command::new("true");
    let wait = move || {
        (&copied).write_all(b"1")?;
        waits.read_exact(&mut [0])
    };
    // SAFETY: it only reads and writes open files.
    unsafe { std::os::unix::process::CommandExt::pre_exec(&mut program, wait) };
    let program = std::thread::spawn(move || program.status().unwrap());
    here.read_exact(&mut [0]).unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
    (&go).write_all(b"1").unwrap();
    assert!(program.join().unwrap().success());
    result.unwrap_or_else(|e| std::panic::resume_unwind(e))
}
/// Closing the journal lets others in at once, also while a program starts.
#[test]
fn a_closed_journal_is_free_while_a_program_starts() {
    let f = Fixture::new();
    let j = f.command_journal();
    let dir = j.dir.clone();
    while_a_program_starts(move || {
        // The one that has the journal open keeps others out.
        assert!(journal::busy(&dir) && Journal::open(dir.clone()).is_err());
        drop(j);
        assert!(!journal::busy(&dir));
        let out = botmop(&f, &["run"]).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        drop(Journal::open(dir).unwrap());
    });
}
#[test]
fn status_explains_the_last_check() {
    let mut f = Fixture::new();
    three_day_rule(&mut f);
    let dir = f.tree.repo.parent().unwrap().join("xdg/botmop");
    let show = |args: &[&str]| {
        let out = botmop(&f, args).output().unwrap();
        String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned()
    };
    let mut j = Journal::open(dir.clone()).unwrap();
    j.data.rules = f.j.data.rules.clone();
    j.data.pins.insert(f.tree.id());
    j.data.last_run = Some(botmop::now() + DAY);
    j.save().unwrap();
    drop(j);
    show(&["run"]);
    let failed = |text: &str| text.contains("Last run failed") && text.contains("clock moved");
    let status = show(&["status"]);
    assert!(failed(&status), "{status}");
    // Another command is using Botmop. That says nothing about the failure.
    let mut j = Journal::open(dir).unwrap();
    assert!(show(&["run"]).contains("another Botmop command"));
    let status = show(&["status"]);
    assert!(failed(&status), "{status}");

    j.data.last_run = None;
    j.save().unwrap();
    drop(j);
    show(&["run"]);
    let status = show(&["status"]);
    assert!(status.contains("Last run  20"), "{status}");
    assert!(status.contains("Skipped · Pinned in Botmop"), "{status}");
    let saved: serde_json::Value = serde_json::from_str(&show(&["status", "--json"])).unwrap();
    assert!(saved["last_check"]["failure"].is_null() && saved["version"] == 1);
    assert_eq!(saved["last_check"]["events"].as_array().unwrap().len(), 1);
}
/// Someone who reads only the first lines, as `head` does, sees no crash. The
/// command still ends as it does otherwise.
#[test]
fn a_command_goes_on_quietly_when_nobody_reads_the_rest() {
    let f = Fixture::new();
    f.site();
    // A command's exit status and errors, once nobody reads its output. With
    // `both`, nobody reads the errors either, as in `2>&1 | head`.
    let unread = |args: &[&str], both: bool| {
        let (reader, writer) = std::io::pipe().unwrap();
        let mut command = botmop(&f, args);
        if both {
            command.stderr(writer.try_clone().unwrap());
        }
        let child = command.stdout(writer).spawn().unwrap();
        drop((command, reader));
        let out = child.wait_with_output().unwrap();
        let said = String::from_utf8(out.stderr).unwrap();
        assert!(!said.contains("panicked"), "{args:?}: {said}");
        (out.status.code(), said)
    };
    let mut j = f.command_journal();
    for i in 0..2000 {
        j.data
            .pins
            .insert(format!("a pinned worktree with number {i}"));
    }
    j.save().unwrap();
    drop(j);
    let whole = botmop(&f, &["status"]).output().unwrap().stdout;
    assert!(whole.len() > 64 * 1024, "more than a pipe takes");
    let repo = f.tree.repo.to_str().unwrap();
    for args in [
        &["status"][..],
        &["status", "--json"],
        &["history"],
        &["scan", "--repo", repo],
        &["scan", "--repo", repo, "--json"],
        &["plan", "--repo", repo],
        &["explain", &f.tree.id(), "--repo", repo],
        &["clean", "--repo", repo],
        &["completions", "bash"],
        &["config", "copies"],
        &["config", "scripts"],
        &["config", "folders"],
        &["systemd", "service"],
        &["systemd", "timer"],
        &["--help"],
    ] {
        for both in [false, true] {
            let (code, said) = unread(args, both);
            let read = botmop(&f, args).output().unwrap();
            assert_eq!(code, read.status.code(), "{args:?}: {said}");
        }
    }
    // `head` stops in the middle of a long answer.
    let script = "\"$0\" status 2>&1 | head -30";
    let mut head = Command::new("sh");
    head.args(["-c", script, env!("CARGO_BIN_EXE_botmop")]);
    head.env("XDG_STATE_HOME", f.tree.repo.parent().unwrap().join("xdg"));
    let said = head.output().unwrap();
    let first: Vec<_> = whole.split_inclusive(|b| *b == b'\n').take(30).collect();
    assert_eq!(said.stdout, first.concat());
    assert!(said.stderr.is_empty(), "{said:?}");
}
#[test]
fn reports_name_what_changed_without_full_paths() {
    let mut f = Fixture::new();
    f.site();
    let before = report::before(&f.j.data);
    assert_eq!(report::changes(&before, &BTreeSet::new(), &f.j.data), "");
    let target = f.target();
    maintenance::clean(&mut f.j, &[target], Method::Permanent, 3, &Idle, f.now).unwrap();
    let text = report::changes(&before, &BTreeSet::new(), &f.j.data);
    assert!(
        text.starts_with("**Botmop cleaned 1 folder** · about "),
        "{text}"
    );
    assert!(text.contains("- `app / fix / dist` · "), "{text}");
    let home = f.tree.repo.parent().unwrap().to_str().unwrap();
    assert!(!text.contains(home), "{text}");
    // The next check has nothing new to say.
    assert_eq!(
        report::changes(&report::before(&f.j.data), &BTreeSet::new(), &f.j.data),
        ""
    );

    let error = anyhow::anyhow!("cannot read {home}/app: denied");
    let text = report::failure(&error);
    assert!(text.contains("cannot read app: denied"), "{text}");
    let busy = anyhow::anyhow!("another Botmop command is writing state");
    assert!(report::busy(&busy) && !report::busy(&error));

    let mut f = Fixture::new();
    let before = report::before(&f.j.data);
    f.retire();
    let text = report::changes(&before, &BTreeSet::new(), &f.j.data);
    assert!(text.contains("set aside 1 merged worktree"), "{text}");
    assert!(
        text.contains("`app / fix` · `botmop restore R000001`"),
        "{text}"
    );
}

#[test]
fn a_scan_opens_no_file_in_a_folder_it_could_clean() {
    let f = Fixture::new();
    f.site();
    let image = f.put("dist/assets/logo.png", "pixels");
    let long_ago = SystemTime::UNIX_EPOCH + Duration::from_secs(DAY);
    let times = fs::FileTimes::new().set_accessed(long_ago);
    let file = fs::File::options().write(true).open(&image).unwrap();
    file.set_times(times).unwrap();
    let opened = || fs::metadata(&image).unwrap().accessed().unwrap();
    assert_eq!(f.reason("dist"), "ready");
    assert_eq!(opened(), long_ago);
    // Cleanup reads every file. A disk that doesn't note reads proves nothing.
    assert!(
        !disk::manifest(&f.tree.path.join("dist"))
            .unwrap()
            .digest
            .is_empty()
    );
    if opened() == long_ago {
        eprintln!("skipped: this disk doesn't record when a file is read");
    }
}
#[test]
fn a_rewrite_that_keeps_its_size_and_time_still_blocks_cleanup() {
    let mut f = Fixture::new();
    f.site();
    let script = f.tree.path.join("dist/assets/app-1234abcd.js");
    let approved = f.target();
    let before = fs::metadata(&script).unwrap();
    let changed = |m: &fs::Metadata| (m.ctime(), m.ctime_nsec());
    // The disk notes when a file changed, and no program can set that back.
    // Its clock is coarse, so write until it moves.
    loop {
        fs::write(&script, "console.log(2)").unwrap();
        let file = fs::File::options().write(true).open(&script).unwrap();
        file.set_modified(before.modified().unwrap()).unwrap();
        if changed(&fs::metadata(&script).unwrap()) != changed(&before) {
            break;
        }
    }
    let after = fs::metadata(&script).unwrap();
    assert_eq!(
        (after.len(), after.modified().unwrap(), after.ino()),
        (before.len(), before.modified().unwrap(), before.ino())
    );
    let method = Method::Permanent;
    let log = maintenance::clean(&mut f.j, &[approved], method, 3, &Idle, f.now).unwrap();
    assert!(log[0].contains("Skipped"), "{log:?}");
    assert!(script.is_file() && f.j.data.receipts.is_empty());
    // A new review sees the folder as it is now.
    f.clean("dist");
}
#[test]
fn a_file_nobody_can_read_blocks_cleanup_before_anything_moves() {
    let mut f = Fixture::new();
    f.site();
    let image = f.put("dist/assets/logo.png", "pixels");
    fs::set_permissions(&image, fs::Permissions::from_mode(0o200)).unwrap();
    assert_eq!(f.reason("dist"), "unverified");
    fs::set_permissions(&image, fs::Permissions::from_mode(0o600)).unwrap();
    f.clean("dist");
}
#[test]
fn worktrees_are_checked_together_and_a_stop_ends_the_scan() {
    let f = Fixture::new();
    f.site();
    let mut trees = vec![f.tree.clone()];
    for name in ["two", "three", "four", "five"] {
        let path = f.tree.path.with_file_name(name);
        git(
            &f.tree.repo,
            &["worktree", "add", "-b", name, path.to_str().unwrap()],
        );
        trees.push(git::lookup(&f.tree.repo, &path).unwrap());
    }
    let options = Options {
        at: f.now,
        ..Default::default()
    };
    let idle = Activity::default();
    let stop = AtomicBool::new(false);
    let mut together = BTreeMap::new();
    inventory::check(&trees, &options, &f.j.data, &idle, &stop, |i, row| {
        together.insert(i, row.unwrap().id);
    });
    let alone = |t| {
        inventory::inspect(t, &options, &f.j.data, &idle)
            .unwrap()
            .id
    };
    let alone: Vec<_> = trees.iter().map(alone).collect();
    assert_eq!(together.into_values().collect::<Vec<_>>(), alone);

    // The whole scan tells its listener about each step, in order.
    let mut steps = vec![];
    let mut tally = inventory::Tally::default();
    let repos = [f.tree.repo.clone()].into();
    let find = |progress: &mut dyn FnMut(usize)| {
        progress(1);
        Ok(botmop::projects::Found {
            repos,
            ..Default::default()
        })
    };
    let warnings = inventory::stream(find, &options, &f.j.data, &stop, &mut |event| {
        steps.push(match &event {
            inventory::Event::Note(_) => "note",
            inventory::Event::Repos(_) => "repos",
            inventory::Event::Listed(_) => "listed",
            inventory::Event::Trees(_) => "trees",
            inventory::Event::Checked(..) => "checked",
            inventory::Event::Finished(_) => "finished",
        });
        tally.accept(event).unwrap();
    });
    tally.accept(inventory::Event::Finished(warnings)).unwrap();
    let mut expected = vec!["repos"];
    expected.resize(6, "listed");
    expected.push("trees");
    expected.resize(12, "checked");
    assert_eq!(steps, expected);
    // Whether a folder is ready depends on what else runs on this system.
    assert_eq!(tally.report(&options).rows.len(), 5);

    stop.store(true, Relaxed);
    inventory::check(&trees, &options, &f.j.data, &idle, &stop, |_, _| {
        panic!("checked a worktree after the stop")
    });
}
#[test]
fn a_stop_ends_a_cleanup_and_leaves_the_other_folders_alone() {
    let mut f = Fixture::new();
    f.site();
    let mut trees = vec![f.tree.clone()];
    for name in ["three", "two"] {
        let path = f.tree.path.with_file_name(name);
        git(
            &f.tree.repo,
            &["worktree", "add", "-b", name, path.to_str().unwrap()],
        );
        fs::create_dir_all(path.join("dist/assets")).unwrap();
        fs::write(
            path.join("dist/index.html"),
            "<script type=module src=/assets/app-1234abcd.js></script>",
        )
        .unwrap();
        fs::write(path.join("dist/assets/app-1234abcd.js"), "console.log(1)").unwrap();
        trees.push(git::lookup(&f.tree.repo, &path).unwrap());
    }
    let options = Options {
        at: f.now,
        ..Default::default()
    };
    let target = |t: &Tree| {
        let row = inventory::inspect(t, &options, &f.j.data, &Activity::default()).unwrap();
        let found = row.outputs.iter().find_map(|o| o.target.clone());
        found.unwrap_or_else(|| panic!("{row:?}"))
    };
    let targets: Vec<Target> = trees.iter().map(target).collect();
    let dist = |i: usize| trees[i].path.join("dist");
    fn clean(
        j: &mut Journal,
        targets: &[Target],
        now: u64,
        c: maintenance::Control,
    ) -> Vec<String> {
        maintenance::clean_with(j, targets, Method::Permanent, 3, &Idle, now, c).unwrap()
    }

    // A key is pressed while Botmop reads the second folder, before it moves.
    let stop = AtomicBool::new(false);
    let mut turns = vec![];
    let control = maintenance::Control {
        stop: &stop,
        each: &mut |i, t: &Target| {
            turns.push((i, t.path()));
            stop.store(i == 1, Relaxed);
        },
    };
    let log = clean(&mut f.j, &targets, f.now, control);
    assert_eq!(turns, [(0, dist(0)), (1, dist(1))]);
    assert_eq!(log.len(), 2, "{log:?}");
    assert!(log[0].contains("Removed") && log[0].ends_with(dist(0).to_str().unwrap()));
    let two_left = "Stopped · 2 folders left as they were. Run botmop to clean them.";
    assert_eq!(log[1], two_left);
    assert!(!dist(0).exists());
    assert!(dist(1).join("index.html").is_file() && dist(2).join("index.html").is_file());
    // Nothing is half done: one finished receipt, and none that waits.
    assert_eq!(f.j.data.receipts.len(), 1);
    assert!(f.j.data.receipts[0].phase == Phase::Removed && !f.j.data.receipts[0].pending());

    // A stop before the first folder gives no folder a turn.
    let mut never = |_: usize, _: &Target| panic!("no folder gets a turn");
    let control = maintenance::Control {
        stop: &stop,
        each: &mut never,
    };
    assert_eq!(clean(&mut f.j, &targets[1..], f.now, control), [two_left]);
    let one_left = "Stopped · 1 folder left as it was. Run botmop to clean it.";
    let control = maintenance::Control {
        stop: &stop,
        each: &mut never,
    };
    assert_eq!(clean(&mut f.j, &targets[2..], f.now, control), [one_left]);
    assert_eq!(f.j.data.receipts.len(), 1);

    // The folders left are still the ones reviewed, so they clean as usual.
    let log = maintenance::clean(&mut f.j, &targets[1..], Method::Permanent, 3, &Idle, f.now);
    let log = log.unwrap();
    assert!(
        log.len() == 2 && log.iter().all(|line| line.contains("Removed")),
        "{log:?}"
    );
    assert!(!dist(1).exists() && !dist(2).exists());
}
#[test]
fn a_removal_staged_by_an_older_version_still_finishes() {
    let mut f = Fixture::new();
    f.site();
    let provider = f.retire();
    let staged = f.j.stage("R000001");
    let retirement = f.j.data.receipts[0].retirement.as_mut().unwrap();
    let recorded = retirement.generated.get_mut(Path::new("dist")).unwrap();
    assert!(recorded.starts_with("outline-"), "{recorded}");
    // Versions up to 0.2.0 recorded the contents of every file.
    *recorded = disk::manifest(&staged.join("dist")).unwrap().digest;
    assert_eq!(recorded.len(), 64);
    f.j.save().unwrap();
    for i in 25..=80 {
        maintenance::run(&mut f.j, &Idle, &provider, f.now + i * HOUR).unwrap();
    }
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    assert!(!staged.exists());
}

#[test]
fn a_worktree_lists_the_commits_its_main_branch_lacks() {
    let f = Fixture::new();
    let main = &f.tree.repo;
    let fresh = f.tree.history().unwrap().unwrap();
    assert_eq!(
        (fresh.base.as_str(), fresh.ahead, fresh.behind),
        ("main", 0, 0)
    );
    assert!(fresh.commits.is_empty());

    let commit = |dir: &Path, file: &str, message: &str| {
        fs::write(dir.join(file), message).unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", message]);
    };
    commit(&f.tree.path, "one", "Fix the login redirect");
    // A commit message can hold codes that would redraw a terminal.
    let second = "Add a test \u{1b}[2J\n\nThe rest of the message stays out of the list.";
    commit(&f.tree.path, "two", second);
    commit(main, "three", "Write the release notes");
    let tree = f.tree.refresh().unwrap();
    let subjects =
        |h: &git::History| -> Vec<String> { h.commits.iter().map(|c| c.subject.clone()).collect() };
    let h = tree.history().unwrap().unwrap();
    assert_eq!(
        subjects(&h),
        ["Add a test \u{fffd}[2J", "Fix the login redirect"]
    );
    assert_eq!((h.base.as_str(), h.ahead, h.behind), ("main", 2, 1));
    assert!(tree.head.starts_with(&h.commits[0].id) && h.commits[0].time > 0);
    assert_eq!((h.remote, h.landed), (false, Some(git::Landed::Missing)));
    assert_eq!(h.standing().as_deref(), Some("Not found in main."));

    // The remote's copy of main is the closer one here: it already holds the
    // first commit.
    let first = format!("{}~1", tree.head);
    git(main, &["update-ref", "refs/remotes/origin/main", &first]);
    let h = tree.history().unwrap().unwrap();
    assert_eq!((h.base.as_str(), h.ahead, h.behind), ("origin/main", 1, 0));
    assert_eq!(subjects(&h), ["Add a test \u{fffd}[2J"]);
    assert_eq!((h.remote, h.landed), (true, Some(git::Landed::Missing)));
    let standing = "Not found in origin/main as of your last fetch.";
    assert_eq!(h.standing().as_deref(), Some(standing));

    // A remote can name another branch as the project's main one.
    git(
        main,
        &["update-ref", "refs/remotes/origin/trunk", &tree.head],
    );
    let head = ["symbolic-ref", "refs/remotes/origin/HEAD"];
    git(main, &[head[0], head[1], "refs/remotes/origin/trunk"]);
    let h = tree.history().unwrap().unwrap();
    assert_eq!((h.base.as_str(), h.ahead, h.behind), ("origin/trunk", 0, 0));
    let standing = "Every commit here is already in origin/trunk.";
    assert_eq!((h.landed, h.standing().as_deref()), (None, Some(standing)));

    // Git never runs inside the worktree, where it would make the worktree
    // look in use: the answer is the same once the folder is gone.
    fs::rename(&tree.path, tree.path.with_extension("moved")).unwrap();
    assert_eq!(tree.history().unwrap(), Some(h));

    // With no main branch anywhere, there is nothing to compare with.
    git(main, &[head[0], "--delete", head[1]]);
    for name in ["refs/remotes/origin/trunk", "refs/remotes/origin/main"] {
        git(main, &["update-ref", "-d", name]);
    }
    git(main, &["checkout", "--detach"]);
    git(main, &["branch", "-D", "main"]);
    assert_eq!(tree.history().unwrap(), None);
}

#[test]
fn a_worktree_says_when_main_already_holds_its_changes() {
    use git::Landed::{Merged, Missing, Same};
    let commit = |dir: &Path, file: &str, text: &str| {
        fs::write(dir.join(file), text).unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", text]);
    };
    let read = |f: &Fixture| f.tree.refresh().unwrap().history().unwrap().unwrap();
    // Two commits in the worktree, and one on main since it branched off.
    let worked = || {
        let f = Fixture::new();
        commit(&f.tree.path, "one", "Fix the login redirect");
        commit(&f.tree.path, "two", "Add a test for the redirect");
        commit(&f.tree.repo, "three", "Write the release notes");
        f
    };
    let squash = |f: &Fixture| {
        git(&f.tree.repo, &["merge", "--squash", "agent/fix"]);
        git(
            &f.tree.repo,
            &["commit", "-m", "Fix the login redirect (#12)"],
        );
    };

    // A squash merge puts both commits on main as one new commit.
    let f = worked();
    let main = &f.tree.repo;
    assert_eq!(read(&f).landed, Some(Missing));
    squash(&f);
    let objects = || {
        let mut count = Command::new("git");
        count.args(["count-objects", "-v"]).current_dir(main);
        String::from_utf8(count.output().unwrap().stdout).unwrap()
    };
    let before = objects();
    let h = read(&f);
    assert_eq!((h.ahead, h.behind, h.landed), (2, 2, Some(Merged)));
    let standing = "The same changes were merged into main.";
    assert_eq!(h.standing().as_deref(), Some(standing));
    // Looking added nothing to the repository.
    assert_eq!(objects(), before);
    // Later work on the same file doesn't hide the merge.
    commit(main, "one", "Reword the redirect");
    assert_eq!(read(&f).landed, Some(Merged));
    // A commit made after the merge isn't on main.
    commit(&f.tree.path, "four", "Handle a missing session");
    let h = read(&f);
    assert_eq!((h.ahead, h.landed), (3, Some(Missing)));
    // Git stays out of the worktree: the answer holds once its folder is gone.
    let tree = f.tree.refresh().unwrap();
    fs::rename(&tree.path, tree.path.with_extension("moved")).unwrap();
    assert_eq!(tree.history().unwrap(), Some(h));

    // Merging main back after the squash leaves the same files on both
    // sides, before main has moved again.
    let f = worked();
    squash(&f);
    git(&f.tree.path, &["merge", "--no-edit", "main"]);
    let h = read(&f);
    assert_eq!((h.ahead, h.behind, h.landed), (3, 0, Some(Same)));
    let standing = "Nothing here is missing from main.";
    assert_eq!(h.standing().as_deref(), Some(standing));

    // A rebase or a cherry-pick gives each commit a twin on main.
    let f = worked();
    git(&f.tree.repo, &["cherry-pick", "agent/fix~1", "agent/fix"]);
    let h = read(&f);
    assert_eq!((h.ahead, h.behind, h.landed), (2, 3, Some(Merged)));

    // One commit of two isn't all of the work.
    let f = worked();
    git(&f.tree.repo, &["cherry-pick", "agent/fix~1"]);
    assert_eq!(read(&f).landed, Some(Missing));

    // A twin makes the same change to the letter. Git also pairs two commits
    // whose lines differ only in their spaces, and those are two changes.
    let f = Fixture::new();
    commit(&f.tree.path, "one", "Fix the login redirect");
    commit(&f.tree.path, "two", "  indent: kept");
    commit(&f.tree.repo, "three", "Write the release notes");
    git(&f.tree.repo, &["cherry-pick", "agent/fix~1"]);
    commit(&f.tree.repo, "two", "indent: kept");
    let mut paired = Command::new("git");
    paired.args(["rev-list", "--count", "--cherry-pick", "--right-only"]);
    paired.arg("main...agent/fix").current_dir(&f.tree.repo);
    assert_eq!(paired.output().unwrap().stdout, b"0\n");
    let h = read(&f);
    assert_eq!((h.ahead, h.landed), (2, Some(Missing)));

    // Git pairs commits without looking at where an edit is, so it also
    // pairs the same edit to two blocks that read alike. A twin makes the
    // edit at the same lines.
    let block = |wait: u8| {
        format!("retries: 3\nmode: fast\nsize: 9\nwait: {wait}\ndepth: 2\nwidth: 4\ncolor: red\n")
    };
    let limits = |first: u8, second: u8| format!("a:\n{}b:\n{}", block(first), block(second));
    for (first, second, landed) in [(2, 1, Merged), (1, 2, Missing)] {
        let f = Fixture::new();
        let main = &f.tree.repo;
        commit(main, "limits", &limits(1, 1));
        git(&f.tree.path, &["merge", "-q", "--ff-only", "main"]);
        commit(&f.tree.path, "one", "Fix the login redirect");
        // The worktree raises the first block's limit.
        commit(&f.tree.path, "limits", &limits(2, 1));
        commit(main, "three", "Write the release notes");
        git(main, &["cherry-pick", "agent/fix~1"]);
        commit(main, "limits", &limits(first, second));
        let mut paired = Command::new("git");
        paired.args(["rev-list", "--count", "--cherry-pick", "--right-only"]);
        paired.arg("main...agent/fix").current_dir(main);
        assert_eq!(paired.output().unwrap().stdout, b"0\n", "{first}");
        let h = read(&f);
        assert_eq!((h.ahead, h.landed), (2, Some(landed)), "{first}");
    }
    // Look-alike changes on the second block can't be placed while main
    // also edits the first one. A squash can still prove the whole change.
    let f = Fixture::new();
    let main = &f.tree.repo;
    commit(main, "limits", &limits(1, 1));
    git(&f.tree.path, &["merge", "--ff-only", "main"]);
    commit(&f.tree.path, "limits", &limits(2, 1));
    commit(&f.tree.path, "limits", &limits(3, 1));
    commit(main, "limits", &limits(4, 1));
    commit(main, "limits", &limits(4, 2));
    commit(main, "limits", &limits(4, 3));
    assert_eq!(read(&f).landed, None);
    commit(main, "limits", &limits(1, 3));
    commit(main, "limits", &limits(3, 3));
    assert_eq!(read(&f).landed, Some(Merged));

    // Lines that main added above the edit move it down, and the twin is
    // still found.
    let f = Fixture::new();
    let main = &f.tree.repo;
    commit(main, "limits", &limits(1, 1));
    git(&f.tree.path, &["merge", "-q", "--ff-only", "main"]);
    commit(&f.tree.path, "one", "Fix the login redirect");
    commit(&f.tree.path, "limits", &limits(1, 2));
    commit(main, "limits", &format!("# Limits\n\n{}", limits(1, 1)));
    git(main, &["cherry-pick", "agent/fix~1", "agent/fix"]);
    let h = read(&f);
    assert_eq!((h.ahead, h.landed), (2, Some(Merged)));

    // Commits that undo each other leave nothing to merge.
    let f = Fixture::new();
    commit(&f.tree.path, "one", "Try a redirect");
    git(&f.tree.path, &["revert", "--no-edit", "HEAD"]);
    assert_eq!(read(&f).landed, Some(Same));
    commit(&f.tree.repo, "three", "Write the release notes");
    let h = read(&f);
    assert_eq!((h.ahead, h.behind, h.landed), (2, 1, Some(Same)));

    // The same edit in another place is other work, whatever the project's
    // settings say about how much of a file a change shows.
    let f = Fixture::new();
    let main = &f.tree.repo;
    let save = |dir: &Path, first: u8, second: u8, message: &str| {
        let text = format!("a\nb\nc\nwait: {first}\nd\ne\nf\nwait: {second}\ng\nh\n");
        fs::write(dir.join("limits"), text).unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", message]);
    };
    save(main, 1, 1, "Add the limits");
    git(&f.tree.path, &["merge", "--ff-only", "main"]);
    git(main, &["config", "diff.context", "0"]);
    save(&f.tree.path, 2, 1, "Raise the first limit");
    save(main, 1, 2, "Raise the second limit");
    let h = read(&f);
    assert_eq!((h.ahead, h.behind, h.landed), (1, 1, Some(Missing)));
}

#[test]
fn a_squash_is_found_after_main_changed_the_lines_around_it() {
    use git::Landed::{Merged, Missing};
    let read = |f: &Fixture| f.tree.refresh().unwrap().history().unwrap().unwrap();
    let save = |dir: &Path, text: &str, message: &str| {
        fs::write(dir.join("limits"), text).unwrap();
        git(dir, &["add", "."]);
        git(dir, &["commit", "-m", message]);
    };
    // `added` lines follow the limit, which is two lines below `setting`.
    let limits = |setting: &str, wait: u8, added: usize| {
        let more: String = (0..added).map(|i| format!("retry {i}: on\n")).collect();
        format!("a\n{setting}\nc\nwait: {wait}\n{more}d\ne\nf\n")
    };
    // The worktree changes the limit. Main renames a setting two lines above
    // it and then takes the worktree's change as one squashed commit.
    let merged = |added: usize, ours: &str, theirs: &str| {
        let f = Fixture::new();
        let main = &f.tree.repo;
        save(main, &limits("b", 1, 0), "Add the limits");
        git(&f.tree.path, &["merge", "--ff-only", "main"]);
        save(&f.tree.path, &limits("b", 2, added), ours);
        save(main, &limits("B", 1, 0), "Rename a setting");
        assert_eq!(read(&f).landed, Some(Missing));
        git(main, &["merge", "--squash", "agent/fix"]);
        git(main, &["commit", "-m", theirs]);
        let text = fs::read_to_string(main.join("limits")).unwrap();
        assert_eq!(text, limits("B", 2, added));
        f
    };

    // GitHub titles the squash after the commit and adds the pull request.
    let f = merged(0, "Raise the limit", "Raise the limit (#7)");
    let main = f.tree.repo.clone();
    let objects = || {
        let mut count = Command::new("git");
        count.args(["count-objects", "-v"]).current_dir(&main);
        String::from_utf8(count.output().unwrap().stdout).unwrap()
    };
    let before = objects();
    let h = read(&f);
    assert_eq!((h.ahead, h.behind, h.landed), (1, 2, Some(Merged)));
    let standing = "The same changes were merged into main.";
    assert_eq!(h.standing().as_deref(), Some(standing));
    assert!(!h.unmerged() && h.held.is_none() && h.elsewhere().is_none());
    // Looking added nothing to the repository, and Git stayed out of the
    // worktree: the answer holds once its folder is gone.
    assert_eq!(objects(), before);
    let tree = f.tree.refresh().unwrap();
    fs::rename(&tree.path, tree.path.with_extension("moved")).unwrap();
    assert_eq!(tree.history().unwrap(), Some(h));

    // The title alone, without the number, is the same commit too.
    let f = merged(0, "Raise the limit", "Raise the limit");
    assert_eq!(read(&f).landed, Some(Merged));

    // Under another title the squash is found by where it is: it edits the
    // very lines the worktree does, however few.
    for theirs in ["Tune the timeouts (#8)", "Raise the limit (again)"] {
        let f = merged(0, "Raise the limit", theirs);
        let h = read(&f);
        assert_eq!((h.landed, h.unmerged()), (Some(Merged), false), "{theirs}");
    }
    let f = merged(8, "Retry more often", "Tune the timeouts (#8)");
    assert_eq!(read(&f).landed, Some(Merged));
    // Lines that main added above the edit move it down. It is still found.
    let f = Fixture::new();
    let main = &f.tree.repo;
    save(main, &limits("b", 1, 0), "Add the limits");
    git(&f.tree.path, &["merge", "--ff-only", "main"]);
    save(&f.tree.path, &limits("b", 2, 0), "Raise the limit");
    let above = format!("new\nlines\n{}", limits("B", 1, 0));
    save(main, &above, "Add settings");
    git(main, &["merge", "--squash", "agent/fix"]);
    git(main, &["commit", "-m", "Tune the timeouts (#8)"]);
    assert_eq!(read(&f).landed, Some(Merged));

    // The same edit to other lines is another change, such as the same
    // number raised in a second place.
    let twice =
        |first: u8, second: u8| format!("a\nwait: {first}\nb\nc\nd\ne\nwait: {second}\nf\n");
    // A title in common doesn't make it the worktree's change.
    for theirs in ["Raise the second limit", "Raise the first limit"] {
        let f = Fixture::new();
        let main = &f.tree.repo;
        save(main, &twice(1, 1), "Add two limits");
        git(&f.tree.path, &["merge", "--ff-only", "main"]);
        save(&f.tree.path, &twice(2, 1), "Raise the first limit");
        save(main, &twice(1, 2), theirs);
        let h = read(&f);
        assert_eq!((h.landed, h.unmerged()), (Some(Missing), true), "{theirs}");
    }

    // Git gives two edits one name when they differ only in their spaces.
    // They are two edits all the same, with or without a change nearby, and
    // the title a squash would have doesn't change that.
    let value = |note: &str, text: &str| format!("# {note}\nname: demo\nvalue: \"{text}\"\nend\n");
    let spaced = |theirs: &str, note: &str| {
        let f = Fixture::new();
        let main = &f.tree.repo;
        save(main, &value("old", "a b"), "Add the value");
        git(&f.tree.path, &["merge", "--ff-only", "main"]);
        save(&f.tree.path, &value("old", "x y"), "Change the value");
        if note != "old" {
            save(main, &value(note, "a b"), "Reword a note");
        }
        save(main, &value(note, theirs), "Change the value (#9)");
        read(&f).landed
    };
    for note in ["old", "new"] {
        assert_eq!(spaced("xy", note), Some(Missing), "{note}");
        assert_eq!(spaced("x  y", note), Some(Missing), "{note}");
    }
    // To the letter, it is the worktree's change.
    assert_eq!(spaced("x y", "old"), Some(git::Landed::Same));
    assert_eq!(spaced("x y", "new"), Some(Merged));

    // When main moved the lines first, there is no place to compare. The
    // commit that then makes the same edit may be the squash or not, and its
    // title doesn't settle it. Botmop says that it can't tell.
    let unsure = "Botmop couldn't tell whether main has these changes.";
    for theirs in ["Raise the limit (#7)", "Tune the timeouts (#8)"] {
        let f = Fixture::new();
        let main = &f.tree.repo;
        save(main, &limits("b", 1, 0), "Add the limits");
        git(&f.tree.path, &["merge", "--ff-only", "main"]);
        save(&f.tree.path, &limits("b", 2, 0), "Raise the limit");
        save(main, "a\nb\nc\nd\ne\nf\nwait: 1\n", "Move the limit");
        save(main, "a\nb\nc\nd\ne\nf\nwait: 2\n", theirs);
        let h = read(&f);
        assert_eq!((h.landed, h.unmerged()), (None, false), "{theirs}");
        assert_eq!(h.standing().as_deref(), Some(unsure), "{theirs}");
    }
    // Here it is not the squash: main moved the first of two limits to the
    // end and raised the second one, under the worktree's own title. The
    // worktree's change to the first limit is nowhere on main.
    let f = Fixture::new();
    let main = &f.tree.repo;
    save(main, &twice(1, 1), "Add two limits");
    git(&f.tree.path, &["merge", "--ff-only", "main"]);
    save(&f.tree.path, &twice(2, 1), "Raise the limit");
    let moved = |second: u8| format!("a\nb\nc\nd\ne\nwait: {second}\nf\nwait: 1\n");
    save(main, &moved(1), "Move the first limit");
    save(main, &moved(2), "Raise the limit");
    let h = read(&f);
    assert_eq!((h.landed, h.standing().as_deref()), (None, Some(unsure)));

    // The squash is found however many later commits make the same edit.
    let f = merged(0, "Raise the limit", "Raise the limit (#7)");
    for round in 0..17 {
        let main = &f.tree.repo;
        save(
            main,
            &limits("B", 1, 0),
            &format!("Lower it, round {round}"),
        );
        save(
            main,
            &limits("B", 2, 0),
            &format!("Raise it, round {round}"),
        );
    }
    assert_eq!(read(&f).landed, Some(Merged));

    // Ten changed lines somewhere else are another change, also between the
    // same two lines. The worktree edits the first of two equal blocks, and
    // main the second one.
    let block = |speed: u8| -> String { (0..5).map(|i| format!("step {i}: {speed}\n")).collect() };
    let steps = |first: u8, second: u8| {
        format!(
            "first\nedge\n{}edge\nbetween\nmore\nedge\n{}edge\nlast\n",
            block(first),
            block(second)
        )
    };
    let f = Fixture::new();
    let main = &f.tree.repo;
    save(main, &steps(1, 1), "Add the steps");
    git(&f.tree.path, &["merge", "--ff-only", "main"]);
    save(&f.tree.path, &steps(2, 1), "Speed up the first steps");
    save(main, &steps(1, 2), "Speed up the second steps");
    let h = read(&f);
    assert_eq!((h.landed, h.unmerged()), (Some(Missing), true));
    // The same edit to the same block is the squash, whatever it is called.
    save(main, &steps(2, 2), "Speed up every step");
    assert_eq!(read(&f).landed, Some(Merged));
}

#[test]
fn a_scan_names_the_largest_folders_it_leaves_alone() {
    let f = Fixture::new();
    let filled = |megabytes: usize| "x".repeat(megabytes * 1_000_000);
    f.put("target/debug/app", &filled(3));
    f.put("target/release/app", &filled(1));
    f.put("build/App.app/binary", &filled(2));
    f.put("docs/guide.md", "A short page");
    // A file at the top is in no folder to name.
    f.put("notes.txt", &filled(1));
    // The folders Botmop cleans are counted apart, wherever they are.
    f.site();
    f.put("node_modules/pkg/index.js", &filled(5));
    f.put("build/web/node_modules/pkg/index.js", &filled(5));
    // The project ignores one of the two, as it would a build tool's folder.
    f.put(".gitignore", "dist/\nnode_modules/\n.env\ntarget/\n");

    let row = f.inspect();
    let named: Vec<_> = row.other_folders.iter().collect();
    let paths: Vec<_> = named.iter().map(|o| o.path.to_str().unwrap()).collect();
    assert_eq!(paths, ["target", "build"], "{named:?}");
    // Holding an ignored folder doesn't make the other one ignored.
    let ignored: Vec<_> = named.iter().map(|o| o.ignored).collect();
    assert_eq!(ignored, [true, false], "{named:?}");
    let megabytes = |bytes: u64| (bytes as f64 / 1e6).round() as u64;
    assert_eq!(megabytes(named[0].bytes), 4, "{named:?}");
    assert_eq!(megabytes(named[1].bytes), 2, "{named:?}");
    // With the file at the top and the small ones, and without the ten
    // megabytes of packages.
    assert_eq!(megabytes(row.other_bytes), 7, "{}", row.other_bytes);
    let listed: Vec<_> = row.outputs.iter().map(|o| o.path.clone()).collect();
    for path in ["dist", "node_modules", "build/web/node_modules"] {
        assert!(listed.contains(&path.into()), "{listed:?}");
    }
    assert_eq!(row.filtered, 0);

    // A filter that leaves out every folder Botmop cleans doesn't make the
    // worktree one that has none.
    let options = Options {
        at: f.now,
        kinds: vec![Kind::Vitest],
        ..Default::default()
    };
    let row = inventory::inspect(&f.tree, &options, &f.j.data, &Activity::default()).unwrap();
    assert!(row.outputs.is_empty(), "{:?}", row.outputs);
    assert_eq!(row.filtered, 3);
    assert_eq!(megabytes(row.other_bytes), 7, "{}", row.other_bytes);
}

#[test]
fn a_worktree_says_where_else_its_unmerged_commits_are() {
    let f = Fixture::new();
    let main = &f.tree.repo;
    fs::write(f.tree.path.join("one"), "one").unwrap();
    git(&f.tree.path, &["add", "."]);
    git(&f.tree.path, &["commit", "-m", "Fix the login redirect"]);
    let tree = f.tree.refresh().unwrap();
    let h = tree.history().unwrap().unwrap();
    assert!(h.unmerged());
    assert_eq!(h.held, Some(git::Held::Here(1)));
    let only = "Only this computer has it.";
    assert_eq!(h.elsewhere().as_deref(), Some(only));

    // The remote's main branch is no copy of this branch's work.
    let base = format!("{}~1", tree.head);
    git(main, &["update-ref", "refs/remotes/origin/main", &base]);
    let head = ["symbolic-ref", "refs/remotes/origin/HEAD"];
    git(main, &[head[0], head[1], "refs/remotes/origin/main"]);
    let here = Some(git::Held::Here(1));
    assert_eq!(tree.history().unwrap().unwrap().held, here);

    // A branch may be called HEAD. Only the remote's own HEAD is another
    // name for a branch.
    let odd = "refs/remotes/origin/feature/HEAD";
    git(main, &["update-ref", odd, &tree.head]);
    let remote = git::Held::Remote("origin/feature/HEAD".into());
    assert_eq!(tree.history().unwrap().unwrap().held, Some(remote));
    git(main, &["update-ref", "-d", odd]);

    // A pushed branch is, and its name can't redraw the terminal.
    let pushed = "refs/remotes/origin/agent/fix";
    git(main, &["update-ref", pushed, &tree.head]);
    let h = tree.history().unwrap().unwrap();
    let remote = git::Held::Remote("origin/agent/fix".into());
    assert_eq!((h.unmerged(), h.held.clone()), (true, Some(remote)));
    let has = "origin/agent/fix has it as of your last fetch.";
    assert_eq!(h.elsewhere().as_deref(), Some(has));

    // A commit made since the push is on no remote. The pushed branch still
    // holds the older one, so only the new one has its single copy here.
    fs::write(f.tree.path.join("two"), "two").unwrap();
    git(&f.tree.path, &["add", "."]);
    git(&f.tree.path, &["commit", "-m", "Cover the redirect"]);
    let newer = f.tree.refresh().unwrap();
    let h = newer.history().unwrap().unwrap();
    assert_eq!((h.ahead, h.held.clone()), (2, Some(git::Held::Here(1))));
    let part = "Only this computer has 1 of them.";
    assert_eq!(h.elsewhere().as_deref(), Some(part));
    // With no pushed branch, it has the only copy of both.
    git(main, &["update-ref", "-d", pushed]);
    let h = newer.history().unwrap().unwrap();
    assert_eq!(h.held, Some(git::Held::Here(2)));
    let both = "Only this computer has them.";
    assert_eq!(h.elsewhere().as_deref(), Some(both));
    // An answer rests on one listing of the branches. A branch that a fetch
    // brings after that listing is no part of it.
    let listed = git::tips(main).unwrap();
    git(main, &["update-ref", pushed, &newer.head]);
    let then = newer.history_from(&listed).unwrap().unwrap();
    assert_eq!(then.held, Some(git::Held::Here(2)));
    let now = newer.history().unwrap().unwrap();
    let remote = git::Held::Remote("origin/agent/fix".into());
    assert_eq!(now.held, Some(remote));
    // Neither does it lose a branch that a fetch removes after the listing:
    // the older commit still counts as held there.
    git(main, &["update-ref", pushed, &tree.head]);
    let listed = git::tips(main).unwrap();
    git(main, &["update-ref", "-d", pushed]);
    let then = newer.history_from(&listed).unwrap().unwrap();
    assert_eq!(then.held, Some(git::Held::Here(1)));
    // The same goes for a branch with every commit, whether it's gone or
    // names another commit by then.
    let past = main.with_file_name("past");
    let detach = ["worktree", "add", "--detach"];
    git(
        main,
        &[detach[0], detach[1], detach[2], past.to_str().unwrap()],
    );
    git(&past, &["reset", "--hard", &newer.head]);
    fs::write(past.join("three"), "three").unwrap();
    git(&past, &["add", "."]);
    git(&past, &["commit", "-m", "Go on elsewhere"]);
    let beyond = git_output(&past, &["rev-parse", "HEAD"]);
    for held in [&newer.head, beyond.trim()] {
        for after in [None, Some(&tree.head)] {
            git(main, &["update-ref", pushed, held]);
            let listed = git::tips(main).unwrap();
            match after {
                None => git(main, &["update-ref", "-d", pushed]),
                Some(older) => git(main, &["update-ref", pushed, older]),
            }
            let then = newer.history_from(&listed).unwrap().unwrap();
            let remote = git::Held::Remote("origin/agent/fix".into());
            assert_eq!(then.held, Some(remote));
        }
    }
    git(main, &["worktree", "remove", past.to_str().unwrap()]);
    git(main, &["update-ref", pushed, &tree.head]);

    // Once main has the commits, nothing is said about copies.
    git(main, &["merge", "--ff-only", &newer.head]);
    git(
        main,
        &["update-ref", "refs/remotes/origin/main", &newer.head],
    );
    let h = newer.history().unwrap().unwrap();
    assert_eq!((h.ahead, h.unmerged(), h.held.clone()), (0, false, None));
    // A listing of the worktree from before its second commit reads the
    // same: the branch counts as it is now.
    assert_eq!(tree.history().unwrap(), Some(h));
}

#[test]
fn a_new_read_sees_moved_branches_and_detached_heads() {
    let f = Fixture::new();
    let main = &f.tree.repo;
    git(main, &["branch", "agent/other"]);
    assert_eq!(f.tree.history().unwrap().map(|h| h.ahead), Some(0));
    fs::write(f.tree.path.join("late"), "late").unwrap();
    git(&f.tree.path, &["add", "."]);
    git(&f.tree.path, &["commit", "-m", "Add a late fix"]);
    let h = f.tree.history().unwrap().unwrap();
    assert_eq!(
        (h.ahead, h.commits[0].subject.as_str()),
        (1, "Add a late fix")
    );
    git(&f.tree.path, &["reset", "-q", "--hard", "HEAD~1"]);
    // A review lists the worktrees and then the branches. A commit between
    // the two is only on the branch, and counts.
    let heads = git::Heads::read(main).unwrap();
    git(&f.tree.path, &["reset", "-q", "--hard", "HEAD@{1}"]);
    let listed = git::tips(main).unwrap();
    let before = heads.tree(&f.tree).unwrap();
    assert_eq!(before, f.tree);
    let h = before.history_from(&listed).unwrap().unwrap();
    assert_eq!(
        (h.ahead, h.commits[0].subject.as_str()),
        (1, "Add a late fix")
    );
    git(&f.tree.path, &["reset", "-q", "--hard", "HEAD~1"]);
    // A worktree on no branch is at a commit that no branch names. Git's own
    // list of the worktrees says where it is now.
    git(&f.tree.path, &["checkout", "-q", "--detach"]);
    let detached = f.tree.refresh().unwrap();
    assert_eq!(
        (detached.branch.as_deref(), &detached.head),
        (None, &f.tree.head)
    );
    fs::write(f.tree.path.join("late"), "late").unwrap();
    git(&f.tree.path, &["add", "."]);
    git(&f.tree.path, &["commit", "-m", "Add a late fix"]);
    // The worktree as the scan listed it can't tell.
    assert_eq!(detached.history().unwrap().map(|h| h.ahead), Some(0));
    let moved = detached.refresh().unwrap();
    let h = moved.history().unwrap().unwrap();
    assert_eq!(
        (h.ahead, h.commits[0].subject.as_str()),
        (1, "Add a late fix")
    );
    git(&f.tree.path, &["checkout", "-q", "agent/fix"]);
    assert_eq!(f.tree.refresh().unwrap(), f.tree);

    // A fetch brings the remote's main branch. The local one didn't move,
    // and a comparison could still come out differently.
    let head = f.tree.head.clone();
    git(main, &["update-ref", "refs/remotes/origin/main", &head]);
    assert!(f.tree.history().unwrap().unwrap().remote);
    git(main, &["checkout", "-q", "-b", "release"]);
    // A project with no main branch has none to compare with. Once it has
    // one, the answer is another.
    git(main, &["checkout", "-q", "--detach"]);
    for branch in ["main", "release", "agent/other"] {
        git(main, &["branch", "-D", branch]);
    }
    git(main, &["update-ref", "-d", "refs/remotes/origin/main"]);
    let tree = f.tree.refresh().unwrap();
    assert_eq!(tree.history().unwrap(), None);
    git(main, &["branch", "main", &head]);
    assert_eq!(tree.history().unwrap().map(|h| h.ahead), Some(0));
}

/// Give a file the time of a write that many seconds after `start`.
fn dated(path: &Path, start: SystemTime, after: u64) {
    // A folder opens only for reading, which is enough to set its time.
    let file = fs::File::options()
        .read(path.is_dir())
        .write(!path.is_dir())
        .open(path)
        .unwrap();
    file.set_modified(start + Duration::from_secs(after))
        .unwrap();
}
#[test]
fn a_build_folder_is_trusted_when_one_build_run_wrote_all_of_it() {
    let mut f = Fixture::new();
    f.site();
    f.put("dist/assets/app-1234abcd.css", "body{}");
    // Pages that the project's own plugin writes, under names no rule knows.
    let page = f.put("dist/pages/about.txt", "about");
    let rules = f.put("dist/_redirects", "/old /new");
    assert_eq!(f.reason("dist"), "unexpected_build_entry");

    // Vite's own list of the build says which run wrote the folder.
    let list = r#"{"src/main.js":{"file":"assets/app-1234abcd.js"}}"#;
    let record = f.put("dist/.vite/manifest.json", list);
    assert_eq!(f.reason("dist"), "ready");
    // The plugin goes on writing after the list is on disk.
    let written = fs::metadata(&record).unwrap().modified().unwrap();
    dated(&page, written, 40);
    dated(&rules, written, 90);
    assert_eq!(f.reason("dist"), "ready");

    // A change more than a minute after the last write is not the build's,
    // not even by a nanosecond.
    dated(&rules, written, 100);
    assert_eq!(f.reason("dist"), "ready");
    dated(&rules, written + Duration::from_nanos(1), 100);
    assert_eq!(f.reason("dist"), "later_writes");
    dated(&rules, written, 101);
    assert_eq!(f.reason("dist"), "later_writes");
    // Removing a file changes only its folder's time. That is no write, so
    // it doesn't join a file from two minutes later to the run.
    let folder = f.tree.path.join("dist/pages");
    dated(&page, written, 40);
    dated(&folder, written, 90);
    dated(&rules, written, 140);
    assert_eq!(f.reason("dist"), "later_writes");
    // In the minute after the last write it is still part of the run. Later
    // it is a change like any other.
    dated(&rules, written, 90);
    dated(&folder, written, 140);
    assert_eq!(f.reason("dist"), "ready");
    dated(&folder, written, 160);
    assert_eq!(f.reason("dist"), "later_writes");
    dated(&folder, written, 0);
    dated(&rules, written, 101);
    // Neither is a file from before the run that no rule knows.
    age(&rules);
    assert_eq!(f.reason("dist"), "unexpected_build_entry");
    dated(&rules, written, 0);
    assert_eq!(f.reason("dist"), "ready");

    // A list that names a file the folder lacks is not this build's list.
    // Nothing then says when the build ended but the record itself, which
    // here is as old as the build.
    let gone = list.replace("app-1234abcd", "gone-1234abcd");
    dated(&f.put("dist/.vite/manifest.json", &gone), written, 0);
    assert_eq!(f.reason("dist"), "later_writes");
    dated(&page, written, 0);
    assert_eq!(f.reason("dist"), "unexpected_build_entry");
    // The same goes for a style or another file that a chunk loads. Only
    // the list changes here: a new file would date its folder after the
    // record.
    for (key, name) in [
        ("css", "gone-1234abcd.css"),
        ("assets", "gone-1234abcd.png"),
    ] {
        let with = |name: &str| {
            format!(
                r#"{{"src/main.js":{{"file":"assets/app-1234abcd.js","{key}":["assets/{name}"]}}}}"#
            )
        };
        dated(&f.put("dist/.vite/manifest.json", &with(name)), written, 0);
        assert_eq!(f.reason("dist"), "unexpected_build_entry", "{key}");
        let named = with("app-1234abcd.css");
        dated(&f.put("dist/.vite/manifest.json", &named), written, 0);
        assert_eq!(f.reason("dist"), "ready", "{key}");
        // A list that isn't one names nothing to check.
        let odd = named.replace("[", "{\"a\":").replace("]", "}");
        dated(&f.put("dist/.vite/manifest.json", &odd), written, 0);
        assert_eq!(f.reason("dist"), "unexpected_build_entry", "{key}");
    }
    f.put("dist/.vite/manifest.json", list);
    assert_eq!(f.reason("dist"), "ready");

    // A script is never the build's by its time alone: a browser could run
    // a handwritten one as a service worker.
    for name in ["dist/sw.js", "dist/pages/worker.mjs", "dist/worker.JS"] {
        let worker = f.put(name, "self.addEventListener('fetch', () => {})");
        assert_eq!(f.reason("dist"), "unexpected_build_entry", "{name}");
        fs::remove_file(worker).unwrap();
    }
    assert_eq!(f.reason("dist"), "ready");

    // One run doesn't excuse what was never safe to remove.
    let secret = f.put("dist/.env.production", "KEY=1");
    assert_eq!(f.reason("dist"), "sensitive_file");
    fs::remove_file(secret).unwrap();
    let link = f.tree.path.join("dist/pages/home.txt");
    symlink("about.txt", &link).unwrap();
    assert_eq!(f.reason("dist"), "unsafe_entry");
    fs::remove_file(link).unwrap();

    f.clean("dist");
    f.tree.check().unwrap();
}
#[test]
fn a_folder_that_changed_just_after_the_build_is_still_the_builds() {
    let f = Fixture::new();
    f.site();
    let list = r#"{"src/main.js":{"file":"assets/app-1234abcd.js"}}"#;
    let record = f.put("dist/.vite/manifest.json", list);
    let written = fs::metadata(&record).unwrap().modified().unwrap();
    // A plugin writes a file with the build, in a folder no rule knows, and
    // removes a temporary one from there half a minute later.
    let output = f.put("dist/.plugin/output.txt", "output");
    let folder = f.tree.path.join("dist/.plugin");
    let empty = f.tree.path.join("dist/.empty");
    fs::create_dir(&empty).unwrap();
    dated(&output, written, 40);
    dated(&empty, written, 40);
    let nanosecond = Duration::from_nanos(1);
    for (start, after, reason) in [
        (written, 40, "ready"),
        (written, 70, "ready"),
        // Exactly a minute after the last file, and a moment more.
        (written, 100, "ready"),
        (written + nanosecond, 100, "later_writes"),
        (written, 101, "later_writes"),
        (written, 3_600, "later_writes"),
    ] {
        dated(&folder, start, after);
        assert_eq!(f.reason("dist"), reason, "{after}");
        // An empty one is no different.
        dated(&folder, written, 40);
        dated(&empty, start, after);
        assert_eq!(f.reason("dist"), reason, "{after}");
        dated(&empty, written, 40);
    }
    // A folder from before the build is not the build's.
    dated(&folder, std::time::UNIX_EPOCH, 0);
    assert_eq!(f.reason("dist"), "unexpected_build_entry");

    // The minute is only for folders. A file from after the build still holds
    // it, in that folder and in one the layout knows, and so does a script
    // from the same minute.
    dated(&folder, written, 70);
    dated(&output, written, 0);
    assert_eq!(f.reason("dist"), "later_writes");
    dated(&folder, written, 30);
    assert_eq!(f.reason("dist"), "ready");
    for name in ["dist/.plugin/notes.txt", "dist/assets/notes.txt"] {
        let notes = f.put(name, "notes");
        let parent = notes.parent().unwrap();
        dated(&notes, written, 61);
        dated(parent, written, 30);
        assert_eq!(f.reason("dist"), "later_writes", "{name}");
        fs::remove_file(&notes).unwrap();
        dated(parent, written, 30);
        assert_eq!(f.reason("dist"), "ready", "{name}");
    }
    let script = f.put("dist/.plugin/worker.js", "run()");
    dated(&script, written, 0);
    dated(&folder, written, 30);
    assert_eq!(f.reason("dist"), "unexpected_build_entry");
    fs::remove_file(script).unwrap();

    // Without Vite's list no run is known, and the folder stays unexplained.
    dated(&folder, written, 30);
    assert_eq!(f.reason("dist"), "ready");
    fs::remove_dir_all(f.tree.path.join("dist/.vite")).unwrap();
    assert_eq!(f.reason("dist"), "unexpected_build_entry");
}
#[test]
fn one_build_run_excuses_neither_an_edited_copy_nor_a_later_run() {
    let mut f = Fixture::new();
    f.put("public/notes.txt", "original");
    f.put("public/logo.png", "picture");
    git(&f.tree.path, &["add", "public"]);
    git(&f.tree.path, &["commit", "-m", "Public files"]);
    f.tree = f.tree.refresh().unwrap();
    f.site();
    let list = r#"{"src/main.js":{"file":"assets/app-1234abcd.js"}}"#;
    let record = f.put("dist/.vite/manifest.json", list);
    // The build copies the tracked files, and a plugin adds one of its own.
    let copy = f.put("dist/notes.txt", "original");
    let logo = f.put("dist/logo.png", "picture");
    let plugin = f.put("dist/plugin.txt", "plugin");
    assert_eq!(f.reason("dist"), "ready");
    // An edit to a copy is no part of the build, even in the same minute.
    // That holds under a name the layout knows too, and whether or not the
    // edit changes the file's size.
    for (file, original) in [(&copy, "original"), (&logo, "picture")] {
        for edit in ["painted", "edited at more length"] {
            fs::write(file, edit).unwrap();
            assert_eq!(f.reason("dist"), "unexpected_build_entry", "{edit}");
        }
        fs::write(file, original).unwrap();
        assert_eq!(f.reason("dist"), "ready");
    }

    // A second record from a later run doesn't stretch the run that Vite's
    // list is in, so the plugin's file isn't excused by two runs together.
    let written = fs::metadata(&record).unwrap().modified().unwrap();
    let pages = r#"{"urls":{"https://example.com/":"a"}}"#;
    let pages = f.put("dist/indexnow-manifest.json", pages);
    dated(&pages, written, 200);
    assert_eq!(f.reason("dist"), "later_writes");
    // Written in the same run, the two records agree.
    dated(&pages, written, 30);
    assert_eq!(f.reason("dist"), "ready");

    // Without Vite's list no run is known. The other record is then the
    // build's last write, and any change after it is a later write.
    fs::remove_dir_all(f.tree.path.join("dist/.vite")).unwrap();
    assert_eq!(f.reason("dist"), "unexpected_build_entry");
    fs::remove_file(plugin).unwrap();
    assert_eq!(f.reason("dist"), "ready");
    around_the_end(&copy, &pages, &|| f.reason("dist"));
}
#[test]
fn a_cache_is_accepted_when_a_package_below_it_lists_the_tool() {
    let mut f = Fixture::new();
    let commit = |f: &mut Fixture, member: &str| {
        // The first package lists no tool.
        f.put("package.json", r#"{"private":true}"#);
        f.put("packages/ui/package.json", member);
        git(&f.tree.path, &["add", "."]);
        git(&f.tree.path, &["commit", "-m", "Packages"]);
        f.tree = f.tree.refresh().unwrap();
    };
    let caches = ["node_modules/.vitest-cache", "node_modules/.vite"];
    commit(&mut f, r#"{"devDependencies":{"left-pad":"^1"}}"#);
    f.caches();
    // A package file that Git doesn't track proves nothing.
    f.put(
        "node_modules/tool/package.json",
        r#"{"devDependencies":{"vitest":"^3"}}"#,
    );
    for cache in caches {
        assert_eq!(f.reason(cache), "unknown_producer", "{cache}");
    }
    // The package file is read. Nothing in it runs.
    let member = r#"{"scripts":{"prepare":"touch ../../ran","test":"touch ../../ran"},"devDependencies":{"vitest":"^3"}}"#;
    commit(&mut f, member);
    for cache in caches {
        assert_eq!(f.reason(cache), "ready", "{cache}");
    }
    assert!(!f.tree.path.join("ran").exists());
    f.clean("node_modules/.vitest-cache");
    f.tree.check().unwrap();
}
#[test]
fn an_install_is_offered_and_checked_only_when_someone_asks_for_it() {
    let mut f = Fixture::new();
    let lock = r#"{"lockfileVersion":3,"packages":{"node_modules/demo":{"version":"1.0.0","integrity":"sha512-ZGVtbw==","resolved":"https://example.invalid/demo.tgz"}}}"#;
    f.put("package-lock.json", lock);
    git(&f.tree.path, &["add", "package-lock.json"]);
    git(&f.tree.path, &["commit", "-m", "Tracked package lock"]);
    f.tree = f.tree.refresh().unwrap();
    f.put("node_modules/demo/package.json", r#"{"version":"1.0.0"}"#);
    f.put("node_modules/.package-lock.json", lock);
    f.site();
    f.caches();

    let row = f.inspect();
    let output = |row: &inventory::Row, path: &str| {
        let found = row.outputs.iter().find(|o| o.path == Path::new(path));
        found.unwrap_or_else(|| panic!("{path}: {row:?}")).clone()
    };
    // A scan measures the install and checks nothing in it.
    let install = output(&row, "node_modules");
    assert_eq!(install.reason, "downloads_off");
    assert!(install.target.is_none());
    let offers = row.offers();
    assert_eq!(offers.len(), 1);
    assert_eq!(
        (offers[0].path.as_path(), offers[0].kind),
        (Path::new("node_modules"), Kind::Npm)
    );
    // The offer counts the caches that go with the install.
    assert!(offers[0].usage.estimate() > install.usage.estimate());
    let cache = output(&row, "node_modules/.vite").target.unwrap();
    let site = output(&row, "dist").target.unwrap();
    assert!(offers[0].holds(&cache) && !offers[0].holds(&site));

    // Asking for it gives the folder a scan with installs would have found.
    let asked = output(&f.downloads(), "node_modules").target.unwrap();
    let accepted = offers[0].accept().unwrap();
    assert!(accepted.approved() == asked.approved());
    assert_eq!(accepted.bytes, asked.bytes);
    assert!(!offers[0].holds(&accepted));

    // The totals keep it apart from what is cleaned without asking.
    let options = Options {
        at: f.now,
        ..Default::default()
    };
    let without = inventory::Report::new(vec![row], vec![], &options);
    let with = inventory::Report::new(vec![f.downloads()], vec![], &options);
    assert!(without.offered_bytes > 0 && with.offered_bytes == 0);
    assert_eq!(
        without.ready_bytes + without.offered_bytes,
        with.ready_bytes
    );

    // A worktree that something else holds back offers nothing.
    let recent = Options {
        at: botmop::now(),
        ..Default::default()
    };
    let busy = inventory::inspect(&f.tree, &recent, &f.j.data, &Activity::default()).unwrap();
    assert_eq!(output(&busy, "node_modules").reason, "recent");
    assert!(busy.offers().is_empty());

    // An install that fails its check stays where it is.
    f.put(
        "node_modules/.package-lock.json",
        &lock.replace("1.0.0", "1.0.1"),
    );
    assert!(f.inspect().offers()[0].accept().is_err());
    f.put("node_modules/.package-lock.json", lock);

    let accepted = f.inspect().offers()[0].accept().unwrap();
    let method = Method::Permanent;
    let log = maintenance::clean(&mut f.j, &[accepted], method, 3, &Idle, f.now).unwrap();
    assert!(log[0].contains("Removed"), "{log:?}");
    assert!(!f.tree.path.join("node_modules").exists());
    assert!(f.tree.path.join("dist").is_dir());
    f.tree.check().unwrap();
}
#[test]
fn an_install_folder_with_no_files_is_not_offered() {
    let f = Fixture::new();
    fs::create_dir(f.tree.path.join("node_modules")).unwrap();
    let row = f.inspect();
    assert_eq!(row.outputs.len(), 1, "{row:?}");
    assert_eq!(row.outputs[0].reason, "empty");
    assert!(row.offers().is_empty());
}
#[test]
fn reports_name_the_commits_a_worktree_has_that_main_lacks() {
    let f = Fixture::new();
    f.site();
    let run = |args: &[&str]| {
        let state = f.j.dir.join("app-state");
        let out = Command::new(env!("CARGO_BIN_EXE_botmop"))
            .env("XDG_STATE_HOME", &state)
            .args(args)
            .args(["--repo", f.tree.repo.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        assert!(!state.exists());
        String::from_utf8(out.stdout).unwrap()
    };
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&run(args)).unwrap() };
    let id = f.tree.id();

    // Nothing to warn about while main holds every commit.
    let merged = json(&["scan", "--json"]);
    assert_eq!(merged["rows"][0]["commits"]["ahead"], 0);
    assert!(!run(&["scan", "--days", "1"]).contains("not in main"));

    f.put("notes.md", "notes");
    git(&f.tree.path, &["add", "notes.md"]);
    git(&f.tree.path, &["commit", "-m", "Add notes"]);
    let commits = &json(&["scan", "--json"])["rows"][0]["commits"];
    assert_eq!(commits["ahead"], 1);
    assert_eq!(commits["landed"], "missing");
    assert_eq!(commits["held"]["here"], 1);
    assert_eq!(commits["base"], "main");
    let one = &json(&["explain", &id, "--json"])["row"]["commits"];
    assert_eq!(one, commits);

    let list = run(&["scan"]);
    assert!(list.contains("1 commit not in main"), "{list}");
    let detail = run(&["explain", &id]);
    assert!(detail.contains("Not found in main."), "{detail}");
    assert!(detail.contains("Only this computer has it."), "{detail}");
    // A preview names it only beside folders it would remove, and nothing
    // here is old enough to clean.
    let preview = run(&["clean", "--preview", "--days", "1"]);
    assert!(
        !preview.contains("Commits not in the main branch"),
        "{preview}"
    );
}

#[test]
fn layout_exceptions_require_a_manual_choice_and_an_unchanged_folder() {
    let mut f = Fixture::new();
    f.site();
    f.put("dist/plugin-output.txt", "generated page");
    f.caches();
    f.put("node_modules/.package-lock.json", "{}");
    f.put(
        "node_modules/.vitest-cache/_manifest-extra.json/entry",
        "cache",
    );
    assert!(
        f.inspect()
            .outputs
            .iter()
            .any(|o| o.kind == Kind::Vitest && o.review.is_some())
    );
    fs::remove_dir_all(
        f.tree
            .path
            .join("node_modules/.vitest-cache/_manifest-extra.json"),
    )
    .unwrap();
    f.put("node_modules/.vitest-cache/v6-entry", "cache");
    let r = f.inspect();
    assert!(r.offers().is_empty());
    assert_eq!(inventory::offered(&[&r]), 0);
    let options = Options {
        at: f.now,
        ..Default::default()
    };
    let report = inventory::Report::new(vec![r], vec![], &options);
    assert_eq!(report.targets("ready").len(), 1);
    let choices: Vec<_> = report.rows[0]
        .outputs
        .iter()
        .filter_map(|o| o.review.clone())
        .collect();
    assert_eq!(choices.len(), 2);
    let find = |kind| choices.iter().find(|t| t.kind == kind).unwrap();
    let dist = find(Kind::Build);
    let vitest = find(Kind::Vitest);
    assert!(dist.review.as_ref().unwrap().contains("plugin-output.txt"));
    assert!(vitest.review.as_ref().unwrap().contains("v6-entry"));
    assert!(maintenance::queue(&mut f.j, choices.clone(), Method::Permanent, 3, f.now).is_err());
    f.put("dist/plugin-output.txt", "edited");
    let log = maintenance::clean(&mut f.j, &choices, Method::Permanent, 3, &Idle, f.now).unwrap();
    assert!(dist.path().is_dir() && !vitest.path().exists(), "{log:?}");
    f.put("dist/.env", "mine");
    let r = f.inspect();
    let held = r.outputs.iter().find(|o| o.kind == Kind::Build).unwrap();
    assert!(held.target.is_none() && held.review.is_none());
    assert_eq!(held.reason, "sensitive_file");
}

#[test]
fn a_custom_output_needs_a_compiled_site_even_for_manual_cleanup() {
    let mut f = Fixture::new();
    f.put(".gitignore", "dist/\ndist-test/\n");
    git(&f.tree.path, &["commit", "-am", "Ignore test output"]);
    f.tree = f.tree.refresh().unwrap();
    f.site();
    fs::rename(f.tree.path.join("dist"), f.tree.path.join("dist-test")).unwrap();
    let row = f.inspect();
    assert_eq!(row.outputs[0].reason, "unknown_build");
    assert!(row.outputs[0].target.is_none() && row.outputs[0].review.is_some());
    f.put("dist-test/index.html", "handwritten");
    assert!(f.inspect().outputs[0].review.is_none());
}

#[test]
fn a_finished_agent_worktree_can_be_removed_and_its_commit_recovered() {
    let mut f = Fixture::new();
    let path = f.tree.repo.join(".claude/worktrees/example");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    git(
        &f.tree.repo,
        &[
            "worktree",
            "move",
            f.tree.path.to_str().unwrap(),
            path.to_str().unwrap(),
        ],
    );
    f.tree = git::lookup(&f.tree.repo, &path).unwrap();
    assert_eq!(f.tree.owner, git::Owner::Claude);
    fs::write(
        f.tree.repo.join(".git/info/exclude"),
        ".local/\n.wrangler/\n",
    )
    .unwrap();
    f.put(".env", "ignored settings");
    f.put(".local/.env.local", "copy");
    f.put(".wrangler/state/local.sqlite", "local data");
    f.put(".local/cache/data", "local");
    // This folder has none of the signatures required for folder cleanup.
    f.put("dist/custom-output.txt", "part of the build");
    f.put("node_modules/.vitest-cache/unfamiliar", "cached");
    git(
        &f.tree.repo,
        &["commit", "--allow-empty", "-m", "Later on main"],
    );
    git(
        &f.tree.repo,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );
    let plan = f.review().unwrap();
    assert_eq!(plan.base(), "origin/main");
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    assert!(!path.exists());
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    assert_eq!(f.j.data.version, 2);
    git(
        &f.tree.repo,
        &["rev-parse", "--verify", "refs/heads/agent/fix"],
    );
    // Exercise recovery from the saved receipt without racing a new writer.
    f.j.data = journal::load(&f.j.dir).unwrap();
    maintenance::restore(&mut f.j, &id, f.now).unwrap();
    assert!(path.join("package.json").is_file());
    let read = |rel: &str| fs::read_to_string(path.join(rel)).unwrap();
    assert_eq!(read(".env"), "ignored settings");
    assert_eq!(read(".local/.env.local"), "copy");
    assert_eq!(read(".wrangler/state/local.sqlite"), "local data");
    // Botmop didn't recognize this build, so someone may need it.
    assert_eq!(read("dist/custom-output.txt"), "part of the build");
    assert!(!path.join("node_modules").exists());
}

/// A finished worktree with everything that Git doesn't have.
fn with_local_files() -> Fixture {
    let f = Fixture::new();
    f.site();
    let ignored = "data/\ntarget/\nshared\n*.sock\n";
    fs::write(f.tree.repo.join(".git/info/exclude"), ignored).unwrap();
    let tag = "Signature: 8a477f597d28d172789f06886806bc55";
    f.put("target/CACHEDIR.TAG", tag);
    f.put("target/debug/app", "compiled");
    f.put("node_modules/pkg/index.js", "installed");
    f.put("packages/api/node_modules/pkg/index.js", "installed");
    f.put(".env", "TOKEN=hunter2");
    f.put("data/app.sqlite", "");
    fs::write(
        f.tree.path.join("data/app.sqlite"),
        [0, 159, 146, 150, 10, 0],
    )
    .unwrap();
    fs::create_dir(f.tree.path.join("data/empty")).unwrap();
    for (path, mode) in [(".env", 0o600), ("data/app.sqlite", 0o440), ("data", 0o750)] {
        let mode = fs::Permissions::from_mode(mode);
        fs::set_permissions(f.tree.path.join(path), mode).unwrap();
    }
    symlink("/nowhere/shared", f.tree.path.join("shared")).unwrap();
    std::os::unix::net::UnixListener::bind(f.tree.path.join("app.sock")).unwrap();
    f
}
fn mode(path: &Path) -> u32 {
    path.metadata().unwrap().permissions().mode() & 0o777
}
#[test]
fn local_files_come_back_with_a_removed_worktree() {
    let mut f = with_local_files();
    let kept = [".env", "data/app.sqlite", "data"];
    let groups = kept.map(|p| f.tree.path.join(p).metadata().unwrap().gid());
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    assert!(!f.tree.path.exists());

    // Only this user can open the copy, and it has no builds or packages.
    let copy = copies::folder(&f.j.dir, &id);
    assert_eq!((mode(copy.parent().unwrap()), mode(&copy)), (0o700, 0o700));
    let files = copy.join("files");
    let names = |dir: &Path| {
        let all = fs::read_dir(dir).unwrap();
        let mut names: Vec<_> = all.map(|e| e.unwrap().file_name()).collect();
        names.sort();
        names
    };
    assert_eq!(names(&files), [".env", "data", "packages"]);
    assert_eq!(names(&files.join("data")), ["app.sqlite", "empty"]);
    let saved = copies::load(&f.j.dir, &id).unwrap().unwrap();
    assert_eq!((saved.files(), saved.bytes()), (3, 19));
    for record in [f.j.dir.join("journal.json"), copy.join("record.json")] {
        assert!(!fs::read_to_string(record).unwrap().contains("hunter2"));
    }

    assert_eq!(maintenance::restore(&mut f.j, &id, f.now).unwrap().files, 3);
    let at = |rel: &str| f.tree.path.join(rel);
    assert_eq!(fs::read(at(".env")).unwrap(), b"TOKEN=hunter2");
    let data = fs::read(at("data/app.sqlite")).unwrap();
    assert_eq!(data, [0, 159, 146, 150, 10, 0]);
    let modes = [".env", "data/app.sqlite", "data"].map(|p| mode(&at(p)));
    assert_eq!(modes, [0o600, 0o440, 0o750]);
    assert_eq!(kept.map(|p| at(p).metadata().unwrap().gid()), groups);
    assert!(at("data/empty").is_dir());
    let link = fs::read_link(at("shared")).unwrap();
    assert_eq!(link, Path::new("/nowhere/shared"));
    for rebuilt in [
        "dist",
        "target",
        "node_modules",
        "packages/api/node_modules",
    ] {
        assert!(!at(rebuilt).exists(), "{rebuilt}");
    }
    assert!(!copy.exists());
}
#[test]
fn local_files_that_cannot_be_copied_stop_the_removal() {
    let locked = |f: &Fixture| {
        let path = f.tree.path.join(".env");
        fs::set_permissions(path, fs::Permissions::from_mode(0o000)).unwrap();
    };
    // The same receipt ID, from a journal that someone deleted.
    let taken = |f: &Fixture| {
        let other = f.tree.repo.parent().unwrap().join("workers/other");
        let add = ["worktree", "add", "-b", "other", other.to_str().unwrap()];
        git(&f.tree.repo, &add);
        fs::write(other.join(".env"), "last copy").unwrap();
        let other = git::lookup(&f.tree.repo, &other).unwrap();
        copies::save(&f.j.dir, "R000001", &other, &|_| false, f.now, &mut || {
            Ok(())
        })
        .unwrap();
    };
    type Case<'a> = (&'a str, &'a dyn Fn(&Fixture));
    let cases: [Case; 2] = [("Cannot copy .env", &locked), ("another worktree", &taken)];
    for (reason, prepare) in cases {
        let mut f = with_local_files();
        prepare(&f);
        let plan = f.review().unwrap();
        let e = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap_err();
        let e = format!("{e:#}");
        assert!(
            e.starts_with("Nothing was removed") && e.contains(reason),
            "{e}"
        );
        assert!(f.tree.path.join("data/app.sqlite").is_file());
        assert!(f.j.data.receipts.is_empty());
        let left = copies::folder(&f.j.dir, "R000001");
        let kept = reason == "another worktree";
        assert_eq!(left.exists(), kept);
        assert_eq!(left.join("files/.env").exists(), kept);
    }
}
#[test]
fn restore_never_replaces_a_newer_local_file() {
    // Git stopped partway, and someone wrote a new file in what was left.
    let mut f = with_local_files();
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    maintenance::restore(&mut f.j, &id, f.now).unwrap();
    f.tree = git::lookup(&f.tree.repo, &f.tree.path).unwrap();
    copies::save(&f.j.dir, &id, &f.tree, &|_| false, f.now, &mut || Ok(())).unwrap();
    f.put(".env", "newer");
    fs::remove_file(f.tree.path.join("data/app.sqlite")).unwrap();
    let e = copies::put_back(&f.j.dir, &id, &f.tree.path).unwrap_err();
    assert!(
        e.to_string().contains("1 local files there are different"),
        "{e}"
    );
    let env = fs::read_to_string(f.tree.path.join(".env")).unwrap();
    assert_eq!(env, "newer");
    assert!(f.tree.path.join("data/app.sqlite").is_file());
    let kept = copies::folder(&f.j.dir, &id).join("files/.env");
    assert_eq!(fs::read_to_string(kept).unwrap(), "TOKEN=hunter2");
}
#[test]
fn an_empty_local_folder_comes_back_too() {
    let mut f = Fixture::new();
    f.site();
    fs::write(f.tree.repo.join(".git/info/exclude"), "uploads/\n").unwrap();
    let uploads = f.tree.path.join("uploads");
    fs::create_dir(&uploads).unwrap();
    fs::set_permissions(&uploads, fs::Permissions::from_mode(0o750)).unwrap();
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    let saved = copies::load(&f.j.dir, &id).unwrap().unwrap();
    assert_eq!((saved.files(), saved.folders()), (0, 1));
    maintenance::restore(&mut f.j, &id, f.now).unwrap();
    assert_eq!(mode(&uploads), 0o750);
}
#[test]
fn restore_finishes_the_local_files_when_run_again() {
    let mut f = with_local_files();
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    let kept = copies::folder(&f.j.dir, &id).join("files/data/app.sqlite");
    let saved = fs::read(&kept).unwrap();
    let writable = |mode| fs::set_permissions(&kept, fs::Permissions::from_mode(mode)).unwrap();
    writable(0o640);
    fs::write(&kept, "damaged").unwrap();
    // Late in the time limit, which then starts again.
    let late = f.now + 29 * DAY;
    let e = maintenance::restore(&mut f.j, &id, late).unwrap_err();
    assert!(
        format!("{e:#}").contains("botmop restore R000001 again"),
        "{e:#}"
    );
    assert_eq!(f.j.data.receipts[0].phase, Phase::Restored);
    assert_eq!(copies::load(&f.j.dir, &id).unwrap().unwrap().at, late);
    let at = |rel: &str| f.tree.path.join(rel);
    assert!(at(".env").is_file() && !at("data/app.sqlite").exists());

    fs::write(&kept, saved).unwrap();
    writable(0o440);
    assert_eq!(maintenance::restore(&mut f.j, &id, late).unwrap().files, 2);
    let data = fs::read(at("data/app.sqlite")).unwrap();
    assert_eq!(data, [0, 159, 146, 150, 10, 0]);
    assert_eq!(mode(&at("data")), 0o750);
    assert_eq!(mode(&at("data/app.sqlite")), 0o440);
    assert!(fs::read_link(at("shared")).is_ok());
    assert!(!copies::folder(&f.j.dir, &id).exists());
}
fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}
/// A copy whose `data/` refuses new files, after a restore that stopped
/// inside it. The copy is whole again.
fn restore_stopped_in_read_only_data() -> (Fixture, tempfile::TempDir, PathBuf) {
    let f = with_local_files();
    chmod(&f.tree.path.join("data"), 0o550);
    let rebuilt = |rel: &Path| copies::rebuilt(&f.tree, rel);
    copies::save(
        &f.j.dir,
        "R000001",
        &f.tree,
        &rebuilt,
        f.now,
        &mut || Ok(()),
    )
    .unwrap();
    chmod(&f.tree.path.join("data"), 0o750);
    let kept = copies::folder(&f.j.dir, "R000001").join("files/data/app.sqlite");
    chmod(&kept, 0o640);
    fs::write(&kept, "damaged").unwrap();

    let tmp = disposable::folder().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    copies::put_back(&f.j.dir, "R000001", &root).unwrap_err();
    // It still has to take the files that are left.
    assert_eq!(mode(&root.join("data")), 0o700);
    fs::write(&kept, [0, 159, 146, 150, 10, 0]).unwrap();
    chmod(&kept, 0o440);
    (f, tmp, root)
}
#[test]
fn a_folder_that_refuses_files_gets_its_settings_when_restore_finishes() {
    let (f, _tmp, root) = restore_stopped_in_read_only_data();
    // Another try stops before it gets to that folder.
    let env = copies::folder(&f.j.dir, "R000001").join("files/.env");
    fs::remove_file(root.join(".env")).unwrap();
    fs::write(&env, "damaged").unwrap();
    copies::put_back(&f.j.dir, "R000001", &root).unwrap_err();
    fs::write(&env, "TOKEN=hunter2").unwrap();

    assert_eq!(copies::put_back(&f.j.dir, "R000001", &root).unwrap(), 3);
    assert_eq!(mode(&root.join("data")), 0o550);
    assert!(root.join("data/app.sqlite").is_file());
    chmod(&root.join("data"), 0o750);
}
#[test]
fn a_folder_put_in_its_place_between_restores_keeps_its_settings() {
    let (f, _tmp, root) = restore_stopped_in_read_only_data();
    fs::rename(root.join("data"), root.join("moved")).unwrap();
    fs::create_dir(root.join("data")).unwrap();
    chmod(&root.join("data"), 0o770);

    assert_eq!(copies::put_back(&f.j.dir, "R000001", &root).unwrap(), 2);
    assert_eq!(mode(&root.join("data")), 0o770);
    assert!(root.join("data/app.sqlite").is_file());
}
#[test]
fn a_restore_that_stopped_after_git_made_the_worktree_finishes() {
    let mut f = with_local_files();
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    let path = f.tree.path.to_str().unwrap().to_owned();
    let branch = format!("botmop/recover-{id}");
    let add = |at: &str, branch: &[&str], from: &str| {
        let add = [&["worktree", "add"], branch, &["--", at, from]].concat();
        git(&f.tree.repo, &add);
    };
    // Someone else's worktree in its place still stops it.
    add(&path, &["-b", "other"], "main");
    maintenance::restore(&mut f.j, &id, f.now).unwrap_err();
    git(&f.tree.repo, &["worktree", "remove", "--force", &path]);

    // So does one from the recovery branch that Botmop didn't name, because
    // it can't tell that from a worktree someone put there.
    add(
        &path,
        &["-b", &branch],
        &format!("refs/botmop/recovery/{id}"),
    );
    let e = maintenance::restore(&mut f.j, &id, f.now).unwrap_err();
    assert!(format!("{e:#}").contains("can't tell whether"), "{e:#}");
    assert!(!f.tree.path.join(".env").exists());
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    git(&f.tree.repo, &["worktree", "remove", "--force", &path]);

    // Botmop stopped after Git made it in staging, before or after naming it.
    let staged = f.j.stage(&id);
    add(staged.to_str().unwrap(), &[], &branch);
    maintenance::restore(&mut f.j, &id, f.now).unwrap();
    assert_eq!(f.j.data.receipts[0].phase, Phase::Restored);
    let env = fs::read_to_string(f.tree.path.join(".env")).unwrap();
    assert_eq!(env, "TOKEN=hunter2");
    assert!(!copies::folder(&f.j.dir, &id).exists());
}
#[test]
fn a_restore_uses_the_branch_that_a_stopped_one_left() {
    let mut f = with_local_files();
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    let branch = format!("botmop/recover-{id}");
    // One at another commit stays as it is, and so does the copy.
    git(&f.tree.repo, &["commit", "--allow-empty", "-m", "Later"]);
    git(&f.tree.repo, &["branch", &branch, "main"]);
    let e = maintenance::restore(&mut f.j, &id, f.now).unwrap_err();
    assert!(format!("{e:#}").contains("is at another commit"), "{e:#}");
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    assert!(copies::folder(&f.j.dir, &id).exists());

    // Git stopped after it made the branch, before the worktree was ready.
    let saved = format!("refs/botmop/recovery/{id}");
    git(&f.tree.repo, &["branch", "--force", &branch, &saved]);
    maintenance::restore(&mut f.j, &id, f.now).unwrap();
    assert_eq!(f.j.data.receipts[0].phase, Phase::Restored);
    let env = fs::read_to_string(f.tree.path.join(".env")).unwrap();
    assert_eq!(env, "TOKEN=hunter2");
}
#[test]
fn a_restore_refuses_a_worktree_that_git_did_not_finish() {
    let mut f = with_local_files();
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    let branch = format!("botmop/recover-{id}");
    let saved = format!("refs/botmop/recovery/{id}");
    let at = f.j.stage(&id).to_str().unwrap().to_owned();
    // Git was stopped hard before it had every file in place.
    git(
        &f.tree.repo,
        &["worktree", "add", "-b", &branch, "--", &at, &saved],
    );
    fs::remove_file(Path::new(&at).join("package.json")).unwrap();
    let e = maintenance::restore(&mut f.j, &id, f.now).unwrap_err();
    assert!(format!("{e:#}").contains("Git didn't finish"), "{e:#}");
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    assert!(!f.tree.path.exists());
    assert!(copies::folder(&f.j.dir, &id).exists());

    // What the message says to do lets the next restore finish.
    git(
        &f.tree.repo,
        &["worktree", "remove", "--force", "--force", &at],
    );
    maintenance::restore(&mut f.j, &id, f.now).unwrap();
    assert_eq!(f.j.data.receipts[0].phase, Phase::Restored);
    assert!(f.tree.path.join("package.json").is_file());
    let env = fs::read_to_string(f.tree.path.join(".env")).unwrap();
    assert_eq!(env, "TOKEN=hunter2");
}
#[test]
fn a_restore_names_the_worktree_before_it_leaves_staging() {
    let mut f = with_local_files();
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    // Botmop made the worktree, named it and moved it into place, then
    // stopped before the receipt said so.
    let staged = f.j.stage(&id);
    let (staged, path) = (staged.to_str().unwrap(), f.tree.path.to_str().unwrap());
    let branch = format!("botmop/recover-{id}");
    let from = format!("refs/botmop/recovery/{id}");
    git(
        &f.tree.repo,
        &["worktree", "add", "-b", &branch, "--", staged, &from],
    );
    let made = git::lookup(&f.tree.repo, Path::new(staged)).unwrap();
    copies::hand_to(&f.j.dir, &id, &f.tree, &made, f.now).unwrap();
    git(&f.tree.repo, &["worktree", "move", "--", staged, path]);

    // Someone deletes it and makes another from the same branch. Linux can
    // give the new folders the old ones' numbers.
    git(&f.tree.repo, &["worktree", "remove", "--force", path]);
    git(&f.tree.repo, &["worktree", "add", "--", path, &branch]);
    let e = maintenance::restore(&mut f.j, &id, f.now).unwrap_err();
    assert!(
        format!("{e:#}").contains("isn't the worktree Botmop restored"),
        "{e:#}"
    );
    assert!(!f.tree.path.join(".env").exists());
    assert!(copies::folder(&f.j.dir, &id).join("files/.env").is_file());
    // Nor does it keep the schedule away from that one.
    let other = git::lookup(&f.tree.repo, &f.tree.path).unwrap();
    assert!(!f.j.data.pins.contains(&other.id()));
}
/// Linux can give the folders of a new worktree the numbers of deleted ones.
/// Which disk does that, and when, is up to Linux, so this writes the numbers of
/// the new folders into Botmop's notes about the old ones.
#[cfg(target_os = "linux")]
#[test]
fn a_new_folder_with_the_numbers_of_a_deleted_one_is_another_folder() {
    let reused = |old: &disk::Identity, new: &disk::Identity| {
        assert!(old.born.is_some() && old.born != new.born);
        disk::Identity {
            born: old.born,
            ..new.clone()
        }
    };
    let record = |f: &Fixture, id: &str| copies::folder(&f.j.dir, id).join("record.json");
    let read = |at: &Path| -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(at).unwrap()).unwrap()
    };
    let gone = |known: bool| {
        let mut f = with_local_files();
        let plan = f.review().unwrap();
        let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
        let noted = &mut f.j.data.receipts[0].tree;
        if !known {
            // Versions up to 0.3.20 didn't note when the folders were made.
            *noted = noted.numbered();
            let mut saved = read(&record(&f, &id));
            assert!(saved["worktree_at"]["root"]["born"].is_array());
            saved.as_object_mut().unwrap().remove("worktree_at");
            fs::write(record(&f, &id), saved.to_string()).unwrap();
        }
        (f, id)
    };
    let env = |f: &Fixture| fs::read_to_string(f.tree.path.join(".env")).ok();
    let place = |f: &Fixture| f.tree.path.to_str().unwrap().to_owned();

    // Notes of an earlier version still bring everything back.
    for known in [true, false] {
        let (mut f, id) = gone(known);
        maintenance::restore(&mut f.j, &id, f.now).unwrap();
        assert_eq!(env(&f).as_deref(), Some("TOKEN=hunter2"));
        assert!(maintenance::restore(&mut f.j, &id, f.now).unwrap().before);
        assert!(!copies::folder(&f.j.dir, &id).exists());
    }

    // Someone made a worktree of their own where the removed one was.
    let (mut f, id) = gone(true);
    let add = ["worktree", "add", "-b", "other", "--", &place(&f), "main"];
    git(&f.tree.repo, &add);
    let new = git::lookup(&f.tree.repo, &f.tree.path).unwrap();
    let mut old = f.j.data.receipts[0].tree.clone();
    old.root_id = reused(&old.root_id, &new.root_id);
    old.admin_id = reused(&old.admin_id, &new.admin_id);
    assert!(old.itself().unwrap() == new.itself().unwrap() && !old.same(&new));
    f.j.data.receipts[0].tree = old;
    let e = maintenance::restore(&mut f.j, &id, f.now).unwrap_err();
    assert!(format!("{e:#}").contains("Something else is at"), "{e:#}");
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    assert_eq!(env(&f), None);
    assert!(copies::folder(&f.j.dir, &id).join("files/.env").is_file());

    // Botmop made the worktree again, named it as the one that gets the files
    // and was stopped. Someone deleted that one and made another.
    for known in [true, false] {
        let (mut f, id) = gone(true);
        let branch = format!("botmop/recover-{id}");
        let from = format!("refs/botmop/recovery/{id}");
        let (path, other) = (place(&f), f.tree.path.with_file_name("aside"));
        let add = ["worktree", "add", "-b", &branch, "--", &path, &from];
        git(&f.tree.repo, &add);
        let made = git::lookup(&f.tree.repo, &f.tree.path).unwrap();
        copies::hand_to(&f.j.dir, &id, &f.tree, &made, f.now).unwrap();
        // The first one stays somewhere else, so the numbers do differ.
        let move_away = ["worktree", "move", "--", &path, other.to_str().unwrap()];
        git(&f.tree.repo, &move_away);
        git(
            &f.tree.repo,
            &["worktree", "add", "--force", "--", &path, &branch],
        );
        let new = git::lookup(&f.tree.repo, &f.tree.path).unwrap();
        let mut saved = read(&record(&f, &id));
        saved["restored"] = new.itself().unwrap().into();
        saved["restored_at"] = serde_json::json!({
            "root": reused(&made.root_id, &new.root_id),
            "admin": reused(&made.admin_id, &new.admin_id),
        });
        if !known {
            saved.as_object_mut().unwrap().remove("restored_at");
        }
        fs::write(record(&f, &id), saved.to_string()).unwrap();
        let restored = maintenance::restore(&mut f.j, &id, f.now);
        if known {
            let e = format!("{:#}", restored.unwrap_err());
            assert!(e.contains("isn't the worktree Botmop restored"), "{e}");
            assert_eq!(env(&f), None);
            assert!(copies::folder(&f.j.dir, &id).join("files/.env").is_file());
        } else {
            // Without a note of when it was made, the numbers decide as before.
            assert_eq!(restored.unwrap().files, 3);
            assert_eq!(env(&f).as_deref(), Some("TOKEN=hunter2"));
        }
    }

    // A build made a folder again that an undo had brought back.
    let mut f = Fixture::new();
    f.site();
    let t = f.target();
    let bin = Bin(f.tree.repo.clone());
    maintenance::clean(&mut f.j, &[t], Method::Trash, 3, &bin, f.now).unwrap();
    maintenance::restore(&mut f.j, "R000001", f.now).unwrap();
    let dist = f.tree.path.join("dist");
    fs::rename(&dist, f.tree.repo.join("replaced")).unwrap();
    f.site();
    let output = f.j.data.receipts[0].output.as_mut().unwrap();
    output.root_id = reused(&output.root_id, &disk::identity(&dist).unwrap());
    let e = maintenance::restore(&mut f.j, "R000001", f.now).unwrap_err();
    assert!(
        e.to_string().contains("dist is another folder now"),
        "{e:#}"
    );
}
#[test]
fn a_restore_gives_the_copy_its_full_time_again() {
    for restored in [false, true] {
        let mut f = with_local_files();
        let plan = f.review().unwrap();
        let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
        let kept = copies::folder(&f.j.dir, &id).join("files/.env");
        let path = f.tree.path.to_str().unwrap().to_owned();
        if restored {
            // The worktree came back without all of its files, then moved.
            fs::write(&kept, "damaged").unwrap();
            maintenance::restore(&mut f.j, &id, f.now).unwrap_err();
            fs::write(&kept, "TOKEN=hunter2").unwrap();
            let away = format!("{path}-moved");
            git(&f.tree.repo, &["worktree", "move", &path, &away]);
        } else {
            let add = ["worktree", "add", "-b", "other", "--", &path, "main"];
            git(&f.tree.repo, &add);
        }
        // A restore the day before the limit doesn't finish.
        let late = f.now + (copies::DAYS - 1) * DAY;
        maintenance::restore(&mut f.j, &id, late).unwrap_err();
        let after = f.now + (copies::DAYS + 1) * DAY;
        copies::expire(&f.j.dir, &f.j.data.receipts, after).unwrap();
        assert!(kept.is_file(), "restored: {restored}");
    }
}
#[test]
fn restore_puts_files_into_a_folder_it_may_write_to_but_not_read() {
    let f = with_local_files();
    let rebuilt = |rel: &Path| copies::rebuilt(&f.tree, rel);
    copies::save(
        &f.j.dir,
        "R000001",
        &f.tree,
        &rebuilt,
        f.now,
        &mut || Ok(()),
    )
    .unwrap();
    let tmp = disposable::folder().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    fs::create_dir(root.join("data")).unwrap();
    chmod(&root.join("data"), 0o300);

    assert_eq!(copies::put_back(&f.j.dir, "R000001", &root).unwrap(), 3);
    // That one stays as it was, and the folder made in it gets its own.
    assert_eq!(mode(&root.join("data")), 0o300);
    let empty = mode(&f.tree.path.join("data/empty"));
    assert_eq!(mode(&root.join("data/empty")), empty);
    chmod(&root.join("data"), 0o700);
    assert!(root.join("data/app.sqlite").is_file());
    // Botmop can't make sure the disk keeps names in it, so the copy stays
    // until the time limit.
    assert!(copies::folder(&f.j.dir, "R000001").exists());
}
#[test]
fn restore_puts_files_only_into_the_worktree_it_named() {
    let f = with_local_files();
    let rebuilt = |rel: &Path| copies::rebuilt(&f.tree, rel);
    copies::save(
        &f.j.dir,
        "R000001",
        &f.tree,
        &rebuilt,
        f.now,
        &mut || Ok(()),
    )
    .unwrap();
    let tmp = disposable::folder().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    // Another folder is at the path of the worktree Botmop named.
    let named = botmop::disk::identity(&f.tree.path).unwrap();
    let e = copies::put_back_into(&f.j.dir, "R000001", &root, &named).unwrap_err();
    assert!(
        format!("{e:#}").contains("another folder took the place"),
        "{e:#}"
    );
    assert!(!root.join(".env").exists());
    assert!(
        copies::folder(&f.j.dir, "R000001")
            .join("files/.env")
            .is_file()
    );
}
#[test]
fn a_restore_tried_again_and_again_notes_each_folder_once() {
    let f = with_local_files();
    let rebuilt = |rel: &Path| copies::rebuilt(&f.tree, rel);
    copies::save(
        &f.j.dir,
        "R000001",
        &f.tree,
        &rebuilt,
        f.now,
        &mut || Ok(()),
    )
    .unwrap();
    let copy = copies::folder(&f.j.dir, "R000001");
    let kept = copy.join("files/data/app.sqlite");
    chmod(&kept, 0o640);
    fs::write(&kept, "damaged").unwrap();
    let tmp = disposable::folder().unwrap();
    let root = fs::canonicalize(tmp.path()).unwrap();
    let made = || {
        let record = fs::read(copy.join("record.json")).unwrap();
        let record: serde_json::Value = serde_json::from_slice(&record).unwrap();
        record["made"].as_array().unwrap().len()
    };
    for _ in 0..3 {
        copies::put_back(&f.j.dir, "R000001", &root).unwrap_err();
        assert_eq!(made(), 1);
        // Someone deletes the folder it made, which has nothing in it yet.
        fs::remove_dir(root.join("data")).unwrap();
    }
}
/// What this thread wrote until now, in bytes, wherever it went.
#[cfg(target_os = "linux")]
fn written() -> u64 {
    let io = fs::read_to_string("/proc/thread-self/io").unwrap();
    let wrote = io.lines().find_map(|line| line.strip_prefix("wchar: "));
    wrote.unwrap().parse().unwrap()
}
#[test]
#[cfg(target_os = "linux")]
fn a_restore_of_twice_as_many_folders_writes_twice_as_much() {
    let wrote = |folders: usize| {
        let f = Fixture::new();
        fs::write(f.tree.repo.join(".git/info/exclude"), "uploads/\n").unwrap();
        let uploads = f.tree.path.join("uploads");
        for n in 0..folders {
            fs::create_dir_all(uploads.join(format!("customer-{n:04}"))).unwrap();
        }
        let none = &|_: &Path| false;
        copies::save(&f.j.dir, "R000001", &f.tree, none, f.now, &mut || Ok(())).unwrap();
        let tmp = disposable::folder().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        let before = written();
        copies::put_back(&f.j.dir, "R000001", &root).unwrap();
        let wrote = written() - before;
        assert_eq!(fs::read_dir(root.join("uploads")).unwrap().count(), folders);
        wrote
    };
    let (some, twice) = (wrote(300), wrote(600));
    // Each folder adds two short lines to the log.
    assert!((300 * 50..300 * 300).contains(&some), "{some}");
    assert!(twice < some * 5 / 2, "{some} and then {twice}");
}
#[test]
fn a_copy_of_only_a_link_comes_back() {
    let mut f = Fixture::new();
    f.site();
    fs::write(f.tree.repo.join(".git/info/exclude"), "shared\n").unwrap();
    symlink("/nowhere/shared", f.tree.path.join("shared")).unwrap();
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    assert!(copies::folder(&f.j.dir, &id).exists());
    assert_eq!(maintenance::restore(&mut f.j, &id, f.now).unwrap().files, 1);
    let link = fs::read_link(f.tree.path.join("shared")).unwrap();
    assert_eq!(link, Path::new("/nowhere/shared"));
}
#[test]
fn a_restored_file_shares_nothing_with_a_group_it_did_not_have() {
    let mut f = with_local_files();
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    // The copy says they had a group that this user isn't in.
    let record = copies::folder(&f.j.dir, &id).join("record.json");
    let mut saved: serde_json::Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    for item in saved["items"].as_array_mut().unwrap() {
        item["group"] = (u32::MAX - 7).into();
    }
    fs::write(&record, serde_json::to_vec(&saved).unwrap()).unwrap();

    assert_eq!(maintenance::restore(&mut f.j, &id, f.now).unwrap().files, 3);
    let at = |rel: &str| f.tree.path.join(rel);
    let modes = [".env", "data/app.sqlite", "data"].map(|p| mode(&at(p)));
    assert_eq!(modes, [0o600, 0o400, 0o700]);
}
#[test]
fn a_link_in_a_tracked_folder_comes_back() {
    let mut f = Fixture::new();
    f.site();
    f.put("a/b/base", "tracked");
    git(&f.tree.path, &["add", "a/b/base"]);
    git(&f.tree.path, &["commit", "-m", "Base"]);
    let branch = f.tree.branch.clone().unwrap();
    git(&f.tree.repo, &["merge", "--ff-only", &branch]);
    f.tree = f.tree.refresh().unwrap();
    // Git lists only the link, without the folders that lead to it.
    fs::write(f.tree.repo.join(".git/info/exclude"), "a/b/shared\n").unwrap();
    symlink("/nowhere/shared", f.tree.path.join("a/b/shared")).unwrap();

    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    assert_eq!(maintenance::restore(&mut f.j, &id, f.now).unwrap().files, 1);
    let link = fs::read_link(f.tree.path.join("a/b/shared")).unwrap();
    assert_eq!(link, Path::new("/nowhere/shared"));
}
#[test]
fn restored_files_are_no_easier_to_reach_than_before() {
    let mut f = with_local_files();
    f.put("config/app.toml", "tracked");
    git(&f.tree.path, &["add", "config/app.toml"]);
    git(&f.tree.path, &["commit", "-m", "Config"]);
    let branch = f.tree.branch.clone().unwrap();
    git(&f.tree.repo, &["merge", "--ff-only", &branch]);
    f.tree = f.tree.refresh().unwrap();
    let exclude = f.tree.repo.join(".git/info/exclude");
    let ignored = fs::read_to_string(&exclude).unwrap() + "config/secret\n";
    fs::write(&exclude, ignored).unwrap();
    f.put("config/secret", "TOKEN=hunter3");
    chmod(&f.tree.path.join("config/secret"), 0o644);
    // The folders kept others out, and Git makes them again without that.
    chmod(&f.tree.path.join("config"), 0o700);
    chmod(&f.tree.path, 0o750);

    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    assert_eq!(maintenance::restore(&mut f.j, &id, f.now).unwrap().files, 4);
    assert_eq!(mode(&f.tree.path.join("config")), 0o700);
    assert_eq!(mode(&f.tree.path) & 0o007, 0);
    assert_eq!(mode(&f.tree.path.join("config/secret")), 0o644);
}
#[test]
fn a_copy_that_a_restore_is_using_stops_a_removal() {
    let f = with_local_files();
    let rebuilt = |rel: &Path| copies::rebuilt(&f.tree, rel);
    copies::save(
        &f.j.dir,
        "R000001",
        &f.tree,
        &rebuilt,
        f.now,
        &mut || Ok(()),
    )
    .unwrap();
    // A restore of the same worktree began to put files back. Then a journal
    // started again gives the number to its next removal.
    copies::hand_to(&f.j.dir, "R000001", &f.tree, &f.tree, f.now).unwrap();
    let e = copies::save(
        &f.j.dir,
        "R000001",
        &f.tree,
        &rebuilt,
        f.now,
        &mut || Ok(()),
    )
    .unwrap_err();
    assert!(
        format!("{e:#}").contains("didn't finish putting back"),
        "{e:#}"
    );
    let kept = copies::folder(&f.j.dir, "R000001").join("files/.env");
    assert_eq!(fs::read_to_string(kept).unwrap(), "TOKEN=hunter2");
}
#[test]
fn a_second_restore_gives_files_only_to_the_worktree_it_made() {
    let mut f = with_local_files();
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    let kept = copies::folder(&f.j.dir, &id).join("files/.env");
    fs::write(&kept, "damaged").unwrap();
    maintenance::restore(&mut f.j, &id, f.now).unwrap_err();
    fs::write(&kept, "TOKEN=hunter2").unwrap();

    // Someone moves it away and makes another worktree in its place.
    let path = f.tree.path.to_str().unwrap().to_owned();
    let away = format!("{path}-moved");
    git(&f.tree.repo, &["worktree", "move", &path, &away]);
    git(
        &f.tree.repo,
        &["worktree", "add", "-b", "next", &path, "main"],
    );
    let e = maintenance::restore(&mut f.j, &id, f.now).unwrap_err();
    assert!(
        format!("{e:#}").contains("isn't the worktree Botmop restored"),
        "{e:#}"
    );
    assert!(!f.tree.path.join(".env").exists() && kept.is_file());
}
#[test]
fn a_restore_that_cannot_change_the_copy_changes_nothing() {
    let mut f = with_local_files();
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    // Botmop can't note that a restore began, or which worktree gets the files.
    let copy = copies::folder(&f.j.dir, &id);
    let access = mode(&copy);
    chmod(&copy, 0o500);
    maintenance::restore(&mut f.j, &id, f.now).unwrap_err();
    chmod(&copy, access);
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    assert!(disk::vacant(&f.tree.path) && disk::vacant(&f.j.stage(&id)));

    assert_eq!(maintenance::restore(&mut f.j, &id, f.now).unwrap().files, 3);
    assert!(!copy.exists());
}
#[test]
fn a_worktree_whose_settings_change_during_removal_stays() {
    // The owner keeps others out after Botmop copied the files.
    struct Tighten(PathBuf);
    impl Host for Tighten {
        fn snapshot(&self) -> Activity {
            if self.0.exists() {
                fs::set_permissions(&self.0, fs::Permissions::from_mode(0o700)).unwrap();
            }
            Activity::default()
        }
    }
    // The worktree, then a folder the copy has.
    for rel in ["", "data"] {
        let mut f = with_local_files();
        chmod(&f.tree.path, 0o755);
        let plan = f.review().unwrap();
        let host = Tighten(f.j.stage("R000001").join(rel));
        let e = maintenance::remove_checkout(&mut f.j, plan, &host, f.now).unwrap_err();
        assert!(format!("{e:#}").contains("settings"), "{rel}: {e:#}");
        assert!(f.j.stage("R000001").join(".env").is_file());
    }
    // A scheduled removal deletes what an agent tool copied from the main
    // checkout before its last look, so it checks those first.
    struct After(PathBuf, PathBuf);
    impl Host for After {
        fn snapshot(&self) -> Activity {
            if self.0.exists() && self.1.exists() {
                fs::set_permissions(&self.1, fs::Permissions::from_mode(0o700)).unwrap();
            }
            Activity::default()
        }
    }
    let mut f = with_copies(CLAUDE);
    let writes = f.j.stage("R000001").join(".claude/.cc-writes");
    chmod(&f.tree.path.join(".claude/.cc-writes"), 0o755);
    let host = After(
        copies::folder(&f.j.dir, "R000001").join("record.json"),
        writes.clone(),
    );
    for hour in CHECKS {
        check_at(&mut f, &host, hour);
    }
    assert_eq!(f.j.data.receipts[0].phase, Phase::Restored);
    let writes = f.tree.path.join(".claude/.cc-writes");
    assert_eq!(mode(&writes), 0o700);
    assert!(f.tree.path.join(SETTINGS).is_file());
}
#[test]
fn a_copy_that_names_no_worktree_is_given_to_none() {
    let mut f = with_local_files();
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    // A cleanup stopped before it deleted anything, and restore brought the
    // worktree back with its files. The copy stayed and named none. Then the
    // worktree went, and someone made another one there.
    f.j.data.receipts[0].phase = Phase::Restored;
    let path = f.tree.path.to_str().unwrap();
    git(
        &f.tree.repo,
        &["worktree", "add", "-b", "next", "--", path, "main"],
    );
    let e = maintenance::restore(&mut f.j, &id, f.now).unwrap_err();
    assert!(format!("{e:#}").contains("can't tell whether"), "{e:#}");
    assert!(!f.tree.path.join(".env").exists());
    assert!(copies::folder(&f.j.dir, &id).join("files/.env").is_file());
}
#[test]
fn another_worktrees_copy_under_the_same_number_stays() {
    // A journal that someone deleted and started again reuses the number.
    let mut f = with_local_files();
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    copies::remove(&f.j.dir, &id).unwrap();
    let other = f.tree.repo.parent().unwrap().join("workers/other");
    let add = ["worktree", "add", "-b", "other", other.to_str().unwrap()];
    git(&f.tree.repo, &add);
    fs::write(other.join(".env"), "last copy").unwrap();
    let other = git::lookup(&f.tree.repo, &other).unwrap();
    copies::save(&f.j.dir, &id, &other, &|_| false, f.now, &mut || Ok(())).unwrap();

    assert!(
        copies::of(&f.j.dir, &f.j.data.receipts[0])
            .unwrap()
            .is_none()
    );
    assert_eq!(
        maintenance::restore(&mut f.j, &id, f.now + DAY)
            .unwrap()
            .files,
        0
    );
    // The worktree comes back without someone else's files, and their copy
    // isn't given to it.
    assert!(f.tree.path.join(".git").is_file());
    assert!(!f.tree.path.join(".env").exists());
    let kept = copies::folder(&f.j.dir, &id).join("files/.env");
    assert_eq!(fs::read_to_string(&kept).unwrap(), "last copy");
    assert_eq!(copies::load(&f.j.dir, &id).unwrap().unwrap().at, f.now);

    // A cleanup of this worktree that hasn't finished doesn't keep it longer.
    f.j.data.receipts[0].phase = Phase::Held;
    let later = f.now + (copies::DAYS + 1) * DAY;
    copies::expire(&f.j.dir, &f.j.data.receipts, later).unwrap();
    assert!(!kept.exists());
}
#[test]
fn copies_go_after_the_limit_a_person_chose() {
    let mut f = with_local_files();
    let plan = f.review().unwrap();
    let id = maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    let copy = copies::folder(&f.j.dir, &id);
    let reference = format!("refs/botmop/recovery/{id}");
    let provider = MergedAt(String::new(), 0);
    let check = |f: &mut Fixture, day: u64| {
        let now = f.now + day * DAY;
        let log = maintenance::run(&mut f.j, &Idle, &provider, now).unwrap();
        let refs = git_output(&f.tree.repo, &["for-each-ref", &reference]);
        (copy.exists(), !refs.is_empty(), log.join("\n"))
    };
    assert_eq!(copies::limit(&f.j.dir).unwrap(), 30);
    assert_eq!(check(&mut f, 29), (true, true, String::new()));

    // The commit has to stay as long as the copy, or restore has no use.
    copies::set_limit(&f.j.dir, 40).unwrap();
    assert_eq!(check(&mut f, 39), (true, true, String::new()));
    let (copy, reference, log) = check(&mut f, 40);
    assert!(!copy && !reference, "{log}");
    assert_eq!(
        log,
        format!("{id}  Deleted the copy of its local files after 40 days")
    );

    // One that a person still has to decide about stays.
    let mut f = with_local_files();
    copies::save(&f.j.dir, "R000001", &f.tree, &|_| false, f.now, &mut || {
        Ok(())
    })
    .unwrap();
    f.j.data.receipts = interrupted().j.data.receipts.clone();
    f.j.data.receipts[0].tree = f.tree.clone();
    assert_eq!(f.j.data.receipts[0].phase, Phase::Held);
    let expire = |f: &Fixture| copies::expire(&f.j.dir, &f.j.data.receipts, f.now + 90 * DAY);
    assert!(expire(&f).unwrap().is_empty());
    f.j.data.receipts[0].phase = Phase::Removed;
    assert_eq!(expire(&f).unwrap().len(), 1);
}
#[test]
fn a_copy_that_no_receipt_has_can_be_found_and_discarded() {
    // A removal stopped after it copied the files, before it noted itself.
    let f = with_local_files();
    let j = f.command_journal();
    copies::save(
        &j.dir,
        "R000009",
        &f.tree,
        &|_| false,
        f.now,
        &mut || Ok(()),
    )
    .unwrap();
    drop(j);
    let show = |args: &[&str]| {
        let out = botmop(&f, args).output().unwrap();
        String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned()
    };
    let status = show(&["status"]);
    assert!(status.contains("R000009  Copy with no receipt"), "{status}");
    let asked = show(&["discard", "R000009"]);
    assert!(asked.contains("No receipt has it"), "{asked}");

    // And one that stopped before its record, while copying the files.
    let j = f.command_journal();
    let partial = copies::folder(&j.dir, "R000010").join("files");
    drop(j);
    fs::create_dir_all(&partial).unwrap();
    fs::write(partial.join(".env"), "TOKEN=hunter2").unwrap();
    let status = show(&["status"]);
    assert!(status.contains("R000010  Unfinished copy"), "{status}");
    let saved: serde_json::Value = serde_json::from_str(&show(&["status", "--json"])).unwrap();
    assert_eq!(saved["copies"]["unfinished"][0], "R000010");
    let asked = show(&["discard", "R000010"]);
    assert!(asked.contains("an unfinished copy"), "{asked}");
    assert!(partial.join(".env").is_file());

    // Only a receipt's number names a copy, and nothing else is listed or
    // deleted, even with a record that looks like one.
    let j = f.command_journal();
    let record = copies::folder(&j.dir, "R000009").join("record.json");
    let other = copies::folder(&j.dir, "notes");
    drop(j);
    let tmp = disposable::folder().unwrap();
    let outside = fs::canonicalize(tmp.path()).unwrap();
    for folder in [&other, &outside] {
        fs::create_dir_all(folder).unwrap();
        fs::copy(&record, folder.join("record.json")).unwrap();
    }
    assert!(!show(&["status"]).contains("notes"));
    let refused = show(&["discard", outside.to_str().unwrap()]);
    assert!(refused.contains("receipt not found"), "{refused}");
    assert!(outside.join("record.json").is_file() && other.join("record.json").is_file());
}
#[test]
fn commands_say_what_is_kept_without_naming_it() {
    let f = with_local_files();
    let show = |args: &[&str]| {
        let out = botmop(&f, args).output().unwrap();
        String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned()
    };
    assert!(show(&["config", "copies"]).contains("Kept for 30 days"));
    assert!(show(&["config", "copies", "--days", "0"]).contains("1..=3650"));
    let plan = f.review().unwrap();
    let mut j = f.command_journal();
    assert!(show(&["config", "copies", "--days", "14"]).contains("another Botmop command"));
    maintenance::remove_checkout(&mut j, plan, &Idle, f.now).unwrap();
    drop(j);
    assert!(show(&["config", "copies", "--days", "14"]).contains("Kept for 14 days"));
    let status = show(&["status"]);
    assert!(
        status.contains("Copies of local files  1 worktree  ·  19 B  ·  kept for 14 days"),
        "{status}"
    );
    let history = show(&["history"]);
    assert!(
        history.contains("3 local files  ·  19 B  ·  kept until"),
        "{history}"
    );
    let saved: serde_json::Value = serde_json::from_str(&show(&["status", "--json"])).unwrap();
    assert_eq!(saved["copies"]["days"], 14);
    assert_eq!(saved["copies"]["kept"][0]["files"], 3);
    for text in [status, history, saved.to_string()] {
        assert!(
            !text.contains("hunter2") && !text.contains("sqlite"),
            "{text}"
        );
    }
    let refused = show(&["discard", "R000001"]);
    assert!(refused.contains("copy of 3 local files"), "{refused}");

    // A cleanup that didn't finish keeps its copy, and says so.
    let set = |phase: Phase| {
        let mut j = f.command_journal();
        j.data.receipts[0].phase = phase;
        j.save().unwrap();
        let record = copies::folder(&j.dir, "R000001").join("record.json");
        drop(j);
        record
    };
    set(Phase::Held);
    let status = show(&["status"]);
    let kept = "3 local files  ·  19 B  ·  kept until this cleanup ends";
    assert!(status.contains(kept), "{status}");
    // So is a restore that didn't put every file back.
    set(Phase::Restored);
    let status = show(&["status"]);
    assert!(status.contains("not all back yet"), "{status}");

    // A copy that can't be read doesn't hide the rest.
    let record = set(Phase::Held);
    fs::write(&record, "{").unwrap();
    let status = show(&["status"]);
    assert!(status.contains("R000001  Held"), "{status}");
    assert!(status.contains("Cannot read the copy"), "{status}");
    let saved: serde_json::Value = serde_json::from_str(&show(&["status", "--json"])).unwrap();
    assert_eq!(saved["copies"]["unreadable"][0], "R000001");
    // Nor a restore that didn't put every file back.
    set(Phase::Restored);
    let status = show(&["status"]);
    assert!(status.contains("R000001  Restored"), "{status}");
    let hint = "botmop restore R000001 after Botmop can read it";
    assert!(status.contains(hint), "{status}");
    // And restore says which copy stopped it, without changing anything.
    let refused = show(&["restore", "R000001"]);
    assert!(refused.contains("Cannot read the copy"), "{refused}");
    let j = f.command_journal();
    assert_eq!(j.data.receipts[0].phase, Phase::Restored);
    drop(j);
}

#[test]
fn display_escaping_never_changes_the_base_used_by_git() {
    let mut f = Fixture::new();
    let name = "origin/ma\u{202e}in";
    let base = format!("refs/remotes/{name}");
    git(&f.tree.repo, &["update-ref", &base, "HEAD"]);
    git(
        &f.tree.repo,
        &["symbolic-ref", "refs/remotes/origin/HEAD", &base],
    );
    let h = f.tree.history().unwrap().unwrap();
    assert_eq!(h.base, name);
    assert!(!h.standing().unwrap().contains('\u{202e}'));
    let plan = f.review().unwrap();
    maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    assert!(!f.tree.path.exists());
}

#[test]
fn whole_worktree_review_rejects_unfinished_and_changed_work() {
    let mut f = Fixture::new();
    let now = f.now;
    f.now = botmop::now();
    assert!(f.review().is_none());
    f.now = now;
    f.j.data.pins.insert(f.tree.id());
    assert!(f.review().is_none());
    f.j.data.pins.clear();
    f.j.data.session(&f.tree, "session".into(), true, f.now);
    assert!(f.review().is_none());
    f.j.data.sessions.clear();
    git(
        &f.tree.repo,
        &["worktree", "lock", f.tree.path.to_str().unwrap()],
    );
    assert!(f.review().is_none());
    git(
        &f.tree.repo,
        &["worktree", "unlock", f.tree.path.to_str().unwrap()],
    );
    git(&f.tree.repo, &["remote", "add", "origin", "./unused"]);
    assert!(f.review().is_none());
    git(&f.tree.repo, &["remote", "remove", "origin"]);
    git(
        &f.tree.repo,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );
    git(
        &f.tree.repo,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/missing",
        ],
    );
    assert!(f.review().is_none());
    git(
        &f.tree.repo,
        &["symbolic-ref", "--delete", "refs/remotes/origin/HEAD"],
    );
    git(
        &f.tree.repo,
        &["update-ref", "-d", "refs/remotes/origin/main"],
    );
    f.site();
    let plan = f.review().unwrap();
    f.put("dist/late.txt", "mine");
    assert!(maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).is_err());
    assert!(f.tree.path.join("dist/late.txt").is_file());
    let plan = f.review().unwrap();
    git(
        &f.tree.repo,
        &["commit", "--allow-empty", "-m", "New base tip"],
    );
    assert!(maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).is_err());
    for name in [".env", "dist/.env.local"] {
        let settings = f.put(name, "local");
        let plan = f.review().unwrap();
        fs::write(&settings, "edited after review").unwrap();
        assert!(maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).is_err());
        fs::remove_file(settings).unwrap();
    }
    f.put("notes.md", "uncommitted");
    assert!(f.review().is_none());
    git(&f.tree.path, &["add", "notes.md"]);
    git(&f.tree.path, &["commit", "-m", "Pending change"]);
    f.tree = f.tree.refresh().unwrap();
    assert!(f.review().is_none());
    assert!(f.j.data.receipts.is_empty());
}

#[test]
fn repeat_scans_reuse_comparisons_but_deletion_never_trusts_them() {
    let mut f = Fixture::new();
    let dir = f.j.dir.clone();
    f.put("pending", "not merged");
    git(&f.tree.path, &["add", "."]);
    git(&f.tree.path, &["commit", "-m", "Pending"]);
    f.tree = f.tree.refresh().unwrap();
    let cache = git::Comparisons::load(&dir);
    assert!(cache.history(&f.tree).unwrap().unwrap().unmerged());
    cache.save(&dir);
    let path = dir.join("comparisons.json");
    let mut data: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let entry = data.as_object_mut().unwrap().values_mut().next().unwrap();
    *entry = serde_json::json!([1, 0, "merged"]);
    fs::write(&path, data.to_string()).unwrap();

    // A contrived stale hit affects only the preview.
    let next = git::Comparisons::load(&dir);
    let cached = next.history(&f.tree).unwrap().unwrap();
    assert!(cached.integrated());
    let plan = maintenance::Checkout::review(&f.inspect(), &cached, 3).unwrap();
    assert!(maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).is_err());
    assert!(f.tree.path.is_dir() && f.j.data.receipts.is_empty());
    fs::write(&path, "broken").unwrap();
    assert!(
        git::Comparisons::load(&dir)
            .history(&f.tree)
            .unwrap()
            .unwrap()
            .unmerged()
    );
    git(
        &f.tree.repo,
        &["commit", "--allow-empty", "-m", "Base moved"],
    );
    // A fetch or commit doesn't move the base partway through one scan.
    assert_eq!(next.history(&f.tree).unwrap().unwrap().tip, cached.tip);
    let fresh = git::Comparisons::load(&dir);
    let moved = fresh.history(&f.tree).unwrap().unwrap();
    assert_ne!(moved.tip, cached.tip);
    assert!(moved.unmerged());
    git(
        &f.tree.path,
        &["commit", "--allow-empty", "-m", "Branch moved"],
    );
    assert_eq!(
        git::Comparisons::load(&dir)
            .history(&f.tree)
            .unwrap()
            .unwrap()
            .ahead,
        2
    );
}

#[test]
fn squash_removal_needs_the_complete_change_on_the_fetched_base() {
    let mut f = Fixture::new();
    let main = &f.tree.repo;
    git(main, &["update-ref", "refs/remotes/origin/main", "HEAD"]);
    for name in ["one", "two"] {
        f.put(name, name);
        git(&f.tree.path, &["add", "."]);
        git(&f.tree.path, &["commit", "-m", name]);
    }
    f.tree = f.tree.refresh().unwrap();
    git(
        &f.tree.repo,
        &["update-ref", "refs/remotes/origin/main", "agent/fix~1"],
    );
    git(&f.tree.repo, &["merge", "--squash", "agent/fix"]);
    git(&f.tree.repo, &["commit", "-m", "Combined change (#25)"]);
    assert!(f.review().is_none(), "Only part of the work reached origin");
    git(
        &f.tree.repo,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );
    let plan = f.review().unwrap();
    f.put("three", "new work");
    git(&f.tree.path, &["add", "."]);
    git(&f.tree.path, &["commit", "-m", "Follow-up"]);
    assert!(maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).is_err());
    f.tree = f.tree.refresh().unwrap();
    assert!(f.review().is_none());
    git(&f.tree.repo, &["merge", "--squash", "agent/fix"]);
    git(&f.tree.repo, &["commit", "-m", "All changes"]);
    git(
        &f.tree.repo,
        &["update-ref", "refs/remotes/origin/main", "HEAD"],
    );
    let plan = f.review().unwrap();
    maintenance::remove_checkout(&mut f.j, plan, &Idle, f.now).unwrap();
    assert!(!f.tree.path.exists());
}

#[test]
fn a_short_session_during_removal_restarts_the_quiet_period() {
    let mut f = Fixture::new();
    struct BriefSession(PathBuf, Tree, u64);
    impl Host for BriefSession {
        fn snapshot(&self) -> Activity {
            for start in [true, false] {
                journal::record(
                    &self.0,
                    &Event {
                        tree: self.1.clone(),
                        session: "brief".into(),
                        start,
                        at: self.2,
                    },
                )
                .unwrap();
            }
            Activity::default()
        }
    }
    let plan = f.review().unwrap();
    let session = BriefSession(f.j.dir.clone(), f.tree.clone(), f.now);
    assert!(maintenance::remove_checkout(&mut f.j, plan, &session, f.now).is_err());
    assert!(f.tree.path.is_dir() && f.j.data.receipts.is_empty());
}

#[test]
fn a_write_during_the_last_activity_check_keeps_the_staged_worktree() {
    let mut f = Fixture::new();
    struct Writer(PathBuf);
    impl Host for Writer {
        fn snapshot(&self) -> Activity {
            if self.0.is_dir() {
                fs::write(self.0.join(".env"), "late edit").unwrap();
            }
            Activity::default()
        }
    }
    let plan = f.review().unwrap();
    let id = f.j.new_id();
    let writer = Writer(f.j.stage(&id));
    assert!(maintenance::remove_checkout(&mut f.j, plan, &writer, f.now).is_err());
    maintenance::restore(&mut f.j, &id, f.now).unwrap();
    assert_eq!(
        fs::read_to_string(f.tree.path.join(".env")).unwrap(),
        "late edit"
    );
}

#[test]
fn scripted_clean_requires_scope_method_and_explicit_consent() {
    let f = Fixture::new();
    f.site();
    let state = f.j.dir.join("cli");
    let cmd = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_botmop"))
            .env("XDG_STATE_HOME", &state)
            .args(args)
            .output()
            .unwrap()
    };
    let repo = f.tree.repo.to_str().unwrap();
    for args in [
        &["clean", "--delete", "--yes"][..],
        &["clean", "--yes", "--repo", repo],
        &["clean", "--yes", "--preview", "--repo", repo, "--delete"],
        &[
            "--kind", "vite", "clean", "--repo", repo, "--yes", "--delete",
        ],
    ] {
        assert!(!cmd(args).status.success(), "{args:?}");
    }
    let preview = cmd(&["clean", "--delete", "--repo", repo]);
    assert!(String::from_utf8_lossy(&preview.stdout).contains("Preview only"));
    let apply = cmd(&["clean", "--delete", "--yes", "--repo", repo, "--json"]);
    assert!(apply.status.success(), "{apply:?}");
    let result: serde_json::Value = serde_json::from_slice(&apply.stdout).unwrap();
    assert!(result["events"].is_array(), "{result}");
    assert!(f.tree.path.join("dist").exists() && !state.exists());
    fs::create_dir_all(f.tree.path.join("dist/nested/.git")).unwrap();
    let nested = cmd(&["clean", "--delete", "--yes", "--repo", repo, "--json"]);
    assert!(!nested.status.success(), "{nested:?}");
    let reasons: serde_json::Value = serde_json::from_slice(&nested.stdout).unwrap();
    assert!(
        reasons["warnings"]
            .to_string()
            .contains("incomplete worktree scan · Holds another Git repository")
    );
    assert!(!state.exists());
    fs::rename(&f.tree.path, f.tree.path.with_extension("gone")).unwrap();
    let partial = cmd(&["clean", "--delete", "--yes", "--repo", repo, "--json"]);
    assert!(!partial.status.success(), "{partial:?}");
    let result: serde_json::Value = serde_json::from_slice(&partial.stdout).unwrap();
    assert!(!result["warnings"].as_array().unwrap().is_empty());
    assert!(!state.exists());
}
/// The records that Claude Code and Codex keep about their chats, and what the
/// system would say about them. Something can happen at one of its looks.
struct AgentRecords<'a> {
    dir: PathBuf,
    looks: Cell<u32>,
    at: u32,
    act: &'a dyn Fn(&Self),
}
impl AgentRecords<'_> {
    fn new(f: &Fixture) -> Self {
        let dir = f.tree.repo.parent().unwrap().join("agents");
        for name in ["claude/sessions", "claude/projects", "codex"] {
            fs::create_dir_all(dir.join(name)).unwrap();
        }
        Self {
            dir,
            looks: Cell::new(0),
            at: 0,
            act: &|_| {},
        }
    }
    /// Claude Code wrote to a chat about this folder.
    fn wrote(&self, cwd: &Path, id: &str, at: u64) {
        let name = cwd.to_str().unwrap();
        let name = name.replace(|c: char| !c.is_ascii_alphanumeric(), "-");
        let dir = self.dir.join("claude/projects").join(name);
        fs::create_dir_all(&dir).unwrap();
        let file = fs::File::create(dir.join(format!("{id}.jsonl"))).unwrap();
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(at);
        file.set_modified(time).unwrap();
    }
    /// Claude Code runs in this folder and last did something then.
    fn runs(&self, cwd: &Path, id: &str, at: u64) {
        let pid = std::process::id();
        let record = serde_json::json!({
            "pid": pid, "sessionId": id, "cwd": cwd, "updatedAt": at * 1000,
        });
        let path = self.dir.join(format!("claude/sessions/{pid}.json"));
        fs::write(path, record.to_string()).unwrap();
    }
    fn stops(&self) {
        let path = format!("claude/sessions/{}.json", std::process::id());
        fs::remove_file(self.dir.join(path)).unwrap();
    }
    fn activity(&self) -> Activity {
        let mut a = Activity::default();
        let homes = ["claude", "codex"].map(|name| self.dir.join(name));
        a.chats = Chats::from(Some(&homes[0]), Some(&homes[1]), &Default::default());
        a
    }
}
impl Host for AgentRecords<'_> {
    fn snapshot(&self) -> Activity {
        self.looks.set(self.looks.get() + 1);
        if self.at == self.looks.get() {
            (self.act)(self)
        }
        self.activity()
    }
    fn chats(&self) -> Chats {
        self.snapshot().chats
    }
}
#[test]
fn a_recent_or_open_chat_holds_a_worktree_whose_files_are_old() {
    let f = Fixture::new();
    f.site();
    let agents = AgentRecords::new(&f);
    let reason = || {
        let options = Options {
            at: f.now,
            ..Default::default()
        };
        let row = inventory::inspect(&f.tree, &options, &f.j.data, &agents.activity()).unwrap();
        assert_eq!(row.outputs[0].target.is_some(), row.reasons.is_empty());
        row.reasons.join(" ")
    };
    assert_eq!(reason(), "");
    agents.wrote(&f.tree.path, "one", f.now - 3 * DAY);
    assert_eq!(reason(), "");
    agents.wrote(&f.tree.path, "one", f.now - 3 * DAY + 1);
    assert_eq!(reason(), "recent");
    // An open one holds it however long ago it last did something.
    agents.wrote(&f.tree.path, "one", f.now - 9 * DAY);
    agents.runs(&f.tree.path.join("dist"), "two", f.now - 9 * DAY);
    assert_eq!(reason(), "chat_open");
    agents.stops();
    assert_eq!(reason(), "");
    // A chat in the main checkout or another worktree says nothing here.
    agents.runs(&f.tree.repo, "two", f.now);
    agents.wrote(&f.tree.path.with_file_name("fix-2"), "three", f.now);
    assert_eq!(reason(), "");
}
#[test]
fn a_chat_that_starts_during_a_cleanup_keeps_the_folder() {
    // At the last look before the folder moves, and at the one after it.
    for (at, brief) in [(2, false), (3, false), (2, true), (3, true)] {
        let mut f = Fixture::new();
        f.site();
        let target = f.target();
        let tree = f.tree.path.clone();
        let mut agents = AgentRecords::new(&f);
        let starts = |agents: &AgentRecords| {
            if brief {
                agents.wrote(&tree, "one", f.now)
            } else {
                agents.runs(&tree, "one", f.now)
            }
        };
        (agents.at, agents.act) = (at, &starts);
        let method = Method::Permanent;
        let log = maintenance::clean(&mut f.j, &[target], method, 3, &agents, f.now).unwrap();
        let log = log.join("\n");
        let why = ["chat is open here", "A session just ran"][usize::from(brief)];
        assert!(log.contains(why), "{at}: {log}");
        if at == 3 {
            assert_eq!(f.j.data.receipts[0].phase, Phase::Held);
            maintenance::restore(&mut f.j, "R000001", f.now).unwrap();
        }
        assert!(tree.join("dist/index.html").is_file());
    }
}
#[test]
fn a_chat_that_starts_during_a_removal_by_hand_keeps_the_worktree() {
    // The last look comes after every file was compared once more.
    let looks = [(1, false), (2, false), (2, true)];
    let aside = [(3, false), (3, true), (4, false), (4, true)];
    for (at, brief) in looks.into_iter().chain(aside) {
        let mut f = with_local_files();
        let plan = f.review().unwrap();
        let tree = f.tree.path.clone();
        let mut agents = AgentRecords::new(&f);
        let starts = |agents: &AgentRecords| {
            if brief {
                agents.wrote(&tree, "one", f.now)
            } else {
                agents.runs(&tree, "one", f.now)
            }
        };
        (agents.at, agents.act) = (at, &starts);
        let e = maintenance::remove_checkout(&mut f.j, plan, &agents, f.now).unwrap_err();
        let expected = match (at, brief) {
            (1, _) => "Recent changes",
            (_, true) => "A session just ran",
            _ => "chat is open here",
        };
        let e = botmop::policy::reason(&e);
        assert!(e.contains(expected), "{at}: {e}");
        if at >= 3 {
            maintenance::restore(&mut f.j, "R000001", f.now).unwrap();
        }
        assert!(tree.join(".env").is_file(), "{at}");
    }
}
#[test]
fn a_chat_during_the_undo_hour_keeps_a_worktree() {
    for path in [CLAUDE, CODEX] {
        for chat in ["none", "open", "ended", "aside", "codex"] {
            let mut f = finished(path);
            let agents = AgentRecords::new(&f);
            let (tree, at) = (f.tree.path.clone(), f.now + 101 * HOUR);
            // What it had before counts toward its quiet days only.
            agents.wrote(&tree, "before", f.now - HOUR);
            for hour in &CHECKS[..3] {
                check_at(&mut f, &agents, *hour);
            }
            assert_eq!(f.j.data.receipts[0].phase, Phase::Staged);
            assert!(!tree.exists());
            match chat {
                "open" => agents.runs(&tree, "one", at + 60),
                "ended" => agents.wrote(&tree.join("dist"), "one", at + 60),
                // Someone opened it where Botmop keeps it for the hour.
                "aside" => agents.wrote(&f.j.stage("R000001"), "one", at + 60),
                "codex" => codex_chat(&agents.dir.join("codex"), &tree, at + 60),
                _ => {}
            }
            let log = check_at(&mut f, &agents, 102);
            if chat == "none" {
                assert!(log.contains("Removed checkout"), "{log}");
                continue;
            }
            assert!(log.contains("Held"), "{path} {chat}: {log}");
            assert_eq!(f.j.data.receipts[0].phase, Phase::Held);
            maintenance::restore(&mut f.j, "R000001", at + HOUR).unwrap();
            assert!(tree.join("dist/index.html").is_file());
        }
    }
}
#[test]
fn a_chat_that_starts_right_before_a_scheduled_removal_stops_it() {
    let mut last = 0;
    for chat in [false, true] {
        let mut f = finished(CLAUDE);
        let mut agents = AgentRecords::new(&f);
        for hour in &CHECKS[..3] {
            check_at(&mut f, &agents, *hour);
        }
        let (tree, at) = (f.tree.path.clone(), f.now + 102 * HOUR);
        let starts = |agents: &AgentRecords| agents.wrote(&tree, "one", at);
        let before = agents.looks.get();
        if chat {
            (agents.at, agents.act) = (before + last, &starts);
        }
        let log = check_at(&mut f, &agents, 102);
        last = agents.looks.get() - before;
        assert_eq!(log.contains("  Put back "), chat, "{log}");
        assert_eq!(log.contains("Removed checkout"), !chat, "{log}");
        assert_eq!(f.tree.path.join("package.json").exists(), chat);
    }
}
#[test]
fn a_scheduled_run_says_whose_chats_it_cannot_read() {
    let mut f = finished(CLAUDE);
    let agents = AgentRecords::new(&f);
    assert!(!check_at(&mut f, &agents, 0).contains("chats"));
    // Chats without the database that says where they work.
    fs::create_dir(agents.dir.join("codex/sessions")).unwrap();
    let log = check_at(&mut f, &agents, 1);
    let note = "Botmop can't read Codex chats. Check for open ones yourself.";
    assert_eq!(log.matches(note).count(), 1, "{log}");
    assert!(log.contains("Waiting · Quiet for 0 of 3 days"), "{log}");
}
#[test]
fn a_short_chat_while_a_rule_sets_a_worktree_aside_stops_it() {
    // The check at hour 101 looks once at its start, before the move and after
    // it.
    for look in 1..=3 {
        let mut f = finished(CLAUDE);
        let mut agents = AgentRecords::new(&f);
        check_at(&mut f, &agents, 0);
        check_at(&mut f, &agents, 100);
        let tree = f.tree.path.clone();
        let at = f.now + 101 * HOUR + 1;
        let chat = |agents: &AgentRecords| agents.wrote(&tree, "one", at);
        (agents.at, agents.act) = (agents.looks.get() + look, &chat);
        let log = check_at(&mut f, &agents, 101);
        assert!(!log.contains("Staged"), "{look}: {log}");
        assert!(agents.looks.get() >= agents.at, "{look}");
        assert_eq!(tree.exists(), look < 3, "{look}: {log}");
        let log = check_at(&mut f, &agents, 103);
        assert!(!log.contains("Removed"), "{look}: {log}");
        if look == 3 {
            maintenance::restore(&mut f.j, "R000001", at + DAY).unwrap();
        }
        assert!(tree.join("dist/index.html").is_file());
    }
}
/// Codex's database with one chat that works in this folder.
fn codex_chat(home: &Path, cwd: &Path, at: u64) {
    fs::create_dir_all(home.join("thread-writer-locks")).unwrap();
    let db = rusqlite::Connection::open(home.join("state_5.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TABLE threads (id TEXT, cwd TEXT, updated_at INTEGER);
         CREATE TABLE thread_attachments (thread_id TEXT, attachment_type TEXT,
           identity_key TEXT);",
    )
    .unwrap();
    db.execute(
        "INSERT INTO threads VALUES ('one', ?1, ?2)",
        (cwd.to_str().unwrap(), at as i64),
    )
    .unwrap();
}
#[test]
fn a_scan_says_whose_chats_it_cannot_read() {
    let home = Home::new();
    let tree = home.project("dev/app");
    let repo = home.1.join("dev/app");
    let scan = |json: bool| {
        let args = ["scan", "--repo", repo.to_str().unwrap(), "--json"];
        home.run(&args[..if json { 4 } else { 3 }])
    };
    assert!(!scan(false).1.contains("chats"));
    // A version of Codex that Botmop doesn't know.
    codex_chat(&home.1.join(".codex"), &tree, 1);
    let known = home.1.join(".codex/state_5.sqlite");
    fs::rename(&known, known.with_file_name("state_6.sqlite")).unwrap();
    let note = "Botmop can't read Codex chats. Check for open ones yourself.";
    let (ok, text) = scan(false);
    assert!(ok && text.contains(note), "{text}");
    let (ok, text) = scan(true);
    let report: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(ok && report["notes"][0] == note, "{text}");
    assert_eq!(report["warnings"], serde_json::json!([]));
    // A chat there holds the worktree once Botmop can read it.
    let reason = || {
        let report: serde_json::Value = serde_json::from_str(&scan(true).1).unwrap();
        report["rows"][0]["reasons"].to_string()
    };
    fs::rename(known.with_file_name("state_6.sqlite"), &known).unwrap();
    fs::create_dir_all(home.1.join(".claude/projects")).unwrap();
    fs::create_dir_all(home.1.join(".claude/sessions")).unwrap();
    let record = serde_json::json!({
        "pid": std::process::id(), "sessionId": "one", "cwd": tree, "updatedAt": 0,
    });
    let record = record.to_string();
    fs::write(home.1.join(".claude/sessions/1.json"), record).unwrap();
    assert!(reason().contains("chat_open"), "{}", reason());
}

/// GitHub for one project with the automatic setting. It merged this commit.
struct Hub {
    merged: String,
    at: u64,
    /// What it says instead.
    says: Mutex<Option<&'static str>>,
}
impl Hub {
    fn answer(&self, says: Option<&'static str>) {
        *self.says.lock().unwrap() = says;
    }
}
impl Provider for Hub {
    fn identify(&self, _: &Path) -> Result<Remote> {
        if *self.says.lock().unwrap() == Some(provider::UNREAD) {
            bail!(provider::UNREAD)
        }
        Ok(Remote {
            name: "test/app".into(),
            id: 1,
        })
    }
    fn check(&self, t: &Tree, _: &Remote, _: &str) -> Result<Merge> {
        if let Some(says) = *self.says.lock().unwrap() {
            bail!(says)
        }
        if t.head != self.merged {
            bail!("no exact merged PR")
        }
        Ok(Merge {
            number: 42,
            merged: self.at,
        })
    }
}
/// A worktree with a build and a commit that a pull request merged, four days
/// ago, with the automatic setting on since now.
fn automatic(path: &str) -> (Fixture, Hub) {
    let mut f = unfinished(path, None);
    let repo = f.tree.repo.clone();
    f.put("feature.js", "work");
    git(&f.tree.path, &["add", "."]);
    git(&f.tree.path, &["commit", "-m", "Feature"]);
    f.tree = f.tree.refresh().unwrap();
    // The pull request was merged after every commit a test makes here.
    f.now = botmop::now() + 4 * DAY + HOUR;
    let origin = "https://github.com/test/app.git";
    git(&repo, &["remote", "add", "origin", origin]);
    git(&repo, &["update-ref", "refs/remotes/origin/main", "main"]);
    f.j.data.rules.clear();
    let auto = Auto {
        since: f.now,
        days: 3,
        projects: vec![Project::find(&repo).unwrap()],
        left_out: vec![],
        by: None,
    };
    f.j.set_auto(Some(auto)).unwrap();
    let hub = Hub {
        merged: f.tree.head.clone(),
        at: f.now - 4 * DAY,
        says: Mutex::new(None),
    };
    (f, hub)
}
/// Records of a chat with each agent that used the worktree four days ago.
fn quiet_chats(f: &Fixture) -> AgentRecords<'static> {
    let agents = AgentRecords::new(f);
    agents.wrote(&f.tree.path, "before", f.now - 4 * DAY);
    codex_chat(&agents.dir.join("codex"), &f.tree.path, f.now - 4 * DAY);
    agents
}
/// The hourly check, some hours after the setting was turned on.
fn hourly(f: &mut Fixture, host: &dyn Host, hub: &Hub, hour: u64) -> maintenance::Run {
    maintenance::check(&mut f.j, host, hub, f.now + hour * HOUR).unwrap()
}
/// Why the only worktree that the setting covers waits.
fn waits(run: &maintenance::Run) -> (&str, &str) {
    match &run.waiting[..] {
        [w] => (&w.code, &w.text),
        _ => panic!("{run:?}"),
    }
}
#[test]
fn the_automatic_setting_removes_finished_agent_worktrees_without_hooks_or_rules() {
    for path in [CLAUDE, CODEX] {
        let (mut f, hub) = automatic(path);
        let agents = quiet_chats(&f);
        // Chats in the main checkout don't matter to one with a record.
        agents.runs(&f.tree.repo, "main", f.now);
        let run = hourly(&mut f, &agents, &hub, 0);
        assert!(run.log[0].contains("Staged"), "{path}: {run:?}");
        assert!(run.waiting.is_empty() && run.problems.is_empty(), "{run:?}");
        assert!(!f.tree.path.exists() && f.j.stage("R000001").exists());
        assert!(f.j.data.receipts[0].auto() && f.j.data.receipts[0].bytes > Some(0));

        let run = hourly(&mut f, &agents, &hub, 1);
        assert!(run.log[0].contains("Removed checkout"), "{path}: {run:?}");
        assert!(!f.j.stage("R000001").exists());
        let branch = git_output(&f.tree.repo, &["rev-parse", "refs/heads/agent/done"]);
        assert_eq!(branch.trim(), f.tree.head);
        // A person's own worktree is none of its business, merged or not.
        let mine = f.tree.repo.parent().unwrap().join("workers/fix");
        assert!(mine.join("package.json").is_file());

        // Someone who brings it back also keeps it.
        let hour = 2 * DAY / HOUR;
        maintenance::restore(&mut f.j, "R000001", f.now + 2 * DAY).unwrap();
        assert!(f.tree.path.join("feature.js").is_file());
        hourly(&mut f, &agents, &hub, hour);
        let run = hourly(&mut f, &agents, &hub, hour + 1);
        assert_eq!(waits(&run).0, "kept");
    }
}
#[test]
fn the_automatic_setting_takes_a_swift_build_folder_that_passes_along() {
    let Some(built) = Fixture::swift("swift") else {
        return;
    };
    let (mut f, mut hub) = automatic(CLAUDE);
    fs::remove_dir_all(f.tree.path.join("dist")).unwrap();
    for e in fs::read_dir(&built.tree.path).unwrap() {
        let name = e.unwrap().file_name();
        if name != ".git" {
            f.copy(&built.tree.path, Path::new(&name));
        }
    }
    f.checkouts_moved(&built.tree.path, &f.tree.path);
    git(&f.tree.path, &["add", "."]);
    git(&f.tree.path, &["commit", "--quiet", "-m", "Swift package"]);
    f.tree = f.tree.refresh().unwrap();
    hub.merged = f.tree.head.clone();
    let agents = quiet_chats(&f);

    let notes = f.tree.path.join(".build/checkouts/swift-dep/notes.txt");
    fs::write(&notes, "kept").unwrap();
    age(&notes);
    let run = hourly(&mut f, &agents, &hub, 0);
    assert_eq!(waits(&run).0, "changed_checkout");
    fs::remove_file(&notes).unwrap();

    let run = hourly(&mut f, &agents, &hub, 1);
    assert!(run.log[0].contains("Staged"), "{run:?}");
    let run = hourly(&mut f, &agents, &hub, 2);
    assert!(run.log[0].contains("Removed checkout"), "{run:?}");
    assert!(!f.tree.path.exists() && !f.j.stage("R000001").exists());
}
type Setup = fn(&mut Fixture, &mut Hub, &AgentRecords);
#[test]
fn the_automatic_setting_leaves_other_worktrees_and_says_why() {
    let cases: [(&str, &str, Setup); 14] = [
        (
            "chat_open",
            "A Claude Code or Codex chat is open here",
            |f, _, a| a.runs(&f.tree.path, "one", f.now),
        ),
        ("recent", "1 of 3 days quiet", |f, _, a| {
            a.wrote(&f.tree.path, "one", f.now - 2 * DAY + 2 * HOUR)
        }),
        ("recent", "0 of 3 days quiet", |f, _, _| {
            let file = fs::File::open(f.tree.path.join("feature.js")).unwrap();
            let time = SystemTime::UNIX_EPOCH + Duration::from_secs(f.now);
            file.set_modified(time).unwrap()
        }),
        (
            "local_changes",
            "Local changes or untracked files",
            |f, _, _| {
                age(&f.put("feature.js", "more"));
            },
        ),
        (
            "local_changes",
            "Local changes or untracked files",
            |f, _, _| {
                age(&f.put("idea.md", "new"));
            },
        ),
        ("sensitive_file", "", |f, _, _| {
            age(&f.put(".env", "KEY=1"));
        }),
        ("not_merged", "1 commit isn't merged", |_, hub, _| {
            hub.merged.clear()
        }),
        ("not_merged", "2 commits aren't merged", |f, _, _| {
            let more = ["commit", "--allow-empty", "-m", "After the merge"];
            git_at(&f.tree.path, f.now - 4 * DAY, &more)
        }),
        (
            "pull_request_open",
            "Its pull request is still open",
            |_, hub, _| hub.answer(Some("pull_request_open")),
        ),
        ("kept", "Pinned in Botmop", |f, _, _| {
            f.j.data.pins.insert(f.tree.id());
        }),
        ("paused", "", |f, _, _| f.j.data.paused = true),
        ("locked", "Locked in Git", |f, _, _| {
            git(
                &f.tree.repo,
                &["worktree", "lock", f.tree.path.to_str().unwrap()],
            );
            f.tree = f.tree.refresh().unwrap();
        }),
        ("main_chat", "", |f, _, a| {
            // Nothing shows who made this one or works in it.
            fs::remove_dir_all(a.dir.join("claude/projects")).unwrap();
            fs::create_dir(a.dir.join("claude/projects")).unwrap();
            fs::remove_file(a.dir.join("codex/state_5.sqlite")).unwrap();
            codex_chat(&a.dir.join("codex"), &f.tree.repo, f.now - 9 * DAY);
            a.runs(&f.tree.repo.join("src"), "main", f.now - 9 * DAY)
        }),
        ("next_check", "", |f, _, _| {
            f.j.data.last_run = Some(f.now - 3 * HOUR);
            f.j.data.auto.as_mut().unwrap().since = f.now - 9 * DAY
        }),
    ];
    for path in [CLAUDE, CODEX] {
        for (code, text, change) in &cases {
            let (mut f, mut hub) = automatic(path);
            let agents = quiet_chats(&f);
            change(&mut f, &mut hub, &agents);
            for hour in 0..2 {
                let run = hourly(&mut f, &agents, &hub, hour);
                if *code == "paused" {
                    assert_eq!(run.log, ["Cleanup is paused."]);
                    continue;
                }
                if *code == "next_check" && hour == 1 {
                    assert!(run.log[0].contains("Staged"), "{run:?}");
                    continue;
                }
                let (found, words) = waits(&run);
                assert_eq!(found, *code, "{path} {hour}: {run:?}");
                assert!(text.is_empty() || words == *text, "{path}: {words}");
                assert!(f.tree.path.join("dist/index.html").is_file());
            }
        }
    }
}
type Break = fn(&Path);
/// Ways in which an agent's records can fail to show who uses a worktree.
fn unknown_records() -> [(&'static str, Break); 3] {
    [
        ("missing", |dir| {
            fs::remove_dir_all(dir.join("claude")).unwrap();
            fs::remove_dir_all(dir.join("codex")).unwrap();
        }),
        ("damaged", |dir| {
            fs::write(dir.join("claude/sessions/1.json"), "{").unwrap();
            fs::write(dir.join("codex/state_5.sqlite"), "no database").unwrap();
        }),
        ("new", |dir| {
            let record = r#"{"process": 1, "folder": "/"}"#;
            fs::write(dir.join("claude/sessions/1.json"), record).unwrap();
            let db = dir.join("codex/state_5.sqlite");
            fs::rename(&db, db.with_file_name("state_6.sqlite")).unwrap();
        }),
    ]
}
#[test]
fn worktrees_wait_when_nothing_shows_who_uses_them() {
    for (path, code) in [(CLAUDE, "claude_chats"), (CODEX, "codex_chats")] {
        for (name, change) in unknown_records() {
            let (mut f, hub) = automatic(path);
            let agents = quiet_chats(&f);
            change(&agents.dir);
            for hour in 0..2 {
                let run = hourly(&mut f, &agents, &hub, hour);
                assert_eq!(waits(&run).0, code, "{path} {name}");
                assert!(run.problems[0].contains("can't read"), "{run:?}");
                assert!(f.tree.path.exists());
            }
        }
        // One agent's records say nothing about the other's worktrees.
        let (mut f, hub) = automatic(path);
        let agents = quiet_chats(&f);
        let other = if path == CLAUDE { "codex" } else { "claude" };
        fs::remove_dir_all(agents.dir.join(other)).unwrap();
        let run = hourly(&mut f, &agents, &hub, 0);
        assert!(run.log[0].contains("Staged"), "{path}: {run:?}");
    }
}
#[test]
fn a_worktree_goes_back_when_something_uses_it_in_the_undo_hour() {
    let cases: [(&str, &str, Setup); 6] = [
        ("open", "chat is open here", |f, _, a| {
            a.runs(&f.tree.path, "one", f.now + 60)
        }),
        ("ended", "A session just ran", |f, _, a| {
            a.wrote(&f.tree.path.join("dist"), "one", f.now + 60)
        }),
        ("codex", "A session just ran", |f, _, a| {
            fs::remove_file(a.dir.join("codex/state_5.sqlite")).unwrap();
            codex_chat(&a.dir.join("codex"), &f.tree.path, f.now + 60)
        }),
        ("hook", "", |f, _, _| {
            f.j.data.session(&f.tree, "one".into(), true, f.now + 60);
            f.j.data.session(&f.tree, "one".into(), false, f.now + 90)
        }),
        ("file", "Local changes", |f, _, _| {
            fs::write(f.j.stage("R000001").join("idea.md"), "new").unwrap()
        }),
        ("reopened", "still open", |_, hub, _| {
            hub.answer(Some("pull_request_open"))
        }),
    ];
    for path in [CLAUDE, CODEX] {
        for (name, why, change) in &cases {
            let (mut f, mut hub) = automatic(path);
            let agents = quiet_chats(&f);
            hourly(&mut f, &agents, &hub, 0);
            assert!(!f.tree.path.exists());
            change(&mut f, &mut hub, &agents);
            let run = hourly(&mut f, &agents, &hub, 1);
            let back = run.log[0].contains("Put back") && run.log[0].contains(why);
            assert!(back, "{path} {name}: {run:?}");
            assert!(f.tree.path.join("dist/index.html").is_file());
            assert_eq!(f.j.data.receipts[0].phase, Phase::Restored);
            // Nobody asked to keep it for good.
            assert!(f.j.data.pins.is_empty());
        }
    }
}
#[test]
fn a_worktree_stays_aside_for_a_day_when_its_last_check_cannot_be_made() {
    for case in ["github", "damaged", "missing", "new"] {
        let (mut f, hub) = automatic(CODEX);
        let agents = quiet_chats(&f);
        hourly(&mut f, &agents, &hub, 0);
        let records = unknown_records();
        match records.iter().find(|(name, _)| *name == case) {
            Some((_, change)) => change(&agents.dir),
            None => hub.answer(Some(provider::UNREAD)),
        }
        for hour in 1..24 {
            let run = hourly(&mut f, &agents, &hub, hour);
            assert!(run.log[0].contains("Waiting"), "{case} {hour}: {run:?}");
            assert!(f.j.stage("R000001").exists());
        }
        let run = hourly(&mut f, &agents, &hub, 24);
        assert!(run.log[0].contains("Put back"), "{case}: {run:?}");
        assert!(f.tree.path.join("dist/index.html").is_file());

        // It goes on when the answer comes in time.
        let (mut f, hub) = automatic(CODEX);
        let agents = quiet_chats(&f);
        let first = hourly(&mut f, &agents, &hub, 0);
        hub.answer(Some(provider::UNREAD));
        let second = hourly(&mut f, &agents, &hub, 1);
        hub.answer(None);
        let run = hourly(&mut f, &agents, &hub, 2);
        let gone = run.log.iter().any(|l| l.contains("Removed checkout"));
        assert!(gone, "{case}: {first:?}\n{second:?}\n{run:?}");
    }
}
#[test]
fn a_worktree_stays_aside_for_one_more_check_after_the_computer_slept() {
    let (mut f, hub) = automatic(CLAUDE);
    let agents = quiet_chats(&f);
    hourly(&mut f, &agents, &hub, 0);
    let run = hourly(&mut f, &agents, &hub, 9);
    assert!(run.log[0].contains("Waiting"), "{run:?}");
    assert!(f.j.stage("R000001").exists());
    let run = hourly(&mut f, &agents, &hub, 10);
    assert!(run.log[0].contains("Removed checkout"), "{run:?}");
}
#[test]
fn a_held_worktree_from_the_setting_goes_back_and_a_pin_stays() {
    // Someone pins it, everything is paused for a while, or the clock is wrong.
    for case in ["pin", "pause", "clock"] {
        let (mut f, hub) = automatic(CLAUDE);
        let agents = quiet_chats(&f);
        hourly(&mut f, &agents, &hub, 0);
        let id = f.tree.id();
        match case {
            "pin" => {
                f.j.data.pins.insert(id.clone());
                f.j.data.freeze(Some(&id));
            }
            "pause" => f.j.data.freeze(None),
            _ => {
                f.j.data.last_run = Some(f.now + 900 * DAY);
                let now = f.now + HOUR;
                let e = maintenance::check(&mut f.j, &agents, &hub, now).unwrap_err();
                assert!(e.to_string().contains("clock moved"), "{e}");
            }
        }
        let run = hourly(&mut f, &agents, &hub, 1);
        assert!(run.log[0].contains("Put back"), "{case}: {run:?}");
        assert!(f.tree.path.join("dist/index.html").is_file());
        assert_eq!(f.j.data.pins.contains(&id), case == "pin");
        assert_eq!(
            waits(&run).0,
            if case == "pin" { "kept" } else { "put_back" }
        );
        // Without a pin, a later check takes it again.
        let run = hourly(&mut f, &agents, &hub, 2);
        assert_eq!(f.tree.path.exists(), case == "pin", "{case}: {run:?}");
    }
}
#[test]
fn test_reports_go_with_a_copy_and_local_data_never_goes() {
    let ignore = |f: &mut Fixture, hub: &mut Hub| {
        f.put(".gitignore", "*\n!*.js\n!*.html\n!*.json\n!.gitignore\n");
        git(&f.tree.path, &["add", ".gitignore"]);
        git(&f.tree.path, &["commit", "-m", "Ignore more"]);
        f.tree = f.tree.refresh().unwrap();
        hub.merged.clone_from(&f.tree.head);
    };
    let reports = [
        "test-results/one.txt",
        "coverage/lcov.info",
        "logs/app.log",
        // The folder's name means data. What a build leaves there isn't.
        ".wrangler/deploy/config.json",
        ".local/preview/run.txt",
        // A cache is made again, but not what a run reported there.
        "target/deep/run.log",
        "target/coverage/lcov.info",
    ];
    let cache = ["target/deep/part.o", "target/other/part.o", "cache/part.o"];
    let (mut f, mut hub) = automatic(CLAUDE);
    ignore(&mut f, &mut hub);
    let agents = quiet_chats(&f);
    let tag = "Signature: 8a477f597d28d172789f06886806bc55";
    for tagged in ["target/CACHEDIR.TAG", "cache/CACHEDIR.TAG"] {
        age(&f.put(tagged, tag));
    }
    for name in reports.iter().chain(&cache) {
        age(&f.put(name, name));
    }
    hourly(&mut f, &agents, &hub, 0);
    let run = hourly(&mut f, &agents, &hub, 1);
    assert!(run.log[0].contains("Removed checkout"), "{run:?}");
    let later = f.now + 20 * DAY;
    maintenance::restore(&mut f.j, "R000001", later).unwrap();
    for name in reports {
        let text = fs::read_to_string(f.tree.path.join(name)).unwrap();
        assert_eq!(text, name);
    }
    let gone = |name: &str| !f.tree.path.join(name).exists();
    assert!(cache.into_iter().all(gone) && gone("target/other") && gone("cache"));
    for name in [
        ".env",
        ".env.local",
        ".env.log",
        ".dev.vars.log",
        "server.pem",
        "data/app.sqlite",
        "app.db",
        "coverage/app.sqlite",
        ".local/app.sqlite",
        ".local/.env",
        ".wrangler/state/v3/kv/blob",
        "secrets/notes.txt",
    ] {
        let (mut f, mut hub) = automatic(CLAUDE);
        ignore(&mut f, &mut hub);
        let agents = quiet_chats(&f);
        age(&f.put(name, "secret"));
        let run = hourly(&mut f, &agents, &hub, 0);
        assert_eq!(waits(&run).0, "sensitive_file", "{name}");
        assert!(f.tree.path.join(name).is_file());
    }
}
#[test]
fn a_damaged_session_event_starts_the_quiet_days_again() {
    let damage = |dir: &Path, at: u64| {
        let path = dir.join("sessions.jsonl");
        fs::write(&path, "{\"tree\":").unwrap();
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(at);
        let file = fs::File::options().append(true).open(&path).unwrap();
        file.set_modified(time).unwrap();
    };
    let (mut f, hub) = automatic(CLAUDE);
    let agents = quiet_chats(&f);
    f.j.receive().unwrap();
    damage(&f.j.dir, f.now - 2 * DAY);
    f.j.receive().unwrap();
    for hour in [0, 23] {
        let run = hourly(&mut f, &agents, &hub, hour);
        assert_eq!(waits(&run), ("recent", "2 of 3 days quiet"));
    }
    let run = hourly(&mut f, &agents, &hub, 24);
    assert!(run.log[0].contains("Staged"), "{run:?}");

    // One can come at any look, also in the undo hour. Only the last one there
    // goes by the agents' own records alone.
    for (hour, looks) in [(0, 3), (1, 4)] {
        for at in 1..=looks {
            let (mut f, hub) = automatic(CLAUDE);
            let agents = quiet_chats(&f);
            f.j.receive().unwrap();
            if hour == 1 {
                hourly(&mut f, &agents, &hub, 0);
            }
            let (dir, now) = (f.j.dir.clone(), f.now + hour * HOUR);
            let breaks = |_: &AgentRecords| damage(&dir, now);
            let mut agents = AgentRecords {
                act: &breaks,
                ..agents
            };
            (agents.looks, agents.at) = (Cell::new(0), at);
            let run = hourly(&mut f, &agents, &hub, hour);
            assert!(agents.looks.get() >= at, "{hour} {at}: {run:?}");
            let kept = f.tree.path.join("feature.js");
            assert!(kept.is_file(), "{hour} {at}: {run:?}");
        }
    }
}
#[test]
fn a_codex_chat_that_starts_in_the_main_folder_keeps_a_worktree_without_records() {
    let mut looks = 0;
    for at in 1..20 {
        let (mut f, hub) = automatic(CODEX);
        let agents = AgentRecords::new(&f);
        let codex = agents.dir.join("codex");
        // Nothing shows who made this one or works in it.
        codex_chat(&codex, &f.tree.repo, f.now - 9 * DAY);
        let run = hourly(&mut f, &agents, &hub, 0);
        assert!(run.log[0].contains("Staged"), "{run:?}");
        let now = f.now + HOUR;
        let starts = |_: &AgentRecords| {
            let db = rusqlite::Connection::open(codex.join("state_5.sqlite")).unwrap();
            db.execute("UPDATE threads SET updated_at = ?1", [now as i64])
                .unwrap();
        };
        let mut agents = AgentRecords {
            act: &starts,
            ..agents
        };
        (agents.looks, agents.at) = (Cell::new(0), at);
        let run = hourly(&mut f, &agents, &hub, 1);
        if agents.looks.get() < at {
            assert!(run.log[0].contains("Removed"), "{at}: {run:?}");
            break;
        }
        looks = at;
        assert!(run.log[0].contains("Put back"), "{at}: {run:?}");
        assert!(f.tree.path.join("feature.js").is_file(), "{at}");
    }
    assert!(looks > 3, "{looks}");
}
#[test]
fn work_that_left_the_main_branch_when_the_branch_changed_goes_back() {
    let (mut f, hub) = automatic(CLAUDE);
    hub.answer(Some(provider::UNREAD));
    let agents = quiet_chats(&f);
    on_main(&f, 0, &MERGE);
    for hour in 0..72 {
        hourly(&mut f, &agents, &hub, hour);
    }
    let run = hourly(&mut f, &agents, &hub, 72);
    assert!(run.log[0].contains("Staged"), "{run:?}");
    // The project's main branch is another one now, without this work.
    let repo = f.tree.repo.clone();
    let develop = "refs/remotes/origin/develop";
    git(&repo, &["update-ref", develop, "main~1"]);
    git(
        &repo,
        &["symbolic-ref", "refs/remotes/origin/HEAD", develop],
    );
    let run = hourly(&mut f, &agents, &hub, 73);
    assert!(run.log[0].contains("Put back"), "{run:?}");
    assert_eq!(f.j.data.auto.as_ref().unwrap().projects[0].base, "develop");
    assert!(f.tree.path.join("feature.js").is_file());
}
#[test]
fn a_put_back_that_stops_partway_is_finished_by_a_later_check() {
    let mut stopped = 0;
    for at in 1..20 {
        let (mut f, hub) = automatic(CLAUDE);
        fs::write(f.tree.repo.join(".git/info/exclude"), "*.log\n").unwrap();
        let agents = quiet_chats(&f);
        for name in ["one.log", "two.log"] {
            age(&f.put(name, "passed"));
        }
        hourly(&mut f, &agents, &hub, 0);
        let (tree, now) = (f.tree.path.clone(), f.now + HOUR);
        let staged = f.j.stage("R000001").join("two.log");
        let copy = copies::folder(&f.j.dir, "R000001").join("files/two.log");
        // A chat starts after the files went, and the disk damages the copy.
        let stops = |agents: &AgentRecords| {
            if !staged.exists() {
                agents.runs(&tree, "one", now);
                chmod(&copy, 0o600);
                fs::write(&copy, "damaged").unwrap();
            }
        };
        let mut agents = AgentRecords {
            act: &stops,
            ..agents
        };
        (agents.looks, agents.at) = (Cell::new(0), at);
        let run = hourly(&mut f, &agents, &hub, 1);
        if agents.looks.get() < at {
            break;
        }
        let r = &f.j.data.receipts[0];
        if r.phase == Phase::Removed {
            // Nothing had gone yet when the test looked.
            continue;
        }
        stopped += 1;
        let two = f.tree.path.join("two.log");
        assert!(run.log[0].contains("but not all"), "{at}: {run:?}");
        assert!(r.phase == Phase::Removing && !two.exists(), "{at}: {run:?}");
        assert!(f.tree.path.join("one.log").is_file() && f.j.data.pins.is_empty());

        agents.stops();
        let run = hourly(&mut f, &agents, &hub, 2);
        assert!(run.log[0].contains("but not all"), "{at}: {run:?}");
        // Nothing takes it again meanwhile.
        assert_eq!(waits(&run).0, "partly_back", "{at}");

        fs::write(&copy, "passed").unwrap();
        let run = hourly(&mut f, &agents, &hub, 3);
        assert!(run.log[0].contains("Put back"), "{at}: {run:?}");
        assert_eq!(fs::read_to_string(two).unwrap(), "passed");
        assert!(!copy.exists() && f.j.data.receipts.len() == 1);
        assert!(f.j.data.receipts[0].phase == Phase::Restored, "{at}");
    }
    assert!(stopped > 0);
}
#[test]
fn turning_the_setting_off_during_a_check_puts_everything_back() {
    // One worktree is past its undo hour and another one is ready.
    for at in 1..12 {
        let (mut f, hub) = automatic(CLAUDE);
        let agents = quiet_chats(&f);
        hourly(&mut f, &agents, &hub, 0);
        let next = f.tree.path.with_file_name("next");
        let add = [
            "worktree",
            "add",
            "-b",
            "next",
            next.to_str().unwrap(),
            "agent/done",
        ];
        git(&f.tree.repo, &add);
        agents.wrote(&next, "next", f.now - 4 * DAY);
        let dir = f.j.dir.clone();
        let asks = |_: &AgentRecords| journal::ask_off(&dir).unwrap();
        let mut agents = AgentRecords {
            act: &asks,
            ..agents
        };
        (agents.looks, agents.at) = (Cell::new(0), at);
        let run = hourly(&mut f, &agents, &hub, 1);
        if agents.looks.get() < at {
            assert!(at > 4, "{at}: {run:?}");
            continue;
        }
        assert!(f.j.data.auto.is_none() && !f.j.off_asked(), "{at}");
        assert!(next.join("feature.js").is_file(), "{at}: {run:?}");
        // The first one is back, or its removal had begun and finished.
        let removed = f.j.data.receipts[0].phase == Phase::Removed;
        assert_eq!(f.tree.path.exists(), !removed, "{at}: {run:?}");
        assert!(at > 1 || !removed);
        assert!(!f.j.data.receipts.iter().any(|r| r.pending()));
        assert!(f.j.data.pins.is_empty());
        // Later checks take nothing.
        let run = hourly(&mut f, &agents, &hub, 2);
        assert!(run.log.is_empty() && run.waiting.is_empty(), "{run:?}");
    }
}
#[test]
fn turning_the_setting_off_leaves_one_aside_whose_place_is_taken() {
    let (mut f, hub) = automatic(CLAUDE);
    let agents = quiet_chats(&f);
    hourly(&mut f, &agents, &hub, 0);
    let mine = f.put("notes.md", "mine");
    let log = maintenance::turn_off(&mut f.j, f.now + 1).unwrap();
    assert!(
        log[0].contains("R000001  Held · Something else is at ")
            && log[0].ends_with("then run botmop restore R000001"),
        "{log:?}"
    );
    assert_eq!(fs::read_to_string(&mine).unwrap(), "mine");
    // An earlier Botmop can bring it back too.
    assert!(f.j.data.version == 2 && f.j.data.receipts[0].phase == Phase::Held);
    fs::rename(&f.tree.path, f.tree.path.with_file_name("mine")).unwrap();
    maintenance::restore(&mut f.j, "R000001", f.now + DAY).unwrap();
    assert!(f.tree.path.join("dist/index.html").is_file());
}
#[test]
fn an_earlier_botmop_cannot_use_a_journal_with_the_setting() {
    let (mut f, _) = automatic(CLAUDE);
    let version = |f: &Fixture| {
        let text = fs::read_to_string(f.j.dir.join("journal.json")).unwrap();
        let saved: serde_json::Value = serde_json::from_str(&text).unwrap();
        (saved["version"].clone(), saved.get("auto").is_some())
    };
    assert_eq!(version(&f), (3.into(), true));
    let now = f.now;
    let log = maintenance::turn_off(&mut f.j, now).unwrap();
    assert_eq!(log, ["Automatic cleanup is off."]);
    assert_eq!(version(&f), (2.into(), false));
}
#[test]
fn the_setting_counts_local_merges_after_three_days_without_github() {
    let (mut f, hub) = automatic(CODEX);
    hub.answer(Some(provider::UNREAD));
    let agents = quiet_chats(&f);
    let run = hourly(&mut f, &agents, &hub, 0);
    assert_eq!(waits(&run).0, "github_failed");
    assert!(run.problems[0].contains("GitHub"), "{run:?}");
    on_main(&f, 0, &MERGE);
    for hour in 1..72 {
        let run = hourly(&mut f, &agents, &hub, hour);
        let text = format!("In main for {} of 3 days", hour / 24);
        assert_eq!(waits(&run), ("just_merged", &*text));
    }
    let run = hourly(&mut f, &agents, &hub, 72);
    assert!(run.log[0].contains("Staged"), "{run:?}");
    assert_eq!(f.j.data.version, 3);
    // Someone undoes the merge in the undo hour.
    on_main(&f, 72, &["reset", "--hard", "HEAD~1"]);
    let run = hourly(&mut f, &agents, &hub, 73);
    assert!(run.log[0].contains("Put back"), "{run:?}");
    assert!(f.tree.path.join("feature.js").is_file());
}
#[test]
fn the_automatic_setting_covers_the_chosen_projects_and_no_other() {
    let (mut f, hub) = automatic(CLAUDE);
    let repo = f.tree.repo.clone();
    let dir = repo.parent().unwrap().to_owned();
    // Two more projects with the same merged commit in an agent's worktree.
    let project = |name: &str, tree: &str| {
        let (repo, tree) = (dir.join(name), dir.join(tree));
        git(&dir, &["clone", "-q", "app", name]);
        let url = "https://github.com/test/app.git";
        git(&repo, &["remote", "set-url", "origin", url]);
        let add = ["worktree", "add", "-q", "-b"];
        let at = [tree.to_str().unwrap(), &f.tree.head];
        git(&repo, &[&add[..], &["agent/done"], &at[..]].concat());
        (repo, tree)
    };
    let (notes, chosen) = project("notes", ".codex/worktrees/3c4d/notes");
    let (_, other) = project("studio", "studio/.claude/worktrees/done");
    let own = dir.join("workers/notes");
    let add = ["worktree", "add", "-q", "--detach"];
    git(&notes, &[&add[..], &[own.to_str().unwrap()]].concat());

    let agents = AgentRecords::new(&f);
    agents.wrote(&f.tree.path, "before", f.now - 4 * DAY);
    codex_chat(&agents.dir.join("codex"), &chosen, f.now - 4 * DAY);
    let setting = f.j.data.auto.as_mut().unwrap();
    setting.projects.push(Project::find(&notes).unwrap());

    let run = hourly(&mut f, &agents, &hub, 0);
    assert!(run.waiting.is_empty() && run.problems.is_empty(), "{run:?}");
    assert!(!f.tree.path.exists() && !chosen.exists(), "{run:?}");
    let run = hourly(&mut f, &agents, &hub, 1);
    let removed = run.log.iter().filter(|l| l.contains("Removed checkout"));
    assert_eq!(removed.count(), 2, "{run:?}");
    assert_eq!(f.j.data.receipts.len(), 2);
    for repo in [&repo, &notes] {
        let branch = git_output(repo, &["rev-parse", "refs/heads/agent/done"]);
        assert_eq!(branch.trim(), f.tree.head);
    }
    // The project nobody chose, and the worktrees people made themselves.
    assert!(other.join("feature.js").is_file());
    assert!(own.join("package.json").is_file());
    assert!(dir.join("workers/fix/package.json").is_file());
}
#[test]
fn a_project_that_moved_does_not_stop_the_others() {
    let (mut f, hub) = automatic(CLAUDE);
    let agents = quiet_chats(&f);
    let mut gone = Project::find(&f.tree.repo).unwrap();
    gone.repo = f.tree.repo.with_file_name("gone");
    f.j.data.auto.as_mut().unwrap().projects.insert(0, gone);
    let run = hourly(&mut f, &agents, &hub, 0);
    assert!(run.log[0].contains("Staged"), "{run:?}");
    assert!(run.problems[0].contains("gone"), "{run:?}");
}
#[test]
fn the_job_keeps_a_log_and_goes_once_nothing_needs_it() {
    let f = Fixture::new();
    let home = f.tree.repo.parent().unwrap().join("home");
    let mut j = f.command_journal();
    let dir = j.dir.clone();
    let program = PathBuf::from(env!("CARGO_BIN_EXE_botmop"));
    let answers = |_: &str, _: &[&str]| Ok(String::new());
    let system = Scheduler::new(job::Kind::Cron, home.join("jobs"), Box::new(answers));
    let auto = Auto {
        since: botmop::now(),
        days: 3,
        projects: vec![],
        left_out: vec![],
        by: None,
    };
    job::turn_on(&mut j, auto, &Default::default(), program, &system).unwrap();
    drop(j);
    let run = |started: bool| {
        let mut run = botmop(&f, &["run"]);
        run.env("HOME", &home).env_remove(job::STARTED);
        if started {
            run.env(job::STARTED, "1");
        }
        let out = run.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    // Someone who runs it by hand sees the result, so that isn't logged.
    run(false);
    assert!(!job::log(&dir).exists());
    run(true);
    let text = fs::read_to_string(job::log(&dir)).unwrap();
    assert!(text.ends_with("  Nothing to remove\n"), "{text}");
    assert!(job::Job::load(&dir).is_some());

    journal::ask_off(&dir).unwrap();
    assert!(run(true).contains("Automatic cleanup is off."));
    let text = fs::read_to_string(job::log(&dir)).unwrap();
    assert!(text.ends_with("  Automatic cleanup is off.\n"), "{text}");
    assert!(job::Job::load(&dir).is_none());
}
#[test]
#[cfg(target_os = "macos")]
#[ignore = "changes the jobs of this computer, so only GitHub's own machines run it"]
fn the_real_system_gets_a_newer_job_by_itself() {
    let hosted = std::env::var("RUNNER_ENVIRONMENT").is_ok_and(|v| v == "github-hosted");
    assert!(hosted, "only for a computer that is thrown away");
    let f = Fixture::new();
    let home = f.tree.repo.parent().unwrap().join("home");
    let mut j = f.command_journal();
    let dir = j.dir.clone();
    let call = |program: &str, args: &[&str]| {
        let out = Command::new(program).args(args).output()?;
        anyhow::ensure!(out.status.success(), "{program} {args:?}: {out:?}");
        Ok(String::from_utf8_lossy(&out.stdout).into())
    };
    let jobs = home.join("Library/LaunchAgents");
    let system = Scheduler::new(job::Kind::Launchd, jobs.clone(), Box::new(call));
    j.set_auto(Some(Auto {
        since: botmop::now(),
        days: 3,
        projects: vec![],
        left_out: vec![],
        by: None,
    }))
    .unwrap();
    drop(j);
    let program = PathBuf::from(env!("CARGO_BIN_EXE_botmop"));
    let mut job = job::Job::new(job::Kind::Launchd, program, 7);
    for (key, value) in [
        ("HOME", &home),
        ("XDG_STATE_HOME", &dir.parent().unwrap().into()),
    ] {
        job.env.insert(key.into(), value.to_str().unwrap().into());
    }
    // The run needs to see that this computer is GitHub's, too.
    for key in ["GITHUB_ACTIONS", "RUNNER_ENVIRONMENT"] {
        job.env.insert(key.into(), std::env::var(key).unwrap());
    }
    // Wait for a run that the system started, and return the log of all runs.
    let log = |runs: usize| {
        for _ in 0..240 {
            let text = fs::read_to_string(job::log(&dir)).unwrap_or_default();
            if text.lines().count() >= runs && !journal::busy(&dir) {
                return text;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        panic!("no run {runs}: {:?}", fs::read_to_string(job::log(&dir)));
    };
    system.start(&dir, job).unwrap();
    log(1);
    let file = jobs.join("dev.botmop.hourly.plist");
    let new = fs::read_to_string(&file).unwrap();

    // The job as an earlier version made it.
    let nice = "  <key>Nice</key><integer>10</integer>\n";
    let slow = "  <key>ProcessType</key><string>Background</string>\n";
    let old = new.replace(nice, "").replace(
        "  <key>LowPriorityIO</key>",
        &format!("{slow}  <key>LowPriorityIO</key>"),
    );
    assert!(old.contains(slow) && !old.contains(nice));
    fs::write(&file, &old).unwrap();
    assert_eq!(system.trouble(&dir), None);
    let domain = format!("gui/{}", botmop::disk::uid());
    let service = format!("{domain}/{}", job::LABEL);
    let launchctl = |args: &[&str]| Command::new("launchctl").args(args).output().unwrap();
    launchctl(&["bootout", &service]);
    while launchctl(&["print", &service]).status.success() {
        std::thread::sleep(Duration::from_millis(100));
    }
    // The system starts a run right away, and that one replaces the job.
    let started = launchctl(&["bootstrap", &domain, file.to_str().unwrap()]);
    assert!(started.status.success(), "{started:?}");
    let text = log(2);
    assert!(
        text.lines()
            .all(|line| line.ends_with("  Nothing to remove")),
        "{text}"
    );
    assert_eq!(fs::read_to_string(&file).unwrap(), new);
    assert_eq!(system.trouble(&dir), None);
    let shown = launchctl(&["print", &service]);
    let shown = String::from_utf8_lossy(&shown.stdout).into_owned();
    assert!(!shown.contains("spawn type = background"), "{shown}");
    system.remove(&dir).unwrap();
}
#[test]
fn an_agent_can_look_and_turn_it_off_but_not_turn_it_on() {
    let home = Home::new();
    home.project("dev/app");
    let repo = home.1.join("dev/app");
    let tree = repo.join(".claude/worktrees/nav");
    let place = tree.to_str().unwrap();
    git(&repo, &["worktree", "add", "-b", "claude/nav", place]);
    let state = home.0.tree.repo.parent().unwrap().join("xdg/botmop");
    for args in [&["on", "--yes"][..], &["on", "--yes", "--json"]] {
        let (ok, text) = home.run(args);
        assert!(!ok && text.contains("Only you can turn this on"), "{text}");
    }
    for args in [
        &["config", "scripts", "allow"][..],
        &["off", "--everything"],
    ] {
        let (ok, text) = home.run(args);
        assert!(!ok && text.contains("Only you can"), "{text}");
    }
    let (ok, text) = home.run(&["config", "scripts"]);
    assert!(ok && text.contains("Only you can turn on automatic cleanup."));
    let (ok, text) = home.run(&["status"]);
    assert!(ok && text.contains("Automatic cleanup is off. Turn it on with botmop on."));
    let (ok, text) = home.run(&["off"]);
    assert!(ok && text.contains("Automatic cleanup is off."), "{text}");
    assert!(!state.join("journal.json").exists() && tree.exists());
}
#[test]
fn status_fails_when_automatic_cleanup_does() {
    let home = Home::new();
    let mut j = home.0.command_journal();
    let auto = Auto {
        since: botmop::now(),
        days: 3,
        projects: vec![],
        left_out: vec![],
        by: Some("Codex".into()),
    };
    j.set_auto(Some(auto)).unwrap();
    drop(j);
    // It has no job, so it can't run.
    let (ok, text) = home.run(&["status"]);
    assert!(
        !ok && text.contains("The background job is missing."),
        "{text}"
    );
    assert!(text.contains("by Codex") && text.contains("Try botmop on"));
    assert!(!text.contains("Monitoring settings"), "{text}");
    let (ok, text) = home.run(&["status", "--json"]);
    let (value, error) = text.split_once('\n').unwrap();
    assert!(!ok && error.contains("Automatic cleanup needs you."));
    let value: serde_json::Value = serde_json::from_str(value).unwrap();
    assert!(value["automatic"]["on"] == true && value["automatic"]["problem"].is_string());
    assert!(home.run(&["history"]).0);
}
#[test]
fn older_setup_commands_name_the_new_one() {
    let home = Home::new();
    let tree = home.project("dev/app");
    let root = tree.parent().unwrap().to_str().unwrap();
    let hint = "botmop on cleans up finished Codex and Claude Code worktrees";
    let repo = home.1.join("dev/app");
    let repo = repo.to_str().unwrap();
    let (_, text) = home.run(&["--repo", repo, "init", "--preview"]);
    assert!(
        text.contains(hint) && text.contains("Preview only."),
        "{text}"
    );
    let merged = ["--repo", repo, "auto", "merged", "--root", root];
    let agents = [&merged[..], &["--agents", "--any-branch"]].concat();
    assert!(home.run(&agents).1.contains(hint));
    let plain = [&merged[..], &["--prefix", "fix"]].concat();
    assert!(!home.run(&plain).1.contains(hint));
    // The job file on stdout stays one that a system can read.
    let job = match cfg!(target_os = "macos") {
        true => &["launchd"][..],
        false => &["systemd", "service"],
    };
    let out = botmop(&home.0, job).output().unwrap();
    assert!(!String::from_utf8_lossy(&out.stdout).contains(hint));
    assert!(String::from_utf8_lossy(&out.stderr).contains(hint));
}

/// Bring something back as another Botmop command does, also during a check.
fn undo(dir: &Path, id: &str, now: u64) -> Result<maintenance::Back> {
    let mut j = Journal::open_to_undo(dir.into())?;
    maintenance::restore(&mut j, id, now)
}
/// One worktree that is past its undo hour, with a build, a few reports and a
/// file that Finder left, and another one that the next check sets aside.
fn two_in_turn() -> (Fixture, Hub, AgentRecords<'static>, PathBuf) {
    let (mut f, hub, agents) = one_with_reports();
    let run = hourly(&mut f, &agents, &hub, 0);
    assert!(run.log[0].contains("Staged"), "{run:?}");
    let next = one_more(&f, &agents);
    (f, hub, agents, next)
}
fn one_with_reports() -> (Fixture, Hub, AgentRecords<'static>) {
    let (f, hub) = automatic(CLAUDE);
    fs::write(f.tree.repo.join(".git/info/exclude"), "*.log\n").unwrap();
    ignore_finder(&f, true);
    age(&f.put(FINDER_FILE, FINDER));
    let agents = quiet_chats(&f);
    for n in 0..20 {
        age(&f.put(&format!("run-{n}.log"), &format!("passed {n}")));
    }
    (f, hub, agents)
}
fn one_more(f: &Fixture, agents: &AgentRecords) -> PathBuf {
    let next = f.tree.path.with_file_name("next");
    let place = next.to_str().unwrap();
    git(
        &f.tree.repo,
        &["worktree", "add", "-b", "next", place, "agent/done"],
    );
    agents.wrote(&next, "next", f.now - 4 * DAY);
    next
}
/// Let a command in that waits, now that the check is over.
fn let_in<T>(j: &mut Journal, waits: std::thread::ScopedJoinHandle<T>) -> T {
    while !waits.is_finished() {
        j.make_way().unwrap();
        std::thread::sleep(Duration::from_millis(1));
    }
    waits.join().unwrap()
}
/// Whether a worktree is there with everything that Git and its copy have. One
/// with logs also has a file that Finder left.
fn is_back(tree: &Path, logs: usize) -> bool {
    let log = |n| fs::read_to_string(tree.join(format!("run-{n}.log")));
    let finder = || fs::read_to_string(tree.join(FINDER_FILE));
    tree.join("feature.js").is_file()
        && (logs == 0 || finder().is_ok_and(|text| text == FINDER))
        && (0..logs).all(|n| log(n).is_ok_and(|text| text == format!("passed {n}")))
}
/// What `undo` said has to be what is there.
fn says_what_is_left(back: &maintenance::Back, tree: &Path) {
    let whole = tree.join("dist/index.html").is_file();
    let said = back.lost == [PathBuf::from("dist")] || back.branch.is_some();
    assert_eq!(whole, !said, "{back:?}");
}
#[test]
fn a_check_that_starts_during_an_undo_waits_for_it() {
    let f = Fixture::new();
    let dir = f.command_journal().dir.clone();
    let undoing = Journal::open_to_undo(dir.clone()).unwrap();
    std::thread::scope(|scope| {
        let check = scope.spawn(|| Journal::open(dir.clone()).map(drop));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!check.is_finished());
        drop(undoing);
        check.join().unwrap().unwrap();
    });
    // It doesn't wait for a command of an earlier version, which can take long.
    let earlier = fs::File::open(dir.join("lock")).unwrap();
    earlier.lock().unwrap();
    let e = Journal::open(dir).err().unwrap();
    assert!(botmop::report::busy(&e), "{e:#}");
}
#[test]
fn a_worktree_can_come_back_at_any_moment_of_a_check() {
    // Someone asks at each look that the check takes, and doesn't get in at all
    // of them, because Botmop is writing.
    for (id, logs) in [("R000001", 20), ("R000002", 0)] {
        let (mut came, mut late) = (0, 0);
        for at in 1.. {
            let (mut f, hub, agents, next) = two_in_turn();
            let (dir, now) = (f.j.dir.clone(), f.now + HOUR);
            let looks = std::thread::scope(|scope| {
                let back = Mutex::new(None);
                let asks = |_: &AgentRecords| {
                    let undo = scope.spawn(|| undo(&dir, id, now));
                    for _ in 0..40 {
                        if undo.is_finished() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    *back.lock().unwrap() = Some(undo);
                };
                let agents = AgentRecords {
                    looks: Cell::new(0),
                    at,
                    act: &asks,
                    ..agents
                };
                let first = f.tree.path.clone();
                let run = hourly(&mut f, &agents, &hub, 1);
                let looks = agents.looks.get();
                let undo = back.lock().unwrap().take();
                let result = undo.map(|undo| let_in(&mut f.j, undo));
                let (mine, other) = match id {
                    "R000001" => (&first, "Staged"),
                    _ => (&next, "Removed checkout"),
                };
                let Some(Ok(result)) = result else {
                    // Nothing was set aside yet, or the check was over.
                    assert!(looks < at || id == "R000002", "{at}: {result:?}");
                    return looks;
                };
                let log = run.log.join("\n");
                assert!(!log.contains("Held"), "{at}: {log}");
                assert!(log.contains(other), "{at}: {log}");
                assert!(is_back(mine, logs), "{at}: {result:?} {log}");
                if id == "R000001" {
                    says_what_is_left(&result, mine);
                }
                let state = journal::load(&dir).unwrap();
                let r = state.receipts.iter().find(|r| r.id == id).unwrap();
                assert_eq!(r.phase, Phase::Restored, "{at}: {log}");
                assert!(!copies::unfinished(&dir, r));
                assert_eq!(state.pins.len(), 1, "{at}: {log}");
                match result.branch {
                    Some(_) => late += 1,
                    None => came += 1,
                }
                // It stays from now on.
                let run = hourly(&mut f, &agents, &hub, 3);
                assert!(is_back(mine, logs), "{at}: {run:?}");
                looks
            });
            if looks < at {
                break;
            }
        }
        // Only one look comes after the second one moved. The last one before
        // Git removes the first one is too late for it.
        let enough = match id {
            "R000001" => came > 3 && late > 0,
            _ => came > 0,
        };
        assert!(enough, "{id}: {came} came back, {late} were made again");
    }
}
#[test]
fn a_worktree_that_is_being_deleted_comes_back_with_its_files() {
    // The files that Botmop has a copy of go one by one, and an undo gets in
    // between two of them.
    let mut between = 0;
    for _ in 0..10 {
        let (mut f, hub) = automatic(CLAUDE);
        fs::write(f.tree.repo.join(".git/info/exclude"), "*.log\n").unwrap();
        ignore_finder(&f, true);
        age(&f.put(FINDER_FILE, FINDER));
        let agents = quiet_chats(&f);
        for n in 0..1500 {
            age(&f.put(&format!("run-{n}.log"), &format!("passed {n}")));
        }
        hourly(&mut f, &agents, &hub, 0);
        let (dir, now) = (f.j.dir.clone(), f.now + HOUR);
        let staged = f.j.stage("R000001");
        let place = f.tree.path.clone();
        let back = std::thread::scope(|scope| {
            let undo = scope.spawn(|| {
                // The last one goes first.
                while staged.join("run-999.log").exists() {
                    std::thread::yield_now();
                }
                undo(&dir, "R000001", now)
            });
            let run = hourly(&mut f, &agents, &hub, 1);
            assert!(!run.log.join("\n").contains("Held"), "{run:?}");
            let_in(&mut f.j, undo).unwrap()
        });
        assert!(is_back(&place, 1500), "{back:?}");
        says_what_is_left(&back, &place);
        if back.branch.is_none() {
            assert!(back.files > 0, "{back:?}");
            between += 1;
            break;
        }
    }
    assert!(between > 0, "the undo never came in time");
}
#[test]
fn undoing_twice_and_turning_off_at_once_ends_well() {
    for at in 1..8 {
        let (mut f, hub, agents, next) = two_in_turn();
        let (dir, now) = (f.j.dir.clone(), f.now + HOUR);
        std::thread::scope(|scope| {
            let undone = Mutex::new(vec![]);
            let asks = |_: &AgentRecords| {
                journal::ask_off(&dir).unwrap();
                for _ in 0..2 {
                    let undo = scope.spawn(|| undo(&dir, "R000001", now));
                    undone.lock().unwrap().push(undo);
                }
            };
            let agents = AgentRecords {
                looks: Cell::new(0),
                at,
                act: &asks,
                ..agents
            };
            let run = hourly(&mut f, &agents, &hub, 1);
            if agents.looks.get() < at {
                assert!(at > 4, "{at}: {run:?}");
                journal::ask_off(&dir).unwrap();
                hourly(&mut f, &agents, &hub, 1);
                return;
            }
            let log = run.log.join("\n");
            assert!(log.contains("Automatic cleanup is off"), "{at}: {log}");
            let all = undone.lock().unwrap().drain(..).collect::<Vec<_>>();
            let all = all.into_iter().map(|u| let_in(&mut f.j, u).unwrap());
            let all: Vec<_> = all.collect();
            // Turning it off can put it back before both of them.
            let again = all.iter().filter(|back| back.before).count();
            assert!((1..=2).contains(&again), "{at}: {all:?} {log}");
        });
        let state = journal::load(&dir).unwrap();
        let gone = state.receipts[0].phase == Phase::Removed;
        assert!(gone || is_back(&f.tree.path, 20), "{at}");
        assert!(next.join("feature.js").is_file(), "{at}");
        assert!(state.auto.is_none() && !state.receipts.iter().any(|r| r.pending()));
    }
}
#[test]
fn a_run_that_dies_lets_an_undo_through() {
    // The run ends at each of its looks, while someone waits to undo.
    for at in 1.. {
        let (f, hub, agents, _) = two_in_turn();
        let Fixture {
            _tmp, tree, j, now, ..
        } = f;
        let (dir, now) = (j.dir.clone(), now + HOUR);
        drop(j);
        let died = std::thread::scope(|scope| {
            let back = Mutex::new(None);
            let dies = |_: &AgentRecords| {
                *back.lock().unwrap() = Some(scope.spawn(|| undo(&dir, "R000001", now)));
                panic!("the run dies here");
            };
            let agents = AgentRecords {
                looks: Cell::new(0),
                at,
                act: &dies,
                ..agents
            };
            let run = || {
                let mut j = Journal::open(dir.clone()).unwrap();
                maintenance::check(&mut j, &agents, &hub, now)
            };
            let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).is_err();
            if let Some(undo) = back.lock().unwrap().take() {
                let back = undo.join().unwrap().unwrap();
                assert!(is_back(&tree.path, 20), "{at}: {back:?}");
                says_what_is_left(&back, &tree.path);
            }
            died
        });
        if !died {
            break;
        }
        // The next run leaves it there and ends without an error.
        let mut j = Journal::open(dir.clone()).unwrap();
        maintenance::check(&mut j, &agents_again(&dir), &hub, now + 60).unwrap();
        assert!(is_back(&tree.path, 20), "{at}");
        assert_eq!(j.data.receipts[0].phase, Phase::Restored);
    }
}
/// The records of a fixture whose test took them apart.
fn agents_again(state: &Path) -> AgentRecords<'static> {
    AgentRecords {
        dir: state.with_file_name("agents"),
        looks: Cell::new(0),
        at: 0,
        act: &|_| {},
    }
}
/// Something that happens at every look at running programs.
struct Each<'a>(AgentRecords<'static>, &'a dyn Fn());
impl Host for Each<'_> {
    fn snapshot(&self) -> Activity {
        (self.1)();
        self.0.snapshot()
    }
    fn chats(&self) -> Chats {
        self.0.chats()
    }
}
/// The same, with a Trash of its own.
struct Looks<'a>(Bin, &'a dyn Fn());
impl Host for Looks<'_> {
    fn snapshot(&self) -> Activity {
        (self.1)();
        self.0.snapshot()
    }
    fn trash(&self, path: &Path) -> Result<PathBuf> {
        self.0.trash(path)
    }
}
/// What keeps a run from going on after it let someone in.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Trouble {
    /// The system refuses to lock the file again.
    Lock,
    /// Nobody can read what the journal says now.
    Records,
}
/// The one open file of this process at that path, as its number.
fn open_file(path: &Path) -> i32 {
    let m = path.metadata().unwrap();
    let same = |fd: &i32| {
        let mut at = std::mem::MaybeUninit::<libc::stat>::zeroed();
        // SAFETY: the pointer is valid for the call, and an all-zero `stat` is a
        // valid value that stays when nothing has this number.
        let at = unsafe {
            libc::fstat(*fd, at.as_mut_ptr());
            at.assume_init()
        };
        (at.st_dev as u64, at.st_ino as u64) == (m.dev(), m.ino())
    };
    let all: Vec<_> = (0..4096).filter(same).collect();
    assert_eq!(all.len(), 1, "{path:?}: {all:?}");
    all[0]
}
/// Put a file in the place of an open one that the system can't lock.
fn never_locks_again(fd: i32) {
    #[cfg(target_os = "linux")]
    let other = {
        use std::os::unix::fs::OpenOptionsExt;
        let mut open = fs::File::options();
        open.read(true).custom_flags(libc::O_PATH);
        open.open("/").unwrap()
    };
    #[cfg(not(target_os = "linux"))]
    let other = std::os::unix::net::UnixDatagram::unbound().unwrap();
    // SAFETY: both numbers are of open files, and the one that owns `fd` still
    // closes it once.
    let done = unsafe { libc::dup2(other.as_raw_fd(), fd) };
    assert_eq!(done, fd);
}
/// Everything in a folder, with what each file says.
fn everything(root: &Path) -> BTreeMap<PathBuf, (u32, Vec<u8>)> {
    let all = walkdir::WalkDir::new(root).into_iter().map(|e| {
        let e = e.unwrap();
        let m = e.metadata().unwrap();
        let text = match () {
            _ if m.is_file() => fs::read(e.path()).unwrap(),
            _ if m.is_symlink() => {
                let to = fs::read_link(e.path()).unwrap();
                to.into_os_string().into_encoded_bytes()
            }
            _ => vec![],
        };
        (e.path().to_owned(), (m.mode(), text))
    });
    all.collect()
}
/// Someone who brings the first worktree back, once a run lets them in. After
/// that, the run can't go on.
struct CutsOff<'a> {
    dir: &'a Path,
    now: u64,
    trouble: Trouble,
}
/// How everything was when the run got its turn again.
struct Then {
    all: BTreeMap<PathBuf, (u32, Vec<u8>)>,
    /// Nothing before the first change.
    journal: Option<Vec<u8>>,
    /// Whether the worktree had been set aside by then, so that it came back.
    came: bool,
}
impl CutsOff<'_> {
    /// Returns once the run can see that someone waits, or was there already.
    fn start<'s, 'e>(
        &'e self,
        scope: &'s std::thread::Scope<'s, 'e>,
    ) -> std::thread::ScopedJoinHandle<'s, Then> {
        let lock = open_file(&self.dir.join("lock"));
        let waits = scope.spawn(move || {
            let mut j = Journal::open_to_undo(self.dir.into()).unwrap();
            let came = maintenance::restore(&mut j, "R000001", self.now).is_ok();
            let path = self.dir.join("journal.json");
            let journal = fs::read(&path).ok();
            match self.trouble {
                Trouble::Lock => never_locks_again(lock),
                Trouble::Records => fs::write(&path, "{").unwrap(),
            }
            Then {
                all: everything(self.dir.parent().unwrap()),
                journal,
                came,
            }
        });
        let undo = fs::File::open(self.dir.join("undo")).unwrap();
        // It can be over before a slow computer looks.
        while !waits.is_finished() && undo.try_lock_shared().is_ok() {
            undo.unlock().unwrap();
            std::thread::yield_now();
        }
        waits
    }
    /// Nothing is different, and nothing can be from now on.
    fn check(&self, j: &mut Journal, then: &Then, case: &str) {
        let before = &then.all;
        let same = || {
            let after = everything(self.dir.parent().unwrap());
            let new = after
                .iter()
                .filter(|(path, is)| before.get(*path) != Some(is));
            let new: Vec<_> = new.map(|(path, _)| path).collect();
            let gone = before.keys().filter(|path| !after.contains_key(*path));
            let gone: Vec<_> = gone.collect();
            assert!(
                new.is_empty() && gone.is_empty(),
                "{case}: {new:?} {gone:?}"
            );
        };
        same();
        let failed = [
            j.save(),
            j.settle(),
            j.receive(),
            j.make_way(),
            j.apart(|_| ()),
            j.set_auto(None),
            j.keep_text("kept", ""),
        ];
        for (i, result) in failed.into_iter().enumerate() {
            let e = result.expect_err(&format!("{case}: {i}"));
            assert_eq!(e.to_string(), journal::LOST, "{case}: {i}");
        }
        // Someone else can still undo while this one is there.
        let undo = fs::File::open(self.dir.join("undo")).unwrap();
        let from = Instant::now();
        while undo.try_lock().is_err() {
            assert!(from.elapsed() < Duration::from_secs(20), "{case}");
            std::thread::yield_now();
        }
        undo.unlock().unwrap();
        if !j.data.receipts.is_empty() {
            let e = maintenance::restore(j, "R000001", self.now).unwrap_err();
            assert_eq!(e.to_string(), journal::LOST, "{case}");
        }
        same();
        if let Some(journal) = &then.journal {
            fs::write(self.dir.join("journal.json"), journal).unwrap();
        }
    }
}
/// Cut a check off from each look that it takes. It lets someone in at the next
/// moment that it can, which is also between two files that it copies or deletes.
/// `first` is the check right after someone turned the setting on, with both
/// worktrees still in their place. The two kinds of trouble take turns. Returns
/// how far the one that came back was.
fn cut_off_at_each_look(first: bool) -> BTreeMap<String, u32> {
    let mut phases = BTreeMap::new();
    for at in 1.. {
        let trouble = match at % 2 {
            0 => Trouble::Records,
            _ => Trouble::Lock,
        };
        let case = format!("{trouble:?} at {at}");
        let (f, hub, agents, next) = match first {
            false => two_in_turn(),
            true => {
                let (f, hub, agents) = one_with_reports();
                let next = one_more(&f, &agents);
                (f, hub, agents, next)
            }
        };
        let Fixture {
            _tmp,
            tree,
            mut j,
            now,
            ..
        } = f;
        let now = if first { now } else { now + HOUR };
        let goes = Mutex::new(vec![]);
        if first {
            let each = |step| {
                if let maintenance::Step::Goes(one) = step {
                    goes.lock().unwrap().push(one);
                }
            };
            let (mut auto, stop) = (j.data.auto.clone().unwrap(), AtomicBool::new(false));
            maintenance::preview(&j.data, &mut auto, &agents, &hub, now, &stop, &each);
            assert_eq!(goes.lock().unwrap().len(), 2, "{case}");
        }
        let looked = maintenance::Looked::new(goes.into_inner().unwrap(), BTreeMap::new());
        let dir = j.dir.clone();
        let cuts = CutsOff {
            dir: &dir,
            now,
            trouble,
        };
        let then = std::thread::scope(|scope| {
            let waits = Cell::new(None);
            let asks = |_: &AgentRecords| waits.set(Some(cuts.start(scope)));
            let agents = AgentRecords {
                looks: Cell::new(0),
                at,
                act: &asks,
                dir: agents.dir.clone(),
            };
            let run = match first {
                false => maintenance::check(&mut j, &agents, &hub, now),
                true => maintenance::first(&mut j, &agents, &hub, now, &looked),
            };
            let Some(waits) = waits.take() else {
                run.unwrap();
                return None;
            };
            match run {
                // It says why, and not only what the system said.
                Err(e) => assert_eq!(e.to_string(), journal::LOST, "{case}"),
                // It was over before it could let anyone in.
                Ok(_) => assert!(j.make_way().is_err(), "{case}"),
            }
            let then = waits.join().unwrap();
            cuts.check(&mut j, &then, &case);
            Some(then)
        });
        let Some(then) = then else { break };
        let phase = j.data.receipts.first().map(|r| &r.phase);
        *phases.entry(format!("{phase:?}")).or_insert(0) += 1;
        drop(j);
        // What the undo wrote is still there, so the next run leaves that one
        // alone, puts back what this one had begun, and goes on.
        let mut j = Journal::open(dir.clone()).unwrap();
        assert_eq!(j.data.pins.len(), usize::from(then.came), "{case}");
        let run = maintenance::check(&mut j, &agents_again(&dir), &hub, now + 60).unwrap();
        if then.came {
            // A first check can begin with either of them.
            let r = &j.data.receipts[0];
            let logs = if r.tree.path == next { 0 } else { 20 };
            assert!(is_back(&r.tree.path, logs), "{case}: {run:?}");
            assert_eq!(r.phase, Phase::Restored, "{case}");
        }
        let held = j.data.receipts.iter().any(|r| r.phase == Phase::Held);
        assert!(!held, "{case}: {run:?} {:?}", j.data.receipts);
        drop(j);
        let ids = ["R000001", "R000002", "R000003", "R000004"];
        let all = ids.map(|id| undo(&dir, id, now + 90));
        for (tree, logs) in [(&tree.path, 20), (&next, 0)] {
            assert!(is_back(tree, logs), "{case}: {tree:?} {run:?} {all:?}");
        }
    }
    phases
}
#[test]
fn a_run_that_cannot_get_its_lock_back_changes_nothing_more() {
    // That was before, during and after the deletion.
    let phases = cut_off_at_each_look(false);
    assert!(phases.len() > 2, "{phases:?}");
}
#[test]
fn a_first_check_that_cannot_get_its_lock_back_changes_nothing_more() {
    // That was before and after the first one moved.
    let phases = cut_off_at_each_look(true);
    assert!(phases.len() > 1, "{phases:?}");
}
#[test]
fn cleaning_stops_at_the_folder_where_the_lock_does_not_come_back() {
    let mut deleted = vec![];
    for at in 1.. {
        let mut f = Fixture::new();
        f.site();
        f.caches();
        let outputs = f.inspect().outputs;
        let all: Vec<_> = outputs.into_iter().filter_map(|o| o.target).collect();
        assert!(all.len() > 1);
        let dir = f.j.dir.clone();
        let cuts = CutsOff {
            dir: &dir,
            now: f.now,
            trouble: Trouble::Lock,
        };
        let cut = std::thread::scope(|scope| {
            let waits = Cell::new(None);
            let asks = |_: &AgentRecords| waits.set(Some(cuts.start(scope)));
            let agents = AgentRecords {
                at,
                act: &asks,
                ..AgentRecords::new(&f)
            };
            let method = Method::Permanent;
            let log = maintenance::clean(&mut f.j, &all, method, 3, &agents, f.now).unwrap();
            let Some(waits) = waits.take() else {
                return false;
            };
            // It tells what is gone, why it stopped and how many are left.
            let gone = log.iter().filter(|l| l.contains("  Removed ")).count();
            deleted.push(gone);
            if gone == all.len() {
                assert!(f.j.make_way().is_err());
            } else {
                assert!(
                    log.iter().any(|l| l.contains(journal::LOST)),
                    "{at}: {log:?}"
                );
                let tail = ["Stopped · ", "Check botmop history", "Held "];
                let last = log.last().unwrap();
                assert!(tail.iter().any(|t| last.starts_with(t)), "{at}: {log:?}");
            }
            cuts.check(&mut f.j, &waits.join().unwrap(), &format!("{at}"));
            true
        });
        if !cut {
            break;
        }
    }
    assert!(deleted.contains(&0) && deleted.contains(&1), "{deleted:?}");
}
#[test]
fn turning_it_on_stops_when_the_lock_does_not_come_back() {
    // An older rule had set one aside. Its owner brings that back while the
    // setting takes over from the rule.
    for trouble in [Trouble::Lock, Trouble::Records] {
        let mut f = Fixture::new();
        f.retire();
        let (dir, now) = (f.j.dir.clone(), f.now + DAY);
        let cuts = CutsOff {
            dir: &dir,
            now,
            trouble,
        };
        std::thread::scope(|scope| {
            let waits = cuts.start(scope);
            let rules = ["A1".to_string()].into();
            let e = maintenance::hand_over(&mut f.j, &rules, now).unwrap_err();
            assert_eq!(e.to_string(), journal::LOST);
            let then = waits.join().unwrap();
            assert!(then.came);
            cuts.check(&mut f.j, &then, &format!("{trouble:?}"));
        });
        assert!(f.tree.path.join("package.json").is_file());
        drop(f.j);
        let state = journal::load(&dir).unwrap();
        assert!(state.auto.is_none() && state.rules.len() == 1);
        assert_eq!(state.receipts[0].phase, Phase::Restored);
        assert!(state.pins.contains(&f.tree.id()));
    }
}
#[test]
fn an_undo_that_dies_is_finished_by_the_run_or_by_the_next_undo() {
    // By then it had noted the wish, or moved the worktree too, once with files
    // that had begun to go.
    for case in ["noted", "moved", "deleting"] {
        for by_run in [true, false] {
            let (f, hub, agents, _) = two_in_turn();
            let Fixture {
                _tmp, tree, j, now, ..
            } = f;
            let (dir, now) = (j.dir.clone(), now + HOUR);
            let staged = j.stage("R000001");
            drop(j);
            let died = Cell::new(false);
            let dies = || {
                let begun = staged.exists() && !staged.join("run-9.log").exists();
                if died.get() || (case == "deleting" && !begun) {
                    return;
                }
                died.set(true);
                let mut j = Journal::open_to_undo(dir.clone()).unwrap();
                j.data.pins.insert(tree.id());
                j.save().unwrap();
                if case != "noted" {
                    let (from, to) = (staged.to_str().unwrap(), tree.path.to_str().unwrap());
                    git(&tree.repo, &["worktree", "move", from, to]);
                }
                assert!(by_run, "the run dies too");
            };
            let run = || {
                let mut j = Journal::open(dir.clone()).unwrap();
                maintenance::check(&mut j, &Each(agents, &dies), &hub, now).unwrap()
            };
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
            assert!(died.get(), "{case}");
            if by_run {
                let log = run.unwrap().log.join("\n");
                assert!(!log.contains("Held"), "{case}: {log}");
            } else {
                assert!(run.is_err());
                let back = undo(&dir, "R000001", now).unwrap();
                says_what_is_left(&back, &tree.path);
            }
            assert!(is_back(&tree.path, 20), "{case} {by_run}");
            let mut j = Journal::open(dir.clone()).unwrap();
            let r = &j.data.receipts[0];
            assert_eq!(r.phase, Phase::Restored, "{case} {by_run}");
            assert!(!copies::unfinished(&dir, r), "{case} {by_run}");
            // The person's wish stays.
            assert!(j.data.pins.contains(&tree.id()), "{case} {by_run}");
            let later = now + 2 * HOUR;
            maintenance::check(&mut j, &agents_again(&dir), &hub, later).unwrap();
            assert!(is_back(&tree.path, 20), "{case} {by_run}");
        }
    }
}
#[test]
fn a_check_that_dies_as_it_puts_a_worktree_back_is_finished_by_the_next() {
    // Some of its files had gone by then, and only their copy has them.
    let (f, hub, agents, _) = two_in_turn();
    let Fixture {
        _tmp, tree, j, now, ..
    } = f;
    let (dir, now) = (j.dir.clone(), now + HOUR);
    let staged = j.stage("R000001");
    drop(j);
    let dies = || {
        if staged.exists() && !staged.join("run-9.log").exists() {
            let (from, to) = (staged.to_str().unwrap(), tree.path.to_str().unwrap());
            git(&tree.repo, &["worktree", "move", from, to]);
            panic!("the run dies");
        }
    };
    let run = || {
        let mut j = Journal::open(dir.clone()).unwrap();
        maintenance::check(&mut j, &Each(agents, &dies), &hub, now).unwrap()
    };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).unwrap_err();
    assert!(!is_back(&tree.path, 20));
    let mut j = Journal::open(dir.clone()).unwrap();
    let r = &j.data.receipts[0];
    assert_eq!(r.phase, Phase::Removing);
    let run = maintenance::check(&mut j, &agents_again(&dir), &hub, now + 60).unwrap();
    assert!(is_back(&tree.path, 20), "{run:?}");
    let r = &j.data.receipts[0];
    assert!(r.phase == Phase::Restored && !copies::unfinished(&dir, r));
    // Nobody asked to keep it.
    assert!(j.data.pins.is_empty());
}
/// Someone's file is in the way of a copied one when such a worktree is back. The
/// setting leaves the cleanup open. That keeps the worktree, and the copy past
/// its time limit, until the file is gone or a person decides.
#[test]
fn the_setting_keeps_a_copy_until_someone_decides_about_a_file_in_the_way() {
    for case in ["goes", "restores", "closes", "deletes"] {
        let (mut f, hub, agents) = one_with_reports();
        let mut j = f.command_journal();
        j.data = f.j.data.clone();
        f.j = j;
        hourly(&mut f, &agents, &hub, 0);
        let (dir, place) = (f.j.dir.clone(), f.tree.path.clone());
        let (staged, now) = (f.j.stage("R000001"), f.now + HOUR);
        let (local, mine) = ("run-9.log", place.join("run-9.log"));
        // A chat goes on there after the copied files went, and another folder
        // is in its place.
        let chat = AgentRecords {
            dir: agents.dir.clone(),
            ..agents_again(&dir)
        };
        let begins = || {
            if staged.exists() && !staged.join(local).exists() && !place.exists() {
                fs::create_dir(&place).unwrap();
                chat.runs(&place, "new", now);
            }
        };
        let run = hourly(&mut f, &Each(agents, &begins), &hub, 1);
        let log = run.log.join("\n");
        assert!(log.contains("R000001  Stopped partway · "), "{case}: {log}");
        // It's back before Botmop can note that.
        chat.stops();
        fs::remove_dir(&place).unwrap();
        let [from, to] = [&staged, &place].map(|p| p.to_str().unwrap());
        git(&f.tree.repo, &["worktree", "move", from, to]);
        assert!(!mine.exists());
        fs::write(&mine, "someone's").unwrap();
        age(&mine);

        // Two checks in a row could take it, and a year goes by.
        let year = 365 * 24;
        for hour in [2, 3, 30, 31, 40 * 24, 40 * 24 + 1, year - 1, year] {
            let run = hourly(&mut f, &chat, &hub, hour);
            let log = run.log.join("\n");
            assert!(log.contains("R000001  Stopped partway · "), "{hour}: {log}");
            assert!(
                log.contains("1 local files there are different"),
                "{hour}: {log}"
            );
            let why = ("partly_back", "Back without all of its files");
            assert_eq!(waits(&run), why, "{hour}");
        }
        let phase = |f: &Fixture| f.j.data.receipts[0].phase.clone();
        assert!(f.j.data.receipts.len() == 1 && phase(&f) == Phase::Removing);
        assert!(f.j.data.pins.is_empty() && !staged.exists());
        for n in (0..20).filter(|n| *n != 9) {
            let text = fs::read_to_string(place.join(format!("run-{n}.log")));
            assert_eq!(text.unwrap(), format!("passed {n}"));
        }
        assert_eq!(fs::read_to_string(&mine).unwrap(), "someone's");
        let copy = copies::folder(&dir, "R000001");
        let kept = || fs::read_to_string(copy.join("files").join(local)).unwrap();
        let saved = || copies::load(&dir, "R000001").unwrap().unwrap();
        assert!(kept() == "passed 9" && saved().undecided());
        let status = |f: &Fixture| {
            let out = botmop(f, &["status"]).output().unwrap();
            String::from_utf8(out.stdout).unwrap()
        };
        let said = status(&f);
        for text in [
            "1 worktree is back, but not all of its local files are.",
            "  app / agent/done   botmop restore R000001",
            "The worktree is back in its folder, but not all of its local files are",
            "Put back the rest with botmop restore R000001",
            "If you don't need the rest, close this with botmop discard R000001",
        ] {
            assert!(said.contains(text), "{text}: {said}");
        }
        let copies = said
            .lines()
            .find(|line| line.starts_with("Copies of local"));
        assert!(
            copies.unwrap().ends_with("  kept until you decide"),
            "{said}"
        );
        let aside = |said: &str| said.to_lowercase().contains("set aside");
        assert!(!aside(&said) && !said.contains("Staged"), "{said}");

        let later = f.now + (year + 1) * HOUR;
        match case {
            "goes" => {
                // The next check finishes once that file is out of the way.
                fs::remove_file(&mine).unwrap();
                let run = hourly(&mut f, &chat, &hub, year + 1);
                assert!(run.log[0].contains("R000001  Put back "), "{run:?}");
                assert!(phase(&f) == Phase::Restored && is_back(&place, 20));
                assert!(f.j.data.pins.is_empty() && !copy.exists());
                assert_eq!(waits(&run).0, "put_back");
                // Then the setting decides about it again.
                hourly(&mut f, &chat, &hub, year + 2);
                assert_eq!(f.j.data.receipts[1].phase, Phase::Staged);
                continue;
            }
            "restores" => {
                let e = maintenance::restore(&mut f.j, "R000001", later).unwrap_err();
                assert!(format!("{e:#}").contains("are different"), "{e:#}");
            }
            "closes" => {
                maintenance::discard(&mut f.j, "R000001", &Idle, later).unwrap();
            }
            _ => {
                // Nobody has decided about the copy yet.
                git(&f.tree.repo, &["worktree", "remove", "--force", to]);
                f.j.data = journal::load(&dir).unwrap();
                assert_eq!(phase(&f), Phase::Removed);
                hourly(&mut f, &chat, &hub, 2 * year);
                assert!(kept() == "passed 9" && saved().undecided());
                let said = status(&f);
                let text = "not all of them went back  ·  kept until you decide";
                assert!(said.contains(text), "{said}");
                let later = f.now + 2 * year * HOUR;
                maintenance::restore(&mut f.j, "R000001", later).unwrap();
                assert!(is_back(&place, 20) && !copy.exists());
                continue;
            }
        }
        // From then on the copy has its usual time.
        assert!(phase(&f) == Phase::Restored && !saved().undecided());
        assert_eq!(fs::read_to_string(&mine).unwrap(), "someone's");
        hourly(&mut f, &chat, &hub, year + 29 * 24);
        assert_eq!(kept(), "passed 9");
        hourly(&mut f, &chat, &hub, year + 32 * 24);
        assert!(!copy.exists(), "{case}");
    }
}
const CACHE: &str = "node_modules/.vitest-cache";
/// A worktree with a build that is in the Trash and a cache of so many files.
fn trash_and_cache(files: usize) -> (Fixture, Bin, Target) {
    let mut f = Fixture::new();
    f.site();
    f.caches();
    // It has two of its own.
    for n in 2..files {
        f.put(&format!("{CACHE}/{n:040x}"), "cache");
    }
    let bin = Bin(f.tree.repo.clone());
    let find = |f: &Fixture, path: &str| {
        let mut outputs = f.inspect().outputs.into_iter();
        let found = outputs.find(|o| o.path == Path::new(path)).unwrap();
        found.target.unwrap()
    };
    let dist = find(&f, "dist");
    maintenance::clean(&mut f.j, &[dist], Method::Trash, 3, &bin, f.now).unwrap();
    assert_eq!(f.j.data.receipts[0].phase, Phase::Trashed);
    let cache = find(&f, CACHE);
    (f, bin, cache)
}
/// How many of its files are in this folder.
fn cached(folder: &Path) -> usize {
    fs::read_dir(folder).map_or(0, Iterator::count)
}
#[test]
fn a_folder_that_comes_back_keeps_the_others_of_its_worktree() {
    // Someone brings the build back at each look that the cleanup of the cache
    // takes. The last one comes after the cache moved.
    for method in [Method::Trash, Method::Permanent] {
        for at in 1..=3 {
            let (mut f, bin, cache) = trash_and_cache(20);
            let (dir, now, looks) = (f.j.dir.clone(), f.now, Cell::new(0));
            let host = Looks(bin, &|| {
                looks.set(looks.get() + 1);
                if looks.get() == at {
                    undo(&dir, "R000001", now).unwrap();
                }
            });
            let log = maintenance::clean(&mut f.j, &[cache], method, 3, &host, now).unwrap();
            let case = format!("{method:?} {at}: {log:?}");
            assert_eq!(looks.get(), at, "{case}");
            assert!(f.tree.path.join("dist/index.html").is_file(), "{case}");
            assert!(f.j.data.pins.contains(&f.tree.id()), "{case}");
            let place = f.tree.path.join(CACHE);
            if at < 3 {
                assert_eq!(f.j.data.receipts.len(), 1, "{case}");
            } else {
                assert!(log[0].starts_with("Held "), "{case}");
                assert!(log[0].ends_with("Pinned in Botmop"), "{case}");
                assert_eq!(f.j.data.receipts[1].phase, Phase::Held, "{case}");
                assert!(!place.exists(), "{case}");
                maintenance::restore(&mut f.j, "R000002", now).unwrap();
            }
            assert_eq!(cached(&place), 20, "{case}");
        }
    }
}
/// Clean the cache, and do something in another command once its files begin to
/// go. Returns none when it was over before that.
fn as_it_goes<T: Send>(
    f: &mut Fixture,
    cache: Target,
    act: impl FnOnce() -> T + Send,
) -> Option<(T, Vec<String>)> {
    let (staged, now) = (f.j.stage("R000002"), f.now);
    let method = Method::Permanent;
    let cleans = |j: &mut Journal| maintenance::clean(j, &[cache], method, 3, &Idle, now);
    as_files_go(&mut f.j, &staged, cleans, act)
}
/// The same for anything that deletes the files of the cache.
fn as_files_go<T: Send>(
    j: &mut Journal,
    staged: &Path,
    deletes: impl FnOnce(&mut Journal) -> Result<Vec<String>>,
    act: impl FnOnce() -> T + Send,
) -> Option<(T, Vec<String>)> {
    let over = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let other = scope.spawn(|| {
            // The last one goes first.
            while !staged.exists() || staged.join(format!("{:040x}", 1400)).exists() {
                if over.load(Relaxed) {
                    return None;
                }
                std::thread::yield_now();
            }
            Some(act())
        });
        let log = deletes(j);
        over.store(true, Relaxed);
        Some((let_in(j, other)?, log.unwrap()))
    })
}
/// Set the cache aside, and hold it there because nobody can see what runs.
fn hold(f: &mut Fixture, cache: Target) {
    let host = BlindTo(f.j.stage("R000002"));
    maintenance::clean(&mut f.j, &[cache], Method::Permanent, 3, &host, f.now).unwrap();
    assert_eq!(f.j.data.receipts[1].phase, Phase::Held);
}
#[test]
fn a_folder_that_comes_back_stops_the_deletion_of_another_one() {
    for _ in 0..10 {
        let (mut f, _, cache) = trash_and_cache(1500);
        let (dir, now, staged) = (f.j.dir.clone(), f.now, f.j.stage("R000002"));
        let act = || {
            undo(&dir, "R000001", now).unwrap();
            cached(&staged)
        };
        let Some((left, log)) = as_it_goes(&mut f, cache, act) else {
            continue;
        };
        assert!(f.tree.path.join("dist/index.html").is_file(), "{log:?}");
        if left == 0 {
            continue;
        }
        // Not one more went after that.
        assert_eq!(cached(&staged), left, "{log:?}");
        assert!(log[0].ends_with("Pinned in Botmop"), "{log:?}");
        assert_eq!(f.j.data.receipts[1].phase, Phase::Removing);
        // A person can still say that the rest may go.
        maintenance::discard(&mut f.j, "R000002", &Idle, now).unwrap();
        assert_eq!(f.j.data.receipts[1].phase, Phase::Removed);
        assert!(!staged.exists());
        return;
    }
    panic!("the undo never came in time");
}
#[test]
fn a_cleanup_finishes_the_undo_of_a_folder_that_died() {
    for _ in 0..10 {
        let (mut f, _, cache) = trash_and_cache(1500);
        let (dir, tree) = (f.j.dir.clone(), f.tree.clone());
        let (staged, place) = (f.j.stage("R000002"), f.tree.path.join(CACHE));
        let act = || {
            let mut j = Journal::open_to_undo(dir.clone()).unwrap();
            if !staged.exists() {
                return 0;
            }
            j.data.pins.insert(tree.id());
            j.save().unwrap();
            fs::rename(&staged, &place).unwrap();
            cached(&place)
        };
        let Some((left @ 1.., log)) = as_it_goes(&mut f, cache, act) else {
            continue;
        };
        assert_eq!(cached(&place), left, "{log:?}");
        assert!(log[0].starts_with("Brought back "), "{log:?}");
        let state = journal::load(&f.j.dir).unwrap();
        assert_eq!(state.receipts[1].phase, Phase::Restored);
        assert!(state.pins.contains(&f.tree.id()));
        return;
    }
    panic!("the undo never came in time");
}
/// How far someone who brings a folder back got before that was stopped.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Died {
    /// It said which folder comes back.
    Asked,
    /// The folder was back, and only the pin said why, as in 0.3.17.
    Moved,
}
fn undo_that_dies(dir: &Path, tree: &Tree, id: &str, died: Died) {
    let mut j = Journal::open_to_undo(dir.into()).unwrap();
    let r = j.data.receipts.iter_mut().find(|r| r.id == id).unwrap();
    r.wanted = died == Died::Asked;
    let place = r.source();
    j.save().unwrap();
    if died == Died::Moved {
        j.data.pins.insert(tree.id());
        j.save().unwrap();
        fs::rename(j.stage(id), place).unwrap();
    }
}
#[test]
fn a_cleanup_finishes_an_undo_that_died_before_it_deletes() {
    for method in [Method::Trash, Method::Permanent] {
        for died in [Died::Asked, Died::Moved] {
            let (mut f, bin, cache) = trash_and_cache(20);
            let (dir, tree, staged) = (f.j.dir.clone(), f.tree.clone(), f.j.stage("R000002"));
            let once = Cell::new(true);
            let host = Looks(bin, &|| {
                // The cache was set aside, and its files are still whole.
                if staged.exists() && once.replace(false) {
                    undo_that_dies(&dir, &tree, "R000002", died);
                }
            });
            let log = maintenance::clean(&mut f.j, &[cache], method, 3, &host, f.now).unwrap();
            let case = format!("{method:?} {died:?}: {log:?}");
            assert!(!once.get() && log[0].starts_with("Brought back "), "{case}");
            assert_eq!(cached(&f.tree.path.join(CACHE)), 20, "{case}");
            let state = journal::load(&f.j.dir).unwrap();
            let r = &state.receipts[1];
            assert!(r.phase == Phase::Restored && !r.wanted, "{case}");
            assert!(state.pins.contains(&f.tree.id()), "{case}");
        }
    }
}
#[test]
fn a_deletion_stops_for_an_undo_that_died_before_the_folder_moved() {
    // Once in a cleanup, and once in a discard that someone confirmed.
    for discards in [false, true] {
        let done = (0..10).any(|_| {
            let (mut f, _, cache) = trash_and_cache(1500);
            let (dir, tree) = (f.j.dir.clone(), f.tree.clone());
            let (staged, place) = (f.j.stage("R000002"), f.tree.path.join(CACHE));
            if discards {
                hold(&mut f, cache.clone());
            }
            let act = || {
                undo_that_dies(&dir, &tree, "R000002", Died::Asked);
                cached(&staged)
            };
            let cleans = |j: &mut Journal| match discards {
                false => maintenance::clean(j, &[cache], Method::Permanent, 3, &Idle, f.now),
                true => match maintenance::discard(j, "R000002", &Idle, f.now) {
                    Ok(()) => Ok(vec!["Discarded".into()]),
                    Err(e) => Ok(vec![e.to_string()]),
                },
            };
            let Some((left @ 1.., log)) = as_files_go(&mut f.j, &staged, cleans, act) else {
                return false;
            };
            let said = if discards {
                "R000002 came back"
            } else {
                "Brought back "
            };
            assert!(log[0].starts_with(said), "{log:?}");
            // Not one more went after that.
            assert_eq!(cached(&place), left, "{log:?}");
            assert!(!staged.exists(), "{log:?}");
            let state = journal::load(&dir).unwrap();
            assert_eq!(state.receipts[1].phase, Phase::Restored);
            assert!(state.pins.contains(&tree.id()));
            true
        });
        assert!(done, "the undo never came in time");
    }
}
/// When nothing else runs, the next check finishes it. Someone who then says
/// that the folder may go has the last word.
#[test]
fn a_check_finishes_the_undo_of_a_folder_that_died() {
    let provider = Local {
        merged: 0,
        failed: AtomicBool::new(true),
    };
    let mut f = interrupted();
    f.j.data.receipts[0].wanted = true;
    f.j.save().unwrap();
    let log = maintenance::run(&mut f.j, &Idle, &provider, f.now + 1).unwrap();
    assert!(log[0].contains("Brought back"), "{log:?}");
    assert!(f.tree.path.join("dist/index.html").is_file());
    assert_eq!(f.j.data.receipts[0].phase, Phase::Restored);

    let mut f = interrupted();
    f.j.data.receipts[0].wanted = true;
    f.j.save().unwrap();
    maintenance::discard(&mut f.j, "R000001", &Idle, f.now).unwrap();
    assert!(!f.j.stage("R000001").exists() && !f.tree.path.join("dist").exists());

    // One that can't come back waits for the person, who hears why.
    let mut f = interrupted();
    let built = f.put("dist/index.html", "a new build");
    let e = maintenance::restore(&mut f.j, "R000001", f.now).unwrap_err();
    assert!(e.to_string().contains("Something else is at"), "{e:#}");
    fs::remove_dir_all(built.parent().unwrap()).unwrap();
    let log = maintenance::run(&mut f.j, &Idle, &provider, f.now + 1).unwrap();
    assert!(log.is_empty() && f.j.stage("R000001").exists(), "{log:?}");
}
#[test]
fn an_undo_of_a_folder_that_died_can_be_done_again() {
    // It had moved back, whole or not, and nothing said so yet.
    for case in ["held", "going", "trash"] {
        let mut f = match case {
            "trash" => {
                let mut f = Fixture::new();
                f.site();
                let (t, bin) = (f.target(), Bin(f.tree.repo.clone()));
                maintenance::clean(&mut f.j, &[t], Method::Trash, 3, &bin, f.now).unwrap();
                f
            }
            _ => interrupted(),
        };
        let r = &mut f.j.data.receipts[0];
        let from = r.trash_path.clone();
        let from = from.unwrap_or_else(|| f.j.dir.join("R000001"));
        if case == "going" {
            r.phase = Phase::Removing;
            fs::remove_file(from.join("index.html")).unwrap();
            // An undo notes this before anything moves.
            f.j.data.pins.insert(f.tree.id());
        }
        fs::rename(&from, f.tree.path.join("dist")).unwrap();
        // Other commands read and write the journal before someone tries again.
        for _ in 0..2 {
            f.j.save().unwrap();
            f.j.data = journal::load(&f.j.dir).unwrap();
        }
        let back = maintenance::restore(&mut f.j, "R000001", f.now).unwrap();
        let lost = if case == "going" {
            vec!["dist"]
        } else {
            vec![]
        };
        let lost: Vec<_> = lost.into_iter().map(PathBuf::from).collect();
        assert_eq!(back.lost, lost, "{case}");
        assert_eq!(f.j.data.receipts[0].phase, Phase::Restored, "{case}");
        assert!(f.j.data.pins.contains(&f.tree.id()), "{case}");
        assert!(f.tree.path.join("dist/assets").is_dir(), "{case}");
    }

    // One that was deleted for good can't be back. A new build can have the
    // number of the old folder, because Linux uses those again.
    let mut f = Fixture::new();
    f.site();
    f.clean("dist");
    f.site();
    let built = f.tree.path.join("dist");
    let output = f.j.data.receipts[0].output.as_mut().unwrap();
    output.root_id = disk::identity(&built).unwrap();
    let before = everything(&f.tree.path);
    let e = maintenance::restore(&mut f.j, "R000001", f.now).unwrap_err();
    assert!(e.to_string().contains("Something else is at"), "{e:#}");
    assert!(f.j.data.pins.is_empty() && everything(&f.tree.path) == before);
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    // The same when Botmop was stopped before it could save that it was gone.
    f.j.data.receipts[0].phase = Phase::Removing;
    f.j.save().unwrap();
    f.j.data = journal::load(&f.j.dir).unwrap();
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    maintenance::restore(&mut f.j, "R000001", f.now).unwrap_err();
    assert!(f.j.data.pins.is_empty() && everything(&f.tree.path) == before);
}
#[test]
fn the_wish_to_keep_it_is_noted_before_anything_moves_back() {
    let refuses = |folder: &Path, refuses: bool| {
        let mode = fs::Permissions::from_mode(if refuses { 0o555 } else { 0o755 });
        fs::set_permissions(folder, mode).unwrap();
    };
    // The folder can't move, as when Botmop stops right before that.
    let mut f = interrupted();
    refuses(&f.tree.path, true);
    maintenance::restore(&mut f.j, "R000001", f.now).unwrap_err();
    refuses(&f.tree.path, false);
    let state = journal::load(&f.j.dir).unwrap();
    assert!(state.pins.contains(&f.tree.id()));
    maintenance::restore(&mut f.j, "R000001", f.now).unwrap();
    assert!(f.tree.path.join("dist/index.html").is_file());

    // The same for a worktree that Git made again.
    let (mut f, hub) = automatic(CLAUDE);
    let agents = quiet_chats(&f);
    hourly(&mut f, &agents, &hub, 0);
    hourly(&mut f, &agents, &hub, 1);
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    let above = f.tree.path.parent().unwrap().to_owned();
    refuses(&above, true);
    let later = f.now + 2 * HOUR;
    maintenance::restore(&mut f.j, "R000001", later).unwrap_err();
    refuses(&above, false);
    let state = journal::load(&f.j.dir).unwrap();
    assert_eq!(state.pins.len(), 1);
    maintenance::restore(&mut f.j, "R000001", later).unwrap();
    assert!(is_back(&f.tree.path, 0));
    assert!(state.pins.contains(&f.tree.refresh().unwrap().id()));
}
#[test]
fn an_undo_after_turning_off_died_ends_well() {
    // It had put the first one back, and stopped before it wrote that down.
    for undo_first in [true, false] {
        let (f, hub, agents, next) = two_in_turn();
        let Fixture {
            _tmp, tree, j, now, ..
        } = f;
        let (dir, now) = (j.dir.clone(), now + HOUR);
        let staged = j.stage("R000001");
        drop(j);
        journal::ask_off(&dir).unwrap();
        let (from, to) = (staged.to_str().unwrap(), tree.path.to_str().unwrap());
        git(&tree.repo, &["worktree", "move", from, to]);
        let turn_off = || {
            let mut j = Journal::open(dir.clone()).unwrap();
            let run = maintenance::check(&mut j, &agents, &hub, now).unwrap();
            let log = run.log.join("\n");
            assert!(log.contains("Automatic cleanup is off"), "{log}");
            assert!(!log.contains("Held"), "{log}");
        };
        if !undo_first {
            turn_off();
        }
        let back = undo(&dir, "R000001", now).unwrap();
        assert_eq!(back.before, !undo_first, "{back:?}");
        if undo_first {
            turn_off();
        }
        assert!(is_back(&tree.path, 20) && next.join("feature.js").is_file());
        assert!(tree.path.join("dist/index.html").is_file());
        let state = journal::load(&dir).unwrap();
        assert_eq!(state.receipts[0].phase, Phase::Restored);
        assert!(state.auto.is_none() && state.pins.contains(&tree.id()));
    }
}
#[test]
fn undoing_again_keeps_the_same_worktree_and_no_other() {
    let mut f = Fixture::new();
    f.site();
    let t = f.target();
    let bin = Bin(f.tree.repo.clone());
    maintenance::clean(&mut f.j, &[t], Method::Trash, 3, &bin, f.now).unwrap();
    let now = f.now;
    let again = |j: &mut Journal, id: &str| {
        j.data.pins.clear();
        j.save().unwrap();
        maintenance::restore(j, id, now)
    };
    assert!(!again(&mut f.j, "R000001").unwrap().before);
    // Someone no longer keeps the worktree, and then undoes the folder again.
    assert!(again(&mut f.j, "R000001").unwrap().before);
    assert!(f.j.data.pins.contains(&f.tree.id()));
    // The line about it says the same as the answer.
    let refused = |j: &mut Journal| {
        let shown = Arc::new(Progress::default());
        let _shown = progress::show(&shown);
        let e = again(j, "R000001").unwrap_err().to_string();
        let state = shown.items().remove(0).state;
        assert!(matches!(state, progress::State::Stays(_)), "{state:?}");
        assert!(j.data.pins.is_empty());
        e
    };
    // A build made the folder again since.
    fs::remove_dir_all(f.tree.path.join("dist")).unwrap();
    f.site();
    let e = refused(&mut f.j);
    assert!(e.contains("dist is another folder now"), "{e}");
    assert!(f.tree.path.join("dist/index.html").is_file());

    let (mut f, hub) = automatic(CLAUDE);
    let agents = quiet_chats(&f);
    hourly(&mut f, &agents, &hub, 0);
    assert!(!again(&mut f.j, "R000001").unwrap().before);
    assert!(again(&mut f.j, "R000001").unwrap().before);
    assert!(f.j.data.pins.contains(&f.tree.id()));
    // Another worktree that is there now isn't the one they had.
    let place = f.tree.path.to_str().unwrap();
    let aside = f.tree.path.with_file_name("elsewhere");
    let aside = aside.to_str().unwrap();
    git(&f.tree.repo, &["worktree", "move", place, aside]);
    git(&f.tree.repo, &["worktree", "add", "-b", "other", place]);
    let before = everything(&f.tree.path);
    let e = refused(&mut f.j);
    assert!(e.contains("may be another worktree"), "{e}");
    assert!(everything(&f.tree.path) == before);

    // Botmop makes one that was deleted again, on a branch of its own.
    let (mut f, hub) = automatic(CLAUDE);
    let agents = quiet_chats(&f);
    hourly(&mut f, &agents, &hub, 0);
    hourly(&mut f, &agents, &hub, 1);
    assert_eq!(f.j.data.receipts[0].phase, Phase::Removed);
    let back = again(&mut f.j, "R000001").unwrap();
    let branch = back.branch.unwrap();
    assert!(again(&mut f.j, "R000001").unwrap().before);
    // Another one that someone put there on the same branch isn't that one.
    let place = f.tree.path.to_str().unwrap();
    let aside = f.tree.path.with_file_name("elsewhere");
    git(
        &f.tree.repo,
        &["worktree", "move", place, aside.to_str().unwrap()],
    );
    git(&aside, &["switch", "--detach"]);
    git(&f.tree.repo, &["worktree", "add", place, &branch]);
    let before = everything(&f.tree.path);
    let e = refused(&mut f.j);
    assert!(e.contains("may be another worktree"), "{e}");
    assert!(everything(&f.tree.path) == before);
    // An earlier Botmop didn't note which one it had made.
    f.j.data.receipts[0].remade = None;
    assert!(again(&mut f.j, "R000001").unwrap().before);
}
#[test]
fn a_worktree_that_gets_its_files_later_shows_as_back() {
    // An undo brings the worktree back during the deletion, and can't read one
    // of the copied files. Another one finishes that while the run goes on.
    let (mut f, hub, agents, _) = two_in_turn();
    hourly(&mut f, &agents, &hub, 0);
    let (dir, now) = (f.j.dir.clone(), f.now + HOUR);
    let (staged, place) = (f.j.stage("R000001"), f.tree.path.clone());
    let copy = copies::folder(&dir, "R000001").join("files/run-3.log");
    let readable = |mode| {
        let mode = fs::Permissions::from_mode(mode);
        fs::set_permissions(&copy, mode).unwrap();
    };
    let shown = Arc::new(Progress::default());
    let is_held = || {
        let first = shown.items().into_iter().find(|i| i.tree.path == place);
        match first.unwrap().state {
            progress::State::Held => true,
            progress::State::Back => false,
            state => panic!("{state:?}"),
        }
    };
    // Another command does this, so its own lines aren't these.
    let undo = || {
        std::thread::scope(|scope| {
            let undo = scope.spawn(|| undo(&dir, "R000001", now));
            undo.join().unwrap()
        })
    };
    let tries = Cell::new(0);
    let asks = || {
        let begun = staged.exists() && !staged.join("run-9.log").exists();
        if tries.get() == 0 && begun {
            readable(0);
            let e = undo().unwrap_err().to_string();
            assert!(e.contains("not all of its local files"), "{e}");
            tries.set(1);
        } else if tries.get() == 1 {
            // The run deletes the next one now.
            assert!(is_held() && !is_back(&place, 20));
            readable(0o600);
            assert!(undo().unwrap().files > 0);
            tries.set(2);
        } else if tries.get() == 2 {
            assert!(!is_held());
            tries.set(3);
        }
    };
    let _shown = progress::show(&shown);
    let run = hourly(&mut f, &Each(agents, &asks), &hub, 1);
    assert_eq!(tries.get(), 3, "{run:?}");
    assert!(is_back(&place, 20), "{run:?}");
    let phases: Vec<_> = f.j.data.receipts.iter().map(|r| &r.phase).collect();
    assert_eq!(phases, [&Phase::Restored, &Phase::Removed], "{run:?}");
    // The run looks at the first one again, which stays one line.
    assert_eq!(shown.count(), (2, 2), "{:?}", shown.items());
}
