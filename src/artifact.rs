//! A path is a hint for discovery. Every candidate also needs repository
//! evidence. A layout we can’t verify needs a separate choice in the browser.
use crate::{
    disk::{self, Entry, Manifest, Time},
    git::{self, Tree},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Mutex,
};

pub(crate) mod edited;
pub(crate) mod electron;
pub(crate) mod npm;
pub(crate) mod pnpm;

/// A package holds a file that npm or pnpm didn't put there.
pub(crate) const CHANGED: &str = "changed_package";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Build,
    Vite,
    Vitest,
    Npm,
    Browsers,
    Swift,
    /// One that only a newer Botmop knows. An entry about it stays in the
    /// history as it is, and nothing acts on it.
    #[serde(untagged)]
    #[value(skip)]
    Newer(Name),
}
/// What a newer Botmop calls a type of folder that this one doesn't know.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Name(&'static str);
impl<'de> Deserialize<'de> for Name {
    fn deserialize<D: serde::Deserializer<'de>>(from: D) -> std::result::Result<Self, D::Error> {
        // There are only ever a few, and each is kept once.
        static KNOWN: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
        let name = String::deserialize(from)?;
        let mut known = KNOWN.lock().unwrap_or_else(|e| e.into_inner());
        if !known.contains(name.as_str()) {
            known.insert(name.clone().leak());
        }
        Ok(Self(known.get(name.as_str()).unwrap()))
    }
}
impl Kind {
    pub fn known(self) -> bool {
        !matches!(self, Self::Newer(_))
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Build => "Site build",
            Self::Vite => "Vite cache",
            Self::Vitest => "Vitest cache",
            Self::Npm => "npm install",
            Self::Browsers => "Browsers",
            Self::Swift => "Swift build",
            Self::Newer(_) => "Newer type",
        }
    }
    pub fn download(self) -> bool {
        matches!(self, Self::Npm | Self::Browsers)
    }
    /// Whether the tool makes links of its own in the folder. Of those, only
    /// pnpm's leave it, and its check says where each one goes.
    fn links(self) -> bool {
        self.download() || self == Self::Swift
    }
    /// Whether the tool can keep a repository with this entry, at this path
    /// below the folder. SwiftPM checks each dependency out with Git and
    /// copies its repository, which has no `.git` around it. [`verify`] looks
    /// for any other one, and asks Git whether a checkout is unchanged.
    pub fn repository(self, below: &Path) -> bool {
        let checkout = below.starts_with("checkouts") && below.components().count() > 2;
        self == Self::Swift && (checkout || !below.ends_with(".git"))
    }
    pub fn at(rel: &Path) -> Option<Self> {
        let name = rel.file_name()?.to_str()?;
        if rel.ends_with("node_modules/.vitest-cache") {
            return Some(Self::Vitest);
        }
        if rel.ends_with("node_modules/.vite") || rel.ends_with(".vite-cache/deps") {
            return Some(Self::Vite);
        }
        if name.ends_with("playwright") && rel.parent()?.ends_with("node_modules/.cache") {
            return Some(Self::Browsers);
        }
        if rel
            .parent()?
            .components()
            .any(|c| c.as_os_str() == "node_modules")
        {
            return None;
        }
        match name {
            "dist" | "dist-test" => Some(Self::Build),
            "node_modules" => Some(Self::Npm),
            ".build" => Some(Self::Swift),
            _ => None,
        }
    }
}

fn json(path: &Path) -> Result<Value> {
    Ok(serde_json::from_slice(&disk::read(
        path,
        16 * 1024 * 1024,
    )?)?)
}

pub(crate) fn suspect(rel: &Path) -> bool {
    let name = rel
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_ascii_lowercase();
    let suffix = name.rsplit('.').next().unwrap_or("");
    matches!(
        suffix,
        "db" | "sqlite"
            | "sqlite3"
            | "pem"
            | "p12"
            | "pfx"
            | "key"
            | "crt"
            | "jks"
            | "keystore"
            | "mobileprovision"
            | "bak"
            | "log"
    ) || name.starts_with(".env")
        || name.starts_with(".dev.vars")
        || matches!(
            name.as_str(),
            ".git"
                | ".hg"
                | ".svn"
                | ".local"
                | ".wrangler"
                | ".npmrc"
                | ".netrc"
                | ".aws"
                | ".ssh"
                | "credentials.json"
                | "id_rsa"
                | "id_ed25519"
                | "secrets"
                | "secrets.json"
                | "test-results"
                | "coverage"
                | "playwright-report"
        )
}

/// Whether the name is one that `suspect` lists for what a test run or a
/// program reports or for a scratch folder, not for data or credentials.
pub(crate) fn report(rel: &Path) -> bool {
    let name = rel.file_name().unwrap_or_default().to_string_lossy();
    let name = name.to_ascii_lowercase();
    let folders = ["test-results", "coverage", "playwright-report", ".local"];
    let settings = [".env", ".dev.vars"].iter().any(|s| name.starts_with(s));
    folders.contains(&name.as_str()) || (name.ends_with(".log") && !settings)
}

/// The package folder that an output belongs to.
fn package(output: &Path, kind: Kind) -> Option<&Path> {
    let up = match kind {
        Kind::Build | Kind::Npm | Kind::Swift => 1,
        Kind::Vite | Kind::Vitest => 2,
        Kind::Browsers => 3,
        Kind::Newer(_) => return None,
    };
    output.ancestors().nth(up)
}

/// Only these layout mismatches can become an explicit manual choice.
/// Other errors remain blockers, as do failures inside a larger install.
#[derive(Debug)]
pub(crate) struct Review {
    pub code: &'static str,
    pub detail: String,
}
pub fn verify(t: &Tree, rel: &Path, kind: Kind) -> Result<Manifest> {
    let (manifest, review) = assess(t, rel, kind, true)?;
    if let Some(reason) = review {
        bail!(reason.code)
    }
    Ok(manifest)
}

/// Check a folder that a tool can make again. Without `reading`, some packages of
/// an install go by the dates of their files, which is enough for a look at many
/// worktrees. Nothing may go before a check that reads them.
pub(crate) fn assess(
    t: &Tree,
    rel: &Path,
    kind: Kind,
    reading: bool,
) -> Result<(Manifest, Option<Review>)> {
    ensure!(
        Kind::at(rel) == Some(kind) && !rel.is_absolute() && disk::valid_path(rel),
        "unexpected_path"
    );
    t.ignored(rel)?;
    let root = t.path.join(rel);
    ensure!(
        disk::identity(&root)?.dev == t.root_id.dev,
        "different_volume"
    );
    let mut pkg = package(&root, kind).context("missing package")?;
    if root.ends_with(".vitepress/dist") {
        // The docs folder can sit at any depth below the package that builds it.
        pkg = pkg
            .ancestors()
            .skip(1)
            .take_while(|p| p.starts_with(&t.path))
            .find(|p| json(&p.join("package.json")).is_ok_and(|v| runs(&v, "vitepress build")))
            .context("unknown_build")?;
    }
    ensure!(pkg.starts_with(&t.path), "external_package");
    let meta = if kind == Kind::Swift {
        // A Swift package describes itself in a program. Botmop never runs
        // one, so the file only has to be there and tracked.
        let described = t.tracked(&pkg.join("Package.swift"));
        ensure!(described.is_ok(), "no_swift_package");
        Value::Null
    } else {
        let file = pkg.join("package.json");
        t.tracked(&file)?;
        json(&file)?
    };
    let pnpm = (kind == Kind::Npm)
        .then(|| pnpm::Install::find(t, pkg, &root))
        .flatten();
    if kind == Kind::Npm {
        ensure!(
            pnpm.is_some() || root.join(".package-lock.json").is_file(),
            "missing_install_record"
        );
    }
    // Cleanup reads every file before it deletes one. A scan doesn't.
    let mut m = disk::outline(&root)?;
    ensure!(m.entries.iter().any(|e| !e.directory), "empty");
    ensure!(pnpm.is_some() || m.whole(), "unsafe_entry");
    // No build or install makes a repository, so one here is somebody's own,
    // however old it is. SwiftPM does keep some, and its check knows which.
    let own = |e: &Entry| git::repository(&root.join(&e.relative));
    ensure!(
        kind == Kind::Swift || !m.entries.iter().any(own),
        git::NESTED
    );
    // SwiftPM gives some of its own files names that mean local data
    // elsewhere, so its check applies this rule itself. So does pnpm, for
    // the index and folders of a store it keeps in the install. Both kinds of
    // install check where a package's sample settings are, and npm's where a
    // folder with such a name is.
    let own = |e: &Entry| match &pnpm {
        Some(p) => sample(e) || p.keeps(&root, e),
        None => kind == Kind::Npm && (sample(e) || e.directory),
    };
    ensure!(
        kind == Kind::Swift || !m.entries.iter().any(|e| suspect(&e.relative) && !own(e)),
        "sensitive_file"
    );
    let review = match &pnpm {
        Some(install) => {
            m.note = install.check(t, pkg, &root, &meta, &m, reading)?;
            None
        }
        None => {
            let review = contents(t, pkg, &root, kind, &meta, &m)?;
            if kind == Kind::Npm {
                m.note = match npm::dates(&root, &m)? {
                    npm::Later::No => None,
                    npm::Later::Perhaps => {
                        // The copy of a worktree has the packages in question, unless
                        // there are too many for that.
                        let found = edited::search(t, rel, &m.entries, false);
                        ensure!(!found.unsure, "unverified_packages");
                        Some(npm::UNSURE)
                    }
                    npm::Later::Yes => bail!(CHANGED),
                };
            }
            review
        }
    };
    Ok((m, review))
}
/// What may be somebody's own in a `node_modules` folder with these files and
/// links, and whether a copy of the worktree's local files leaves some out. A scan
/// goes without `reading` everything. The page that asks to confirm a removal
/// reads what the scan left `unread`, and the removal reads all of it again. That
/// has to find nothing that the page kept quiet about.
pub(crate) fn own(t: &Tree, install: &Path, found: &[Entry], reading: bool) -> edited::Found {
    let mut own = edited::search(t, install, found, reading);
    let modules = t.path.join(install);
    // pnpm's store confirms the files of its packages. The search looked at those
    // that are in there themselves.
    let links = modules.parent().is_some_and(|dir| !edited::hoisted(dir));
    if modules.join(".modules.yaml").is_file() && links {
        match pnpm::Install::confirm(t, &modules, found, reading) {
            Ok(pnpm::Files::Fine) => {}
            Ok(pnpm::Files::Unread) => own.unread = true,
            // One that can't be read isn't confirmed either.
            Ok(pnpm::Files::Open) | Err(_) => own.unsure = true,
        }
    }
    own
}
/// Make sure that Electron's program in an install that was set aside can still
/// be compared with its download. The cache may have lost that since.
pub(crate) fn still_confirmed(folder: &Path) -> Result<()> {
    // pnpm's store confirms the files of its packages.
    if !folder.ends_with("node_modules") || folder.join(".modules.yaml").is_file() {
        return Ok(());
    }
    electron::confirmed(folder, &disk::outline(folder)?.entries)
}
/// A file named like a sample of the settings that a package reads. It can go
/// with an install only when it is right in the folder of one of its packages.
fn sample(e: &Entry) -> bool {
    let named = [".env.sample", ".env.example"];
    let name = e.relative.file_name().and_then(|s| s.to_str());
    !e.directory && e.link.is_none() && name.is_some_and(|n| named.contains(&n))
}
fn contents(
    t: &Tree,
    pkg: &Path,
    root: &Path,
    kind: Kind,
    meta: &Value,
    m: &Manifest,
) -> Result<Option<Review>> {
    ensure!(
        kind.links() || !m.entries.iter().any(|e| e.link.is_some() || e.shared),
        "unsafe_entry"
    );
    // Every link stays inside, except one that a project keeps in an install's
    // `.cache`. A pnpm install's own check says where its links may go.
    let inside = |e: &Entry| {
        let to = e.link.as_ref();
        to.is_none_or(|to| disk::resolve(&e.relative, to).is_some())
            || kind == Kind::Npm && disk::shortcut(&e.relative)
    };
    ensure!(m.entries.iter().all(inside), "unsafe_entry");
    match kind {
        Kind::Build => return build(t, pkg, root, meta, m),
        Kind::Vite => {
            // Vitest and VitePress bring their own Vite.
            declared(t, pkg, meta, &["vite", "vitest", "vitepress"])?;
            vite(root, m)?
        }
        Kind::Vitest => {
            declared(t, pkg, meta, &["vitest"])?;
            return vitest(root, m);
        }
        Kind::Npm => installed(t, pkg, root, meta, m)?,
        Kind::Browsers => browsers(root, pkg, m)?,
        Kind::Swift => swift(t, pkg, root, m)?,
        Kind::Newer(_) => bail!("unexpected_path"),
    }
    Ok(None)
}
fn producer(meta: &Value, names: &[&str]) -> Result<()> {
    ensure!(
        ["dependencies", "devDependencies"]
            .iter()
            .any(|k| names.iter().any(|name| meta[k][name].is_string())),
        "unknown_producer"
    );
    Ok(())
}
/// The most package files read to find the one that lists a tool.
const MEMBERS: usize = 512;
/// A cache in a project of several packages sits beside the first of them,
/// while any of them can list the tool that fills it. Accept the cache when
/// its own package or one below it does. Only package files that Git tracks
/// count, and they are read, never run.
fn declared(t: &Tree, pkg: &Path, meta: &Value, names: &[&str]) -> Result<()> {
    if producer(meta, names).is_ok() {
        return Ok(());
    }
    let tracked = t.files(pkg)?;
    let member = |p: &&PathBuf| {
        p.file_name().is_some_and(|name| name == "package.json")
            && !p.components().any(|c| c.as_os_str() == "node_modules")
    };
    let lists = |p: &PathBuf| json(&t.path.join(p)).is_ok_and(|v| producer(&v, names).is_ok());
    ensure!(
        tracked.iter().filter(member).take(MEMBERS).any(lists),
        "unknown_producer"
    );
    Ok(())
}
fn runs(pkg: &Value, command: &str) -> bool {
    pkg["scripts"].as_object().is_some_and(|scripts| {
        scripts
            .values()
            .filter_map(Value::as_str)
            .any(|s| s.contains(command))
    })
}
fn build(t: &Tree, pkg: &Path, root: &Path, meta: &Value, m: &Manifest) -> Result<Option<Review>> {
    let scripts = meta["scripts"].as_object().context("no_build_script")?;
    let test = root.ends_with("dist-test");
    let named = scripts.values().filter_map(Value::as_str).any(|s| {
        (s.contains("vite build") || s.contains("vitepress build"))
            && (!test || s.contains("dist-test"))
    });
    // A wrapper script or configured outDir can hide the output name.
    // Still require the package and a compiled site.
    if !named {
        ensure!(
            runs(meta, "vite build")
                || runs(meta, "vitepress build")
                || producer(meta, &["vite", "vitepress"]).is_ok(),
            "unknown_build"
        );
    }
    let indexed = m
        .entries
        .iter()
        .any(|e| e.relative == Path::new("hashmap.json"));
    let docs = indexed && runs(meta, "vitepress build");
    let mut unclear = BTreeSet::new();
    let (unknown, run) = if docs {
        (vitepress_site(root, m, &mut unclear)?, None)
    } else {
        vite_site(root, m, &mut unclear)?
    };
    let unknown = originals(t, pkg, root, m, unknown, run)?;
    if let Some(first) = unknown.first()
        && (docs || !offline(root, meta, m, &unknown)?)
    {
        let more = match unknown.len() - 1 {
            0 => String::new(),
            n => format!(" + {n} more"),
        };
        return Ok(Some(Review {
            code: "unexpected_build_entry",
            detail: format!("Extra file · {}{more}", first.relative.display()),
        }));
    }
    loaded(root, m, &mut unclear)?;
    if let Some(file) = unclear.first() {
        return Ok(Some(Review {
            code: "unexpected_build_entry",
            detail: format!("Unreferenced asset · {file}"),
        }));
    }
    Ok((!named).then(|| Review {
        code: "unknown_build",
        detail: "Build script does not name this output".into(),
    }))
}

/// Vite and VitePress copy the `public` folder unchanged. An identical tracked
/// original stays in the worktree, so removing the copy loses nothing. Return
/// the files that are still unexplained.
///
/// A copy that differs from its tracked original was edited after the build
/// made it, or a build step wrote over it. Nothing explains it, whatever its
/// name and whenever it was written, and no later check may: a service worker
/// that lists the build's files is one such check. So every file of the
/// build with such an original is compared, not only the `unknown` ones, and
/// the first that differs ends the check. Any other file from the build's
/// own `run`, from its start to its end, needs no original. A script does: a
/// browser can run one as a service worker, so its time alone never explains
/// it.
fn originals<'a>(
    t: &Tree,
    pkg: &Path,
    root: &Path,
    m: &'a Manifest,
    mut unknown: Vec<&'a Entry>,
    run: Option<(Time, Time)>,
) -> Result<Vec<&'a Entry>> {
    // Index the tracked files by their path below a `public` folder. A build
    // can hold a hundred thousand pages, too many to compare with each file.
    let tracked = t.files(pkg)?;
    let mut files: BTreeMap<PathBuf, Vec<&Path>> = BTreeMap::new();
    let mut folders = BTreeSet::new();
    for p in &tracked {
        let parts: Vec<_> = p.components().collect();
        for (i, part) in parts.iter().enumerate() {
            if part.as_os_str() != "public" || i + 1 == parts.len() {
                continue;
            }
            let below: PathBuf = parts[i + 1..].iter().collect();
            folders.extend(below.ancestors().skip(1).map(Path::to_owned));
            files.entry(below).or_default().push(p);
        }
    }
    if files.is_empty() && unknown.is_empty() {
        return Ok(unknown);
    }
    // Whether a file is the same as one of its originals. A different size
    // settles it without reading either.
    let copied = |e: &Entry, sources: &[&Path]| {
        let size = |p: &Path| p.symlink_metadata().map(|m| m.len()).ok();
        let own = size(&root.join(&e.relative));
        let sized: Vec<_> = sources
            .iter()
            .map(|p| t.path.join(p))
            .filter(|p| own.is_some() && size(p) == own)
            .collect();
        !sized.is_empty()
            && disk::contents(root, e).is_ok_and(|own| {
                sized
                    .iter()
                    .any(|p| disk::digest(p).is_ok_and(|d| d == own))
            })
    };
    for e in m
        .entries
        .iter()
        .filter(|e| !e.directory && e.link.is_none())
    {
        if let Some(sources) = files.get(&e.relative) {
            ensure!(copied(e, sources), "unexpected_build_entry");
        }
    }
    // Removing or renaming a file changes its folder's time. A build still does
    // that in the minute after its last write, as `vite_site` says.
    let built = |e: &Entry| {
        run.is_some_and(|(start, end)| {
            let end = if e.directory { paused(end) } else { end };
            (start..=end).contains(&e.mtime)
        })
    };
    let script = |e: &Entry| {
        let ext = e.relative.extension().and_then(|s| s.to_str());
        ext.is_some_and(|ext| ["js", "mjs"].iter().any(|s| ext.eq_ignore_ascii_case(s)))
    };
    unknown.retain(|e| {
        !if e.directory {
            folders.contains(&e.relative) || built(e)
        } else {
            // A file with an original is the same as it, or the check ended
            // above.
            files.contains_key(&e.relative) || (built(e) && !script(e))
        }
    });
    Ok(unknown)
}

/// Accept the service worker that vite-plugin-pwa adds. It lists the build's
/// own files and is written after them, so a handwritten one or one from an
/// earlier build doesn't fit.
fn offline(root: &Path, meta: &Value, m: &Manifest, unknown: &[&Entry]) -> Result<bool> {
    if producer(meta, &["vite-plugin-pwa"]).is_err() {
        return Ok(false);
    }
    let read = |rel: &Path| disk::read(&root.join(rel), 64 * 1024 * 1024);
    let mut added = BTreeMap::new();
    for e in unknown {
        let name = e.relative.to_str().unwrap();
        if e.directory || name.contains('/') {
            continue;
        }
        let Ok(text) = String::from_utf8(read(&e.relative)?) else {
            continue;
        };
        added.insert(name, (text, e.mtime));
    }
    let files: BTreeMap<_, _> = m
        .entries
        .iter()
        .filter(|e| !e.directory)
        .map(|e| (e.relative.to_str().unwrap(), e.mtime))
        .collect();
    let index = String::from_utf8(read(Path::new("index.html"))?)?;
    let Some((worker, (code, end))) = added.iter().find(|(name, (code, _))| {
        let listed = precached(code);
        name.ends_with(".js")
            && listed.iter().all(|f| files.contains_key(f))
            && listed
                .iter()
                .any(|f| f.starts_with("assets/") && f.ends_with("js") && index.contains(f))
    }) else {
        return Ok(false);
    };
    ensure!(
        files
            .iter()
            .all(|(name, mtime)| added.contains_key(name) || mtime <= end),
        "later_writes"
    );
    // Extras can require review, but never excuse a later write to a
    // recognized build file.
    if added.len() != unknown.len() {
        return Ok(false);
    }
    for (name, (text, _)) in &added {
        let known = if let Some(file) = name.strip_suffix(".map") {
            let link = format!("//# sourceMappingURL={name}");
            added
                .get(file)
                .is_some_and(|(code, _)| code.trim_end().ends_with(&link))
                && serde_json::from_str::<Value>(text)
                    .is_ok_and(|v| v["version"] == 3 && v["mappings"].is_string())
        } else if *name == "registerSW.js" {
            registers(text, worker)
        } else {
            name == worker || (runtime(name, text) && code.contains(&format!("./{}", &name[..16])))
        };
        if !known {
            return Ok(false);
        }
    }
    Ok(true)
}
/// The files in a Workbox list, such as `{url:"index.html",revision:null}`.
fn precached(code: &str) -> Vec<&str> {
    code.split('{').skip(1).filter_map(listed).collect()
}
fn listed(item: &str) -> Option<&str> {
    let (mut url, mut revision) = (None, false);
    for field in item.split_once('}')?.0.split(',') {
        let (key, value) = field.split_once(':')?;
        let value = value.trim();
        let text = value.strip_prefix('"').and_then(|v| v.strip_suffix('"'));
        match key.trim().trim_matches('"') {
            "url" => url = text,
            "revision" => revision = value == "null" || text.is_some_and(|s| hex(s, 32)),
            _ => return None,
        }
    }
    url.filter(|_| revision)
}
fn hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_hexdigit())
}
/// The plugin's script does nothing but start the service worker.
fn registers(text: &str, worker: &str) -> bool {
    text.strip_prefix("if('serviceWorker' in navigator) {window.addEventListener('load', () => {navigator.serviceWorker.register('")
        .and_then(|s| s.strip_suffix("' })})}"))
        .and_then(|s| s.split_once("', { scope: '"))
        .is_some_and(|(path, scope)| {
            path.rsplit('/').next() == Some(worker) && !path.contains('\'') && !scope.contains('\'')
        })
}
/// Workbox's own code, which the service worker loads by its hashed name.
fn runtime(name: &str, text: &str) -> bool {
    name.strip_prefix("workbox-")
        .and_then(|s| s.strip_suffix(".js"))
        .is_some_and(|id| hex(id, 8))
        && text.starts_with("define(")
        && text.contains("workbox:core:")
}

/// Drop each name that another page, script or style in the build loads.
fn loaded(root: &Path, m: &Manifest, names: &mut BTreeSet<String>) -> Result<()> {
    for e in m.entries.iter().filter(|e| !e.directory) {
        if names.is_empty() {
            break;
        }
        let ext = e.relative.extension().and_then(|s| s.to_str());
        if !matches!(ext, Some("html" | "js" | "mjs" | "css")) {
            continue;
        }
        let own = e.relative.file_name().unwrap().to_str().unwrap();
        let text = disk::read(&root.join(&e.relative), 64 * 1024 * 1024)?;
        for word in String::from_utf8_lossy(&text)
            .split(|c: char| c.is_whitespace() || "/\\\"'`()<>=,?#&".contains(c))
        {
            if word != own {
                names.remove(word);
            }
        }
    }
    Ok(())
}

fn hash(s: &[u8]) -> bool {
    s.len() >= 8
        && s.iter()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(b))
}

/// Vite names files `name-hash`, where the 8-character hash can contain a
/// dash. `Some(true)` means an ordinary name could look the same.
fn vite_hash(stem: &str) -> Option<bool> {
    if stem
        .rsplit_once('-')
        .is_some_and(|(_, s)| hash(s.as_bytes()))
    {
        return Some(false);
    }
    let (name, tail) = stem
        .as_bytes()
        .split_at_checked(stem.len().checked_sub(8)?)?;
    (name.len() > 1 && name.ends_with(b"-") && hash(tail)).then_some(true)
}

/// The longest pause between two writes of one build run, in seconds.
const PAUSE: i64 = 60;
/// The end of such a pause after this write.
fn paused((seconds, nanoseconds): Time) -> Time {
    (seconds.saturating_add(PAUSE), nanoseconds)
}
/// When the build run that wrote `record` began and ended: the stretch of
/// writes around it with no pause longer than a minute. A build's own plugins
/// and the steps after it keep writing once its record is on disk, so the
/// record's time alone is not when the build ended.
///
/// Only a file that was written is such a write. A folder's time also changes
/// when a file in it is removed or renamed, which says nothing of a build
/// still writing, so it can't join a later file to the run.
fn run(m: &Manifest, record: Time) -> (Time, Time) {
    let written = m.entries.iter().filter(|e| !e.directory);
    let mut times: Vec<Time> = written.map(|e| e.mtime).collect();
    times.sort_unstable();
    let (mut start, mut end) = (record, record);
    for &time in times.iter().filter(|&&time| time > record) {
        if time > paused(end) {
            break;
        }
        end = time;
    }
    for &time in times.iter().rev().filter(|&&time| time < record) {
        if start > paused(time) {
            break;
        }
        start = time;
    }
    (start, end)
}
/// Vite's own list of what a build wrote, kept when `build.manifest` is on.
/// Returns when it was written, if every file it names is in the folder: each
/// chunk's own file, its styles and the other files it loads.
fn vite_record(root: &Path, m: &Manifest) -> Option<Time> {
    let at = Path::new(".vite/manifest.json");
    let file = |e: &&Entry| !e.directory && e.link.is_none();
    let entry = m.entries.iter().filter(file).find(|e| e.relative == at)?;
    let record = json(&root.join(at)).ok()?;
    let chunks = record.as_object().filter(|o| !o.is_empty())?;
    let files: BTreeSet<&Path> = m
        .entries
        .iter()
        .filter(file)
        .map(|e| &*e.relative)
        .collect();
    let here = |f: &Value| f.as_str().is_some_and(|f| files.contains(Path::new(f)));
    // A chunk names its own file and, in two lists, the styles and the other
    // files it loads. A list that isn't one names nothing Botmop can check.
    let all = |list: &Value| list.is_null() || list.as_array().is_some_and(|l| l.iter().all(here));
    let written =
        |chunk: &Value| here(&chunk["file"]) && all(&chunk["css"]) && all(&chunk["assets"]);
    chunks.values().all(written).then_some(entry.mtime)
}

/// The files that need another explanation, and the build run that Vite's own
/// list places them in, when the folder holds that list.
type Unexplained<'a> = (Vec<&'a Entry>, Option<(Time, Time)>);
/// Sort a Vite build's files into the ones its layout explains and the rest.
fn vite_site<'a>(
    root: &Path,
    m: &'a Manifest,
    unclear: &mut BTreeSet<String>,
) -> Result<Unexplained<'a>> {
    let index = String::from_utf8(disk::read(&root.join("index.html"), 16 * 1024 * 1024)?)?;
    let mut bundle = false;
    let mut completed = None;
    let mut unknown = vec![];
    let pages = json(&root.join("indexnow-manifest.json"))
        .ok()
        .and_then(|v| v["urls"].as_object().cloned())
        .unwrap_or_default();
    let mut routes = BTreeSet::new();
    for url in pages.keys() {
        if let Some((_, path)) = url.split_once("://").and_then(|(_, s)| s.split_once('/')) {
            routes.insert(path.trim_matches('/'));
        }
    }
    for e in &m.entries {
        let p = &e.relative;
        if p.as_os_str().is_empty() {
            continue;
        }
        let name = p.file_name().unwrap().to_str().unwrap();
        if name.starts_with('.') && name != ".vite" && name != ".well-known" {
            unknown.push(e);
            continue;
        }
        if e.directory {
            continue;
        }
        let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
        let known = match ext {
            "html" => {
                let page = p
                    .to_str()
                    .unwrap()
                    .trim_end_matches(".html")
                    .trim_end_matches("/index");
                p == Path::new("index.html") || routes.contains(page)
            }
            "js" | "mjs" | "css" | "map" | "wasm" => {
                let file = name.trim_end_matches(".map");
                let found = file
                    .rsplit_once('.')
                    .and_then(|(stem, _)| vite_hash(stem))
                    .filter(|_| p.starts_with("assets"));
                if found == Some(true) {
                    unclear.insert(file.to_owned());
                }
                bundle |= found.is_some() && matches!(ext, "js" | "mjs") && index.contains(name);
                found.is_some()
            }
            "woff" | "woff2" | "ttf" | "ico" | "png" | "jpg" | "jpeg" | "webp" | "svg" | "avif"
            | "gif" | "xml" | "webmanifest" | "br" | "gz" => true,
            "json" if p.starts_with("assets") || p.starts_with("data") => true,
            _ => matches!(
                name,
                "robots.txt" | "indexnow-manifest.json" | "manifest.json" | "sitemap.txt"
            ),
        };
        if !known {
            unknown.push(e);
        }
        if p == Path::new("indexnow-manifest.json") || p == Path::new(".vite/manifest.json") {
            let obj = json(&root.join(p))?;
            ensure!(
                obj.as_object().is_some_and(|o| !o.is_empty()),
                "invalid_build_record"
            );
            completed = Some(e.mtime);
        }
    }
    ensure!(bundle, "missing_bundle");
    // Nothing is written once the build has ended. With Vite's list that is
    // the end of the run around it, and every other record has to fall inside
    // the same run. Without the list there is no run to go by, so the record
    // itself is the last write.
    //
    // A run ends when a minute passes without a write. A step that removes or
    // renames a file in that minute changes its folder's time and is still
    // part of the run, though it doesn't keep the run going.
    let run = vite_record(root, m).map(|record| run(m, record));
    if let Some(end) = run.map(|(_, end)| end).or(completed) {
        let tidied = |e: &Entry| e.directory && run.is_some() && e.mtime <= paused(end);
        let later = |e: &Entry| e.mtime > end && !tidied(e);
        ensure!(!m.entries.iter().any(later), "later_writes");
    }
    Ok((unknown, run))
}

/// VitePress names files `name.hash` and records every page in hashmap.json,
/// which it writes after the pages. Only the sitemap comes later.
fn vitepress_site<'a>(
    root: &Path,
    m: &'a Manifest,
    unclear: &mut BTreeSet<String>,
) -> Result<Vec<&'a Entry>> {
    let record = json(&root.join("hashmap.json"))?;
    let pages = record
        .as_object()
        .filter(|o| !o.is_empty() && o.values().all(Value::is_string))
        .context("invalid_build_record")?;
    let shell = String::from_utf8(disk::read(&root.join("404.html"), 16 * 1024 * 1024)?)?;
    let mut bundle = false;
    let mut unknown = vec![];
    let mut end = (0, 0);
    for e in m.entries.iter().skip(1) {
        let p = e.relative.to_str().unwrap();
        let name = e.relative.file_name().unwrap().to_str().unwrap();
        if e.directory {
            if name.starts_with('.') {
                unknown.push(e);
            }
            continue;
        }
        let known = if let Some(page) = p.strip_suffix(".html") {
            let key = format!("{}.md", page.replace('/', "_").to_lowercase());
            p == "404.html" || pages.contains_key(&key)
        } else if e.relative.starts_with("assets") {
            let file = name.trim_end_matches(".map");
            match file
                .rsplit_once('.')
                .and_then(|(stem, _)| stem.trim_end_matches(".lean").rsplit_once('.'))
            {
                Some((page, id)) if hash(id.as_bytes()) => {
                    if pages.get(&page.to_lowercase()).and_then(Value::as_str) != Some(id) {
                        unclear.insert(file.to_owned());
                    }
                    bundle |= page == "app" && shell.contains(name);
                    true
                }
                _ => false,
            }
        } else {
            matches!(p, "hashmap.json" | "vp-icons.css" | "sitemap.xml")
        };
        if !known {
            unknown.push(e);
        }
        if p == "hashmap.json" {
            end = e.mtime;
        }
    }
    ensure!(bundle, "missing_bundle");
    ensure!(
        m.entries
            .iter()
            .filter(|e| !e.directory && e.relative != Path::new("sitemap.xml"))
            .all(|e| e.mtime <= end),
        "later_writes"
    );
    Ok(unknown)
}

/// Starts the file a tool leaves in a folder it can make again.
const CACHE_TAG: &[u8] = b"Signature: 8a477f597d28d172789f06886806bc55";
pub(crate) fn cache_tag(path: &Path) -> Result<()> {
    ensure!(tags_cache(&disk::read(path, 8192)?), "cache_signature");
    Ok(())
}
pub(crate) fn tags_cache(text: &[u8]) -> bool {
    text.starts_with(CACHE_TAG)
}
/// Vitest keeps the last run's timings inside Vite's cache, in one folder per
/// project. Return whether this entry is a results file.
fn vitest_results(root: &Path, e: &Entry, rel: &Path) -> Result<bool> {
    let parts: Vec<_> = rel.iter().filter_map(|s| s.to_str()).collect();
    let project = |s: &str| hex(s, 40);
    match parts[..] {
        [] if e.directory => Ok(false),
        [dir] if e.directory && project(dir) => Ok(false),
        ["CACHEDIR.TAG"] if !e.directory => cache_tag(&root.join(&e.relative)).map(|()| false),
        ["results.json"] if !e.directory => results(root, e),
        [dir, "results.json"] if !e.directory && project(dir) => results(root, e),
        _ => bail!("unknown_cache_file"),
    }
}
fn results(root: &Path, e: &Entry) -> Result<bool> {
    let v = json(&root.join(&e.relative))?;
    ensure!(
        !v["version"].is_null() && (v["projects"].is_object() || v["results"].is_array()),
        "cache_metadata"
    );
    Ok(true)
}

fn vitest(root: &Path, m: &Manifest) -> Result<Option<Review>> {
    cache_tag(&root.join("CACHEDIR.TAG"))?;
    ensure!(
        json(&root.join("_metadata.json"))?["lockfileHash"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "cache_metadata"
    );
    let mut extra = None;
    for e in m.entries.iter().skip(1) {
        let s = e.relative.to_str().unwrap();
        ensure!(!s.ends_with(".lock") && s != "lock", "cache_locked");
        if e.directory {
            extra.get_or_insert(s);
            continue;
        }
        let known = matches!(s, "CACHEDIR.TAG" | "_metadata.json")
            || hex(s, 40)
            || (s.starts_with("_manifest-")
                && s.ends_with(".json")
                && json(&root.join(s))?.is_object());
        if !known {
            extra.get_or_insert(s);
        }
    }
    Ok(extra.map(|name| Review {
        code: "unknown_cache_file",
        detail: format!("Extra cache entry · {name}"),
    }))
}

fn vite(root: &Path, m: &Manifest) -> Result<()> {
    let mut count = 0;
    for e in &m.entries {
        if !root.ends_with("deps") {
            if e.relative.starts_with("lock") {
                // A running server keeps a record here and removes it on exit.
                ensure!(
                    e.directory && e.relative == Path::new("lock"),
                    "cache_locked"
                );
                continue;
            }
            if let Ok(rel) = e.relative.strip_prefix("vitest") {
                count += usize::from(vitest_results(root, e, rel)?);
                continue;
            }
        }
        if e.directory {
            if e.relative.as_os_str().is_empty() && !root.ends_with("deps") {
                continue;
            }
            ensure!(
                e.relative.components().count() <= 1
                    && (root.ends_with("deps") || e.relative.to_str().unwrap().starts_with("deps")),
                "unknown_cache_folder"
            );
            let dir = root.join(&e.relative);
            let meta = json(&dir.join("_metadata.json"))?;
            ensure!(
                meta["hash"].is_string() && meta["optimized"].is_object(),
                "invalid_cache_index"
            );
            let files: Vec<_> = ["optimized", "chunks"]
                .into_iter()
                .filter_map(|k| meta[k].as_object())
                .flat_map(|m| m.values())
                .filter_map(|v| v["file"].as_str())
                .collect();
            for item in m
                .entries
                .iter()
                .filter(|f| !f.directory && f.relative.parent() == Some(e.relative.as_path()))
            {
                let name = item.relative.file_name().unwrap().to_str().unwrap();
                match name {
                    "_metadata.json" => {}
                    "package.json" => ensure!(
                        json(&dir.join(name))?["type"] == "module",
                        "unknown_cache_file"
                    ),
                    _ => ensure!(
                        files.contains(&name.strip_suffix(".map").unwrap_or(name))
                            && (name.ends_with(".js") || name.ends_with(".js.map")),
                        "unknown_cache_file"
                    ),
                }
            }
            count += 1;
        } else if !root.ends_with("deps") {
            ensure!(e.relative.components().count() == 2, "unknown_cache_file");
        }
    }
    ensure!(count > 0, "missing_cache_index");
    Ok(())
}

/// npm links each command in `.bin` to the package that provides it, and its
/// install record lists the same commands.
fn command(e: &Entry, target: &Path, pkgs: &Map<String, Value>) -> Option<()> {
    let name = e.relative.file_name()?.to_str()?;
    let target = Path::new("node_modules").join(disk::resolve(&e.relative, target)?);
    let (key, record) = target
        .ancestors()
        .find_map(|p| pkgs.get_key_value(p.to_str()?))?;
    let file = Path::new(record["bin"][name].as_str()?);
    let recorded = disk::resolve(&Path::new(key).join("package.json"), file)?;
    (e.relative.parent()?.ends_with(".bin") && recorded == target).then_some(())
}
/// Files that tools write into an install after it, and write again when
/// they need them. Vite bundles its config file into `.vite-temp` and
/// deletes the copy once it has loaded it, so one is left only when Vite
/// stopped first. Miniflare saves what Cloudflare tells a request about
/// where it comes from in `.mf/cf.json`, and fetches it again when it's
/// gone. Each needs a package that lists the tool.
fn leftover(t: &Tree, pkg: &Path, root: &Path, meta: &Value, e: &Entry) -> Result<bool> {
    if e.directory || e.link.is_some() {
        return Ok(false);
    }
    let parts: Vec<_> = e.relative.iter().filter_map(|s| s.to_str()).collect();
    match parts[..] {
        [".vite-temp", name] if bundled_config(name) => {
            declared(t, pkg, meta, &["vite", "vitest"])?;
        }
        [".mf", "cf.json"] => {
            let cf = json(&root.join(&e.relative)).ok();
            let known =
                cf.is_some_and(|cf| cf["colo"].is_string() && cf["httpProtocol"].is_string());
            ensure!(known, "unknown_cache_file");
            let tools = ["wrangler", "miniflare", "@cloudflare/vite-plugin"];
            declared(t, pkg, meta, &tools)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}
/// A copy that Vite bundled of a Vite or Vitest config file, named after
/// it with when it started and a random number, as in
/// `vite.config.ts.timestamp-1794327793457-fe66f43231c428.mjs`.
fn bundled_config(name: &str) -> bool {
    let Some((config, rest)) = name.split_once(".timestamp-") else {
        return false;
    };
    let source = ["vite.config", "vitest.config"].iter().any(|stem| {
        config
            .strip_prefix(stem)
            .and_then(|s| s.strip_prefix('.'))
            .is_some_and(|ext| ["js", "mjs", "cjs", "ts", "mts", "cts"].contains(&ext))
    });
    let Some((time, random)) = rest.strip_suffix(".mjs").and_then(|s| s.split_once('-')) else {
        return false;
    };
    let time = (1..=16).contains(&time.len()) && time.bytes().all(|b| b.is_ascii_digit());
    let random = (1..=16).contains(&random.len()) && hex(random, random.len());
    source && time && random
}
/// Vite's TypeScript templates keep the compiler's progress in `.tmp`.
fn typescript(root: &Path, e: &Entry) -> bool {
    e.relative.parent() == Some(Path::new(".tmp"))
        && e.relative.extension().is_some_and(|s| s == "tsbuildinfo")
        && json(&root.join(&e.relative)).is_ok_and(|v| v["version"].is_string())
}
/// Tools keep caches inside node_modules. Check each one by its own rules and
/// return their folders.
fn caches<'a>(
    t: &Tree,
    pkg: &Path,
    root: &Path,
    meta: &Value,
    m: &'a Manifest,
) -> Result<Vec<&'a Path>> {
    let mut found = vec![];
    for dir in m.entries.iter().filter(|e| e.directory) {
        let path = root.join(&dir.relative);
        let Some(kind) = Kind::at(&Path::new("node_modules").join(&dir.relative))
            .filter(|k| *k != Kind::Npm && package(&path, *k) == Some(pkg))
        else {
            continue;
        };
        let part = Manifest {
            entries: m
                .entries
                .iter()
                .filter_map(|e| {
                    Some(Entry {
                        relative: e.relative.strip_prefix(&dir.relative).ok()?.into(),
                        ..e.clone()
                    })
                })
                .collect(),
            ..Manifest::default()
        };
        if let Some(review) = contents(t, pkg, &path, kind, meta, &part)? {
            // Selecting the install must never approve the cache inside it.
            bail!(review.code)
        }
        found.push(dir.relative.as_path());
    }
    Ok(found)
}

/// Check an npm install against npm's own record of it and the lockfile.
fn installed(t: &Tree, pkg: &Path, root: &Path, meta: &Value, m: &Manifest) -> Result<()> {
    let lock = pkg.join("package-lock.json");
    t.tracked(&lock)?;
    let expected = json(&lock)?;
    let installed = json(&root.join(".package-lock.json"))?;
    let pkgs = installed["packages"]
        .as_object()
        .context("missing_install_record")?;
    ensure!(
        !pkgs.is_empty() && installed["lockfileVersion"] == 3,
        "old_install_record"
    );
    // A package can bring others in its own download. They have no checksum,
    // and the one of the package around them covers them.
    let bundled = |path: &Path, record: &Value| {
        let mut around = path
            .ancestors()
            .skip(1)
            .filter_map(|p| pkgs.get(p.to_str()?));
        record["inBundle"] == true
            && record["integrity"].is_null()
            && record["resolved"].is_null()
            && around.any(|r| r["inBundle"] != true)
    };
    for (key, record) in pkgs {
        let path = Path::new(key);
        ensure!(
            path.starts_with("node_modules")
                && disk::valid_path(path)
                && !path.is_absolute()
                && (record["integrity"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("sha512-"))
                    || bundled(path, record))
                && record["version"].is_string()
                && ["integrity", "version", "resolved", "inBundle"]
                    .iter()
                    .all(|k| expected["packages"][key][k] == record[*k]),
            "lock_mismatch"
        );
        ensure!(
            json(&pkg.join(key).join("package.json"))?["version"] == record["version"],
            "installed_version"
        );
    }
    let end = m
        .entries
        .iter()
        .find(|e| e.relative == Path::new(".package-lock.json"))
        .context("missing_install_record")?
        .mtime;
    let caches = caches(t, pkg, root, meta, m)?;
    let listed = |p: &Path| p.to_str().is_some_and(|p| pkgs.contains_key(p));
    for e in m.entries.iter().skip(1) {
        // A package names its folders as it likes, such as `Log` for the code
        // that reads logs. The files in it are checked one by one.
        if e.directory && suspect(&e.relative) {
            let key = Path::new("node_modules").join(&e.relative);
            let hidden = key.file_name().unwrap().as_encoded_bytes()[0] == b'.';
            ensure!(!hidden && key.ancestors().any(listed), "sensitive_file");
        }
        if sample(e) {
            let package = Path::new("node_modules").join(e.relative.parent().unwrap());
            ensure!(listed(&package), "sensitive_file");
            ensure!(e.mtime <= end, "later_writes");
        }
        if e.directory || caches.iter().any(|dir| e.relative.starts_with(dir)) {
            continue;
        }
        if let Some(target) = &e.link {
            if electron::part(&e.relative).is_none() && !disk::shortcut(&e.relative) {
                command(e, target, pkgs).context("unsafe_entry")?;
            }
            continue;
        }
        if typescript(root, e) || leftover(t, pkg, root, meta, e)? {
            continue;
        }
        ensure!(
            electron::part(&e.relative).is_some() || e.mtime <= end,
            "later_writes"
        );
        if e.relative == Path::new(".package-lock.json") {
            continue;
        }
        let key = Path::new("node_modules").join(&e.relative);
        ensure!(key.ancestors().any(listed), "unknown_package");
    }
    // This reads the whole program, so it's only for an install that can go. A
    // scan needs it as well, because automatic cleanup goes by what one says.
    electron::confirmed(root, &m.entries)?;
    Ok(())
}

fn browsers(root: &Path, pkg: &Path, m: &Manifest) -> Result<()> {
    let installed = |dir: &Path| {
        let done = dir.join("INSTALLATION_COMPLETE").symlink_metadata();
        done.is_ok_and(|m| m.is_file())
    };
    // A browser complete in another checkout's folder, in a folder of its
    // own there rather than a link to this one's.
    let complete = |theirs: &Path, folder: &str| {
        let dir = theirs.join(folder);
        let ours = disk::identity(&root.join(folder)).ok();
        disk::identity(&dir).is_ok_and(|id| Some(id) != ours) && installed(&dir)
    };
    let held: Vec<_> = m
        .entries
        .iter()
        .skip(1)
        .filter(|e| e.relative.components().count() == 1 && e.relative != Path::new(".links"))
        .filter_map(|e| e.relative.to_str())
        .collect();
    // Playwright lists in `.links` each copy of it that put browsers here. A
    // folder copied from another checkout still lists that checkout's.
    let mut revisions: Option<Vec<String>> = None;
    let mut others = vec![];
    for e in m.entries.iter().skip(1) {
        if !e.relative.starts_with(".links") || e.relative == Path::new(".links") {
            continue;
        }
        ensure!(!e.directory && e.link.is_none(), "browser_consumers");
        let named = disk::read(&root.join(&e.relative), 8192)?;
        let named = std::str::from_utf8(&named).map(Path::new);
        let owner = named.ok().and_then(|n| playwright(n).map(|o| (n, o)));
        let (named, owner) = owner.context("browser_consumers")?;
        if owner == pkg {
            // This checkout's Playwright, where npm or pnpm put it.
            if let Some(uses) = used(named)? {
                revisions.get_or_insert_default().extend(uses);
            }
            continue;
        }
        let theirs = copied(root, pkg, owner, e, named).context("browser_consumers")?;
        // That checkout's Playwright has to find each browser it uses that
        // this folder holds in its own folder. One that is gone uses none.
        let uses = used(named)?;
        let missing = uses
            .unwrap_or_default()
            .iter()
            .any(|r| held.contains(&r.as_str()) && !complete(&theirs, r));
        ensure!(!missing, "browser_consumers");
        others.push(theirs);
    }
    // The browsers this checkout's Playwright uses. A copied folder may hold
    // only the other checkout's, in a worktree that has no Playwright.
    let revisions = match revisions {
        Some(revisions) => revisions,
        None => {
            let ours = own_playwright(pkg).context("missing_browser_index")?;
            match index(&ours) {
                Ok(revisions) => revisions,
                Err(_) if !others.is_empty() && disk::vacant(&ours) => vec![],
                Err(e) => return Err(e),
            }
        }
    };
    let known: Vec<_> = held
        .iter()
        .filter(|folder| {
            revisions.iter().any(|r| r == *folder)
                || others.iter().any(|theirs| complete(theirs, folder))
        })
        .collect();
    for e in m.entries.iter().skip(1) {
        let folder = e.relative.iter().next().unwrap().to_str().unwrap();
        if folder == ".links" {
            continue;
        }
        if e.link.is_some() {
            // Browsers for macOS link between versions inside the app.
            let target = root.join(&e.relative).canonicalize();
            ensure!(
                target.is_ok_and(|p| p.starts_with(root.join(folder))),
                "unsafe_entry"
            );
        }
        ensure!(known.contains(&&folder), "unknown_browser");
        if e.relative.components().count() == 1 {
            ensure!(
                e.directory && installed(&root.join(folder)),
                "incomplete_browser"
            );
        }
    }
    Ok(())
}
/// The browser folders that the Playwright in `playwright-core` uses, by the
/// names it gives them: the browser's name with `_` for `-`, then its
/// revision. A browser built for one kind of computer, which its
/// `revisionOverrides` names, gets a folder named for that kind too. Every
/// kind's name counts, whichever computer this is.
fn index(playwright: &Path) -> Result<Vec<String>> {
    const MISSING: &str = "missing_browser_index";
    let meta = json(&playwright.join("browsers.json"))
        .ok()
        .context(MISSING)?;
    let listed = meta["browsers"].as_array().context(MISSING)?;
    fn text(v: &Value) -> Result<&str> {
        v.as_str().filter(|s| !s.is_empty()).context(MISSING)
    }
    let folder = |prefix: &str, revision| format!("{}-{revision}", prefix.replace('-', "_"));
    let mut folders = vec![];
    for v in listed {
        let (name, revision) = (text(&v["name"])?, text(&v["revision"])?);
        folders.push(folder(name, revision));
        let overrides = &v["revisionOverrides"];
        if overrides.is_null() {
            continue;
        }
        for (kind, revision) in overrides.as_object().context(MISSING)? {
            folders.push(folder(&format!("{name}_{kind}_special"), text(revision)?));
        }
    }
    Ok(folders)
}
/// What [`index`] says for a Playwright that a `.links` entry names, or
/// nothing when that Playwright is gone.
fn used(playwright: &Path) -> Result<Option<Vec<String>>> {
    match index(playwright) {
        Ok(revisions) => Ok(Some(revisions)),
        Err(_) if disk::vacant(playwright) => Ok(None),
        Err(e) => Err(e),
    }
}
/// Where this package's Playwright is. pnpm makes a link to it, which only
/// counts when it leads to pnpm's own folder of packages, here or in the
/// workspace around it. Nothing is followed.
fn own_playwright(pkg: &Path) -> Option<PathBuf> {
    let at = pkg.join("node_modules/playwright-core");
    if !at.is_symlink() {
        return Some(at);
    }
    let to = pnpm::land(at.parent()?, &disk::read_link(&at).ok()?)?;
    let owner = playwright(&to)?;
    let pnpm = to.starts_with(owner.join("node_modules/.pnpm"));
    (pnpm && pkg.starts_with(owner)).then_some(to)
}
/// The package whose Playwright a `.links` entry names: the part of its
/// whole path before `node_modules/playwright-core`, or before
/// `node_modules/.pnpm/<folder>/node_modules/playwright-core` in a pnpm
/// install.
fn playwright(named: &Path) -> Option<&Path> {
    let plain = named.is_absolute() && disk::valid_path(named);
    let parts: Vec<_> = named.iter().filter_map(|s| s.to_str()).collect();
    let at = parts.iter().position(|p| *p == "node_modules")?;
    let shaped = match parts[at..] {
        ["node_modules", "playwright-core"] => 2,
        [
            "node_modules",
            ".pnpm",
            _,
            "node_modules",
            "playwright-core",
        ] => 5,
        _ => return None,
    };
    let owner = named.ancestors().nth(shaped)?;
    plain.then_some(owner)
}
/// The other checkout's folder when this one is a copy of it. That folder
/// is in the same place in the package that the entry names, and is not
/// this one under another name. It lists the same copy of Playwright, so
/// that copy finds its browsers there. Botmop only reads the other folder.
fn copied(root: &Path, pkg: &Path, owner: &Path, e: &Entry, named: &Path) -> Option<PathBuf> {
    let theirs = owner.join(root.strip_prefix(pkg).ok()?);
    let ours = disk::identity(root).ok()?;
    let own = disk::identity(&theirs).is_ok_and(|id| id != ours);
    let listed = disk::read(&theirs.join(&e.relative), 8192)
        .is_ok_and(|text| text == named.as_os_str().as_encoded_bytes());
    (own && listed).then_some(theirs)
}

/// What SwiftPM's record of a build folder says it fetched into it.
struct Fetched {
    /// Each dependency's folder below `checkouts`, with the commit it is at.
    checkouts: BTreeMap<PathBuf, String>,
    /// The prebuilt files it unpacked, as paths below the build folder.
    artifacts: Vec<PathBuf>,
}
/// The name SwiftPM stores a repository under: the last part of its address,
/// without `.git`. A hash of the whole address follows it.
fn fetched(root: &Path) -> Result<Fetched> {
    const UNREADABLE: &str = "no_swift_record";
    let record = json(&root.join("workspace-state.json"));
    let record = record.ok().context(UNREADABLE)?;
    let list = |key: &str| record["object"][key].as_array().context(UNREADABLE);
    let mut found = Fetched {
        checkouts: BTreeMap::new(),
        artifacts: vec![],
    };
    for dependency in list("dependencies")? {
        if dependency["state"]["name"] != "sourceControlCheckout" {
            continue;
        }
        let folder = dependency["subpath"].as_str().map(Path::new);
        let commit = dependency["state"]["checkoutState"]["revision"].as_str();
        let (Some(folder), Some(commit)) = (folder, commit) else {
            bail!(UNREADABLE)
        };
        ensure!(
            disk::valid_path(folder) && folder.is_relative() && folder.file_name().is_some(),
            UNREADABLE
        );
        found.checkouts.insert(folder.into(), commit.into());
    }
    for artifact in list("artifacts")? {
        // The record holds the whole path. Only the part below the build
        // folder counts, so a worktree that moved still matches. A prebuilt
        // file the package brings itself stays outside the build folder.
        let path = Path::new(artifact["path"].as_str().context(UNREADABLE)?);
        let parts: Vec<_> = path.iter().collect();
        let below = (1..parts.len())
            .rev()
            .find(|&i| parts[i] == "artifacts" && parts[i - 1] == ".build")
            .map(|i| parts[i..].iter().collect::<PathBuf>());
        found
            .artifacts
            .extend(below.filter(|p| p.components().count() > 1));
    }
    Ok(found)
}
/// The hooks Git puts in every repository, each switched off by a name that
/// ends in `.sample`. A Git that brings a new one keeps the folder until it is
/// named here.
const SAMPLE_HOOKS: [&str; 14] = [
    "applypatch-msg",
    "commit-msg",
    "fsmonitor-watchman",
    "post-update",
    "pre-applypatch",
    "pre-commit",
    "pre-merge-commit",
    "pre-push",
    "pre-rebase",
    "pre-receive",
    "prepare-commit-msg",
    "push-to-checkout",
    "sendemail-validate",
    "update",
];
/// The kinds of repository that SwiftPM leaves in a build folder.
#[derive(Clone, Copy, PartialEq)]
enum Repository {
    /// A copy with no files checked out, which has no list of them and no log.
    Copy,
    /// A dependency's checkout, which borrows its commits from such a copy.
    Checkout,
    /// A submodule of one, which stores its own commits.
    Submodule,
}
/// Whether Git itself keeps this entry in a repository it cloned and that
/// nobody worked in, at `below` its folder.
///
/// What Git keeps has a fixed name and place, and that is what is checked. A
/// branch or a tag is a file with any name that holds the name of a commit,
/// and its log holds a line for each commit it has named. Those are read, so
/// a file that someone left among them doesn't pass as one.
fn git_keeps(root: &Path, e: &Entry, below: &[&str], of: Repository) -> bool {
    let bare = of == Repository::Copy;
    let submodule = of == Repository::Submodule;
    let plain = !e.directory && e.link.is_none();
    let commit = |s: &str| hex(s, 40) || hex(s, 64);
    let text = |limit| {
        let read = disk::read(&root.join(&e.relative), limit).ok();
        read.and_then(|bytes| String::from_utf8(bytes).ok())
    };
    let named = |text: String| {
        let Some(name) = text.strip_suffix('\n') else {
            return false;
        };
        let other = name.strip_prefix("ref: refs/");
        commit(name) || other.is_some_and(|to| !to.is_empty() && !to.contains(['\n', ' ']))
    };
    let logged = |text: String| {
        text.split_terminator('\n').all(|line| {
            let mut words = line.splitn(3, ' ');
            let moved = [words.next(), words.next()];
            moved.iter().all(|word| word.is_some_and(commit)) && words.next().is_some()
        })
    };
    // Git writes `mtimes` for what nothing leads to any more. In a submodule
    // that can be a commit someone made there.
    let pack = |name: &str| {
        let parts = name.strip_prefix("pack-").and_then(|n| n.split_once('.'));
        parts.is_some_and(|(id, kind)| {
            commit(id)
                && (matches!(kind, "pack" | "idx" | "rev" | "bitmap")
                    || (kind == "mtimes" && !submodule))
        })
    };
    match below {
        [] => e.directory,
        ["HEAD"] => plain && text(256).is_some_and(named),
        ["ORIG_HEAD"] => plain && !bare && text(256).is_some_and(named),
        ["config" | "description" | "packed-refs" | "FETCH_HEAD"] => plain,
        ["index"] => plain && !bare,
        // The commits where a history that was fetched in part starts.
        ["shallow"] => plain && submodule && text(1 << 20).is_some_and(|t| t.lines().all(commit)),
        ["branches" | "hooks" | "info" | "objects" | "refs"] => e.directory,
        ["hooks", name] => {
            let hook = name.strip_suffix(".sample");
            plain && hook.is_some_and(|hook| SAMPLE_HOOKS.contains(&hook))
        }
        ["info", "exclude" | "refs"] => plain,
        ["objects", "info" | "pack"] => e.directory,
        // Only a checkout borrows its commits from another folder.
        ["objects", "info", "alternates"] => plain && of == Repository::Checkout,
        ["objects", "info", "packs" | "commit-graph"] => plain,
        ["objects", "pack", name] => plain && pack(name),
        ["objects", dir] => e.directory && hex(dir, 2),
        ["objects", dir, name] => plain && hex(dir, 2) && (hex(name, 38) || hex(name, 62)),
        ["refs", _, ..] => e.directory || (plain && text(256).is_some_and(named)),
        ["logs"] | ["logs", "refs"] => e.directory && !bare,
        ["logs", "HEAD"] => plain && !bare && text(1 << 20).is_some_and(logged),
        ["logs", "refs", _, ..] => {
            !bare && (e.directory || (plain && text(1 << 20).is_some_and(logged)))
        }
        _ => false,
    }
}
/// Whether a compiler keeps a file of this name among the modules it has
/// compiled: a module, or its own note of when it last checked or cleared
/// them.
fn module(name: &str) -> bool {
    [".swiftmodule", ".pcm", ".pcm.timestamp"]
        .iter()
        .any(|kind| name.ends_with(kind))
        || matches!(
            name,
            "modules.timestamp" | "modules.idx" | "Session.modulevalidation"
        )
}

/// A Swift package's build folder holds what the build system compiled and
/// what SwiftPM fetched for it. SwiftPM leaves a marker in the folder and a
/// record of every dependency and prebuilt file it fetched.
///
/// The names at the top are SwiftPM's own, and so is every fetched folder the
/// record names. Git confirms that each dependency is still the commit in the
/// record, with nothing changed or added, and the folders Git keeps for it
/// hold only what Git keeps there. The same goes for each submodule and the
/// commit its dependency names. The build system keeps no list of the
/// files it writes, so inside its folders Botmop goes by name and by time:
/// SwiftPM rewrites its marker at the end of every run, and a file written
/// after that is not from a build.
fn swift(t: &Tree, pkg: &Path, root: &Path, m: &Manifest) -> Result<()> {
    const UNEXPECTED: &str = "unexpected_build_entry";
    let tag = disk::read(&root.join("CACHEDIR.TAG"), 8192).ok();
    let tag = tag.context("cache_signature")?;
    ensure!(
        tag.starts_with(CACHE_TAG)
            && String::from_utf8_lossy(&tag).contains("Swift Package Manager"),
        "cache_signature"
    );
    let fetched = fetched(root)?;
    let entries: BTreeMap<&Path, &Entry> = m.entries.iter().map(|e| (&*e.relative, e)).collect();
    let folder = |p: &Path| entries.get(p).is_some_and(|e| e.directory);
    let plain = |e: &Entry| !e.directory && e.link.is_none();
    fn parts(e: &Entry) -> Vec<&str> {
        e.relative.iter().filter_map(|s| s.to_str()).collect()
    }

    // SwiftPM points `debug` or `release` at a build as it ends, then
    // rewrites its marker and the build system's name as the command ends.
    // `swift run` starts the program in place of that last step.
    let last = |e: &&Entry| match parts(e)[..] {
        ["debug" | "release"] => e.link.is_some(),
        [name] => plain(e) && (name == "CACHEDIR.TAG" || name.starts_with(".buildSystem_")),
        _ => false,
    };
    let end = m.entries.iter().filter(last).map(|e| e.mtime).max();
    let end = end.context("cache_signature")?;
    ensure!(
        m.entries.iter().all(|e| e.directory || e.mtime <= end),
        "later_writes"
    );

    // SwiftPM keeps a copy of each dependency's repository under
    // `repositories`, named after the last part of its address and a few
    // characters of a hash. A name like that says little, so a copy counts
    // as a dependency's only when a checkout in the record uses it: a
    // checkout stores no commits and names, in one line, the folder it
    // borrows them from.
    let mut copies: BTreeSet<String> = BTreeSet::new();
    for dir in fetched.checkouts.keys() {
        let dir = Path::new("checkouts").join(dir);
        if !folder(&dir) {
            continue;
        }
        let note = dir.join(".git/objects/info/alternates");
        let lender = || {
            entries.get(&*note).filter(|e| plain(e))?;
            let line = String::from_utf8(disk::read(&root.join(&note), 4096).ok()?).ok()?;
            let objects = Path::new(line.strip_suffix('\n')?);
            let name = objects.parent()?.file_name()?.to_str()?;
            let ours = Path::new("repositories").join(name).join("objects");
            let ours = entries.get(&*ours).filter(|e| e.directory)?;
            // The line holds a whole path, and the worktree can have another
            // name for the same folder.
            let theirs = std::fs::metadata(objects).ok()?;
            (ours.identity == (&theirs).into()).then(|| name.to_owned())
        };
        copies.insert(lender().context("changed_checkout")?);
    }
    // A submodule is a repository of its own inside a dependency. Its folder
    // holds a `.git` file with one line, which names the folder that Git keeps
    // for it among the dependency's own.
    let mut submodules: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    let noted = |e: &&Entry| plain(e) && e.relative.ends_with(".git");
    for e in m.entries.iter().filter(noted) {
        let store = || {
            let line = String::from_utf8(disk::read(&root.join(&e.relative), 4096).ok()?).ok()?;
            let named = line.strip_prefix("gitdir: ")?.strip_suffix('\n')?;
            disk::resolve(&e.relative, Path::new(named)).filter(|store| folder(store))
        };
        if let Some((dir, store)) = e.relative.parent().zip(store()) {
            submodules.insert(dir.into(), store);
        }
    }
    // An entry in the folders Git keeps for the submodules, or a folder on the
    // way to one of them: a submodule is stored under its whole name.
    let stored = |e: &Entry| {
        let mut on_the_way = submodules.values().map(|s| s.starts_with(&e.relative));
        let around = submodules.values().filter(|s| e.relative.starts_with(s));
        let below = around.max_by_key(|s| s.components().count());
        let below = below.and_then(|s| e.relative.strip_prefix(s).ok());
        let below: Option<Vec<&str>> = below.and_then(|p| p.iter().map(|s| s.to_str()).collect());
        (e.directory && on_the_way.any(|leads| leads))
            || below.is_some_and(|below| git_keeps(root, e, &below, Repository::Submodule))
    };
    // A folder that is itself a repository, without one named `.git` in it.
    let bare = |dir: &Path| {
        let stored = folder(&dir.join("objects")) && folder(&dir.join("refs"));
        stored && entries.get(&*dir.join("HEAD")).is_some_and(|e| plain(e))
    };
    // A copy of a dependency's repository, as Git stores one, and an entry
    // in it that Git keeps there.
    let repository = |dir: &Path, name: &str, e: &Entry| {
        let below = e.relative.strip_prefix(dir).ok();
        let below: Option<Vec<&str>> = below.and_then(|p| p.iter().map(|s| s.to_str()).collect());
        let kept = below.is_some_and(|below| git_keeps(root, e, &below, Repository::Copy));
        copies.contains(name) && bare(dir) && kept
    };
    // SwiftPM fills the copy under `repositories` by copying, file for file,
    // the one in its cache. A copy in a cache kept here has that name too,
    // and the name alone doesn't make it the dependency's. So each entry in
    // it has to be in the other copy as well, with the same contents. Both
    // files are read for that, whatever their names and sizes say, so a scan
    // takes longer where a build keeps such a cache.
    let twin = |name: &str, below: &[&str], e: &Entry| {
        let other = Path::new("repositories").join(name);
        let other = other.join(below.iter().collect::<PathBuf>());
        let Some(other) = entries.get(&*other) else {
            return false;
        };
        if e.directory || other.directory {
            return e.directory && other.directory;
        }
        let read = |e: &Entry| disk::contents(root, e).ok();
        let same = read(e).zip(read(other)).is_some_and(|(a, b)| a == b);
        plain(e) && plain(other) && same
    };

    // Some folders at the top have no fixed name, so they are known by what
    // every entry in them is. The build system before Swift 6.4 keeps a
    // folder for each platform, with one for each configuration in it. And a
    // build can be told to keep two caches here that otherwise sit in the
    // home folder, as an agent does where it can't write there: the modules a
    // compiler has compiled, and SwiftPM's own, with its database of package
    // files and its copies of the dependencies' repositories.
    let mut platforms: BTreeMap<&str, bool> = BTreeMap::new();
    let mut modules: BTreeMap<&str, bool> = BTreeMap::new();
    let mut caches: BTreeMap<&str, bool> = BTreeMap::new();
    for e in &m.entries {
        let parts = parts(e);
        let [top, below @ ..] = &parts[..] else {
            continue;
        };
        if let [name] = below {
            let configuration = e.directory && matches!(*name, "debug" | "release");
            *platforms.entry(top).or_insert(true) &= configuration;
        }
        let compiled = match below {
            [] => continue,
            [name] => e.directory || (plain(e) && module(name)),
            [_, name] => plain(e) && module(name),
            _ => false,
        };
        *modules.entry(top).or_insert(true) &= compiled;
        // Once an entry rules a folder out, nothing more in it is read.
        let cache = caches.entry(top).or_insert(true);
        *cache = *cache
            && match below {
                ["manifests" | "repositories"] => e.directory,
                ["manifests", name] => {
                    plain(e)
                        && matches!(*name, "manifest.db" | "manifest.db-shm" | "manifest.db-wal")
                }
                ["repositories", name, inside @ ..] => {
                    repository(&Path::new(top).join("repositories").join(name), name, e)
                        && twin(name, inside, e)
                }
                _ => false,
            };
    }
    let is = |kind: &BTreeMap<&str, bool>, top: &str| kind.get(top) == Some(&true);
    let built = |top: &str| matches!(top, "out" | "plugins") || is(&platforms, top);
    let kept = |top: &str| built(top) || is(&modules, top) || is(&caches, top);

    for e in m.entries.iter().skip(1) {
        let known = match parts(e)[..] {
            [
                ".lock"
                | "CACHEDIR.TAG"
                | "workspace-state.json"
                | "manifest.pif"
                | "build.db"
                | "debug.yaml"
                | "release.yaml"
                | "plugin-tools.yaml",
            ] => plain(e),
            [name] if name.starts_with(".buildSystem_") => plain(e),
            // Each points at the latest build of its configuration.
            ["debug" | "release"] => {
                let to = e
                    .link
                    .as_ref()
                    .and_then(|to| disk::resolve(&e.relative, to));
                let top = to.as_ref().and_then(|to| to.iter().next()?.to_str());
                top.is_some_and(built)
            }
            ["checkouts" | "repositories" | "artifacts"] => e.directory,
            [top] => e.directory && kept(top) && !bare(&e.relative),
            // Git answers below for every file of a dependency. Its own
            // folder there holds what Git keeps in one, and nothing else.
            // Git never mentions another repository that someone made among
            // the files, so only a submodule's has a place there.
            ["checkouts", ..] => {
                let below = e.relative.strip_prefix("checkouts")?;
                let inside = fetched.checkouts.keys();
                let inside = inside.filter_map(|dir| below.strip_prefix(dir).ok()).next();
                match inside.and_then(|p| p.iter().map(|s| s.to_str()).collect()) {
                    Some::<Vec<&str>>(inside) => match &inside[..] {
                        // Git keeps the message of the last commit made here.
                        [".git", .., "COMMIT_EDITMSG"] => bail!("changed_checkout"),
                        [".git", "modules", ..] => stored(e),
                        [".git", kept @ ..] => git_keeps(root, e, kept, Repository::Checkout),
                        // A disk can treat other cases of the name as the same.
                        [.., git] if git.eq_ignore_ascii_case(".git") => {
                            let dir = e.relative.parent();
                            plain(e) && dir.is_some_and(|dir| submodules.contains_key(dir))
                        }
                        _ => true,
                    },
                    None => e.directory,
                }
            }
            ["repositories", name, ..] => {
                repository(&Path::new("repositories").join(name), name, e)
            }
            ["artifacts", ..] => {
                let inside = fetched.artifacts.iter().any(|p| e.relative.starts_with(p));
                (e.directory || inside) && !bare(&e.relative)
            }
            // A build makes no repository, so one here is somebody's own.
            [top, ..] => kept(top) && (is(&caches, top) || !bare(&e.relative)),
            [] => false,
        };
        ensure!(known, UNEXPECTED);
    }
    // Names that mean local data elsewhere are SwiftPM's own here: the build
    // system's database and SwiftPM's, and what a dependency's repository
    // holds. Git answers for every file of a checkout, and every entry of a
    // repository was checked above. The compiler's index sorts its records
    // into folders named with two characters, and `DB` is one of them.
    let own = |e: &Entry| match parts(e)[..] {
        ["checkouts" | "repositories", ..] | ["build.db"] => true,
        ["out", "Intermediates.noindex", "XCBuildData", "build.db"] => true,
        [top, "manifests", "manifest.db"] | [top, "repositories", ..] => is(&caches, top),
        [.., "v5", "records", name] => e.directory && name.len() == 2,
        _ => false,
    };
    let named: Vec<&Entry> = m
        .entries
        .iter()
        .filter(|e| suspect(&e.relative) && !own(e))
        .collect();
    if !named.is_empty() {
        resources(t, pkg, root, &named, |top| built(top))?;
    }

    let stores = submodules.iter();
    let stores: BTreeMap<_, _> = stores.map(|(d, s)| (root.join(d), root.join(s))).collect();
    for (dir, commit) in &fetched.checkouts {
        let dir = Path::new("checkouts").join(dir);
        if !folder(&dir) {
            continue;
        }
        // A checkout borrows every commit from the copy under `repositories`.
        // One it stores itself is a commit or a stash that someone made here.
        let store = dir.join(".git/objects");
        let borrowed = |e: &Entry| e.directory || e.relative == store.join("info/alternates");
        let mut stored = m.entries.iter().filter(|e| e.relative.starts_with(&store));
        // Git can't read a checkout whose copy under `repositories` is gone.
        let exact = || git::exact(&root.join(&dir), commit, &stores).unwrap_or(false);
        ensure!(stored.all(borrowed) && exact(), "changed_checkout");
    }
    Ok(())
}

/// The build system copies a package's resources into the folders it fills,
/// under the names they have in the package. A test's certificate or sample
/// database is named like local data, so such a file passes only as a copy:
/// Git tracks a file of the same name in the package with the same contents,
/// and removing the copy loses nothing. An edited copy, one whose original
/// Git doesn't track, a link or a folder under such a name keeps `.build`.
/// A dependency's resources are copied from under `checkouts`, which Git
/// doesn't track for the package, so they keep it too.
fn resources(
    t: &Tree,
    pkg: &Path,
    root: &Path,
    named: &[&Entry],
    built: impl Fn(&str) -> bool,
) -> Result<()> {
    const SENSITIVE: &str = "sensitive_file";
    let placed = |e: &Entry| {
        let top = e.relative.iter().next().and_then(|s| s.to_str());
        !e.directory && e.link.is_none() && top.is_some_and(&built)
    };
    ensure!(named.iter().all(|e| placed(e)), SENSITIVE);
    // Only tracked files with one of these names can be an original.
    let wanted: BTreeSet<_> = named
        .iter()
        .filter_map(|e| e.relative.file_name())
        .collect();
    let tracked = t.files(pkg)?;
    let mut originals: BTreeMap<_, Vec<PathBuf>> = BTreeMap::new();
    for p in &tracked {
        if let Some(name) = p.file_name().filter(|name| wanted.contains(name)) {
            originals.entry(name).or_default().push(t.path.join(p));
        }
    }
    // A different size settles it without reading either file.
    let size = |p: &Path| p.symlink_metadata().map(|m| m.len()).ok();
    let copied = |e: &Entry| {
        let sources = e.relative.file_name().and_then(|name| originals.get(name));
        let own = size(&root.join(&e.relative));
        let sized: Vec<_> = sources
            .into_iter()
            .flatten()
            .filter(|p| own.is_some() && size(p) == own)
            .collect();
        !sized.is_empty()
            && disk::contents(root, e).is_ok_and(|own| {
                sized
                    .iter()
                    .any(|p| disk::digest(p).is_ok_and(|d| d == own))
            })
    };
    ensure!(named.iter().all(|e| copied(e)), SENSITIVE);
    Ok(())
}
