//! Which folders Claude Code and Codex chats use, from the records both keep.
//! This reads folder names, dates and whether a chat is open. It never reads
//! what was said and never writes to an agent's folder.
//!
//! Neither format is a promise. Anything unexpected makes that agent's records
//! unreadable as a whole, so nobody takes a gap for "no chats here".
use crate::{disk, git::Owner};
use anyhow::{Context, Result, ensure};
use rusqlite::{Connection, OpenFlags};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    fs::{self, File},
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::Duration,
};

/// How far an agent's records could be read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Records {
    /// The agent never ran for this user.
    #[default]
    Absent,
    Read,
    /// They are missing, damaged or in a form this version doesn't know.
    Unreadable,
}

#[derive(Debug, Clone, Default)]
pub struct Chats {
    /// Where an open chat works.
    open: BTreeSet<PathBuf>,
    /// When a chat last used each folder.
    used: BTreeMap<PathBuf, u64>,
    /// The same for Claude Code, which names a folder in its own way, and
    /// whether one of the chats there is open.
    named: BTreeMap<String, (u64, bool)>,
    /// Where chats started that may have gone on to a worktree without a record
    /// of that. It has when one was last used and whether one is open.
    loose: BTreeMap<PathBuf, (u64, bool)>,
    pub claude: Records,
    pub codex: Records,
}

impl Chats {
    /// `files` are the files that programs have open now.
    pub fn read(files: &BTreeSet<PathBuf>) -> Self {
        let home = |variable: &str, name: &str| {
            let set = env::var_os(variable).filter(|p| !p.is_empty());
            set.map(PathBuf::from)
                .or_else(|| Some(env::home_dir()?.join(name)))
        };
        Self::from(
            home("CLAUDE_CONFIG_DIR", ".claude").as_deref(),
            home("CODEX_HOME", ".codex").as_deref(),
            files,
        )
    }
    /// The records in these two folders.
    pub fn from(claude: Option<&Path>, codex: Option<&Path>, files: &BTreeSet<PathBuf>) -> Self {
        let mut chats = Self::default();
        // What was read before an error still counts. It can only hold more.
        let result = |r: Result<Records>| r.unwrap_or(Records::Unreadable);
        chats.claude = result(claude.map_or(Ok(Records::Absent), |dir| chats.read_claude(dir)));
        chats.codex = result(codex.map_or(Ok(Records::Absent), |dir| chats.read_codex(dir, files)));
        chats
    }
    /// Whether a chat is open in this folder.
    pub fn open(&self, path: &Path) -> bool {
        self.open_moved(path, path)
    }
    /// The same for a folder that Botmop moved aside. A chat can know it by
    /// either place, and what is in it shows which names mean a folder below.
    pub fn open_moved(&self, path: &Path, now: &Path) -> bool {
        [path, now].iter().any(|place| {
            let next = self.open.range(place.to_path_buf()..).next();
            next.is_some_and(|p| p.starts_with(place))
                || self.names(place, now).any(|(_, open)| open)
        })
    }
    /// Whether a chat that started in the main checkout is open or was used
    /// since then, and could work in any of its worktrees. Only a look at what
    /// runs shows an open Codex chat, but each use has its time.
    pub fn active_in_main(&self, repo: &Path, worktrees: &[PathBuf], since: u64) -> bool {
        let below = self.loose.range(repo.to_owned()..);
        let below = below.take_while(|(p, _)| p.starts_with(repo));
        let mut main = below.filter(|(p, _)| !worktrees.iter().any(|w| p.starts_with(w)));
        main.any(|(_, (at, open))| *open || *at >= since)
    }
    /// When a chat last used this folder, or nothing without a record of one.
    pub fn used(&self, path: &Path) -> Option<u64> {
        self.used_moved(path, path)
    }
    pub fn used_moved(&self, path: &Path, now: &Path) -> Option<u64> {
        let last = |place: &Path| {
            let below = self.used.range(place.to_owned()..);
            let below = below.take_while(|(p, _)| p.starts_with(place));
            let named = self.names(place, now).map(|(at, _)| at);
            below.map(|(_, at)| *at).chain(named).max()
        };
        last(path).max(last(now))
    }
    /// How far the records of the agent that made a worktree could be read.
    pub fn of(&self, owner: Owner) -> Records {
        match owner {
            Owner::Claude => self.claude,
            Owner::Codex => self.codex,
            Owner::Git | Owner::Unknown => Records::Read,
        }
    }
    /// The agents that ran here and whose records can't be read.
    pub fn unreadable(&self) -> Vec<Owner> {
        [Owner::Claude, Owner::Codex]
            .into_iter()
            .filter(|owner| self.of(*owner) == Records::Unreadable)
            .collect()
    }
    /// What a person has to know before they trust a list without these chats.
    pub fn note(&self) -> Option<String> {
        let agents = match self.unreadable()[..] {
            [Owner::Claude] => "Claude Code",
            [Owner::Codex] => "Codex",
            [_, _] => "Claude Code or Codex",
            _ => return None,
        };
        Some(format!(
            "Botmop can't read {agents} chats. Check for open ones yourself."
        ))
    }
    /// What Claude Code has under the names of this folder and those in it.
    /// Its files are at `now`.
    fn names(&self, path: &Path, now: &Path) -> impl Iterator<Item = (u64, bool)> {
        let own = name(path);
        let cut = own.get(..LONGEST).map(str::to_owned);
        let start = cut.clone().unwrap_or_else(|| own.clone());
        self.named
            .range(start.clone()..)
            .take_while(move |(found, _)| found.starts_with(&start))
            .filter(move |(found, _)| match &cut {
                Some(_) => found.len() > LONGEST || **found == own,
                None => {
                    let rest = &found[own.len()..];
                    let below = rest.strip_prefix('-');
                    rest.is_empty()
                        || below.is_some_and(|rest| found.len() > LONGEST || leads(now, rest))
                }
            })
            .map(|(_, seen)| *seen)
    }

    fn start(&mut self, path: &Path, at: u64, open: bool) {
        let (last, any) = self.loose.entry(real(path)).or_default();
        *last = at.max(*last);
        *any |= open;
    }
    /// A chat used this folder. The path in a record can lead through a link.
    fn add(&mut self, path: &Path, at: u64, open: bool) {
        for path in BTreeSet::from([path.to_owned(), real(path)]) {
            let last = self.used.entry(path.clone()).or_default();
            *last = at.max(*last);
            if open {
                self.open.insert(path);
            }
        }
    }
    /// Claude Code keeps a small file for each running session and a folder of
    /// chats for each folder it was used in.
    /// See https://code.claude.com/docs/en/claude-directory
    fn read_claude(&mut self, dir: &Path) -> Result<Records> {
        let Some(dir) = folder(dir)? else {
            return Ok(Records::Absent);
        };
        let (running, projects) = (
            folder(&dir.join("sessions"))?,
            folder(&dir.join("projects"))?,
        );
        if running.is_none() && projects.is_none() {
            // Someone set it up and never started a chat.
            return Ok(Records::Absent);
        }
        let running = running.context("no list of running sessions")?;
        let projects = projects.context("no chats")?;
        let mut live = BTreeSet::new();
        for entry in fs::read_dir(&running)? {
            let path = entry?.path();
            // The keys beside them are none of Botmop's business.
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let Some(session) = session(&path)? else {
                continue;
            };
            self.add(&session.cwd, session.at, session.running);
            if session.running {
                self.start(&session.cwd, session.at, true);
                live.insert(session.id);
            }
        }
        for entry in fs::read_dir(&projects)? {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !entry.path().is_dir() {
                continue;
            }
            // The chat itself moves here when its session enters a worktree.
            let open = |id: &String| !disk::vacant(&entry.path().join(format!("{id}.jsonl")));
            let open = live.iter().any(open);
            if let Some(at) = newest(&entry.path())? {
                self.named.insert(name, (at, open));
            }
        }
        Ok(Records::Read)
    }

    /// Codex keeps its chats in a database. Only there is a chat linked to a
    /// worktree that it didn't start in. The format isn't documented, so any
    /// other version than the one this was written for is unreadable.
    fn read_codex(&mut self, dir: &Path, files: &BTreeSet<PathBuf>) -> Result<Records> {
        let Some(dir) = folder(dir)? else {
            return Ok(Records::Absent);
        };
        let mut newest = None;
        for entry in fs::read_dir(&dir)? {
            let name = entry?.file_name();
            let version = name.to_str().and_then(|n| {
                let n = n.strip_prefix("state_")?.strip_suffix(".sqlite")?;
                n.parse::<u32>().ok()
            });
            newest = newest.max(version);
        }
        let locks = folder(&dir.join("thread-writer-locks"))?;
        let Some(version) = newest else {
            let chats = ["sessions", "archived_sessions", "thread-writer-locks"];
            ensure!(
                chats.iter().all(|name| disk::vacant(&dir.join(name))),
                "chats without a database"
            );
            return Ok(Records::Absent);
        };
        ensure!(version == 5, "another version of the database");
        let locks = locks.context("no locks of open chats")?;
        // Codex may be busy with it.
        self.threads(&dir, &locks, files).or_else(|_| {
            std::thread::sleep(Duration::from_millis(50));
            self.threads(&dir, &locks, files)
        })?;
        Ok(Records::Read)
    }
    fn threads(&mut self, dir: &Path, locks: &Path, files: &BTreeSet<PathBuf>) -> Result<()> {
        // Many chats share a few folders.
        let mut places: BTreeMap<String, (u64, bool)> = BTreeMap::new();
        let mut starts = places.clone();
        read(&dir.join("state_5.sqlite"), |db| {
            let mut rows = db.prepare(
                "SELECT t.id, t.cwd, t.updated_at, a.identity_key
                 FROM threads t LEFT JOIN thread_attachments a
                 ON a.thread_id = t.id AND a.attachment_type LIKE '%worktree%'",
            )?;
            let mut rows = rows.query([])?;
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let started: String = row.get(1)?;
                let at: u64 = row.get::<_, i64>(2)?.try_into()?;
                let attached: Option<String> = row.get(3)?;
                // The app has this file open while a chat is loaded.
                let open = files.contains(&locks.join(format!("{id}.lock")));
                if attached.is_none() {
                    let (last, any) = starts.entry(started.clone()).or_default();
                    *last = at.max(*last);
                    *any |= open;
                }
                for place in [Some(started), attached].into_iter().flatten() {
                    let (last, any) = places.entry(place).or_default();
                    *last = at.max(*last);
                    *any |= open;
                }
            }
            Ok(())
        })?;
        for (place, (at, open)) in places {
            // A chat on another computer has a path from there.
            if Path::new(&place).is_absolute() {
                self.add(Path::new(&place), at, open);
            }
        }
        for (place, (at, open)) in starts {
            if Path::new(&place).is_absolute() {
                self.start(Path::new(&place), at, open);
            }
        }
        Ok(())
    }
}

/// The folder a path leads to, or nothing if there is none. Settings folders
/// are often links into a dotfiles repository.
fn folder(path: &Path) -> Result<Option<PathBuf>> {
    match path.canonicalize() {
        Ok(real) => {
            ensure!(real.is_dir(), "expected a folder");
            Ok(Some(real))
        }
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Where a path leads, for as much of it as still exists.
fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| {
        let end = path.parent().zip(path.file_name());
        end.map_or(path.into(), |(parent, name)| real(parent).join(name))
    })
}

/// Claude Code cuts a longer name here and adds a hash.
const LONGEST: usize = 200;
/// The name Claude Code gives the folder with the chats of `path`. It replaces
/// each UTF-16 unit that isn't an ASCII letter or digit.
fn name(path: &Path) -> String {
    let mut out = String::new();
    for c in path.to_string_lossy().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else {
            out.extend(std::iter::repeat_n('-', c.len_utf16()));
        }
    }
    out
}
/// Whether a folder below `dir` has a name that Claude Code writes as `rest`.
/// `fix-2` beside `fix` looks like a folder `2` in it until someone checks.
fn leads(dir: &Path, rest: &str) -> bool {
    let entries = fs::read_dir(dir).into_iter().flatten().flatten();
    let mut folders = entries.filter(|e| e.file_type().is_ok_and(|t| t.is_dir()));
    folders.any(|e| {
        let own = name(Path::new(&e.file_name()));
        rest.strip_prefix(&own).is_some_and(|rest| {
            rest.is_empty()
                || rest
                    .strip_prefix('-')
                    .is_some_and(|rest| leads(&e.path(), rest))
        })
    })
}

struct Session {
    id: String,
    cwd: PathBuf,
    /// When it last did something, in seconds.
    at: u64,
    running: bool,
}
/// One of Claude Code's records of a running session, or nothing if it ended
/// meanwhile.
fn session(path: &Path) -> Result<Option<Session>> {
    let read = || -> Result<Option<Session>> {
        if disk::vacant(path) {
            return Ok(None);
        }
        let record: serde_json::Value = serde_json::from_slice(&disk::read(path, 1024 * 1024)?)?;
        let pid = record["pid"].as_i64().and_then(|n| i32::try_from(n).ok());
        let pid = pid.and_then(rustix::process::Pid::from_raw);
        let cwd = PathBuf::from(record["cwd"].as_str().context("no folder")?);
        ensure!(cwd.is_absolute(), "no folder");
        // It writes milliseconds. A date may be left out, but not be empty.
        let time = |key: &str| {
            let at = record.get(key);
            at.map(|at| at.as_u64().map(|ms| ms / 1000).context("no date"))
                .transpose()
        };
        let at = time("updatedAt")?.max(time("startedAt")?);
        Ok(Some(Session {
            id: record["sessionId"].as_str().context("no session")?.into(),
            cwd,
            at: at.context("no date")?,
            // Any answer other than "no such process" can be a live one.
            running: rustix::process::test_kill_process(pid.context("no process")?)
                != Err(rustix::io::Errno::SRCH),
        }))
    };
    // It may be in the middle of writing the file.
    read().or_else(|_| {
        std::thread::sleep(Duration::from_millis(50));
        read()
    })
}

/// When a chat of this folder was last written, with what its helpers wrote.
/// Notes that Claude Code keeps about the project say nothing about chats.
fn newest(dir: &Path) -> Result<Option<u64>> {
    let mut latest = None;
    let files = walkdir::WalkDir::new(dir)
        .into_iter()
        .filter_entry(|e| e.depth() != 1 || e.file_name() != "memory");
    for entry in files {
        let found = entry
            .and_then(|e| Ok((e.file_type().is_file(), e.metadata()?)))
            .map(|(file, m)| file.then_some(m));
        match found {
            Ok(Some(m)) => {
                use std::os::unix::fs::MetadataExt;
                latest = latest.max(Some(m.mtime().max(0) as u64));
            }
            Ok(None) => {}
            // A chat can go away while this looks.
            Err(e)
                if e.io_error()
                    .is_some_and(|e| e.kind() == ErrorKind::NotFound) => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(latest)
}

/// Read a database that its own program may be using, without changing
/// anything in its folder. SQLite would otherwise create two files there.
fn read<T>(path: &Path, query: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
    // Two of these at once in one process would drop each other's lock.
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap_or_else(PoisonError::into_inner);
    // Without the lock, the log could go away before SQLite opens it, and
    // SQLite would make a new one.
    let file = File::open(path)?;
    disk::reading_database(&file)?;
    let mut log = path.as_os_str().to_owned();
    log.push("-wal");
    let state = || -> Result<_> {
        let written = match fs::metadata(&log) {
            Ok(m) => m.len() > 0,
            Err(e) if e.kind() == ErrorKind::NotFound => false,
            Err(e) => return Err(e.into()),
        };
        Ok((written, disk::Stamp::from(&fs::metadata(path)?)))
    };
    let before = state()?;
    let db = open(path, before.0)?;
    let found = query(&db)?;
    drop(db);
    // Without a log, SQLite takes the file as it is and doesn't notice when
    // the program goes on writing meanwhile.
    ensure!(before.0 || state()? == before, "changed during the read");
    Ok(found)
}
fn open(path: &Path, written: bool) -> Result<Connection> {
    let mut uri = String::from("file:");
    for byte in path.to_str().context("unsupported path")?.bytes() {
        if byte.is_ascii_alphanumeric() || b"/._-".contains(&byte) {
            uri.push(byte.into());
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    // With changes in the log, SQLite needs the index beside it to read them.
    // Without any, the file has everything and nothing else is needed.
    uri.push_str(if written {
        "?mode=ro&readonly_shm=1"
    } else {
        "?mode=ro&immutable=1"
    });
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_URI
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(uri, flags)?;
    db.busy_timeout(Duration::from_secs(2))?;
    Ok(db)
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use std::{io::BufRead, time::SystemTime};

    const NOW: u64 = 1_800_000_000;
    struct Home {
        _tmp: tempfile::TempDir,
        dir: PathBuf,
    }
    impl Home {
        fn new() -> Self {
            let tmp = crate::disposable::folder().unwrap();
            let dir = tmp.path().canonicalize().unwrap();
            for name in ["claude/sessions", "claude/projects", "codex"] {
                fs::create_dir_all(dir.join(name)).unwrap();
            }
            Self { _tmp: tmp, dir }
        }
        fn at(&self, rel: &str) -> PathBuf {
            self.dir.join(rel)
        }
        fn folder(&self, rel: &str) -> PathBuf {
            fs::create_dir_all(self.at(rel)).unwrap();
            self.at(rel)
        }
        fn write(&self, rel: &str, text: &str, at: u64) {
            fs::create_dir_all(self.at(rel).parent().unwrap()).unwrap();
            fs::write(self.at(rel), text).unwrap();
            let time = SystemTime::UNIX_EPOCH + Duration::from_secs(at);
            let file = File::options().write(true).open(self.at(rel)).unwrap();
            file.set_modified(time).unwrap();
        }
        fn session(&self, pid: u32, id: &str, cwd: &Path) {
            let ms = (NOW - 9) * 1000;
            let record = serde_json::json!({"pid":pid,"sessionId":id,"cwd":cwd,"updatedAt":ms});
            self.write(
                &format!("claude/sessions/{pid}.json"),
                &record.to_string(),
                NOW,
            );
        }
        fn chat(&self, cwd: &Path, id: &str, at: u64) {
            self.write(&format!("claude/projects/{}/{id}.jsonl", name(cwd)), "", at);
        }
        /// A database like the one Codex keeps.
        fn codex(&self, version: u32) -> Connection {
            self.folder("codex/thread-writer-locks");
            let db = Connection::open(self.at(&format!("codex/state_{version}.sqlite"))).unwrap();
            db.execute_batch(
                "PRAGMA journal_mode = WAL;
                 CREATE TABLE threads (id TEXT PRIMARY KEY, cwd TEXT NOT NULL,
                   updated_at INTEGER NOT NULL);
                 CREATE TABLE thread_attachments (thread_id TEXT NOT NULL,
                   attachment_type TEXT NOT NULL, identity_key TEXT NOT NULL);",
            )
            .unwrap();
            db
        }
        fn read(&self) -> Chats {
            self.read_with(&[])
        }
        fn read_with(&self, files: &[PathBuf]) -> Chats {
            let files = files.iter().cloned().collect();
            Chats::from(Some(&self.at("claude")), Some(&self.at("codex")), &files)
        }
        /// Every file in the agents' folders, with its contents and date.
        fn everything(&self) -> Vec<(PathBuf, String, SystemTime)> {
            walkdir::WalkDir::new(&self.dir)
                .sort_by_file_name()
                .into_iter()
                .map(Result::unwrap)
                .map(|e| {
                    let bytes = fs::read(e.path()).unwrap_or_default();
                    let changed = e.metadata().unwrap().modified().unwrap();
                    (e.into_path(), crate::id(&bytes), changed)
                })
                .collect()
        }
    }
    fn thread(db: &Connection, id: &str, cwd: &Path, at: u64, attached: Option<&Path>) {
        db.execute(
            "INSERT INTO threads (id, cwd, updated_at) VALUES (?1, ?2, ?3)",
            (id, cwd.to_str().unwrap(), at as i64),
        )
        .unwrap();
        if let Some(tree) = attached {
            db.execute(
                "INSERT INTO thread_attachments VALUES (?1, 'worktree', ?2)",
                (id, tree.to_str().unwrap()),
            )
            .unwrap();
        }
    }
    /// A process number that no process has.
    fn ended() -> u32 {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        child.wait().unwrap();
        child.id()
    }

    #[test]
    fn an_open_claude_chat_holds_its_folder_until_it_ends() {
        let h = Home::new();
        let (fix, other) = (h.folder("app/fix"), h.folder("app/other"));
        h.session(std::process::id(), "one", &fix.join("web"));
        h.session(ended(), "two", &other);
        // Tokens beside the records aren't JSON to read.
        h.write("claude/sessions/1.token.key", "secret", NOW);
        let c = h.read();
        assert_eq!(c.claude, Records::Read);
        assert!(c.open(&fix));
        assert_eq!((c.open(&other), c.used(&other)), (false, Some(NOW - 9)));
        assert_eq!(c.used(&h.at("app/none")), None);
    }
    #[test]
    fn a_claude_chat_that_moved_into_a_worktree_holds_it() {
        let h = Home::new();
        let (main, fix) = (h.folder("app"), h.folder("app/.claude/worktrees/fix"));
        h.session(std::process::id(), "one", &main);
        h.chat(&fix, "one", NOW - 100);
        h.chat(&main, "older", NOW - 200);
        assert!(h.read().open(&fix));
    }
    #[test]
    fn a_folder_that_was_moved_aside_is_known_by_its_old_place() {
        let h = Home::new();
        let web = h.folder("app/fix/web");
        let (fix, next) = (h.at("app/fix"), h.folder("app/fix-2"));
        std::os::unix::fs::symlink(h.at("app"), h.at("link")).unwrap();
        h.chat(&web, "a", NOW - 20);
        h.chat(&next, "b", NOW);
        fs::rename(&fix, h.at("aside")).unwrap();
        let c = h.read();
        assert_eq!(c.used(&fix), None);
        assert_eq!(c.used_moved(&fix, &h.at("aside")), Some(NOW - 20));
        assert!(!c.open_moved(&fix, &h.at("aside")));
        // A chat can also start in the place it has now.
        h.chat(&h.at("aside/web"), "d", NOW - 10);
        let c = h.read();
        assert_eq!(c.used_moved(&fix, &h.at("aside")), Some(NOW - 10));
        h.session(ended(), "e", &h.at("aside"));
        let c = h.read();
        assert_eq!(c.used_moved(&fix, &h.at("aside")), Some(NOW - 9));
        h.session(std::process::id(), "c", &h.at("link/fix/web"));
        assert!(h.read().open_moved(&fix, &h.at("aside")));
    }
    #[test]
    fn claude_chats_count_for_their_folder_and_not_for_one_with_a_similar_name() {
        let h = Home::new();
        let fix = h.folder("app/fix");
        let web = h.folder("app/fix/apps/web");
        let next = h.folder("app/fix-2");
        h.chat(&next, "a", NOW);
        assert_eq!(h.read().used(&fix), None);
        assert_eq!(h.read().used(&next), Some(NOW));
        h.chat(&web, "b", NOW - 5);
        assert_eq!(h.read().used(&fix), Some(NOW - 5));
        // Helpers write below the chat. Notes about the project aren't a chat.
        let dir = format!("claude/projects/{}", name(&fix));
        h.write(&format!("{dir}/memory/MEMORY.md"), "", NOW);
        assert_eq!(h.read().used(&fix), Some(NOW - 5));
        h.write(&format!("{dir}/c/subagents/d.jsonl"), "", NOW - 1);
        assert_eq!(h.read().used(&fix), Some(NOW - 1));
    }
    #[test]
    fn claude_names_are_cut_and_count_utf16_units() {
        assert_eq!(name(Path::new("/a.b/c_d/é😀")), "-a-b-c-d----");
        let h = Home::new();
        let long = h.folder(&format!("app/{}", "x".repeat(210)));
        let mut cut = name(&long);
        cut.truncate(LONGEST);
        h.write(&format!("claude/projects/{cut}-1a2b3c/a.jsonl"), "", NOW);
        assert_eq!(h.read().used(&long), Some(NOW));
        // The rest of the name is gone, so it counts for the folder above too.
        assert_eq!(h.read().used(&h.at("app")), Some(NOW));
        assert_eq!(h.read().used(&h.folder("app/other")), None);
    }
    #[test]
    fn claude_records_in_another_form_are_unreadable() {
        let changes: [&dyn Fn(&Home); 10] = [
            &|h| fs::remove_dir(h.at("claude/sessions")).unwrap(),
            &|h| fs::remove_dir_all(h.at("claude/projects")).unwrap(),
            &|h| h.write("claude/sessions/12.json", "{\"pid\":", NOW),
            &|h| h.write("claude/sessions/12.json", r#"{"pid":12}"#, NOW),
            &|h| {
                let record = r#"{"pid":"12","sessionId":"a","cwd":"/a"}"#;
                h.write("claude/sessions/12.json", record, NOW)
            },
            // Without a date, or with one in another form.
            &|h| {
                let record = r#"{"pid":12,"sessionId":"a","cwd":"/a"}"#;
                h.write("claude/sessions/12.json", record, NOW)
            },
            &|h| {
                let record = r#"{"pid":12,"sessionId":"a","cwd":"/a","updatedAt":"now"}"#;
                h.write("claude/sessions/12.json", record, NOW)
            },
            &|h| {
                let record =
                    r#"{"pid":12,"sessionId":"a","cwd":"/a","startedAt":1,"updatedAt":-1}"#;
                h.write("claude/sessions/12.json", record, NOW)
            },
            &|h| {
                let record =
                    r#"{"pid":12,"sessionId":"a","cwd":"/a","startedAt":1,"updatedAt":null}"#;
                h.write("claude/sessions/12.json", record, NOW)
            },
            &|h| {
                let record = r#"{"process":12,"id":"a","folder":"/a"}"#;
                h.write("claude/sessions/a.json", record, NOW)
            },
        ];
        for (i, change) in changes.iter().enumerate() {
            let h = Home::new();
            h.chat(&h.folder("app"), "a", NOW);
            assert_eq!(h.read().claude, Records::Read);
            change(&h);
            let c = h.read();
            assert_eq!(c.of(Owner::Claude), Records::Unreadable, "change {i}");
            assert_eq!(c.unreadable(), [Owner::Claude], "change {i}");
        }
    }
    #[test]
    fn an_agent_that_never_ran_has_no_records() {
        let h = Home::new();
        fs::remove_dir(h.at("claude/sessions")).unwrap();
        fs::remove_dir(h.at("claude/projects")).unwrap();
        h.write("claude/settings.json", "{}", NOW);
        h.write("codex/config.toml", "", NOW);
        let c = h.read();
        assert_eq!((c.claude, c.codex), (Records::Absent, Records::Absent));
        let c = Chats::from(Some(&h.at("none")), None, &BTreeSet::new());
        assert_eq!((c.claude, c.codex), (Records::Absent, Records::Absent));
        assert!(c.unreadable().is_empty());
    }
    #[test]
    fn a_settings_folder_can_be_a_link() {
        let h = Home::new();
        let fix = h.folder("app/fix");
        h.session(std::process::id(), "one", &fix);
        std::os::unix::fs::symlink(h.at("claude"), h.at("link")).unwrap();
        let c = Chats::from(Some(&h.at("link")), None, &BTreeSet::new());
        assert_eq!((c.claude, c.open(&fix)), (Records::Read, true));
    }
    #[test]
    fn a_codex_chat_counts_where_it_started_and_where_it_works() {
        let h = Home::new();
        let (main, fix) = (h.folder("app"), h.folder("trees/fix"));
        let db = h.codex(5);
        thread(&db, "one", &main, NOW - 50, Some(&fix));
        thread(&db, "two", &main, NOW - 90, None);
        thread(&db, "far", Path::new("another computer"), NOW, None);
        let c = h.read();
        assert_eq!(c.codex, Records::Read);
        assert_eq!(
            (c.used(&fix), c.used(&main)),
            (Some(NOW - 50), Some(NOW - 50))
        );
        assert!(!c.open(&fix));
        let lock = |id: &str| h.at(&format!("codex/thread-writer-locks/{id}.lock"));
        assert!(!h.read_with(&[lock("two")]).open(&fix));
        assert!(h.read_with(&[lock("one")]).open(&fix));
    }
    /// Runs in a process of its own for the test below, as Codex does.
    /// Connections of one process share more than two programs would.
    #[test]
    fn codex_stand_in() {
        let Some(dir) = env::var_os("BOTMOP_TEST_CODEX") else {
            return;
        };
        let dir = PathBuf::from(dir);
        let db = Connection::open(dir.join("state_5.sqlite")).unwrap();
        thread(&db, "two", &dir.join("later"), NOW, None);
        println!("ready");
        let mut word = String::new();
        std::io::stdin().read_line(&mut word).unwrap();
        if word.trim() == "close" {
            db.close().unwrap();
        }
        // Quitting without a word leaves everything as it is.
        std::process::exit(0)
    }
    /// Start it and wait until its chat is in the log.
    fn codex_starts(h: &Home) -> std::process::Child {
        let mut codex = std::process::Command::new(env::current_exe().unwrap())
            .args(["--exact", "chats::tests::codex_stand_in", "--nocapture"])
            .env("BOTMOP_TEST_CODEX", h.at("codex"))
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut lines = std::io::BufReader::new(codex.stdout.take().unwrap()).lines();
        assert!(lines.any(|line| line.unwrap().contains("ready")));
        codex
    }
    #[test]
    fn codex_can_quit_or_write_while_botmop_reads() {
        let h = Home::new();
        let db = h.codex(5);
        thread(&db, "one", &h.folder("trees/fix"), NOW - 50, None);
        drop(db);
        let path = h.at("codex/state_5.sqlite");
        let log = h.at("codex/state_5.sqlite-wal");
        let count = |db: &Connection| -> Result<i64> {
            Ok(db.query_row("SELECT count(*) FROM threads", (), |row| row.get(0))?)
        };
        // Its log stays when it quits, so SQLite makes no new one.
        let mut codex = codex_starts(&h);
        let found = read(&path, |db| {
            let mut input = codex.stdin.take().unwrap();
            std::io::Write::write_all(&mut input, b"close\n").unwrap();
            assert!(codex.wait().unwrap().success());
            assert!(fs::metadata(&log).unwrap().len() > 0);
            count(db)
        });
        assert_eq!(found.unwrap(), 2);
        // The next one to quit cleans up as always.
        let next = Connection::open(&path).unwrap();
        assert_eq!(count(&next).unwrap(), 2);
        next.close().unwrap();
        assert!(disk::vacant(&log));
        assert_eq!(read(&path, count).unwrap(), 2);
        assert!(disk::vacant(&log));
        // A chat that starts while Botmop reads a database without a log.
        let mut codex = None;
        let late = read(&path, |db| {
            let found = count(db);
            Connection::open(&path)?.execute("DELETE FROM threads WHERE id = 'two'", ())?;
            codex = Some(codex_starts(&h));
            found
        });
        assert_eq!(late.unwrap_err().to_string(), "changed during the read");
        assert_eq!(h.read().used(&h.at("codex/later")), Some(NOW));
        drop(codex.as_mut().unwrap().stdin.take());
        codex.unwrap().wait().unwrap();
    }
    #[test]
    fn reading_the_codex_database_leaves_its_folder_alone() {
        let h = Home::new();
        let fix = h.folder("trees/fix");
        let db = h.codex(5);
        thread(&db, "one", &fix, NOW - 50, None);
        drop(db);
        let reads = |later: Option<u64>| {
            let before = h.everything();
            let c = h.read();
            assert_eq!(c.codex, Records::Read);
            assert_eq!(c.used(&fix), Some(NOW - 50));
            assert_eq!(c.used(&h.at("codex/later")), later);
            assert_eq!(h.everything(), before);
        };
        let log = h.at("codex/state_5.sqlite-wal");
        // Codex isn't running and left only the database.
        assert!(disk::vacant(&log));
        reads(None);
        // It runs, and its latest changes are only in the log.
        let mut codex = codex_starts(&h);
        assert!(fs::metadata(&log).unwrap().len() > 0);
        reads(Some(NOW));
        // It ended without cleaning up.
        drop(codex.stdin.take());
        assert!(codex.wait().unwrap().success());
        assert!(fs::metadata(&log).unwrap().len() > 0);
        reads(Some(NOW));
    }
    #[test]
    fn a_codex_log_without_its_index_is_unreadable() {
        let h = Home::new();
        let fix = h.folder("trees/fix");
        let db = h.codex(5);
        thread(&db, "one", &fix, NOW, None);
        // As a crash leaves it, in a copy that no program has open.
        for name in ["state_5.sqlite", "state_5.sqlite-wal"] {
            let to = h.folder("crash").join(name);
            fs::copy(h.at("codex").join(name), to).unwrap();
        }
        h.folder("crash/thread-writer-locks");
        let before = h.everything();
        let c = Chats::from(None, Some(&h.at("crash")), &BTreeSet::new());
        assert_eq!(c.codex, Records::Unreadable);
        assert_eq!(h.everything(), before);
    }
    #[test]
    fn codex_records_in_another_form_are_unreadable() {
        let changes: [&dyn Fn(&Home); 6] = [
            // A newer version beside the old one, and an older one alone.
            &|h| drop(h.codex(6)),
            &|h| fs::rename(h.at("codex/state_5.sqlite"), h.at("codex/state_4.sqlite")).unwrap(),
            &|h| {
                let db = Connection::open(h.at("codex/state_5.sqlite")).unwrap();
                db.execute("ALTER TABLE threads RENAME cwd TO folder", ())
                    .unwrap();
            },
            &|h| h.write("codex/state_5.sqlite", "not a database", NOW),
            &|h| fs::remove_dir(h.at("codex/thread-writer-locks")).unwrap(),
            // Chats without a database, as another version may keep them.
            &|h| fs::remove_file(h.at("codex/state_5.sqlite")).unwrap(),
        ];
        for (i, change) in changes.iter().enumerate() {
            let h = Home::new();
            let db = h.codex(5);
            thread(&db, "one", &h.folder("app"), NOW, None);
            drop(db);
            assert_eq!(h.read().codex, Records::Read);
            change(&h);
            let c = h.read();
            assert_eq!(c.of(Owner::Codex), Records::Unreadable, "change {i}");
            assert_eq!(c.unreadable(), [Owner::Codex], "change {i}");
            assert_eq!(c.of(Owner::Git), Records::Read);
        }
    }
}
