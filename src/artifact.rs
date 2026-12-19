//! A path is a hint for discovery. Every candidate also needs repository
//! evidence. A layout we can’t verify needs a separate choice in the browser.
use crate::{
    disk::{self, Entry, Manifest},
    git::Tree,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Build,
    Vite,
    Vitest,
    Npm,
    Browsers,
}
impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Build => "Site build",
            Self::Vite => "Vite cache",
            Self::Vitest => "Vitest cache",
            Self::Npm => "npm install",
            Self::Browsers => "Browsers",
        }
    }
    pub fn download(self) -> bool {
        matches!(self, Self::Npm | Self::Browsers)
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

fn suspect(rel: &Path) -> bool {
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

/// The package folder that an output belongs to.
fn package(output: &Path, kind: Kind) -> Option<&Path> {
    let up = match kind {
        Kind::Build | Kind::Npm => 1,
        Kind::Vite | Kind::Vitest => 2,
        Kind::Browsers => 3,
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
    let (manifest, review) = assess(t, rel, kind)?;
    if let Some(reason) = review {
        bail!(reason.code)
    }
    Ok(manifest)
}

pub(crate) fn assess(t: &Tree, rel: &Path, kind: Kind) -> Result<(Manifest, Option<Review>)> {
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
    let file = pkg.join("package.json");
    t.tracked(&file)?;
    let meta = json(&file)?;
    if kind == Kind::Npm {
        ensure!(
            root.join(".package-lock.json").is_file(),
            "missing_install_record"
        );
    }
    // Cleanup reads every file before it deletes one. A scan doesn't.
    let m = disk::outline(&root)?;
    ensure!(m.entries.iter().any(|e| !e.directory), "empty");
    ensure!(
        !m.entries.iter().any(|e| suspect(&e.relative)),
        "sensitive_file"
    );
    let review = contents(t, pkg, &root, kind, &meta, &m)?;
    Ok((m, review))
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
        kind.download() || !m.entries.iter().any(|e| e.link.is_some() || e.shared),
        "unsafe_entry"
    );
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
        Kind::Npm => npm(t, pkg, root, meta, m)?,
        Kind::Browsers => browsers(root, pkg, m)?,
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
    run: Option<(i64, i64)>,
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
    let built = |e: &Entry| run.is_some_and(|(start, end)| (start..=end).contains(&e.mtime));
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
/// When the build run that wrote `record` began and ended: the stretch of
/// writes around it with no pause longer than a minute. A build's own plugins
/// and the steps after it keep writing once its record is on disk, so the
/// record's time alone is not when the build ended.
///
/// Only a file that was written is such a write. A folder's time also changes
/// when a file in it is removed or renamed, which says nothing of a build
/// still writing, so it can't join a later file to the run.
fn run(m: &Manifest, record: i64) -> (i64, i64) {
    let written = m.entries.iter().filter(|e| !e.directory);
    let mut times: Vec<i64> = written.map(|e| e.mtime).collect();
    times.sort_unstable();
    let (mut start, mut end) = (record, record);
    for &time in times.iter().filter(|&&time| time > record) {
        if time - end > PAUSE {
            break;
        }
        end = time;
    }
    for &time in times.iter().rev().filter(|&&time| time < record) {
        if start - time > PAUSE {
            break;
        }
        start = time;
    }
    (start, end)
}
/// Vite's own list of what a build wrote, kept when `build.manifest` is on.
/// Returns when it was written, if every file it names is in the folder: each
/// chunk's own file, its styles and the other files it loads.
fn vite_record(root: &Path, m: &Manifest) -> Option<i64> {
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
type Unexplained<'a> = (Vec<&'a Entry>, Option<(i64, i64)>);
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
        let tidied = |e: &Entry| e.directory && run.is_some() && e.mtime - end <= PAUSE;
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
    let mut end = 0;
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

fn cache_tag(path: &Path) -> Result<()> {
    ensure!(
        disk::read(path, 8192)?.starts_with(b"Signature: 8a477f597d28d172789f06886806bc55"),
        "cache_signature"
    );
    Ok(())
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
            outline: String::new(),
            digest: String::new(),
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
        };
        if let Some(review) = contents(t, pkg, &path, kind, meta, &part)? {
            // Selecting the install must never approve the cache inside it.
            bail!(review.code)
        }
        found.push(dir.relative.as_path());
    }
    Ok(found)
}

fn npm(t: &Tree, pkg: &Path, root: &Path, meta: &Value, m: &Manifest) -> Result<()> {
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
    for (key, record) in pkgs {
        let path = Path::new(key);
        ensure!(
            path.starts_with("node_modules")
                && disk::valid_path(path)
                && !path.is_absolute()
                && record["integrity"]
                    .as_str()
                    .is_some_and(|s| s.starts_with("sha512-"))
                && record["version"].is_string()
                && ["integrity", "version", "resolved"]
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
    for e in m.entries.iter().skip(1) {
        if e.directory || caches.iter().any(|dir| e.relative.starts_with(dir)) {
            continue;
        }
        if let Some(target) = &e.link {
            command(e, target, pkgs).context("unsafe_entry")?;
            continue;
        }
        if typescript(root, e) {
            continue;
        }
        ensure!(e.mtime <= end, "later_writes");
        if e.relative == Path::new(".package-lock.json") {
            continue;
        }
        let key = Path::new("node_modules").join(&e.relative);
        ensure!(
            key.ancestors()
                .any(|p| pkgs.contains_key(p.to_str().unwrap())),
            "unknown_package"
        );
    }
    Ok(())
}

fn browsers(root: &Path, pkg: &Path, m: &Manifest) -> Result<()> {
    let meta = json(&pkg.join("node_modules/playwright-core/browsers.json"))?;
    let revisions = meta["browsers"]
        .as_array()
        .context("missing_browser_index")?;
    for e in m.entries.iter().skip(1) {
        let folder = e.relative.iter().next().unwrap().to_str().unwrap();
        if folder == ".links" {
            // Playwright lists every checkout that uses these browsers.
            let ours = pkg.join("node_modules/playwright-core");
            ensure!(
                e.relative == Path::new(".links")
                    || (!e.directory
                        && e.link.is_none()
                        && disk::read(&root.join(&e.relative), 8192)?
                            == ours.as_os_str().as_encoded_bytes()),
                "browser_consumers"
            );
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
        ensure!(
            revisions
                .iter()
                .any(|v| v["name"].as_str().is_some_and(|n| format!(
                    "{}-{}",
                    n.replace('-', "_"),
                    v["revision"].as_str().unwrap_or("")
                ) == folder)),
            "unknown_browser"
        );
        if e.relative.components().count() == 1 {
            ensure!(
                e.directory && root.join(folder).join("INSTALLATION_COMPLETE").is_file(),
                "incomplete_browser"
            );
        }
    }
    Ok(())
}
