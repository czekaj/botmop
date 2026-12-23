//! The session hooks that an earlier setup had people add to Claude Code and
//! Codex. Automatic cleanup reads the agents' own records instead. This
//! removes only entries that run `botmop hook`, and leaves the order and
//! formatting of everything else alone.
use crate::{
    disk, git,
    journal::{self, Journal},
};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    env, fs,
    io::Write,
    ops::Range,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

/// Where both agents keep their settings.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub claude: Option<PathBuf>,
    pub codex: Option<PathBuf>,
}
impl Settings {
    /// Those of this user.
    pub fn here() -> Self {
        let home = |variable: &str, name: &str| {
            let set = env::var_os(variable).filter(|p| !p.is_empty());
            set.map(PathBuf::from)
                .or_else(|| Some(env::home_dir()?.join(name)))
        };
        Self {
            claude: home("CLAUDE_CONFIG_DIR", ".claude"),
            codex: home("CODEX_HOME", ".codex"),
        }
    }
    /// The files that can have hooks for every project.
    fn files(&self) -> Vec<(&'static str, PathBuf)> {
        let claude = self.claude.iter();
        let claude = claude.map(|dir| ("Claude Code", dir.join("settings.json")));
        let codex = self.codex.iter();
        let codex = codex.flat_map(|dir| ["hooks.json", "config.toml"].map(|f| dir.join(f)));
        claude.chain(codex.map(|file| ("Codex", file))).collect()
    }
    /// Look for Botmop's hooks without changing anything.
    pub fn find(&self) -> Vec<Hooks> {
        let files = self.files().into_iter();
        files
            .filter_map(|(agent, path)| look(agent, path))
            .collect()
    }
}

/// Botmop's hooks in one settings file.
#[derive(Debug, Clone)]
pub struct Hooks {
    pub agent: &'static str,
    /// The file as the agent names it. It can be a link.
    pub path: PathBuf,
    /// The lines to delete, from the first to the last one of each entry.
    pub lines: Vec<(usize, usize)>,
    /// How to remove them, or why Botmop leaves the file alone.
    pub edit: Result<Edit, String>,
}
/// The file without Botmop's hooks.
#[derive(Debug, Clone)]
pub struct Edit {
    /// The file itself, wherever a link leads.
    file: PathBuf,
    old: String,
    new: String,
}
/// Settings are a few kilobytes.
const LIMIT: u64 = 4 * 1024 * 1024;
pub const CHANGED: &str = "it changed meanwhile";

fn look(agent: &'static str, path: PathBuf) -> Option<Hooks> {
    // Without a file, or behind a link to nothing, there are no hooks.
    let file = path.canonicalize().ok()?;
    let found = |lines, edit| {
        Some(Hooks {
            agent,
            path: path.clone(),
            lines,
            edit,
        })
    };
    let read = disk::read(&file, LIMIT).map(String::from_utf8);
    let Ok(Ok(old)) = read else {
        return found(vec![], Err("Botmop can't read it".into()));
    };
    let json = path.extension().is_some_and(|e| e == "json");
    let parsed = json.then(|| serde_json::from_str::<Value>(&old));
    let Some(Ok(mut value)) = parsed else {
        let lines = mentions(&old);
        let why = match json {
            true => "it isn't valid JSON",
            false => "Botmop doesn't edit this kind of file",
        };
        return (!lines.is_empty()).then(|| found(lines, Err(why.into())))?;
    };
    let entries = entries(&old);
    if entries.is_empty() {
        // Someone may run it in a way of their own, such as in a script.
        let lines = mentions(&old);
        let why = "Botmop didn't write this entry";
        return (!lines.is_empty()).then(|| found(lines, Err(why.into())))?;
    }
    let line = |at: usize| old[..at].matches('\n').count() + 1;
    let lines = entries.iter().map(|e| (line(e.start), line(e.end)));
    let lines = lines.collect::<Vec<_>>();
    let mut new = old.clone();
    while let Some(less) = without_one(&new) {
        new = less;
    }
    drop_ours(&mut value);
    // The rest has to mean exactly what it did before.
    let same = serde_json::from_str::<Value>(&new).is_ok_and(|new| new == value);
    let edit = match same && mentions(&new).is_empty() {
        true => writable(&file).map(|_| Edit { file, old, new }),
        false => Err("Botmop can't tell its entries apart".into()),
    };
    found(lines, edit)
}
fn writable(file: &Path) -> Result<(), String> {
    let m = file.metadata().map_err(|e| e.to_string())?;
    if m.uid() != disk::uid() {
        return Err("it belongs to someone else".into());
    }
    if m.mode() & 0o200 == 0 {
        return Err("it's read-only".into());
    }
    if m.nlink() != 1 {
        return Err("the file has a second name".into());
    }
    Ok(())
}
/// The lines that seem to run `botmop hook`.
fn mentions(text: &str) -> Vec<(usize, usize)> {
    let lines = text.lines().enumerate();
    let plain = |line: &str| line.replace(['"', '\'', '\\', ','], " ");
    let runs = |line: &str| {
        let line = plain(line);
        let words = line.split_whitespace().collect::<Vec<_>>();
        let program = |word: &str| Path::new(word).file_name().is_some_and(|n| n == "botmop");
        words.windows(2).any(|w| program(w[0]) && w[1] == "hook")
    };
    let found = lines.filter(|(_, line)| runs(line));
    found.map(|(i, _)| (i + 1, i + 1)).collect()
}
/// Whether this entry runs `botmop hook` and nothing else.
fn ours(entry: &Value) -> bool {
    let Some(command) = entry["command"].as_str().map(str::trim) else {
        return false;
    };
    let args = entry["args"].as_array().filter(|a| !a.is_empty());
    let program = match args {
        // The program and its arguments, without a shell.
        Some(args) => return args[..] == ["hook"] && names_botmop(command),
        None => match command.strip_suffix("hook") {
            Some(rest) if rest.ends_with([' ', '\t']) => rest.trim_end(),
            _ => return false,
        },
    };
    for quote in ['"', '\''] {
        let inner = program.strip_prefix(quote);
        if let Some(inner) = inner.and_then(|p| p.strip_suffix(quote)) {
            return !inner.contains([quote, '\n', '`', '\\'])
                && !inner.contains("$(")
                && names_botmop(inner);
        }
    }
    let plain = program.replace("\\ ", "_");
    !plain.contains(|c: char| c.is_whitespace() || ";&|<>()`\"'\\=".contains(c))
        && names_botmop(&plain)
}
fn names_botmop(program: &str) -> bool {
    Path::new(program)
        .file_name()
        .is_some_and(|name| name == "botmop")
}

/// Take Botmop's entries out of settings that were read, together with the
/// lists that this leaves empty.
fn drop_ours(settings: &mut Value) {
    let Some(events) = settings["hooks"].as_object_mut() else {
        return;
    };
    let mut any = false;
    events.retain(|_, groups| {
        let Some(groups) = groups.as_array_mut() else {
            return true;
        };
        let mut fewer = false;
        groups.retain_mut(|group| {
            let Some(entries) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                return true;
            };
            let before = entries.len();
            entries.retain(|e| !ours(e));
            let changed = entries.len() < before;
            fewer |= changed;
            !(changed && entries.is_empty())
        });
        any |= fewer;
        !(fewer && groups.is_empty())
    });
    if any
        && events.is_empty()
        && let Some(settings) = settings.as_object_mut()
    {
        settings.remove("hooks");
    }
}

/// One member of an object or item of an array, in text that is valid JSON.
struct Part {
    /// Empty for an item.
    key: String,
    whole: Range<usize>,
    value: Range<usize>,
}
fn skip_space(b: &[u8], mut i: usize) -> usize {
    while b.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    i
}
/// Where the value that starts at `i` ends.
fn end(b: &[u8], mut i: usize) -> usize {
    let mut depth = 0;
    while let Some(c) = b.get(i) {
        match c {
            b'"' => {
                i += 1;
                while b.get(i).is_some_and(|c| *c != b'"') {
                    i += if b[i] == b'\\' { 2 } else { 1 };
                }
                if depth == 0 {
                    return i + 1;
                }
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' if depth <= 1 => return i + depth,
            b'}' | b']' => depth -= 1,
            b',' if depth == 0 => return i,
            c if depth == 0 && c.is_ascii_whitespace() => return i,
            _ => {}
        }
        i += 1;
    }
    b.len()
}
/// The parts of the object or array at `at`. Any other value has none.
fn parts(text: &str, at: Range<usize>) -> Vec<Part> {
    let b = &text.as_bytes()[..at.end];
    let object = match b.get(at.start) {
        Some(b'{') => true,
        Some(b'[') => false,
        _ => return vec![],
    };
    let mut all = vec![];
    let mut i = skip_space(b, at.start + 1);
    while b.get(i).is_some_and(|c| !b"}]".contains(c)) {
        let start = i;
        let mut key = String::new();
        if object {
            let stop = end(b, i);
            key = serde_json::from_str(&text[i..stop]).unwrap_or_default();
            // Past the colon.
            i = skip_space(b, skip_space(b, stop) + 1);
        }
        let stop = end(b, i);
        all.push(Part {
            key,
            whole: start..stop,
            value: i..stop,
        });
        i = skip_space(b, stop);
        if b.get(i) == Some(&b',') {
            i = skip_space(b, i + 1);
        }
    }
    all
}
fn root(text: &str) -> Range<usize> {
    let start = skip_space(text.as_bytes(), 0);
    start..end(text.as_bytes(), start)
}
/// Every entry that is Botmop's, with the lists around it from the outside in.
fn walk(text: &str, mut each: impl FnMut(&[(&Range<usize>, &[Part], usize)]) -> bool) {
    let top = root(text);
    let settings = parts(text, top.clone());
    for (s, hooks) in settings
        .iter()
        .enumerate()
        .filter(|(_, p)| p.key == "hooks")
    {
        let events = parts(text, hooks.value.clone());
        for (e, event) in events.iter().enumerate() {
            let groups = parts(text, event.value.clone());
            for (g, group) in groups.iter().enumerate() {
                let members = parts(text, group.value.clone());
                for list in members.iter().filter(|p| p.key == "hooks") {
                    let entries = parts(text, list.value.clone());
                    for (i, entry) in entries.iter().enumerate() {
                        let value = serde_json::from_str(&text[entry.value.clone()]);
                        if value.is_ok_and(|v| ours(&v))
                            && !each(&[
                                (&top, &settings, s),
                                (&hooks.value, &events, e),
                                (&event.value, &groups, g),
                                (&list.value, &entries, i),
                            ])
                        {
                            return;
                        }
                    }
                }
            }
        }
    }
}
fn entries(text: &str) -> Vec<Range<usize>> {
    let mut all = vec![];
    walk(text, |path| {
        let (_, entries, i) = path[3];
        all.push(entries[i].whole.clone());
        true
    });
    all
}
/// The text without the first of Botmop's entries. A list that would be empty
/// goes as a whole.
fn without_one(text: &str) -> Option<String> {
    let mut new = None;
    walk(text, |path| {
        let level = path.iter().rposition(|(_, all, _)| all.len() > 1);
        let (outer, all, i) = path[level.unwrap_or(0)];
        let cut = match (all.get(i + 1), i.checked_sub(1)) {
            (Some(next), _) => all[i].whole.start..next.whole.start,
            (None, Some(before)) => all[before].whole.end..all[i].whole.end,
            (None, None) => outer.start + 1..outer.end - 1,
        };
        new = Some(format!("{}{}", &text[..cut.start], &text[cut.end..]));
        false
    });
    new
}

impl Hooks {
    /// The name of the copy that Botmop keeps of the file.
    fn copy(&self) -> &'static str {
        match self.agent {
            "Codex" => journal::CODEX_COPY,
            _ => journal::CLAUDE_COPY,
        }
    }
    /// The same file as it is now, unless its hooks are gone.
    pub fn again(&self) -> Option<Self> {
        look(self.agent, self.path.clone())
    }
    /// Remove them, unless the file changed since. Returns the repository that
    /// has the file, because someone has a change to commit there now.
    pub fn remove(&self, j: &Journal) -> Result<Option<PathBuf>> {
        self.remove_with(j, |_| ())
    }
    /// `before` hears of each time that two files are about to trade places.
    fn remove_with(&self, j: &Journal, before: impl Fn(usize)) -> Result<Option<PathBuf>> {
        let Edit { file, old, new } = match &self.edit {
            Ok(edit) => edit,
            Err(why) => bail!("{why}"),
        };
        let now = |path: &Path| disk::read(path, LIMIT).is_ok_and(|text| text == old.as_bytes());
        ensure!(self.path.canonicalize()? == *file && now(file), CHANGED);
        writable(file).map_err(anyhow::Error::msg)?;
        j.keep_text(self.copy(), old)?;
        let folder = file.parent().context("no folder")?;
        let mut next = tempfile::NamedTempFile::new_in(folder)?;
        next.write_all(new.as_bytes())?;
        next.as_file()
            .set_permissions(file.metadata()?.permissions())?;
        next.as_file().sync_all()?;
        before(0);
        // Trading places shows what was there at that moment, so a change by
        // the agent can't get lost.
        disk::swap(next.path(), file)?;
        if !now(next.path()) {
            if let Err(e) = give_back(next.path(), file, new, before) {
                // A version of the agent's is only there now.
                let (_, path) = next.keep()?;
                bail!(
                    "{CHANGED}. One version is in {}, because it couldn't go back: {e:#}",
                    path.display()
                );
            }
            bail!(CHANGED);
        }
        // An agent that had the file open can still write to it. So this file
        // becomes the copy, and nothing is deleted.
        j.keep_file(self.copy(), next);
        fs::File::open(folder)?.sync_all()?;
        Ok(tracked(file))
    }
}
/// Put the agent's version back in its place. This brings out what Botmop put
/// there. Anything else is a newer version of the agent's, which goes back.
fn give_back(next: &Path, file: &Path, ours: &str, before: impl Fn(usize)) -> Result<()> {
    let mut last = ours.as_bytes().to_vec();
    for n in 1..=5 {
        let theirs = disk::read(next, LIMIT)?;
        before(n);
        disk::swap(next, file)?;
        if disk::read(next, LIMIT)? == last {
            return Ok(());
        }
        last = theirs;
    }
    bail!("it keeps changing")
}
/// The repository that has this file.
fn tracked(file: &Path) -> Option<PathBuf> {
    let folder = file.parent()?;
    let top = git::run(folder, &["rev-parse", "--show-toplevel"]).ok()?;
    let name = file.to_str()?;
    git::run(folder, &["ls-files", "--error-unmatch", "--", name]).ok()?;
    Some(top.trim_end_matches('\n').into())
}

#[cfg(test)]
#[allow(clippy::disallowed_methods)]
mod tests {
    use super::*;
    use crate::disposable;
    use std::os::unix::fs::{PermissionsExt, symlink};

    /// Settings with hooks of Botmop, of others and of both in one group.
    const MIXED: &str = r#"{
  "model": "opus",
  "hooks": {
    "SessionStart": [
      {
        "matcher": "",
        "hooks": [
          { "type": "command", "command": "/opt/homebrew/bin/botmop hook" },
          {"type":"command","command":"say \"hi, }] botmop\""}
        ]
      }
    ],
    "SessionEnd": [
      { "hooks": [ { "type": "command", "command": "/opt/homebrew/bin/botmop hook", "timeout": 5 } ] }
    ],
    "Stop": []
  },
  "env": { "A": "1" }
}
"#;
    const LEFT: &str = r#"{
  "model": "opus",
  "hooks": {
    "SessionStart": [
      {
        "matcher": "",
        "hooks": [
          {"type":"command","command":"say \"hi, }] botmop\""}
        ]
      }
    ],
    "Stop": []
  },
  "env": { "A": "1" }
}
"#;
    struct Home {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        j: Journal,
    }
    impl Home {
        fn new() -> Self {
            let tmp = disposable::folder().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            for dir in ["claude", "codex"] {
                fs::create_dir(root.join(dir)).unwrap();
            }
            let j = Journal::open(root.join("state")).unwrap();
            Self { _tmp: tmp, root, j }
        }
        fn write(&self, name: &str, text: &str) -> PathBuf {
            let path = self.root.join(name);
            fs::write(&path, text).unwrap();
            path
        }
        fn find(&self) -> Vec<Hooks> {
            let settings = Settings {
                claude: Some(self.root.join("claude")),
                codex: Some(self.root.join("codex")),
            };
            settings.find()
        }
        fn read(&self, name: &str) -> String {
            fs::read_to_string(self.root.join(name)).unwrap()
        }
        fn git(&self, args: &[&str]) {
            let mut git = std::process::Command::new("git");
            let git = git.args(args).current_dir(self.root.join("dotfiles"));
            assert!(git.output().unwrap().status.success(), "{args:?}");
        }
    }

    #[test]
    fn only_botmops_entries_go_and_the_rest_keeps_its_form() {
        let h = Home::new();
        let path = h.write("claude/settings.json", MIXED);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let found = h.find();
        assert_eq!(found.len(), 1);
        assert!(found[0].agent == "Claude Code" && found[0].path == path);
        assert_eq!(found[0].lines, [(8, 8), (14, 14)]);
        // Looking changes nothing.
        assert_eq!(h.read("claude/settings.json"), MIXED);
        assert_eq!(found[0].remove(&h.j).unwrap(), None);
        assert_eq!(h.read("claude/settings.json"), LEFT);
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o640);
        // The copy is private, and nothing else is left in the folder.
        let copy = h.root.join("state").join(journal::CLAUDE_COPY);
        assert_eq!(fs::read_to_string(&copy).unwrap(), MIXED);
        assert_eq!(copy.metadata().unwrap().mode() & 0o777, 0o600);
        assert_eq!(fs::read_dir(h.root.join("claude")).unwrap().count(), 1);
        assert!(h.find().is_empty());
    }

    #[test]
    fn lists_that_end_up_empty_go_too() {
        let entry = r#"{"type":"command","command":"botmop hook"}"#;
        let other = r#"{"type":"command","command":"other"}"#;
        let on = |event: &str, all: &str| format!(r#""{event}": [{{"hooks": [{all}]}}]"#);
        let all = [
            // Nothing but Botmop's hooks.
            (
                format!("{{\n  \"hooks\": {{{}}}\n}}\n", on("SessionStart", entry)),
                "{}\n".into(),
            ),
            // With a setting before it.
            (
                format!(
                    "{{\"a\": [1, 2],\n \"hooks\": {{{}, {}}}}}",
                    on("SessionStart", entry),
                    on("SessionEnd", entry)
                ),
                "{\"a\": [1, 2]}".into(),
            ),
            // Last in its list, twice in a row.
            (
                format!(
                    "{{\"hooks\": {{{}}}}}",
                    on("Stop", &format!("{other}, {entry}, {entry}"))
                ),
                format!("{{\"hooks\": {{{}}}}}", on("Stop", other)),
            ),
        ];
        for (before, after) in all {
            let h = Home::new();
            h.write("codex/hooks.json", &before);
            let found = h.find();
            assert!(found.len() == 1 && found[0].agent == "Codex");
            found[0].remove(&h.j).unwrap();
            assert_eq!(h.read("codex/hooks.json"), after, "{before}");
        }
    }

    #[test]
    fn it_knows_its_own_command_in_each_form() {
        let entry = |command: &str| serde_json::json!({"type": "command", "command": command});
        for command in [
            "botmop hook",
            " /usr/local/bin/botmop  hook ",
            "~/.cargo/bin/botmop hook",
            "$HOME/.local/bin/botmop hook",
            "\"/Users/sam smith/bin/botmop\" hook",
            "'/Users/sam smith/bin/botmop' hook",
            "/Users/sam\\ smith/bin/botmop hook",
        ] {
            assert!(ours(&entry(command)), "{command}");
        }
        for command in [
            "botmop",
            "botmop hooks",
            "botmop status hook",
            "my-botmop hook",
            "botmop-hook",
            "echo botmop hook",
            "cat /x/botmop hook",
            "true && botmop hook",
            "botmop hook; say done",
            "\"$(which botmop)\" hook",
            "A=1/botmop hook",
            "\"/a/botmop\" \"b\" hook",
        ] {
            assert!(!ours(&entry(command)), "{command}");
        }
        let args = |all: &[&str]| serde_json::json!({"command": "/a b/botmop", "args": all});
        assert!(ours(&args(&["hook"])));
        assert!(!ours(&args(&["hook", "more"])) && !ours(&args(&["status"])));
        assert!(!ours(
            &serde_json::json!({"type": "prompt", "prompt": "botmop hook"})
        ));
    }

    #[test]
    fn a_link_stays_and_names_the_repository_behind_it() {
        let h = Home::new();
        fs::create_dir_all(h.root.join("dotfiles/claude")).unwrap();
        let file = h.write("dotfiles/claude/settings.json", MIXED);
        let link = h.root.join("claude/settings.json");
        symlink("../dotfiles/claude/settings.json", &link).unwrap();
        h.git(&["init", "-q"]);
        let found = h.find();
        assert_eq!(found[0].path, link);
        // Git doesn't have the file yet, so there is nothing to commit.
        assert_eq!(found[0].remove(&h.j).unwrap(), None);
        fs::write(&file, MIXED).unwrap();
        h.git(&["add", "."]);
        let found = h.find();
        let repo = found[0].remove(&h.j).unwrap();
        assert_eq!(repo, Some(h.root.join("dotfiles")));
        assert!(link.is_symlink());
        assert_eq!(fs::read_to_string(&file).unwrap(), LEFT);
        // A link to nothing has no hooks.
        fs::remove_file(&file).unwrap();
        assert!(h.find().is_empty());
    }

    #[test]
    fn a_file_that_changes_meanwhile_stays_as_it_is() {
        let h = Home::new();
        let path = h.write("claude/settings.json", MIXED);
        let found = h.find();
        let other = MIXED.replace("opus", "haiku");
        fs::write(&path, &other).unwrap();
        let error = found[0].remove(&h.j).unwrap_err();
        assert_eq!(error.to_string(), "it changed meanwhile");
        assert_eq!(h.read("claude/settings.json"), other);

        // The agent saves its settings in the last moment, in the same file
        // or as a new one.
        for replace in [false, true] {
            fs::write(&path, MIXED).unwrap();
            let found = h.find();
            let save = |n| {
                if n > 0 {
                    return;
                }
                if replace {
                    fs::remove_file(&path).unwrap();
                }
                fs::write(&path, &other).unwrap();
            };
            let error = found[0].remove_with(&h.j, save).unwrap_err();
            assert_eq!(error.to_string(), "it changed meanwhile");
            assert_eq!(h.read("claude/settings.json"), other);
            assert_eq!(fs::read_dir(h.root.join("claude")).unwrap().count(), 1);
        }

        // It has the file open, and writes once Botmop is done.
        fs::write(&path, MIXED).unwrap();
        let mut open = fs::OpenOptions::new().append(true).open(&path).unwrap();
        h.find()[0].remove(&h.j).unwrap();
        open.write_all(b"late").unwrap();
        assert_eq!(h.read("claude/settings.json"), LEFT);
        let copy = fs::read_to_string(h.j.dir.join(journal::CLAUDE_COPY)).unwrap();
        assert_eq!(copy, format!("{MIXED}late"));

        // It saves them once more, while its first change goes back.
        fs::write(&path, MIXED).unwrap();
        let found = h.find();
        let newest = MIXED.replace("opus", "sonnet");
        let save = |n| match n {
            0 => fs::write(&path, &other).unwrap(),
            1 => fs::write(&path, &newest).unwrap(),
            _ => {}
        };
        assert!(found[0].remove_with(&h.j, save).is_err());
        assert_eq!(h.read("claude/settings.json"), newest);
        assert_eq!(fs::read_dir(h.root.join("claude")).unwrap().count(), 1);
        // When it never stops, every version is still there.
        fs::write(&path, MIXED).unwrap();
        let found = h.find();
        let save = |n: usize| fs::write(&path, format!("{n}")).unwrap();
        let error = found[0].remove_with(&h.j, save).unwrap_err().to_string();
        assert!(error.contains("One version is in "), "{error}");
        let left = fs::read_dir(h.root.join("claude")).unwrap();
        let mut left: Vec<_> = left
            .map(|e| fs::read_to_string(e.unwrap().path()).unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["4", "5"]);
        fs::remove_dir_all(h.root.join("claude")).unwrap();
        fs::create_dir(h.root.join("claude")).unwrap();
        h.write("claude/settings.json", MIXED);

        // The link leads somewhere else now.
        let found = h.find();
        let moved = h.root.join("elsewhere.json");
        fs::rename(&path, &moved).unwrap();
        symlink(&moved, &path).unwrap();
        assert!(found[0].remove(&h.j).is_err());
        assert_eq!(fs::read_to_string(&moved).unwrap(), MIXED);
    }

    #[test]
    fn a_file_it_cannot_edit_stays_and_shows_its_lines() {
        let command = "/opt/homebrew/bin/botmop hook";
        let toml = format!(
            "model = \"x\"\n[[hooks.SessionStart.hooks]]\ntype = \"command\"\ncommand = \"{command}\"\n"
        );
        let own = MIXED.replace("command\": \"/opt", "command\": \"true && /opt");
        let comment = MIXED.replace("\"env\"", "// mine\n  \"env\"");
        let twice = MIXED.replace(
            "\"env\"",
            &format!("\"hooks\": {{\"Stop\": [{{\"hooks\": [{{\"command\": \"{command}\"}}]}}]}},\n  \"env\""),
        );
        for (name, text, why, lines) in [
            ("codex/config.toml", &toml, "this kind of file", 1),
            ("claude/settings.json", &own, "didn't write", 2),
            ("claude/settings.json", &comment, "valid JSON", 2),
            ("claude/settings.json", &twice, "apart", 3),
        ] {
            let h = Home::new();
            h.write(name, text);
            let found = h.find();
            let error = found[0].edit.as_ref().unwrap_err();
            assert!(error.contains(why), "{error}");
            assert_eq!(found[0].lines.len(), lines, "{text}");
            assert!(found[0].remove(&h.j).is_err());
            assert_eq!(&h.read(name), text);
            assert!(!h.root.join("state").join(journal::CLAUDE_COPY).exists());
        }
        // Read-only settings and a file with two names stay as well.
        let h = Home::new();
        let path = h.write("claude/settings.json", MIXED);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o444)).unwrap();
        assert_eq!(h.find()[0].edit.as_ref().unwrap_err(), "it's read-only");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        fs::hard_link(&path, h.root.join("second.json")).unwrap();
        let found = h.find();
        assert!(found[0].edit.as_ref().unwrap_err().contains("second name"));
    }

    #[test]
    fn settings_without_botmop_are_nobodys_business() {
        let h = Home::new();
        assert!(h.find().is_empty());
        h.write("claude/settings.json", "{ not json");
        h.write("codex/hooks.json", LEFT);
        h.write(
            "codex/config.toml",
            "[projects.\"/Users/sam/dev/botmop\"]\ntrust_level = \"trusted\"\n",
        );
        assert!(h.find().is_empty());
        h.write("claude/settings.json", "[1, {\"hooks\": 2}, \"\\\\\"]");
        h.write(
            "codex/hooks.json",
            "{\"hooks\": {\"Stop\": {}, \"A\": [3, {\"hooks\": 1}]}}",
        );
        assert!(h.find().is_empty());
    }
}
