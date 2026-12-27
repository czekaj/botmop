//! The record that pnpm keeps of an install, in `node_modules/.modules.yaml`.
//!
//! From version 10.29.1 on, pnpm writes it as JSON. Before that it is YAML. Of that,
//! Botmop reads only the forms that pnpm 10 uses there: names in order, each with a
//! value on its line, or with more names or a list below it, set in by two spaces.
//! Anything else is no record that Botmop knows.
use super::UNREADABLE;
use crate::disk;
use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value};
use std::{iter::Peekable, path::Path, str::Split};

/// The most a record may hold. It names each package of a hoisted install.
const RECORD: u64 = 16 * 1024 * 1024;
/// How far pnpm sets in the names and lists of its record, with one to spare.
const DEPTH: usize = 3;

pub(super) fn read(modules: &Path) -> Result<Value> {
    let text = disk::read(&modules.join(".modules.yaml"), RECORD)
        .ok()
        .context(UNREADABLE)?;
    let record = match serde_json::from_slice(&text) {
        Ok(record) => record,
        Err(_) => {
            let text = String::from_utf8(text).ok().context(UNREADABLE)?;
            let record = parse(&text).context(UNREADABLE)?;
            ensure!(known(&record), UNREADABLE);
            record
        }
    };
    // pnpm always writes the whole path of its store. Without it, nothing could
    // tell an edit in a package from what pnpm put there.
    let store = record["storeDir"].as_str().map(Path::new);
    ensure!(store.is_some_and(Path::is_absolute), UNREADABLE);
    Ok(record)
}
/// Whether a version of pnpm wrote this whose commands and store Botmop can check.
/// Those of earlier versions differ, and later ones write JSON. This also has to be
/// all of the record: its last name is there.
fn known(record: &Value) -> bool {
    let version = record["packageManager"].as_str();
    let version = version.and_then(|v| v.strip_prefix("pnpm@10.")?.split_once('.'));
    let number = |n: &str| n.parse().ok().filter(|_| digits(n));
    version.is_some_and(|(minor, patch)| {
        number(minor).is_some_and(|n: u32| (13..=28).contains(&n)) && number(patch).is_some()
    }) && record["virtualStoreDirMaxLength"].is_u64()
}

type Lines<'a> = Peekable<Split<'a, char>>;
fn parse(text: &str) -> Option<Value> {
    let mut lines = text.strip_suffix('\n')?.split('\n').peekable();
    let record = names(&mut lines, 0)?;
    lines.next().is_none().then_some(record)
}
/// The next line, without the spaces that set it in, when it is this deep.
fn next<'a>(lines: &mut Lines<'a>, depth: usize) -> Option<&'a str> {
    let line = lines.peek()?;
    let (spaces, line) = line.split_at_checked(2 * depth)?;
    let here = spaces.bytes().all(|b| b == b' ') && !line.starts_with(' ');
    here.then(|| lines.next())?;
    Some(line)
}
/// The names this deep, with what each one stands for.
fn names(lines: &mut Lines, depth: usize) -> Option<Value> {
    let mut all = Map::new();
    let mut last = None;
    while let Some(line) = next(lines, depth) {
        let (name, rest) = name(line)?;
        // pnpm sorts them, so none is there twice.
        if last.as_ref().is_some_and(|last| *last >= name) {
            return None;
        }
        let value = match rest {
            "" => below(lines, depth + 1)?,
            _ => value(rest.strip_prefix(' ')?)?,
        };
        all.insert(name.clone(), value);
        last = Some(name);
    }
    last.is_some().then_some(Value::Object(all))
}
/// A list or more names. pnpm writes something for an empty one, so nothing at all
/// means that the rest is missing.
fn below(lines: &mut Lines, depth: usize) -> Option<Value> {
    if depth > DEPTH {
        return None;
    }
    let list = |line: &&str| line.trim_start_matches(' ').starts_with("- ");
    if !lines.peek().is_some_and(list) {
        return names(lines, depth);
    }
    let mut all = vec![];
    while let Some(line) = next(lines, depth) {
        all.push(value(line.strip_prefix("- ")?)?);
    }
    (!all.is_empty()).then_some(Value::Array(all))
}
/// The name that a line starts with, and what follows its colon.
fn name(line: &str) -> Option<(String, &str)> {
    if line.starts_with('\'') {
        let (name, rest) = quoted(line)?;
        return Some((name, rest.strip_prefix(':')?));
    }
    let (name, rest) = match line.split_once(": ") {
        Some((name, _)) => (name, &line[name.len() + 1..]),
        None => (line.strip_suffix(':')?, ""),
    };
    plain(name).then(|| (name.into(), rest))
}
fn value(text: &str) -> Option<Value> {
    Some(match text {
        "{}" => Value::Object(Map::new()),
        "[]" => Value::Array(vec![]),
        "true" => true.into(),
        "false" => false.into(),
        "null" => Value::Null,
        _ if digits(text) => text.parse::<u64>().ok()?.into(),
        _ if text.starts_with('\'') => {
            let (text, rest) = quoted(text)?;
            rest.is_empty().then_some(text)?.into()
        }
        _ => plain(text).then_some(text)?.into(),
    })
}
/// A text in single quotes, which has two of them for one of its own, and what
/// follows it.
fn quoted(line: &str) -> Option<(String, &str)> {
    let mut rest = line.strip_prefix('\'')?;
    let mut text = String::new();
    loop {
        let (part, after) = rest.split_once('\'')?;
        text.push_str(part);
        let Some(more) = after.strip_prefix('\'') else {
            return text.chars().all(printable).then_some((text, after));
        };
        text.push('\'');
        rest = more;
    }
}
/// Whether pnpm writes this text without quotes. YAML takes others for something
/// else, such as a comment.
fn plain(text: &str) -> bool {
    !text.is_empty()
        && text.chars().all(printable)
        && !text.starts_with([' ', '-', '?', ':', ',', '[', ']', '{', '}', '#', '&', '*'])
        && !text.starts_with(['!', '|', '=', '>', '\'', '"', '%', '@', '`'])
        && !text.ends_with([' ', ':'])
        && !text.contains(": ")
        && !text.contains(" #")
}
/// pnpm puts a text with any other character in double quotes.
fn printable(c: char) -> bool {
    let separates = matches!(c, '\u{a0}' | '\u{2028}' | '\u{2029}');
    !c.is_control() && !separates && !matches!(c, '\u{feff}' | '\u{fffe}' | '\u{ffff}')
}
fn digits(text: &str) -> bool {
    let all = !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    all && (text == "0" || !text.starts_with('0'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// As pnpm 10.28.2 writes it.
    const RECORD: &str = "\
hoistPattern:
  - '*'
hoistedDependencies:
  '@vue/shared@3.5.22':
    '@vue/shared': private
  is-number@6.0.0:
    is-number: private
hoistedLocations:
  '@vue/shared@3.5.22':
    - node_modules/@vue/shared
  is-odd@0.1.2:
    - packages/web/node_modules/is-odd
  vue@3.5.22(typescript@5.9.2):
    - node_modules/vue
    - packages/it's/node_modules/vue
ignoredBuilds: []
included:
  dependencies: true
  devDependencies: true
  optionalDependencies: false
injectedDeps: {}
layoutVersion: 5
nodeLinker: isolated
packageManager: pnpm@10.28.2
pendingBuilds: []
prunedAt: Fri, 25 Dec 2026 23:45:10 GMT
publicHoistPattern: []
registries:
  '@jsr': https://npm.jsr.io/
  default: https://registry.npmjs.org/
skipped: []
storeDir: '/home/it''s # mine/.pnpm-store/v10'
virtualStoreDir: .pnpm
virtualStoreDirMaxLength: 120
";

    #[test]
    fn a_record_in_yaml_says_what_the_same_one_in_json_does() {
        let record = parse(RECORD).unwrap();
        let expected = json!({
            "hoistPattern": ["*"],
            "hoistedDependencies": {
                "@vue/shared@3.5.22": {"@vue/shared": "private"},
                "is-number@6.0.0": {"is-number": "private"},
            },
            "hoistedLocations": {
                "@vue/shared@3.5.22": ["node_modules/@vue/shared"],
                "is-odd@0.1.2": ["packages/web/node_modules/is-odd"],
                "vue@3.5.22(typescript@5.9.2)":
                    ["node_modules/vue", "packages/it's/node_modules/vue"],
            },
            "ignoredBuilds": [],
            "included": {
                "dependencies": true,
                "devDependencies": true,
                "optionalDependencies": false,
            },
            "injectedDeps": {},
            "layoutVersion": 5,
            "nodeLinker": "isolated",
            "packageManager": "pnpm@10.28.2",
            "pendingBuilds": [],
            "prunedAt": "Fri, 25 Dec 2026 23:45:10 GMT",
            "publicHoistPattern": [],
            "registries": {
                "@jsr": "https://npm.jsr.io/",
                "default": "https://registry.npmjs.org/",
            },
            "skipped": [],
            "storeDir": "/home/it's # mine/.pnpm-store/v10",
            "virtualStoreDir": ".pnpm",
            "virtualStoreDirMaxLength": 120,
        });
        assert_eq!(record, expected);
        assert!(known(&record));
    }

    #[test]
    #[allow(clippy::disallowed_methods)]
    fn a_record_has_to_say_where_the_store_is() {
        let tmp = crate::disposable::folder().unwrap();
        let modules = tmp.path().canonicalize().unwrap();
        let line = "storeDir: '/home/it''s # mine/.pnpm-store/v10'\n";
        for (store, ours) in [
            (line, true),
            ("", false),
            ("storeDir: .pnpm-store/v10\n", false),
            ("storeDir: {}\n", false),
        ] {
            let yaml = RECORD.replace(line, store);
            let json = parse(&yaml).unwrap().to_string();
            for text in [yaml, json] {
                std::fs::write(modules.join(".modules.yaml"), &text).unwrap();
                assert_eq!(read(&modules).is_ok(), ours, "{text}");
            }
        }
    }

    /// Wherever the file ends too early, something is missing.
    #[test]
    fn a_record_that_was_cut_off_is_none() {
        for end in 0..RECORD.len() {
            let part = parse(&RECORD[..end]);
            assert!(!part.is_some_and(|r| known(&r)), "{}", &RECORD[..end]);
        }
    }

    #[test]
    fn a_record_in_another_form_is_none() {
        for (from, to) in [
            // Other ways to write YAML.
            ("layoutVersion", "# mine\nlayoutVersion"),
            ("layoutVersion", "\nlayoutVersion"),
            ("layoutVersion: 5", "layoutVersion: 5 # mine"),
            ("layoutVersion: 5", "layoutVersion:  5"),
            ("layoutVersion: 5", "layoutVersion:\t5"),
            ("layoutVersion: 5", "layoutVersion:5"),
            ("layoutVersion: 5", "layoutVersion:"),
            ("layoutVersion: 5", "layoutVersion: 5\r"),
            ("layoutVersion: 5", "? layoutVersion\n: 5"),
            (".pnpm\n", "\".pnpm\"\n"),
            (".pnpm\n", "&a .pnpm\n"),
            (".pnpm\n", "!!str .pnpm\n"),
            (".pnpm\n", ">-\n  .pnpm\n"),
            (".pnpm\n", "|-\n  .pnpm\n"),
            (".pnpm\n", ".pnpm\n  more\n"),
            ("skipped: []", "skipped: [a]"),
            ("injectedDeps: {}", "injectedDeps: {a: b}"),
            ("hoistPattern:", "---\nhoistPattern:"),
            ("120\n", "120\n...\n"),
            ("120\n", "120\n\n"),
            // Set in by more or fewer spaces.
            ("    - node_modules/vue", "      - node_modules/vue"),
            ("    - node_modules/vue", "   - node_modules/vue"),
            ("    - node_modules/vue", "  - node_modules/vue"),
            ("    - node_modules/vue", "    -  node_modules/vue"),
            ("    - node_modules/vue", "    - - node_modules/vue"),
            ("    - node_modules/vue", "    - a: node_modules/vue"),
            ("  is-odd", "   is-odd"),
            ("  is-odd", "is-odd"),
            // The same name twice, or not in order.
            ("skipped: []", "skipped: []\nskipped: []"),
            ("nodeLinker: isolated\n", ""),
            ("storeDir", "nodeLinker"),
            // A text that doesn't end.
            ("/v10'", "/v10"),
            ("/v10'", "/v10' more"),
            ("it''s # mine", "it's # mine"),
        ] {
            let other = RECORD.replacen(from, to, 1);
            assert_ne!(other, RECORD, "{from:?}");
            let read = parse(&other);
            // Only a missing name can still be read, and then nobody finds it.
            match to {
                "" => assert!(read.unwrap()["nodeLinker"].is_null()),
                _ => assert_eq!(read, None, "{from:?} {to:?}"),
            }
        }
        assert_eq!(parse(""), None);
        assert_eq!(parse("\n"), None);
        // Nothing nests this deep.
        let deep: String = (0..9).map(|n| "  ".repeat(n) + "a:\n").collect();
        assert_eq!(parse(&format!("{deep}{}a: 1\n", "  ".repeat(9))), None);
    }

    /// The commands or the store of any other version can differ.
    #[test]
    fn only_versions_whose_installs_botmop_can_check_count() {
        for (version, ours) in [
            ("pnpm@10.13.0", true),
            ("pnpm@10.28.2", true),
            ("pnpm@10.12.4", false),
            ("pnpm@10.29.0", false),
            ("pnpm@10.28.2-0", false),
            ("pnpm@10.28", false),
            ("pnpm@9.15.9", false),
            ("pnpm@11.13.0", false),
            ("@pnpm/core@10.28.2", false),
        ] {
            let mut record = parse(RECORD).unwrap();
            record["packageManager"] = version.into();
            assert_eq!(known(&record), ours, "{version}");
        }
    }
}
