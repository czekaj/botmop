//! The background job that starts the hourly check. Botmop installs it when a
//! person turns automatic cleanup on, compares it with itself later, and
//! removes it when they turn it off.
use crate::{
    clock::{self, Awake},
    disk::{self, valid_path},
    disposable,
    journal::{self, Auto, Check, Journal, Lock, Phase, State},
    maintenance,
    policy::{DAY, HOUR},
    signals,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsStr,
    fs::{self, DirBuilder, Permissions},
    hash::{BuildHasher, Hasher},
    io::Write,
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

/// The same name as the job people installed by hand before, which this one
/// replaces.
pub const LABEL: &str = "dev.botmop.hourly";
/// Tells a run that the job started it.
pub const STARTED: &str = "BOTMOP_JOB";
/// Tells a run to replace the job that started it, because the system ends
/// whatever that job started when the job goes.
const RENEWS: &str = "BOTMOP_RENEWS";

/// What starts jobs on this computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Launchd,
    Systemd,
    /// Nothing that Botmop can set up. A person adds a line to cron.
    Cron,
}
/// The job as Botmop set it up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub kind: Kind,
    pub program: PathBuf,
    /// It starts whenever a clock shows this minute.
    pub minute: u8,
    pub env: BTreeMap<String, String>,
    /// When Botmop last tried to replace the description that an earlier
    /// version made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tried: Option<u64>,
}
const FILE: &str = "job.json";
/// What a Mac holds back while Botmop works, so that people don't notice it.
const POLITE: &str = "  <key>LowPriorityIO</key><true/>
  <key>Nice</key><integer>10</integer>
";
/// What earlier versions asked for instead. A Mac then runs Botmop only when
/// nothing else is going on, and four to six times slower.
const SLOW: &str = "  <key>ProcessType</key><string>Background</string>
  <key>LowPriorityIO</key><true/>
";
impl Job {
    /// The job for this program, with the folders that this terminal uses.
    pub fn new(kind: Kind, program: PathBuf, minute: u8) -> Self {
        Self {
            kind,
            program,
            minute,
            env: environment(kind, |key| env::var(key).ok()),
            tried: None,
        }
    }
    pub fn load(dir: &Path) -> Option<Self> {
        let saved = disk::read(&dir.join(FILE), 1024 * 1024).ok()?;
        serde_json::from_slice(&saved).ok()
    }
    /// The files that describe it, by name.
    fn files(&self) -> Result<Vec<(&'static str, String)>> {
        let program = self.program.to_str().context("unsupported program path")?;
        let texts = || self.env.iter().flat_map(|(k, v)| [k, v]);
        let plain = |s: &str| !s.chars().any(char::is_control);
        ensure!(
            valid_path(&self.program) && plain(program) && texts().all(|s| plain(s)),
            "unsupported program path"
        );
        Ok(match self.kind {
            Kind::Cron => vec![],
            Kind::Launchd => {
                let env = self.env.iter().map(|(key, value)| {
                    let value = xml(value);
                    format!("    <key>{key}</key><string>{value}</string>\n")
                });
                vec![(
                    "dev.botmop.hourly.plist",
                    format!(
                        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array><string>{}</string><string>run</string></array>
  <key>StartCalendarInterval</key><dict>
    <key>Minute</key><integer>{}</integer>
  </dict>
  <key>RunAtLoad</key><true/>
{POLITE}  <key>EnvironmentVariables</key><dict>
{}  </dict>
</dict>
</plist>
"#,
                        xml(program),
                        self.minute,
                        env.collect::<String>()
                    ),
                )]
            }
            Kind::Systemd => {
                let odd = |s: &str| s.contains(['$', '"', '\\']);
                ensure!(
                    !odd(program) && !texts().any(|s| odd(s)),
                    "unsupported program path"
                );
                let env = self.env.iter().map(|(key, value)| {
                    let value = value.replace('%', "%%");
                    format!("Environment=\"{key}={value}\"\n")
                });
                let service = format!(
                    r#"[Unit]
Description=Automatic cleanup by Botmop

[Service]
Type=oneshot
Nice=10
IOSchedulingClass=idle
{}ExecStart="{}" run
"#,
                    env.collect::<String>(),
                    program.replace('%', "%%")
                );
                let timer = format!(
                    "[Unit]
Description=Start automatic cleanup by Botmop every hour

[Timer]
OnCalendar=*:{:02}
Persistent=true

[Install]
WantedBy=timers.target
",
                    self.minute
                );
                vec![("botmop.service", service), (TIMER, timer)]
            }
        })
    }
    /// The files that an earlier version made for the same job, where they were
    /// different.
    fn earlier(&self) -> Vec<(&'static str, String)> {
        let files = self.files().unwrap_or_default().into_iter();
        files
            .filter(|(_, text)| text.contains(POLITE))
            .map(|(name, text)| (name, text.replace(POLITE, SLOW)))
            .collect()
    }
    /// The line for a person's crontab on a system without another way.
    pub fn cron(&self) -> String {
        let quote = |s: &str| format!("'{}'", s.replace('\'', r"'\''").replace('%', r"\%"));
        let env = self.env.iter().map(|(k, v)| format!("{k}={} ", quote(v)));
        format!(
            "{} * * * * {}{} run >/dev/null 2>&1",
            self.minute,
            env.collect::<String>(),
            quote(&self.program.to_string_lossy())
        )
    }
}
const TIMER: &str = "botmop.timer";
const STAYS: &str = "The system still has the background job. Try again in a minute";
fn xml(s: &str) -> String {
    let s = s.replace('&', "&amp;").replace('<', "&lt;");
    s.replace('>', "&gt;")
}

/// Where the agents keep their records, and where Git, GitHub's tool and
/// Botmop keep settings. The system starts a job without a shell's settings.
const FOLDERS: [&str; 5] = [
    "CLAUDE_CONFIG_DIR",
    "CODEX_HOME",
    "GH_CONFIG_DIR",
    "XDG_CONFIG_HOME",
    "XDG_STATE_HOME",
];
fn environment(kind: Kind, get: impl Fn(&str) -> Option<String>) -> BTreeMap<String, String> {
    let mut path: Vec<PathBuf> = match kind {
        Kind::Launchd => "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin:/usr/sbin:/sbin",
        _ => "/usr/local/bin:/usr/bin:/bin:/home/linuxbrew/.linuxbrew/bin",
    }
    .split(':')
    .map(PathBuf::from)
    .collect();
    let shell = get("PATH").unwrap_or_default();
    for tool in ["git", "gh"] {
        let has = |dir: &PathBuf| dir.is_absolute() && dir.join(tool).is_file();
        if !path.iter().any(has)
            && let Some(dir) = env::split_paths(&shell).find(has)
        {
            path.push(dir);
        }
    }
    let path: Vec<_> = path.iter().map(|p| p.to_string_lossy()).collect();
    let mut all = BTreeMap::from([
        ("PATH".to_string(), path.join(":")),
        (STARTED.to_string(), "1".to_string()),
    ]);
    for key in FOLDERS {
        if let Some(value) = get(key).filter(|v| Path::new(v).is_absolute()) {
            all.insert(key.into(), value);
        }
    }
    all
}

/// A path to this program that stays when a new version replaces it.
pub fn program() -> Result<PathBuf> {
    let exe = env::current_exe()?;
    let home = env::home_dir().unwrap_or_default();
    let path = env::var_os("PATH").unwrap_or_default();
    lasting(&exe, &path, &home, &TEMPORARY)
}
const TEMPORARY: [&str; 6] = [
    "/tmp",
    "/var/tmp",
    "/var/folders",
    "/private/tmp",
    "/private/var/tmp",
    "/private/var/folders",
];
fn lasting(exe: &Path, path: &OsStr, home: &Path, temporary: &[&str]) -> Result<PathBuf> {
    let real = exe
        .canonicalize()
        .context("Botmop was replaced while it was open. Open it again")?;
    let name = exe.file_name().context("no program name")?;
    // Homebrew keeps each version in its Cellar and links the current one.
    let cellar = real.ancestors().find(|p| p.ends_with("Cellar"));
    let brew = cellar.and_then(Path::parent).map(|p| p.join("bin"));
    let folders = brew.into_iter().chain(env::split_paths(path));
    let mut paths = folders
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .chain([exe.to_owned(), real.clone()]);
    let mut why = passing(&real, home, temporary);
    // A link elsewhere doesn't keep a download. The one that Homebrew or Nix
    // makes leads to the next version once there is one.
    if why.is_none() {
        let stays = |p: &PathBuf| {
            passing(p, home, temporary).is_none()
                && !versioned(p)
                && p.canonicalize().is_ok_and(|other| other == real)
        };
        if let Some(found) = paths.find(stays) {
            return Ok(found);
        }
        why = versioned(&real).then_some("a folder that the next version replaces");
    }
    let dir = real.parent().unwrap_or(&real).display();
    let why = why.unwrap_or("a folder that may go away");
    bail!(
        "Botmop runs from {dir}, {why}. Install it with Homebrew or move it to ~/.local/bin, then open it from there"
    )
}
/// Whether each version has a folder of its own there.
fn versioned(path: &Path) -> bool {
    path.iter().any(|part| part == "Cellar") || path.starts_with("/nix/store")
}
/// Why a program may soon be gone from this path.
fn passing(path: &Path, home: &Path, temporary: &[&str]) -> Option<&'static str> {
    let downloads = home.join("Downloads");
    let resolved = downloads.canonicalize();
    let downloaded = path.starts_with(&downloads)
        || resolved.is_ok_and(|dir| path.starts_with(dir))
        || path.iter().any(|part| part == ".Trash");
    let built = path.parent().is_some_and(|dir| {
        (dir.ends_with("debug") || dir.ends_with("release")) || dir.ends_with("target")
    });
    if temporary.iter().any(|dir| path.starts_with(dir)) {
        Some("a temporary folder")
    } else if downloaded {
        Some("the folder it was downloaded to")
    } else if built {
        Some("a build folder")
    } else {
        None
    }
}

/// What was at the path of a job file, to put it back.
enum Before {
    Nothing,
    File(Vec<u8>),
    /// Such as one into a repository for someone's settings.
    Link(PathBuf),
}
impl Before {
    fn read(path: &Path) -> Result<Self> {
        if let Ok(to) = fs::read_link(path) {
            return Ok(Self::Link(to));
        }
        if disk::vacant(path) {
            return Ok(Self::Nothing);
        }
        let file = fs::read(path);
        Ok(Self::File(file.with_context(|| {
            format!("cannot read {}", path.display())
        })?))
    }
    fn put_back(&self, path: &Path) -> Result<()> {
        if let Self::File(text) = self {
            return write(path, text);
        }
        if !disk::vacant(path) {
            disk::unlink(path)?;
        }
        if let Self::Link(to) = self {
            std::os::unix::fs::symlink(to, path)?;
        }
        Ok(())
    }
}

const MOMENT: Duration = Duration::from_millis(if cfg!(test) { 1 } else { 250 });
type Call = Box<dyn Fn(&str, &[&str]) -> Result<String> + Send + Sync>;
/// The part of the system that starts jobs.
pub struct Scheduler {
    pub kind: Kind,
    folder: PathBuf,
    call: Call,
}
fn call(program: &str, args: &[&str]) -> Result<String> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .with_context(|| format!("cannot start {program}"))?;
    ensure!(
        out.status.success(),
        "{program} {}: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&out.stdout).into())
}
impl Scheduler {
    pub fn here() -> Result<Self> {
        let home = env::home_dir().context("no home directory")?;
        if cfg!(target_os = "macos") {
            let folder = home.join("Library/LaunchAgents");
            return Ok(Self::new(Kind::Launchd, folder, Box::new(call)));
        }
        let settings = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from);
        let settings = settings.filter(|p| p.is_absolute());
        let folder = settings
            .unwrap_or(home.join(".config"))
            .join("systemd/user");
        let systemd = call("systemctl", &["--user", "show-environment"]).is_ok();
        let kind = if systemd { Kind::Systemd } else { Kind::Cron };
        Ok(Self::new(kind, folder, Box::new(call)))
    }
    /// One with its own folder for job files and its own way to call the
    /// system.
    pub fn new(kind: Kind, folder: PathBuf, call: Call) -> Self {
        Self { kind, folder, call }
    }
    /// Install the job, or put it right. `minute` is the one it had before.
    pub fn install(&self, dir: &Path, program: PathBuf, minute: Option<u8>) -> Result<Job> {
        let minute = minute.unwrap_or_else(random);
        self.start(dir, Job::new(self.kind, program, minute))
    }
    /// The folder for job files, past any links on the way. A file is only
    /// deleted at a path without links.
    fn folder(&self) -> PathBuf {
        let folder = self.folder.canonicalize();
        folder.unwrap_or_else(|_| self.folder.clone())
    }
    /// Wait for a Botmop with another state folder that is setting up or
    /// removing the system's one job. Some disks can't do this, and then
    /// someone who asks for the job still gets it.
    fn turn(&self) -> Option<Lock> {
        Check::turn(&self.folder()).ok()
    }
    /// Start this job in place of an earlier one. When the system refuses it,
    /// the earlier one comes back.
    pub fn start(&self, dir: &Path, job: Job) -> Result<Job> {
        allowed()?;
        job.files()?;
        self.same_system(dir)?;
        let mut maker = DirBuilder::new();
        maker.recursive(true).mode(0o755).create(&self.folder)?;
        let _turn = self.turn();
        self.replace(dir, job)
    }
    /// The part of `start` that needs its turn.
    fn replace(&self, dir: &Path, job: Job) -> Result<Job> {
        let (files, folder) = (job.files()?, self.folder());
        let was_on = self.on();
        let mut before = vec![];
        for (name, _) in &files {
            let path = folder.join(name);
            let old = Before::read(&path)?;
            before.push((path, old));
        }
        for (name, text) in &files {
            self.keep_other(dir, &folder.join(name), Some(text))?;
        }
        let known = Job::load(dir);
        let started = (|| {
            for (name, text) in &files {
                write(&folder.join(name), text.as_bytes())?;
            }
            journal::store(dir, FILE, &job)?;
            self.begin()
        })();
        let Err(e) = started else {
            return Ok(job);
        };
        // While the files are there, the system can still let go of them.
        self.stop();
        let back = (|| {
            for (path, old) in &before {
                old.put_back(path)?;
            }
            match known {
                Some(known) => journal::store(dir, FILE, &known)?,
                None => disk::unlink(&dir.join(FILE)).unwrap_or_default(),
            }
            if was_on {
                self.begin()?;
            } else if self.kind == Kind::Systemd {
                self.user(&["daemon-reload"])?;
            }
            Ok(())
        })();
        back.map_err(|_: anyhow::Error| anyhow!("{e:#}. The earlier job isn't running either"))?;
        Err(e)
    }
    /// Systemd may not answer, such as in a session that it didn't start.
    /// Then its job must not look like none at all.
    fn same_system(&self, dir: &Path) -> Result<()> {
        let Some(job) = Job::load(dir).filter(|job| job.kind != self.kind) else {
            return Ok(());
        };
        let folder = self.folder();
        let files = job.files().unwrap_or_default();
        ensure!(
            files.iter().all(|(n, _)| disk::vacant(&folder.join(n))),
            "systemd doesn't answer, so its background job is still there. Log in again and retry, or delete botmop.service and botmop.timer in {}",
            folder.display()
        );
        Ok(())
    }
    /// Tell the system to let go of the job.
    fn stop(&self) {
        match self.kind {
            Kind::Launchd => {
                let service = format!("gui/{}/{LABEL}", disk::uid());
                (self.call)("launchctl", &["bootout", &service]).ok();
            }
            Kind::Systemd => {
                self.user(&["disable", "--now", TIMER]).ok();
                // That does nothing when someone deleted the timer's file.
                if self.on() {
                    self.user(&["stop", TIMER]).ok();
                }
                let link = self.folder().join("timers.target.wants").join(TIMER);
                if link.is_symlink() {
                    disk::unlink(&link).ok();
                }
            }
            Kind::Cron => {}
        }
    }
    /// Have the system read the files and start what they describe.
    fn begin(&self) -> Result<()> {
        match self.kind {
            Kind::Launchd => self.load()?,
            Kind::Systemd => {
                self.user(&["daemon-reload"])?;
                self.user(&["enable", TIMER])?;
                self.user(&["restart", TIMER])?;
            }
            Kind::Cron => {}
        }
        ensure!(self.on(), "The system didn't start the background job");
        Ok(())
    }
    /// A person may have set this job up by hand, or changed it. `text` is
    /// what replaces it.
    fn keep_other(&self, dir: &Path, path: &Path, text: Option<&str>) -> Result<()> {
        let Ok(old) = fs::read(path) else {
            return Ok(());
        };
        let ours = Job::load(dir).is_some_and(|job| {
            let mut files = job.files().unwrap_or_default();
            files.extend(job.earlier());
            files.iter().any(|(_, text)| text.as_bytes() == old)
        });
        if ours || text.is_some_and(|text| old == text.as_bytes()) {
            return Ok(());
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let name = kept_as(&name);
        // A job for launchd can also be in a form that isn't text.
        match String::from_utf8(old) {
            Ok(text) => journal::store(dir, &name, &text),
            Err(e) => journal::store(dir, &name, &e.into_bytes()),
        }
    }
    fn load(&self) -> Result<()> {
        let domain = format!("gui/{}", disk::uid());
        let service = format!("{domain}/{LABEL}");
        let file = self.folder().join("dev.botmop.hourly.plist");
        let file = file.to_str().context("unsupported home folder")?;
        // Someone may have disabled an earlier job with this name.
        (self.call)("launchctl", &["enable", &service]).ok();
        (self.call)("launchctl", &["bootout", &service]).ok();
        // Otherwise the old one could pass for the new one.
        ensure!(self.gone(), STAYS);
        for _ in 0..20 {
            if (self.call)("launchctl", &["bootstrap", &domain, file]).is_ok() || self.on() {
                return Ok(());
            }
            std::thread::sleep(MOMENT);
        }
        bail!(
            "macOS didn't start the background job. Allow Botmop in System Settings, under General, Login Items & Extensions"
        )
    }
    fn user(&self, args: &[&str]) -> Result<String> {
        (self.call)("systemctl", &[&["--user"], args].concat())
    }
    /// Whether the system has the job. Nobody can tell with cron.
    fn on(&self) -> bool {
        match self.kind {
            Kind::Launchd => {
                let service = format!("gui/{}/{LABEL}", disk::uid());
                (self.call)("launchctl", &["print", &service]).is_ok()
            }
            Kind::Systemd => self.user(&["is-active", TIMER]).is_ok(),
            Kind::Cron => true,
        }
    }
    /// Whether the job also starts after the next login.
    fn stays(&self) -> bool {
        match self.kind {
            Kind::Launchd => {
                let domain = format!("gui/{}", disk::uid());
                let off = |line: &str| {
                    line.contains(&format!("\"{LABEL}\" =>"))
                        && (line.ends_with("disabled") || line.ends_with("true"))
                };
                let all = (self.call)("launchctl", &["print-disabled", &domain]);
                !all.is_ok_and(|text| text.lines().any(|line| off(line.trim_end())))
            }
            Kind::Systemd => self.user(&["is-enabled", TIMER]).is_ok(),
            Kind::Cron => true,
        }
    }
    /// Whether the system let go of the job, which takes a moment while it
    /// runs.
    fn gone(&self) -> bool {
        (0..20).any(|tries| {
            if tries > 0 {
                std::thread::sleep(MOMENT);
            }
            !self.on()
        })
    }
    /// Remove the job. A run that the job started ends here on macOS.
    pub fn remove(&self, dir: &Path) -> Result<()> {
        allowed()?;
        let files: &[&str] = match self.kind {
            Kind::Launchd => &["dev.botmop.hourly.plist"],
            Kind::Systemd => &["botmop.service", TIMER],
            Kind::Cron => &[],
        };
        self.same_system(dir)?;
        let forget = || match disk::vacant(&dir.join(FILE)) {
            true => Ok(()),
            false => disk::unlink(&dir.join(FILE)),
        };
        let _turn = self.turn();
        if self.taken(dir) {
            return forget();
        }
        if self.kind == Kind::Systemd {
            self.stop();
            ensure!(self.gone(), STAYS);
        }
        let folder = self.folder();
        for path in files.iter().map(|name| folder.join(name)) {
            if !disk::vacant(&path) {
                self.keep_other(dir, &path, None)?;
                disk::unlink(&path)?;
            }
        }
        forget()?;
        match self.kind {
            Kind::Launchd => {
                self.stop();
                ensure!(self.gone(), STAYS);
            }
            Kind::Systemd => drop(self.user(&["daemon-reload"])),
            Kind::Cron => {}
        }
        Ok(())
    }
    /// Whether a Botmop with another state folder set up the job since. The
    /// system has only one, and that one isn't this Botmop's to remove.
    fn taken(&self, dir: &Path) -> bool {
        const KEY: &str = "XDG_STATE_HOME";
        let file = match self.kind {
            Kind::Launchd => "dev.botmop.hourly.plist",
            Kind::Systemd => "botmop.service",
            Kind::Cron => return false,
        };
        let text = fs::read_to_string(self.folder().join(file));
        let (Some(job), Ok(text)) = (Job::load(dir), text) else {
            return false;
        };
        match job.env.get(KEY) {
            Some(ours) => {
                let forms = [ours.clone(), xml(ours), ours.replace('%', "%%")];
                !forms.iter().any(|form| text.contains(form))
            }
            None => text.contains(KEY),
        }
    }
    /// The job, if the system still has it the way an earlier version described
    /// it. Not when someone changed it or turned it off, and only once a day in
    /// case the system refuses the new one.
    fn outdated(&self, dir: &Path, now: u64) -> Option<Job> {
        let job = Job::load(dir).filter(|job| job.kind == self.kind)?;
        let earlier = job.earlier();
        let same = |(name, text): &(&str, String)| {
            fs::read_to_string(self.folder.join(name)).is_ok_and(|found| found == *text)
        };
        let due = job.tried.is_none_or(|at| now.abs_diff(at) >= DAY);
        (due && !earlier.is_empty() && earlier.iter().all(same) && self.stays()).then_some(job)
    }
    /// Give the system the description that this version makes. True when it
    /// did, and then the system starts a run of its own right away.
    fn renew(&self, dir: &Path, now: u64) -> Result<bool> {
        // That run waits for this, like for someone who brings a worktree back.
        let j = Journal::open_to_undo(dir.to_path_buf())?;
        // A Botmop with another state folder may have set up its own job just
        // now, or be about to. What is there now counts.
        let turn = Check::turn(&self.folder());
        let Some(job) = self.outdated(dir, now).filter(|_| !idle(&j.data)) else {
            return Ok(false);
        };
        let tried = Some(now);
        journal::store(
            dir,
            FILE,
            &Job {
                tried,
                ..job.clone()
            },
        )?;
        // Nobody asked for this, so it can't risk the job of another Botmop.
        let _turn = turn.context("It can't tell whether another Botmop is changing it")?;
        allowed()?;
        self.replace(dir, Job { tried: None, ..job })?;
        Ok(true)
    }
    /// The same, and write down when it went wrong. An error says why no run
    /// starts by itself any more, because no later run can say that.
    fn renewed(&self, dir: &Path, now: u64) -> Result<bool> {
        self.renew(dir, now).or_else(|e| {
            let line = format!("Problem · Botmop couldn't replace its background job. {e:#}");
            note(dir, now, &[line]).ok();
            self.trouble(dir).map_or(Ok(false), |why| bail!(why))
        })
    }
    /// Why the job doesn't start Botmop as it should, or nothing.
    pub fn trouble(&self, dir: &Path) -> Option<String> {
        self.compare(dir, |key| env::var(key).ok())
    }
    fn compare(&self, dir: &Path, get: impl Fn(&str) -> Option<String>) -> Option<String> {
        let Some(job) = Job::load(dir) else {
            return Some("The background job is missing.".into());
        };
        if !job.program.is_file() {
            return Some("Botmop was moved.".into());
        }
        if job.kind != self.kind {
            return Some("This system starts jobs in another way now.".into());
        }
        let earlier = job.earlier();
        for (name, text) in job.files().unwrap_or_default() {
            match fs::read_to_string(self.folder.join(name)) {
                Ok(found) if found == text => {}
                // The next run replaces this one by itself.
                Ok(found) if earlier.contains(&(name, found.clone())) => {}
                Ok(_) => return Some("Something changed the background job.".into()),
                Err(_) => return Some("The background job is missing.".into()),
            }
        }
        for (key, agent) in [
            ("CLAUDE_CONFIG_DIR", "Claude Code"),
            ("CODEX_HOME", "Codex"),
        ] {
            // An app without these settings says nothing about the terminal,
            // and the job can't use a relative folder.
            if let Some(now) = get(key).filter(|v| Path::new(v).is_absolute())
                && job.env.get(key) != Some(&now)
            {
                return Some(format!("{agent} keeps its files in another folder now."));
            }
        }
        (!self.on() || !self.stays()).then(|| "The background job is off.".into())
    }
}
/// Development builds may change jobs only on a system that is thrown away.
fn allowed() -> Result<()> {
    if cfg!(debug_assertions) {
        disposable::check()?;
    }
    Ok(())
}
/// Many computers shouldn't all ask GitHub at the same minute.
fn random() -> u8 {
    let seed = std::hash::RandomState::new().build_hasher().finish();
    (seed % 60) as u8
}
/// Replace the file, or a link to one, with a file of its own.
fn write(path: &Path, text: &[u8]) -> Result<()> {
    let folder = path.parent().context("no folder")?;
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    file.write_all(text)?;
    file.as_file()
        .set_permissions(Permissions::from_mode(0o644))?;
    file.persist(path)?;
    Ok(())
}

/// Turn automatic cleanup on or change it, with a job that starts its checks.
/// The rules it replaces go in the same step. Nothing changes when the system
/// refuses the job.
pub fn turn_on(
    j: &mut Journal,
    auto: Auto,
    replaces: &BTreeSet<String>,
    program: PathBuf,
    system: &Scheduler,
) -> Result<Job> {
    let (before, rules) = (j.data.auto.clone(), j.data.rules.clone());
    let watches = j.data.watches.clone();
    j.data.rules.retain(|r| !replaces.contains(&r.id));
    let own = |key: &String| replaces.iter().any(|id| key.starts_with(id));
    j.data.watches.retain(|key, _| !own(key));
    j.set_auto(Some(auto))?;
    let minute = Job::load(&j.dir).map(|job| job.minute);
    let job = system.install(&j.dir, program, minute);
    if job.is_err() {
        (j.data.rules, j.data.watches) = (rules, watches);
        j.set_auto(before)?;
    }
    job
}
/// Turn it off, put back what is in its undo hour and remove the job. Rules
/// and folders approved earlier still need the job. It keeps the journal, so
/// that nobody turns the setting on meanwhile.
pub fn turn_off(j: &mut Journal, now: u64, system: &Scheduler) -> Result<Vec<String>> {
    let log = maintenance::turn_off(j, now)?;
    if idle(&j.data) {
        let gone = system.remove(&j.dir);
        gone.map_err(|e| anyhow!("Automatic cleanup is off, but not its background job. {e:#}"))?;
    }
    Ok(log)
}
/// Where Botmop keeps a job file that wasn't its own.
fn kept_as(name: &str) -> String {
    format!("replaced-{name}.json")
}
/// Whether this file in the state folder is one of those.
pub(crate) fn keeps(name: &str) -> bool {
    ["dev.botmop.hourly.plist", "botmop.service", TIMER]
        .iter()
        .any(|file| kept_as(file) == name)
}
/// Whether nothing is left for the hourly check to do.
pub fn idle(state: &State) -> bool {
    state.auto.is_none() && state.rules.is_empty() && state.queue.is_empty()
}

/// Whether the job started this run.
pub fn started() -> bool {
    env::var_os(STARTED).is_some()
}
/// Whether this run is over because another one takes its place. After an
/// update, the first run that the job starts replaces the job, and the system
/// starts the new one at once. An error says why no other run starts by itself.
pub fn replaced(dir: &Path) -> Result<bool> {
    let old = Job::load(dir).is_some_and(|job| !job.earlier().is_empty());
    let Some(system) = Scheduler::here().ok().filter(|_| old && started()) else {
        return Ok(false);
    };
    let now = crate::now();
    if env::var_os(RENEWS).is_some() {
        // This goes on with the check itself when the job stays as it was.
        return system.renewed(dir, now);
    }
    let apart = || {
        let mut run = Command::new(env::current_exe()?);
        run.arg("run").env(RENEWS, "1").stdin(Stdio::null());
        run.stdout(Stdio::null()).stderr(Stdio::null());
        signals::apart(&mut run).spawn()
    };
    Ok(system.outdated(dir, now).is_some() && apart().is_ok())
}
/// The job starts a few seconds earlier or later each time. Without this spare
/// minute, those seconds would choose between one hour to undo and two.
pub const SPARE: u64 = 60;
/// How many seconds a run of the job waits before it opens the journal, so
/// that an undo hour that is almost over can end.
pub fn wait(state: &State, now: u64, awake: &Awake) -> u64 {
    let aside = state
        .receipts
        .iter()
        .filter(|r| r.auto() && r.phase == Phase::Staged);
    let left = aside.map(|r| r.due(now, awake).saturating_sub(now));
    left.filter(|left| *left <= SPARE).max().unwrap_or(0)
}
/// What a check did, going on from the one before it.
pub fn check(dir: &Path, now: u64, result: &Result<maintenance::Run>) -> Check {
    let mut check = Check {
        at: now,
        failure: result.as_ref().err().map(|e| format!("{e:#}")),
        job: started(),
        ..Check::default()
    };
    if let Ok(run) = result {
        check.events.clone_from(&run.log);
        if run.stopped {
            check.events.push(maintenance::CUT_SHORT.into());
        }
        check.waiting.clone_from(&run.waiting);
        check.problems.clone_from(&run.problems);
    }
    check.follow(Check::load(dir).as_ref());
    check
}
/// Write down what a run did. After a day of failures, `tell` gets one notice,
/// again in the next run if it says that nobody could see it.
pub fn finish(dir: &Path, check: &mut Check, tell: impl Fn(&str) -> bool) -> Result<()> {
    let trouble = check.trouble();
    let mut lines = check.events.clone();
    lines.extend(trouble.iter().map(|text| format!("Problem · {text}")));
    if lines.is_empty() {
        lines.push("Nothing to remove".into());
    }
    if let Some(text) = trouble
        && check.failed_for() >= DAY
        && !check.told
    {
        check.told = tell(&format!("Automatic cleanup needs a look. {text}."));
    }
    note(dir, check.at, &lines)
}
/// Checks can fail once or twice, such as before the network is back.
pub const PATIENCE: u64 = 2 * HOUR;
impl Scheduler {
    /// What is wrong with automatic cleanup, or nothing.
    pub fn health(&self, state: &State, dir: &Path, now: u64) -> Option<String> {
        self.look(state, dir, now, Awake::now(), |key| env::var(key).ok())
    }
    fn look(
        &self,
        state: &State,
        dir: &Path,
        now: u64,
        awake: Awake,
        get: impl Fn(&str) -> Option<String>,
    ) -> Option<String> {
        let auto = state.auto.as_ref()?;
        let last = Check::load(dir);
        let ran = last.as_ref().map_or(auto.since, |c| c.at.max(auto.since));
        let still = format!("hasn't run since {}.", clock::since(ran, now));
        if let Some(why) = self.compare(dir, get) {
            return Some(format!("Automatic cleanup {still} {why}"));
        }
        let up = last
            .as_ref()
            .map_or(awake.seconds, |c| awake.since(&c.awake));
        if now.saturating_sub(ran) > LATE && up > LATE {
            let why = match self.kind {
                Kind::Cron => "Its line in your crontab doesn't start it.",
                _ => "The background job didn't start it.",
            };
            return Some(format!("Automatic cleanup {still} {why}"));
        }
        let last = last.filter(|c| c.failure.is_some() || c.failed_for() >= PATIENCE)?;
        Some(format!(
            "Automatic cleanup needs a look. {}.",
            last.trouble()?
        ))
    }
}

/// Awake this long without a run means that the job isn't working. It
/// starts every hour, and right after sleep.
pub const LATE: u64 = 9000;
/// What the job did and what went wrong, newest last.
pub fn log(dir: &Path) -> PathBuf {
    dir.join("log.txt")
}
const LOG_LIMIT: usize = 256 * 1024;
/// Add to the log, and drop the older half when it gets too long.
pub fn note(dir: &Path, now: u64, lines: &[String]) -> Result<()> {
    let at = clock::local(now);
    let date = format!("{}-{:02}-{:02} {}", at.year, at.month, at.day, at.time());
    let path = log(dir);
    let old = match disk::vacant(&path) {
        true => String::new(),
        false => String::from_utf8_lossy(&disk::read(&path, 64 * 1024 * 1024)?).into(),
    };
    let new = lines
        .iter()
        .map(|line| format!("{date}  {}\n", crate::safe(line)));
    let mut text = old + &new.collect::<String>();
    if text.len() > LOG_LIMIT {
        let cut = text.len() - LOG_LIMIT / 2;
        let line = text.as_bytes()[cut..].iter().position(|b| *b == b'\n');
        text = text.split_off(cut + line.map_or(0, |at| at + 1));
    }
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(text.as_bytes())?;
    file.persist(&path)?;
    Ok(())
}
/// Show one notice on the desktop, and return whether that worked. Not every
/// system can.
pub fn notice(text: &str) -> bool {
    let mut command = if cfg!(target_os = "macos") {
        let quoted = text.replace(['\\', '"'], "");
        let script = format!("display notification \"{quoted}\" with title \"Botmop\"");
        let mut command = Command::new("osascript");
        command.args(["-e", &script]);
        command
    } else {
        let mut command = Command::new("notify-send");
        command.args(["Botmop", text]);
        command
    };
    command.stdin(Stdio::null()).stdout(Stdio::null());
    let shown = command.stderr(Stdio::null()).status();
    shown.is_ok_and(|status| status.success())
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use std::{
        os::unix::fs::symlink,
        sync::{Arc, Mutex},
    };

    /// A computer with a fake system that starts jobs.
    struct Computer {
        _tmp: tempfile::TempDir,
        dir: PathBuf,
        /// What Botmop asked the system.
        asked: Arc<Mutex<Vec<String>>>,
        /// Whether the system has the job, and refuses new ones.
        on: Arc<Mutex<(bool, bool)>>,
        /// Whether the job starts again after the next login.
        stays: Arc<Mutex<bool>>,
        /// How many more times the system shows a job that it was told to
        /// end, and how many times it does that for the next one.
        ending: Arc<Mutex<(u8, u8)>>,
    }
    impl Computer {
        fn new() -> Self {
            let tmp = disposable::folder().unwrap();
            let dir = tmp.path().canonicalize().unwrap();
            let mut private = DirBuilder::new();
            private.mode(0o700).create(dir.join("state")).unwrap();
            fs::create_dir_all(dir.join("bin")).unwrap();
            let computer = Self {
                _tmp: tmp,
                dir,
                asked: Arc::default(),
                on: Arc::default(),
                stays: Arc::default(),
                ending: Arc::default(),
            };
            fs::write(computer.program(), "0.3.9").unwrap();
            computer
        }
        fn program(&self) -> PathBuf {
            self.dir.join("bin/botmop")
        }
        fn state(&self) -> PathBuf {
            self.dir.join("state")
        }
        fn jobs(&self) -> PathBuf {
            self.dir.join("jobs")
        }
        fn system(&self, kind: Kind) -> Scheduler {
            let (asked, on) = (self.asked.clone(), self.on.clone());
            let (stays, ending) = (self.stays.clone(), self.ending.clone());
            let call = move |program: &str, args: &[&str]| {
                asked
                    .lock()
                    .unwrap()
                    .push(format!("{program} {}", args.join(" ")));
                let mut on = on.lock().unwrap();
                let mut ending = ending.lock().unwrap();
                let mut stays = stays.lock().unwrap();
                let named = |word: &str| args.contains(&word);
                if named("enable") || named("disable") {
                    *stays = named("enable");
                }
                if named("is-enabled") {
                    ensure!(*stays, "not enabled");
                } else if named("print-disabled") {
                    let word = if *stays { "enabled" } else { "disabled" };
                    let own = format!("\t\t\"{LABEL}\" => {word}\n");
                    let text = "disabled services = {\n\t\t\"com.example.other\" => disabled\n";
                    return Ok(format!("{text}{own}\t}}\n"));
                }
                if named("print") || named("is-active") {
                    let shown = on.0 || ending.0 > 0;
                    ending.0 = ending.0.saturating_sub(1);
                    ensure!(shown, "no such job");
                } else if named("bootstrap") || named("restart") {
                    ensure!(!on.1 && ending.0 == 0, "not allowed");
                    on.0 = true;
                } else if named("bootout") || named("disable") {
                    ensure!(on.0, "no such job");
                    (on.0, ending.0) = (false, ending.1);
                }
                Ok(String::new())
            };
            Scheduler::new(kind, self.jobs(), Box::new(call))
        }
        fn files(&self) -> Vec<String> {
            let entries = fs::read_dir(self.jobs()).into_iter().flatten();
            let mut names: Vec<_> = entries
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        }
    }

    #[test]
    fn a_job_is_installed_repaired_and_removed() {
        let cases = [
            (Kind::Launchd, &["dev.botmop.hourly.plist"][..]),
            (Kind::Systemd, &["botmop.service", "botmop.timer"]),
        ];
        for (kind, files) in cases {
            let c = Computer::new();
            let (system, state) = (c.system(kind), c.state());
            let missing = Some("The background job is missing.".to_string());
            assert_eq!(system.trouble(&state), missing);
            let job = system.install(&state, c.program(), None).unwrap();
            assert!(job.minute < 60);
            assert_eq!(c.files(), files);
            assert_eq!(system.trouble(&state), None);
            let text = fs::read_to_string(c.jobs().join(files[0])).unwrap();
            assert!(text.contains(c.program().to_str().unwrap()), "{text}");
            let last = fs::read_to_string(c.jobs().join(files.last().unwrap())).unwrap();
            let minute = match kind {
                Kind::Launchd => format!("<integer>{}</integer>", job.minute),
                _ => format!("OnCalendar=*:{:02}", job.minute),
            };
            assert!(last.contains(&minute), "{last}");

            // A new version at the same path needs nothing.
            fs::write(c.program(), "0.4.0").unwrap();
            assert_eq!(system.trouble(&state), None);
            // A program that went somewhere else does. The minute stays.
            let moved = c.dir.join("elsewhere");
            fs::rename(c.program(), &moved).unwrap();
            assert_eq!(system.trouble(&state).unwrap(), "Botmop was moved.");
            let again = system
                .install(&state, moved.clone(), Some(job.minute))
                .unwrap();
            assert_eq!((again.minute, again.program), (job.minute, moved));
            assert_eq!(system.trouble(&state), None);

            let file = c.jobs().join(files[0]);
            let whole = fs::read_to_string(&file).unwrap();
            fs::write(&file, format!("{whole}\n")).unwrap();
            assert!(system.trouble(&state).unwrap().contains("changed"));
            fs::remove_file(&file).unwrap();
            assert_eq!(system.trouble(&state), missing);
            system.start(&state, Job::load(&state).unwrap()).unwrap();
            c.on.lock().unwrap().0 = false;
            assert!(system.trouble(&state).unwrap().contains("is off"));

            system.start(&state, Job::load(&state).unwrap()).unwrap();
            assert_eq!(system.trouble(&state), None);
            // It still runs, but won't after the next login.
            *c.stays.lock().unwrap() = false;
            assert!(system.trouble(&state).unwrap().contains("is off"));
            system.start(&state, Job::load(&state).unwrap()).unwrap();
            assert_eq!(system.trouble(&state), None);
            system.remove(&state).unwrap();
            assert!(c.files().is_empty() && !c.on.lock().unwrap().0);
            assert_eq!(system.trouble(&state), missing);
            // Nothing is left to remove, which is fine.
            system.remove(&state).unwrap();
        }
    }
    #[test]
    fn a_mac_runs_the_job_like_other_work_but_lets_people_go_first() {
        let c = Computer::new();
        let text = |kind| {
            let files = Job::new(kind, c.program(), 5).files().unwrap();
            files.into_iter().map(|(_, text)| text).collect::<String>()
        };
        let mac = text(Kind::Launchd);
        // With that, a run took four to six times as long.
        assert!(!mac.contains("ProcessType"), "{mac}");
        for line in [
            "  <key>LowPriorityIO</key><true/>\n",
            "  <key>Nice</key><integer>10</integer>\n",
        ] {
            assert_eq!(mac.matches(line).count(), 1, "{mac}");
        }
        let linux = text(Kind::Systemd);
        assert!(linux.contains("\nNice=10\nIOSchedulingClass=idle\n"));
        assert!(Job::new(Kind::Systemd, c.program(), 5).earlier().is_empty());
    }
    #[test]
    fn an_update_replaces_the_job_without_a_word() {
        let c = Computer::new();
        let (system, state) = (c.system(Kind::Launchd), c.state());
        let mut j = Journal::open(state.clone()).unwrap();
        turn_on(&mut j, setting(NOW), &BTreeSet::new(), c.program(), &system).unwrap();
        drop(j);
        let file = c.jobs().join("dev.botmop.hourly.plist");
        let new = fs::read_to_string(&file).unwrap();
        let job = Job::load(&state).unwrap();
        let old = job.earlier().remove(0).1;
        assert!(old.contains("<key>ProcessType</key><string>Background</string>"));
        let read = || fs::read_to_string(&file).unwrap();
        let starts = || {
            let asked = c.asked.lock().unwrap();
            asked.iter().filter(|a| a.contains("bootstrap")).count()
        };
        // Up to date, so nothing happens.
        assert!(!system.renew(&state, NOW).unwrap());
        assert_eq!(starts(), 1);

        fs::write(&file, &old).unwrap();
        assert_eq!(system.trouble(&state), None);
        assert!(system.renew(&state, NOW).unwrap());
        assert_eq!((read(), starts()), (new.clone(), 2));
        assert_eq!(Job::load(&state).as_ref(), Some(&job));
        assert_eq!(system.trouble(&state), None);
        let kept = state.join("replaced-dev.botmop.hourly.plist.json");
        assert!(!kept.exists(), "it was Botmop's own");

        // One that someone changed stays, and Botmop says so.
        for changed in [
            old.replace("Background", "Interactive"),
            old.replace("<true/>", "<false/>"),
            new.replace(">10<", ">5<"),
        ] {
            fs::write(&file, &changed).unwrap();
            assert!(system.trouble(&state).unwrap().contains("changed"));
            assert!(!system.renew(&state, NOW).unwrap());
            assert_eq!((read(), starts()), (changed, 2));
        }
        // So does one that someone turned off.
        fs::write(&file, &old).unwrap();
        *c.stays.lock().unwrap() = false;
        assert!(!system.renew(&state, NOW).unwrap());
        assert!(!*c.stays.lock().unwrap() && starts() == 2);
        *c.stays.lock().unwrap() = true;

        // When the system refuses the new one, the old one goes on. The run
        // that it starts then doesn't try again until the next day.
        c.on.lock().unwrap().1 = true;
        let why = system.renewed(&state, NOW).unwrap_err().to_string();
        assert_eq!(read(), old);
        // This one didn't come back either, and nothing else would say so.
        assert_eq!(why, "The background job is off.");
        let written = fs::read_to_string(log(&state)).unwrap();
        let line = "Problem · Botmop couldn't replace its background job.";
        assert!(written.contains(line), "{written}");
        c.on.lock().unwrap().1 = false;
        let before = starts();
        assert!(!system.renew(&state, NOW + HOUR).unwrap());
        assert_eq!((read(), starts()), (old.clone(), before));
        assert!(system.renew(&state, NOW + DAY).unwrap());
        assert_eq!(read(), new);
        assert_eq!(Job::load(&state), Some(job));

        // A Botmop with another state folder sets up its own job right now.
        fs::write(&file, &old).unwrap();
        let theirs = old.replace("Background", "Adaptive");
        let turn = system.turn().unwrap();
        std::thread::scope(|scope| {
            let renews = scope.spawn(|| system.renew(&state, NOW + 2 * DAY));
            while !journal::busy(&state) {
                std::thread::yield_now();
            }
            fs::write(&file, &theirs).unwrap();
            drop(turn);
            assert!(!renews.join().unwrap().unwrap());
        });
        assert_eq!(read(), theirs);
    }
    #[test]
    fn a_run_leaves_the_job_alone_when_it_cannot_wait_for_its_turn() {
        let c = Computer::new();
        let (system, state) = (c.system(Kind::Launchd), c.state());
        let mut j = Journal::open(state.clone()).unwrap();
        turn_on(&mut j, setting(NOW), &BTreeSet::new(), c.program(), &system).unwrap();
        drop(j);
        let file = c.jobs().join("dev.botmop.hourly.plist");
        let new = fs::read_to_string(&file).unwrap();
        let old = Job::load(&state).unwrap().earlier().remove(0).1;
        fs::write(&file, &old).unwrap();
        let read = || fs::read_to_string(&file).unwrap();
        let problems = || {
            let text = fs::read_to_string(log(&state)).unwrap();
            text.matches("Problem · Botmop couldn't replace").count()
        };
        // Nobody can open the folder, but the files in it are as before.
        let folder = |mode| {
            let mode = Permissions::from_mode(mode);
            fs::set_permissions(c.jobs(), mode).unwrap();
        };
        folder(0o300);
        // The job is there, so the run goes on with its check. The next one
        // doesn't try again.
        for hour in 0..2 {
            assert!(!system.renewed(&state, NOW + hour * HOUR).unwrap());
            assert_eq!((read(), problems()), (old.clone(), 1));
        }
        folder(0o755);
        assert!(system.renew(&state, NOW + DAY).unwrap());
        assert_eq!(read(), new);
        // Someone who asks for the job gets it anyway.
        folder(0o300);
        let job = system.install(&state, c.program(), Some(5));
        folder(0o755);
        assert_eq!(read(), job.unwrap().files().unwrap().remove(0).1);
    }
    #[test]
    fn a_job_that_takes_a_moment_to_end_is_waited_for() {
        let c = Computer::new();
        let (system, state) = (c.system(Kind::Launchd), c.state());
        system.install(&state, c.program(), Some(5)).unwrap();
        *c.ending.lock().unwrap() = (0, 3);
        // The old job doesn't pass for the new one.
        system.install(&state, c.program(), Some(6)).unwrap();
        assert!(c.on.lock().unwrap().0);
        assert_eq!(system.trouble(&state), None);
        system.remove(&state).unwrap();
        assert!(!c.on.lock().unwrap().0 && c.files().is_empty());
        // One that never ends is reported.
        c.ending.lock().unwrap().1 = 0;
        system.install(&state, c.program(), Some(7)).unwrap();
        c.ending.lock().unwrap().1 = 99;
        let e = system.remove(&state).unwrap_err().to_string();
        assert!(e.contains("still has"), "{e}");
    }
    fn setting(since: u64) -> Auto {
        Auto {
            since,
            days: 3,
            projects: vec![],
            left_out: vec![],
            by: None,
        }
    }
    const NOW: u64 = 1_766_400_000;
    #[test]
    fn the_setting_and_its_job_go_together() {
        let c = Computer::new();
        let (system, state) = (c.system(Kind::Launchd), c.state());
        let mut j = Journal::open(state.clone()).unwrap();
        // The system refuses the job, so the setting stays off.
        c.on.lock().unwrap().1 = true;
        assert!(turn_on(&mut j, setting(NOW), &BTreeSet::new(), c.program(), &system).is_err());
        assert!(j.data.auto.is_none() && c.files().is_empty());
        assert!(Job::load(&state).is_none());

        c.on.lock().unwrap().1 = false;
        let job = turn_on(&mut j, setting(NOW), &BTreeSet::new(), c.program(), &system).unwrap();
        assert!(j.data.auto.is_some() && c.files().len() == 1);
        // Changing it keeps the minute.
        let again = turn_on(
            &mut j,
            setting(NOW + 9),
            &BTreeSet::new(),
            c.program(),
            &system,
        )
        .unwrap();
        assert_eq!(again, job);
        // A refusal then keeps the setting and the job that work.
        c.on.lock().unwrap().1 = true;
        let other = c.dir.join("other");
        fs::write(&other, "").unwrap();
        assert!(turn_on(&mut j, setting(NOW + 20), &BTreeSet::new(), other, &system).is_err());
        assert_eq!(j.data.auto.as_ref().unwrap().since, NOW + 9);
        assert_eq!(Job::load(&state), Some(job));

        c.on.lock().unwrap().1 = false;
        let log = turn_off(&mut j, NOW + 60, &system).unwrap();
        assert_eq!(log, ["Automatic cleanup is off."]);
        assert!(j.data.auto.is_none() && c.files().is_empty());
        assert!(idle(&j.data) && Job::load(&state).is_none());
    }
    #[test]
    fn someone_hears_when_automatic_cleanup_stops_working() {
        let c = Computer::new();
        let (system, state) = (c.system(Kind::Systemd), c.state());
        let mut j = Journal::open(state.clone()).unwrap();
        let up = |boot: &str, seconds| Awake {
            boot: boot.into(),
            seconds,
        };
        let look = |j: &Journal, now, seconds| {
            system.look(&j.data, &state, now, up("one", seconds), |_| None)
        };
        assert_eq!(look(&j, NOW, 50), None, "it is off");
        turn_on(&mut j, setting(NOW), &BTreeSet::new(), c.program(), &system).unwrap();
        assert_eq!(look(&j, NOW + 60, 50), None);
        let mut check = Check {
            at: NOW,
            awake: up("one", 1000),
            ..Check::default()
        };
        check.save(&state).unwrap();
        // Three days of sleep aren't a problem, and three hours awake are.
        assert_eq!(look(&j, NOW + 3 * DAY, 1900), None);
        let late = look(&j, NOW + 3 * DAY, 1000 + 3 * HOUR).unwrap();
        let date = clock::when(NOW, NOW + 3 * DAY);
        let start = format!("Automatic cleanup hasn't run since {date}. ");
        assert_eq!(late, start.clone() + "The background job didn't start it.");
        // A restart, then three hours. That is less than an hour more than
        // the computer had been on before.
        let restarted =
            |seconds| system.look(&j.data, &state, NOW + 3 * DAY, up("two", seconds), |_| None);
        check.awake = up("one", 3 * HOUR - 60);
        check.save(&state).unwrap();
        assert!(restarted(3 * HOUR).is_some());
        assert_eq!(restarted(60), None);
        check.awake = up("one", 1000);

        check.problems = vec!["Botmop can't read Codex's chats".into()];
        check.failing = Some(NOW - HOUR);
        check.save(&state).unwrap();
        assert_eq!(look(&j, NOW + 60, 1060), None, "it may be over soon");
        check.failing = Some(NOW - 2 * HOUR);
        check.save(&state).unwrap();
        let problem = "Automatic cleanup needs a look. Botmop can't read Codex's chats.";
        assert_eq!(look(&j, NOW + 60, 1060).as_deref(), Some(problem));
        check.failure = Some("The journal is damaged".into());
        check.failing = Some(NOW);
        check.save(&state).unwrap();
        assert!(look(&j, NOW + 60, 1060).unwrap().contains("damaged"));

        fs::rename(c.program(), c.dir.join("elsewhere")).unwrap();
        let moved = look(&j, NOW + 3 * DAY, 1060).unwrap();
        assert_eq!(moved, start + "Botmop was moved.");
    }
    #[test]
    fn a_day_of_failures_gets_one_notice() {
        let c = Computer::new();
        let state = c.state();
        let told = Mutex::new(vec![]);
        let mut last: Option<Check> = None;
        let mut shown = |hour: u64, problem: bool, works: bool| {
            let mut check = Check {
                at: NOW + hour * HOUR,
                ..Check::default()
            };
            if problem {
                check
                    .problems
                    .push("Botmop can't read Codex's chats".into());
            }
            check.follow(last.as_ref());
            let tell = |text: &str| {
                if works {
                    told.lock().unwrap().push(text.to_string());
                }
                works
            };
            finish(&state, &mut check, tell).unwrap();
            last = Some(check);
            told.lock().unwrap().len()
        };
        // The desktop can't show the first one, so the next run tries again.
        for hour in 0..25 {
            assert_eq!(shown(hour, true, false), 0, "{hour}");
        }
        let mut run = |hour, problem| shown(hour, problem, true);
        for hour in 25..99 {
            assert_eq!(run(hour, true), 1, "{hour}");
        }
        // The next streak counts from its own start.
        assert_eq!(run(99, false), 1);
        assert_eq!(run(100, true), 1);
        assert_eq!(run(123, true), 1);
        assert_eq!(run(124, true), 2);
        let text = fs::read_to_string(log(&state)).unwrap();
        assert_eq!(text.lines().count(), 103);
        assert!(text.contains("  Nothing to remove\n"));
        assert!(text.contains("  Problem · Botmop can't read Codex's chats\n"));
    }
    #[test]
    #[ignore = "changes the jobs of this computer, so only GitHub's own machines run it"]
    fn the_real_system_starts_the_job_and_removes_it() {
        let hosted = env::var("RUNNER_ENVIRONMENT").is_ok_and(|v| v == "github-hosted");
        assert!(hosted, "only for a computer that is thrown away");
        let c = Computer::new();
        let (system, state) = (Scheduler::here().unwrap(), c.state());
        assert_ne!(system.kind, Kind::Cron);
        let ran = c.dir.join("ran");
        let script = format!("#!/bin/sh\necho \"$1 $BOTMOP_JOB\" >>'{}'\n", ran.display());
        fs::write(c.program(), script).unwrap();
        fs::set_permissions(c.program(), Permissions::from_mode(0o755)).unwrap();
        for minute in [None, Some(7)] {
            let job = system.install(&state, c.program(), minute).unwrap();
            assert!(minute.is_none_or(|minute| minute == job.minute));
            assert_eq!(system.trouble(&state), None);
            // launchd starts it right away. A timer waits for its minute.
            if system.kind == Kind::Systemd {
                call("systemctl", &["--user", "start", "botmop.service"]).unwrap();
            }
            for _ in 0..240 {
                if ran.exists() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            // The timer can start it too, when its minute is now.
            let text = fs::read_to_string(&ran).unwrap();
            let right = !text.is_empty() && text.lines().all(|line| line == "run 1");
            assert!(right, "{text:?} at minute {}", job.minute);
            fs::remove_file(&ran).unwrap();
        }
        system.remove(&state).unwrap();
        assert!(!system.on());
        if system.kind == Kind::Systemd {
            // An install that fails halfway leaves nothing behind, not even
            // the link that starts the timer after the next login.
            let refuse = |program: &str, args: &[&str]| {
                ensure!(!args.contains(&"restart"), "not allowed");
                call(program, args)
            };
            let folder = system.folder();
            let link = folder.join("timers.target.wants").join(TIMER);
            let refusing = Scheduler::new(system.kind, folder.clone(), Box::new(refuse));
            refusing.install(&state, c.program(), None).unwrap_err();
            assert!(disk::vacant(&link) && disk::vacant(&folder.join(TIMER)));
            assert!(!system.on() && !system.stays());
            // One whose files someone deleted still stops.
            system.install(&state, c.program(), None).unwrap();
            assert!(!disk::vacant(&link));
            for name in ["botmop.service", TIMER] {
                fs::remove_file(folder.join(name)).unwrap();
            }
            assert!(system.on());
            system.remove(&state).unwrap();
            assert!(!system.on() && disk::vacant(&link));
        }
        let missing = "The background job is missing.";
        assert_eq!(system.trouble(&state).as_deref(), Some(missing));
        system.remove(&state).unwrap();
    }
    #[test]
    fn a_system_that_refuses_the_job_is_reported() {
        let c = Computer::new();
        c.on.lock().unwrap().1 = true;
        let e = c
            .system(Kind::Launchd)
            .install(&c.state(), c.program(), None);
        let e = format!("{:#}", e.unwrap_err());
        assert!(e.contains("System Settings"), "{e}");
        let e = c
            .system(Kind::Systemd)
            .install(&c.state(), c.program(), None);
        assert!(e.is_err());
        assert!(c.system(Kind::Systemd).trouble(&c.state()).is_some());
        // It took the timer before it refused to start it.
        let asked = c.asked.lock().unwrap().clone();
        assert!(asked.contains(&"systemctl --user enable botmop.timer".to_string()));
        assert!(!*c.stays.lock().unwrap() && c.files().is_empty());
    }
    #[test]
    fn a_job_stays_known_while_systemd_does_not_answer() {
        let c = Computer::new();
        let state = c.state();
        let (system, silent) = (c.system(Kind::Systemd), c.system(Kind::Cron));
        let job = system.install(&state, c.program(), None).unwrap();
        for e in [
            silent.remove(&state).unwrap_err(),
            silent.install(&state, c.program(), None).unwrap_err(),
        ] {
            assert!(e.to_string().contains("systemd doesn't answer"), "{e}");
        }
        assert_eq!(Job::load(&state).as_ref(), Some(&job));
        assert_eq!(c.files().len(), 2);
        // The setting goes off all the same, and says what is left.
        let mut j = Journal::open(state.clone()).unwrap();
        turn_on(&mut j, setting(NOW), &BTreeSet::new(), c.program(), &system).unwrap();
        let e = turn_off(&mut j, NOW, &silent).unwrap_err().to_string();
        assert!(e.starts_with("Automatic cleanup is off, but"), "{e}");
        assert!(j.data.auto.is_none() && c.files().len() == 2);
        turn_off(&mut j, NOW, &system).unwrap();
        assert!(c.files().is_empty() && Job::load(&state).is_none());
        drop(j);

        // A system that stays without it, once someone deleted the files.
        system.install(&state, c.program(), None).unwrap();
        for name in c.files() {
            fs::remove_file(c.jobs().join(name)).unwrap();
        }
        silent.remove(&state).unwrap();
        assert!(Job::load(&state).is_none());
    }
    #[test]
    fn a_job_that_another_state_folder_set_up_since_stays() {
        for kind in [Kind::Launchd, Kind::Systemd] {
            let c = Computer::new();
            let system = c.system(kind);
            let job = |home: Option<&str>| {
                let mut job = Job::new(kind, c.program(), 5);
                job.env.remove("XDG_STATE_HOME");
                let home = home.map(|home| ("XDG_STATE_HOME".to_string(), home.to_string()));
                job.env.extend(home);
                job
            };
            let homes = [None, Some("/data/a & 100%"), Some("/data/b")];
            for (first, second) in [(0, 1), (1, 2), (2, 0)] {
                let states = [c.dir.join("one"), c.dir.join("two")];
                system.start(&states[0], job(homes[first])).unwrap();
                system.start(&states[1], job(homes[second])).unwrap();
                system.remove(&states[0]).unwrap();
                assert!(Job::load(&states[0]).is_none());
                assert_eq!(system.compare(&states[1], |_| None), None, "{kind:?}");
                system.remove(&states[1]).unwrap();
                assert!(c.files().is_empty() && !c.on.lock().unwrap().0);
            }
        }
    }
    #[test]
    fn two_state_folders_change_the_job_one_after_the_other() {
        let c = Computer::new();
        let system = c.system(Kind::Systemd);
        system.install(&c.state(), c.program(), None).unwrap();
        let turn = Check::turn(&c.jobs()).unwrap();
        std::thread::scope(|scope| {
            let removal = scope.spawn(|| system.remove(&c.state()));
            std::thread::sleep(Duration::from_millis(50));
            assert!(!removal.is_finished() && !c.files().is_empty());
            drop(turn);
            removal.join().unwrap().unwrap();
        });
        assert!(c.files().is_empty());
    }
    #[test]
    fn a_folder_for_jobs_can_be_a_link() {
        let c = Computer::new();
        fs::create_dir_all(c.dir.join("dotfiles/jobs")).unwrap();
        symlink("dotfiles/jobs", c.jobs()).unwrap();
        for kind in [Kind::Launchd, Kind::Systemd] {
            let system = c.system(kind);
            system.install(&c.state(), c.program(), None).unwrap();
            assert_eq!(system.trouble(&c.state()), None);
            system.remove(&c.state()).unwrap();
            assert!(c.files().is_empty() && c.jobs().is_symlink());
        }
    }
    #[test]
    fn one_run_at_a_time_goes_on_from_the_last_check() {
        let c = Computer::new();
        let state = c.state();
        let turn = Check::turn(&state).unwrap();
        let next = std::thread::spawn(move || drop(Check::turn(&state).unwrap()));
        std::thread::sleep(Duration::from_millis(50));
        assert!(!next.is_finished());
        drop(turn);
        next.join().unwrap();
    }
    #[test]
    fn a_job_file_that_someone_else_keeps_stays_as_it_was() {
        let c = Computer::new();
        let mine = c.dir.join("dotfiles.plist");
        fs::write(&mine, "my own job").unwrap();
        fs::create_dir(c.jobs()).unwrap();
        let file = c.jobs().join("dev.botmop.hourly.plist");
        symlink(&mine, &file).unwrap();
        let system = c.system(Kind::Launchd);
        // One that the system refuses leaves the link, and a file that isn't
        // text, as they were.
        let other = c.jobs().join("botmop.service");
        fs::write(&other, b"\xff\0binary").unwrap();
        c.on.lock().unwrap().1 = true;
        assert!(system.install(&c.state(), c.program(), None).is_err());
        assert_eq!(fs::read_link(&file).unwrap(), mine);
        let systemd = c.system(Kind::Systemd);
        assert!(systemd.install(&c.state(), c.program(), None).is_err());
        assert_eq!(fs::read(&other).unwrap(), b"\xff\0binary");
        assert_eq!(c.files(), ["botmop.service", "dev.botmop.hourly.plist"]);
        c.on.lock().unwrap().1 = false;
        system.install(&c.state(), c.program(), None).unwrap();
        assert_eq!(fs::read_to_string(&mine).unwrap(), "my own job");
        assert!(!file.is_symlink());
        let kept = c.state().join("replaced-dev.botmop.hourly.plist.json");
        assert!(fs::read_to_string(&kept).unwrap().contains("my own job"));
        // One that the system refuses leaves an earlier job as it was.
        let old = fs::read_to_string(&file).unwrap();
        c.on.lock().unwrap().1 = true;
        assert!(system.install(&c.state(), c.program(), Some(70)).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), old);
        c.on.lock().unwrap().1 = false;
        // Its own earlier file is nobody's work.
        fs::remove_file(&kept).unwrap();
        system.install(&c.state(), c.program(), Some(5)).unwrap();
        assert!(!kept.exists());
        system.remove(&c.state()).unwrap();
        assert!(mine.exists());
    }
    #[test]
    fn a_job_keeps_the_folders_that_the_terminal_uses() {
        let c = Computer::new();
        let tools = c.dir.join("tools");
        fs::create_dir(&tools).unwrap();
        fs::write(tools.join("gh"), "").unwrap();
        let path = format!("relative:{}:/usr/bin", tools.display());
        let get = |key: &str| match key {
            "CODEX_HOME" => Some("/data/100% codex".to_string()),
            "CLAUDE_CONFIG_DIR" => Some("claude".to_string()),
            "PATH" => Some(path.clone()),
            _ => None,
        };
        let env = environment(Kind::Systemd, get);
        assert_eq!(env["CODEX_HOME"], "/data/100% codex");
        // A relative folder would lead somewhere else in the background.
        assert!(!env.contains_key("CLAUDE_CONFIG_DIR"));
        let has_gh = |dir: &str| Path::new(dir).join("gh").is_file();
        let usual = "/usr/local/bin:/usr/bin:/bin:/home/linuxbrew/.linuxbrew/bin";
        assert!(env["PATH"].starts_with(usual));
        if !usual.split(':').any(has_gh) {
            assert!(env["PATH"].ends_with(tools.to_str().unwrap()), "{env:?}");
        }
        let job = Job {
            kind: Kind::Systemd,
            program: "/opt/a b/botmop".into(),
            minute: 7,
            env,
            tried: None,
        };
        let files = job.files().unwrap();
        assert!(
            files[0]
                .1
                .contains("Environment=\"CODEX_HOME=/data/100%% codex\"\n")
        );
        assert!(files[0].1.contains("ExecStart=\"/opt/a b/botmop\" run\n"));
        assert!(files[1].1.contains("OnCalendar=*:07\n"));
        assert!(
            job.cron()
                .starts_with("7 * * * * BOTMOP_JOB='1' CODEX_HOME='/data/100\\% codex'")
        );
        // An agent that moved its folder needs a new job.
        let system = c.system(Kind::Systemd);
        let job = Job {
            program: c.program(),
            ..job
        };
        system.start(&c.state(), job).unwrap();
        assert_eq!(system.compare(&c.state(), |_| None), None);
        assert_eq!(system.compare(&c.state(), get), None);
        let moved = system.compare(&c.state(), |key| {
            (key == "CODEX_HOME").then(|| "/other".into())
        });
        assert!(moved.unwrap().contains("Codex"));
        for odd in ["/a\nb/botmop", "/a\"b/botmop", "/a$b/botmop"] {
            let job = Job {
                program: odd.into(),
                ..Job::load(&c.state()).unwrap()
            };
            assert!(system.start(&c.state(), job).is_err(), "{odd}");
        }
    }
    #[test]
    fn a_job_starts_a_program_that_stays_after_an_upgrade() {
        let c = Computer::new();
        let home = c.dir.join("home");
        let brew = c.dir.join("brew");
        let versioned = brew.join("Cellar/botmop/0.3.9/bin/botmop");
        for dir in [versioned.parent().unwrap(), &brew.join("bin"), &home] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(&versioned, "").unwrap();
        let find = |exe: &Path, path: &str| lasting(exe, OsStr::new(path), &home, &[]);
        // Linux names the file itself, not the link that started it.
        let e = find(&versioned, "").unwrap_err().to_string();
        assert!(e.contains("next version replaces"), "{e}");
        let link = brew.join("bin/botmop");
        symlink(&versioned, &link).unwrap();
        assert_eq!(find(&versioned, "").unwrap(), link);
        assert_eq!(find(&link, "").unwrap(), link);
        // A program with no links is where it is.
        assert_eq!(find(&c.program(), "").unwrap(), c.program());
        // A link elsewhere doesn't keep a build or a download.
        for (folder, why) in [
            ("home/Downloads", "downloaded"),
            ("app/target/release", "a build folder"),
        ] {
            let exe = c.dir.join(folder).join("botmop");
            fs::create_dir_all(exe.parent().unwrap()).unwrap();
            fs::write(&exe, folder).unwrap();
            let e = find(&exe, "").unwrap_err().to_string();
            assert!(e.contains(why) && e.contains("Homebrew"), "{e}");
            let bin = c.dir.join(folder.replace('/', "-"));
            fs::create_dir(&bin).unwrap();
            symlink(&exe, bin.join("botmop")).unwrap();
            let e = find(&exe, bin.to_str().unwrap()).unwrap_err().to_string();
            assert!(e.contains(why), "{e}");
        }
        let temporary = |path: &str| passing(Path::new(path), &home, &TEMPORARY).is_some();
        assert!(temporary("/tmp/botmop") && temporary("/private/var/folders/a/T/botmop"));
        assert!(!temporary("/usr/local/bin/botmop"));
        // Another Botmop on the way there is another program.
        let e = find(&versioned, c.dir.join("bin").to_str().unwrap());
        assert_eq!(e.unwrap(), link);
    }
    #[test]
    fn the_log_drops_its_older_half() {
        let c = Computer::new();
        let state = c.state();
        for i in 0..40 {
            let lines = vec![format!("run {i} {}\u{7}", "x".repeat(10_000)); 2];
            note(&state, 1_766_400_000, &lines).unwrap();
            assert!(fs::metadata(log(&state)).unwrap().len() < 2 * LOG_LIMIT as u64);
        }
        let text = fs::read_to_string(log(&state)).unwrap();
        assert!(text.len() < LOG_LIMIT && !text.contains('\u{7}'));
        assert!(text.contains("run 39 ") && !text.contains("run 0 "));
        assert!(text.lines().all(|line| line.starts_with("2025-12-2")));
    }
}
