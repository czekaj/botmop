//! A path is a hint for discovery. Every candidate also needs repository
//! evidence, a recognized file set, and an explicit disposal grant.
use crate::{
    disk::{self, Manifest},
    git::Tree,
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;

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

pub fn verify(t: &Tree, rel: &Path, kind: Kind) -> Result<Manifest> {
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
    let mut pkg = root.parent().context("missing package")?;
    if matches!(kind, Kind::Vite | Kind::Vitest) {
        pkg = pkg.parent().context("missing package")?;
    }
    if kind == Kind::Browsers {
        pkg = pkg
            .parent()
            .and_then(Path::parent)
            .context("missing package")?;
    }
    ensure!(pkg.starts_with(&t.path), "external_package");
    let package = pkg.join("package.json");
    t.tracked(&package)?;
    let meta = json(&package)?;
    if kind == Kind::Npm {
        ensure!(
            root.join(".package-lock.json").is_file(),
            "missing_install_record"
        );
    }
    let m = disk::manifest(&root, false)?;
    ensure!(m.entries.iter().any(|e| !e.directory), "empty");
    ensure!(
        !m.entries.iter().any(|e| suspect(&e.relative)),
        "sensitive_file"
    );
    match kind {
        Kind::Build => build(&root, &meta, &m)?,
        Kind::Vite => {
            producer(&meta, "vite")?;
            vite(&root, &m)?;
        }
        Kind::Vitest => {
            producer(&meta, "vitest")?;
            vitest(&root, &m)?;
        }
        Kind::Npm => npm(t, pkg, &root, &m)?,
        Kind::Browsers => browsers(&root, pkg, &m)?,
    }
    Ok(m)
}
fn producer(meta: &Value, name: &str) -> Result<()> {
    ensure!(
        ["dependencies", "devDependencies"]
            .iter()
            .any(|k| meta[k][name].is_string()),
        "unknown_producer"
    );
    Ok(())
}
fn build(root: &Path, pkg: &Value, m: &Manifest) -> Result<()> {
    let scripts = pkg["scripts"].as_object().context("no_build_script")?;
    let test = root.ends_with("dist-test");
    ensure!(
        scripts
            .values()
            .filter_map(Value::as_str)
            .any(
                |s| (s.contains("vite build") || s.contains("vitepress build"))
                    && (!test || s.contains("dist-test"))
            ),
        "unknown_build"
    );
    let index = String::from_utf8(disk::read(&root.join("index.html"), 16 * 1024 * 1024)?)?;
    let mut bundle = false;
    let mut completed = None;
    let pages = json(&root.join("indexnow-manifest.json"))
        .ok()
        .and_then(|v| v["urls"].as_object().cloned())
        .unwrap_or_default();
    let mut routes = std::collections::BTreeSet::new();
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
        ensure!(
            !name.starts_with('.') || name == ".vite" || name == ".well-known",
            "unexpected_build_entry"
        );
        if e.directory {
            continue;
        }
        let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
        ensure!(
            matches!(
                ext,
                "html"
                    | "js"
                    | "mjs"
                    | "css"
                    | "woff"
                    | "woff2"
                    | "ttf"
                    | "ico"
                    | "png"
                    | "jpg"
                    | "jpeg"
                    | "webp"
                    | "svg"
                    | "avif"
                    | "gif"
                    | "xml"
                    | "webmanifest"
                    | "wasm"
                    | "map"
                    | "br"
                    | "gz"
            ) || matches!(
                name,
                "robots.txt" | "indexnow-manifest.json" | "manifest.json" | "sitemap.txt"
            ) || (ext == "json" && (p.starts_with("assets") || p.starts_with("data"))),
            "unexpected_build_entry"
        );
        if ext == "html" && p != Path::new("index.html") {
            let page = p
                .to_str()
                .unwrap()
                .trim_end_matches(".html")
                .trim_end_matches("/index");
            ensure!(routes.contains(page), "unexpected_build_entry");
        }
        if matches!(ext, "js" | "mjs" | "css" | "map" | "wasm") {
            let stem = name
                .trim_end_matches(".map")
                .rsplit_once('.')
                .map_or("", |(s, _)| s);
            ensure!(
                p.starts_with("assets")
                    && stem.rsplit_once('-').is_some_and(|(_, s)| s.len() >= 8
                        && s.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))),
                "unexpected_build_entry"
            );
        }
        if p.starts_with("assets")
            && matches!(ext, "js" | "mjs")
            && index.contains(name)
            && name
                .rsplit_once('-')
                .is_some_and(|(_, s)| s.split('.').next().unwrap_or("").len() >= 8)
        {
            bundle = true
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
    if let Some(end) = completed {
        ensure!(m.entries.iter().all(|e| e.mtime <= end), "later_writes");
    }
    Ok(())
}

fn vitest(root: &Path, m: &Manifest) -> Result<()> {
    let tag = disk::read(&root.join("CACHEDIR.TAG"), 8192)?;
    ensure!(
        tag.starts_with(b"Signature: 8a477f597d28d172789f06886806bc55"),
        "cache_signature"
    );
    ensure!(
        json(&root.join("_metadata.json"))?["lockfileHash"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "cache_metadata"
    );
    for e in m.entries.iter().skip(1) {
        let s = e.relative.to_str().unwrap();
        ensure!(
            !e.directory
                && (matches!(s, "CACHEDIR.TAG" | "_metadata.json")
                    || (s.starts_with("_manifest-")
                        && s.ends_with(".json")
                        && json(&root.join(s))?.is_object())
                    || (s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))),
            "unknown_cache_file"
        );
    }
    Ok(())
}

fn vite(root: &Path, m: &Manifest) -> Result<()> {
    let mut count = 0;
    for e in &m.entries {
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

fn npm(t: &Tree, pkg: &Path, root: &Path, m: &Manifest) -> Result<()> {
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
    for e in m.entries.iter().skip(1) {
        if e.directory {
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
            bail!("browser_consumers")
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
