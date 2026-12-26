//! `botmop on`, `off` and `status` on a made-up computer.
#![allow(clippy::disallowed_methods)]
use super::*;
use crate::sample::{Computer, HOUR};
use botmop::{
    job::{Job, Kind},
    journal::{Action, Phase, Rule},
    removal::Method,
};
use std::{cell::RefCell, fs, sync::atomic::Ordering::Relaxed};

/// Who gives a command.
#[derive(Clone, Copy)]
struct Who {
    terminal: bool,
    agent: Option<&'static str>,
    /// Whether they type the word that Botmop asks for.
    agrees: bool,
    json: bool,
}
const PERSON: Who = Who {
    terminal: true,
    agent: None,
    agrees: true,
    json: false,
};
const SCRIPT: Who = Who {
    terminal: false,
    ..PERSON
};
/// An agent can have a terminal of its own.
const AGENT: Who = Who {
    agent: Some("Codex"),
    ..PERSON
};
/// What a command printed, asked for and failed with.
struct Said {
    out: String,
    asked: Vec<String>,
    error: Option<String>,
}
impl Said {
    fn json(&self) -> serde_json::Value {
        serde_json::from_str(&self.out).unwrap()
    }
    #[track_caller]
    fn has(&self, parts: &[&str]) {
        for part in parts {
            assert!(self.out.contains(part), "lost {part:?}:\n{}", self.out);
        }
    }
}
fn give(c: &Computer, who: Who, command: impl FnOnce(&World, &mut Shell) -> Result<()>) -> Said {
    let mut world = c.world();
    world.agent = who.agent;
    let (mut out, asked) = (vec![], RefCell::new(vec![]));
    let ask = |word: &str| {
        assert!(who.terminal, "asked without a terminal");
        asked.borrow_mut().push(word.to_string());
        Ok(who.agrees)
    };
    let find = || {
        let all = fs::read_dir(c.root.join("dev"))?;
        all.map(|e| Ok(e?.path())).collect()
    };
    let mut shell = Shell {
        out: &mut out,
        json: who.json,
        terminal: who.terminal,
        live: Shown::Not,
        ask: &ask,
        find: &find,
    };
    let result = command(&world, &mut shell);
    Said {
        out: String::from_utf8(out).unwrap(),
        asked: asked.into_inner(),
        error: result.err().map(|e| format!("{e:#}")),
    }
}
const ALL: On = On {
    projects: &[],
    days: None,
    yes: false,
};
const YES: On = On { yes: true, ..ALL };
fn turn_on(c: &Computer) -> Said {
    let said = give(c, PERSON, |w, s| on(w, s, &ALL));
    assert!(said.error.is_none(), "{:?}", said.error);
    said
}
fn facts(c: &Computer) -> Facts {
    Facts::read(&c.world()).unwrap()
}
/// Nothing that Botmop keeps or runs is there.
#[track_caller]
fn untouched(c: &Computer) {
    assert!(!c.root.join("state/journal.json").exists());
    assert!(!c.root.join("jobs").exists() && !c.root.join("timer-on").exists());
    assert!(c.path("atlas", "checkout").exists());
}

#[test]
fn on_shows_the_list_asks_once_and_turns_it_on() {
    let c = Computer::new(Kind::Systemd);
    let no = Who {
        agrees: false,
        ..PERSON
    };
    let said = give(&c, no, |w, s| on(w, s, &ALL));
    said.has(&[
        "Turn on automatic cleanup for atlas?",
        "Goes now: 1 worktree · ",
        "atlas / claude/checkout",
        "merged   quiet 4 days",
        "Waiting 1   Not merged 1",
        "unused and quiet for 3 days.",
        "A worktree with a .env file or a database waits for you.",
    ]);
    assert!(said.asked == ["y"] && said.error.is_none());
    untouched(&c);

    let said = turn_on(&c);
    said.has(&[
        "Automatic cleanup is on.",
        "Set aside 1 worktree",
        "botmop off brings them back.",
    ]);
    assert_eq!(said.asked, ["y"]);
    assert!(!c.path("atlas", "checkout").exists() && c.path("atlas", "coupons").exists());
    let auto = c.state().auto.unwrap();
    assert!(auto.by.is_none() && auto.days == 3);
    // Again, it only says so.
    let said = turn_on(&c);
    said.has(&["Automatic cleanup is on for atlas."]);
    assert!(said.asked.is_empty());
}

#[test]
fn a_script_or_an_agent_cannot_say_yes_without_permission() {
    let c = Computer::new(Kind::Systemd);
    for who in [SCRIPT, AGENT] {
        for json in [false, true] {
            let said = give(&c, Who { json, ..who }, |w, s| on(w, s, &YES));
            assert!(
                said.error
                    .clone()
                    .unwrap()
                    .starts_with("Only you can turn this on")
            );
            assert!(said.asked.is_empty() && said.out.is_empty(), "{}", said.out);
            untouched(&c);
        }
        // The list is for everyone, and nobody asks for a yes.
        let said = give(&c, who, |w, s| on(w, s, &ALL));
        said.has(&["Goes now: 1 worktree", "Nothing changed."]);
        assert!(said.asked.is_empty() && said.error.is_none());
        let said = give(&c, Who { json: true, ..who }, |w, s| on(w, s, &ALL));
        let value = said.json();
        assert!(value["on"] == false && value["changed"] == false);
        assert_eq!(value["goes"][0]["branch"], "claude/checkout");
        assert_eq!(value["waiting"][0]["code"], "not_merged");
        untouched(&c);
        // Neither can give the permission.
        let said = give(&c, who, |w, s| scripts(w, s, Some(true)));
        assert!(
            said.error
                .clone()
                .unwrap()
                .starts_with("Only you can allow this")
        );
        assert!(scripts_allowed(&c.dir()).is_none() && said.asked.is_empty());
    }
}

#[test]
fn with_permission_a_script_turns_it_on_and_status_names_it() {
    for (who, by) in [(SCRIPT, "A script"), (AGENT, "Codex")] {
        let c = Computer::new(Kind::Systemd);
        let no = Who {
            agrees: false,
            ..PERSON
        };
        let said = give(&c, no, |w, s| scripts(w, s, Some(true)));
        assert_eq!(said.asked, ["ALLOW"]);
        assert!(scripts_allowed(&c.dir()).is_none());
        let said = give(&c, PERSON, |w, s| scripts(w, s, Some(true)));
        said.has(&["Agents and scripts may turn on automatic cleanup, since Today "]);

        // It still takes --yes.
        let said = give(&c, who, |w, s| on(w, s, &ALL));
        said.has(&["Nothing changed. Add --yes to turn it on."]);
        assert!(c.state().auto.is_none());
        let said = give(&c, who, |w, s| on(w, s, &YES));
        assert!(said.error.is_none() && said.asked.is_empty());
        assert!(!c.path("atlas", "checkout").exists());
        let text = status(&facts(&c)).join("\n");
        assert!(text.contains(&format!("by {by}")), "{text}");
        assert_eq!(status_json(&facts(&c))["by"], by);

        // Whoever changes it later, that stays.
        c.tree("studio", "brand-colors", true);
        let more = [c.root.join("dev/studio")];
        let ask = On {
            projects: &more,
            ..ALL
        };
        assert!(give(&c, PERSON, |w, s| on(w, s, &ask)).error.is_none());
        let auto = c.state().auto.unwrap();
        assert!(auto.projects.len() == 2 && auto.by.as_deref() == Some(by));

        // An agent can take the permission back, but not give it again.
        let said = give(&c, who, |w, s| scripts(w, s, Some(false)));
        said.has(&["Only you can turn on automatic cleanup."]);
        give(&c, who, |w, s| off(w, s, false));
        let said = give(&c, who, |w, s| on(w, s, &YES));
        assert!(
            said.error
                .clone()
                .unwrap()
                .starts_with("Only you can turn this on")
        );
        assert!(c.state().auto.is_none() && c.path("atlas", "checkout").exists());
    }
}

#[test]
fn a_permission_taken_back_meanwhile_does_not_count() {
    let c = Computer::new(Kind::Systemd);
    give(&c, PERSON, |w, s| scripts(w, s, Some(true)));
    let said = give(&c, AGENT, |w, s| {
        let looked = Facts::read(w)?;
        assert!(w.allowed());
        let projects = vec![Project::find(&c.root.join("dev/atlas"))?];
        let auto = Auto {
            since: (w.now)(),
            days: 3,
            projects,
            left_out: vec![],
            by: Some("Codex".into()),
        };
        give(&c, PERSON, |w, s| scripts(w, s, Some(false)));
        let list = Looked::default();
        let before = &looked.state.auto;
        let (kept, older, person) = (BTreeSet::new(), Older::default(), s.person(w));
        automatic::turn_on(w, auto, before, kept, &list, &older, person).map(drop)
    });
    assert!(said.error.unwrap().starts_with("Only you can turn this on"));
    assert!(c.state().auto.is_none() && !c.root.join("timer-on").exists());
    assert!(c.path("atlas", "checkout").exists());
}

#[test]
fn a_permission_that_cannot_be_read_is_none() {
    let c = Computer::new(Kind::Systemd);
    for text in ["", "true", "[1]", "null", "{\"at\": 1}", "\"yes\""] {
        fs::write(c.dir().join(SCRIPTS), text).unwrap();
        assert!(scripts_allowed(&c.dir()).is_none(), "{text}");
    }
}

#[test]
fn one_project_at_a_time_and_other_days() {
    let c = Computer::new(Kind::Systemd);
    let brand = c.tree("studio", "brand-colors", true);
    c.tree("notes", "quick-search", true);
    c.at(4 * DAY + HOUR);
    let (atlas, studio) = (c.root.join("dev/atlas"), c.root.join("dev/studio"));
    let one = [atlas.clone()];
    let ask = On {
        projects: &one,
        days: Some(5),
        yes: false,
    };
    let said = give(&c, PERSON, |w, s| on(w, s, &ask));
    said.has(&["for atlas?", "Goes now: nothing", "quiet for 5 days."]);
    let auto = c.state().auto.unwrap();
    assert!(auto.projects.len() == 1 && auto.projects[0].repo == atlas);
    assert!(auto.days == 5 && brand.exists());

    // Waiting longer needs no yes. Waiting less does, and says what goes.
    let days = |days| On {
        days: Some(days),
        ..ALL
    };
    let said = give(&c, SCRIPT, |w, s| on(w, s, &days(9)));
    said.has(&["Automatic cleanup waits for 9 days now."]);
    assert!(said.error.is_none() && c.state().auto.unwrap().days == 9);
    let said = give(&c, SCRIPT, |w, s| on(w, s, &days(3)));
    said.has(&["Wait only 3 days from now on?", "Goes now: 1 worktree"]);
    assert!(c.state().auto.unwrap().days == 9 && c.path("atlas", "checkout").exists());
    let said = give(&c, PERSON, |w, s| on(w, s, &days(3)));
    assert!(said.asked == ["y"] && !c.path("atlas", "checkout").exists());

    // Another project adds to the ones it has, from any folder inside it.
    let more = [brand.clone()];
    let ask = On {
        projects: &more,
        ..ALL
    };
    let said = give(&c, PERSON, |w, s| on(w, s, &ask));
    said.has(&[
        "Add studio to automatic cleanup?",
        "studio / claude/brand-colors",
    ]);
    let auto = c.state().auto.unwrap();
    assert!(auto.projects.iter().any(|p| p.repo == studio) && auto.projects.len() == 2);
    assert!(!brand.exists() && c.path("notes", "quick-search").exists());

    let none = [c.root.join("claude")];
    let ask = On {
        projects: &none,
        ..ALL
    };
    let said = give(&c, PERSON, |w, s| on(w, s, &ask));
    assert!(
        said.error
            .clone()
            .unwrap()
            .starts_with("No Git project in ")
    );
}

#[test]
fn off_never_asks_and_puts_everything_back() {
    let c = Computer::new(Kind::Systemd);
    let checkout = c.path("atlas", "checkout");
    turn_on(&c);
    assert!(!checkout.exists());
    let said = give(&c, AGENT, |w, s| off(w, s, false));
    said.has(&["Automatic cleanup is off. 1 worktree went back."]);
    assert!(said.asked.is_empty() && said.error.is_none());
    assert!(checkout.join("page.txt").is_file() && c.state().auto.is_none());
    assert!(!c.root.join("jobs/botmop.timer").exists() && !c.root.join("timer-on").exists());
    // Twice is fine.
    let json = Who {
        json: true,
        ..SCRIPT
    };
    let value = give(&c, json, |w, s| off(w, s, false)).json();
    assert!(value["on"] == false && value["put_back"] == 0);
}

#[test]
fn off_removes_a_job_that_lost_its_setting() {
    let c = Computer::new(Kind::Systemd);
    turn_on(&c);
    let mut j = open(&c.world()).unwrap();
    j.set_auto(None).unwrap();
    drop(j);
    assert!(c.root.join("jobs/botmop.timer").exists());
    let said = give(&c, PERSON, |w, s| off(w, s, false));
    assert!(said.error.is_none(), "{:?}", said.error);
    assert!(!c.root.join("jobs/botmop.timer").exists());
}

#[test]
fn off_everything_deletes_only_what_is_botmops() {
    let c = Computer::new(Kind::Systemd);
    let checkout = c.path("atlas", "checkout");
    fs::write(checkout.join("test.log"), "passed").unwrap();
    c.at(4 * DAY + HOUR);
    turn_on(&c);
    c.hourly();
    c.hourly();
    assert_eq!(c.state().receipts[0].phase, Phase::Removed);
    let mine = c.dir().join("my-notes.txt");
    fs::write(&mine, "keep this").unwrap();
    // One looks like a job file that Botmop keeps, and one is.
    let like = c.dir().join("replaced-notes.json");
    let job = c.dir().join("replaced-botmop.timer.json");
    fs::write(&like, "{}").unwrap();
    fs::write(&job, "\"[Timer]\"").unwrap();

    for who in [
        SCRIPT,
        AGENT,
        Who {
            json: true,
            ..PERSON
        },
    ] {
        let said = give(&c, who, |w, s| off(w, s, true));
        assert!(
            said.error
                .clone()
                .unwrap()
                .starts_with("Only you can delete")
        );
        assert!(c.state().auto.is_some());
    }
    // Without the word, it's off and the history stays.
    let no = Who {
        agrees: false,
        ..PERSON
    };
    let said = give(&c, no, |w, s| off(w, s, true));
    said.has(&[
        "settings, its history of 1 cleanup and 1 copy of local files (6 B).",
        "No undo.",
    ]);
    assert_eq!(said.asked, ["DELETE"]);
    let state = c.state();
    assert!(state.auto.is_none() && state.receipts.len() == 1);
    assert_eq!(copies::list(&c.dir()).unwrap().kept.len(), 1);

    let said = give(&c, PERSON, |w, s| off(w, s, true));
    said.has(&["Deleted.", "my-notes.txt, which isn't Botmop's"]);
    assert_eq!(fs::read_to_string(&mine).unwrap(), "keep this");
    let mut left: Vec<_> = fs::read_dir(c.dir())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    left.retain(|name| !["lock", "run", "undo"].iter().any(|own| name == own));
    left.sort();
    assert_eq!(left, ["my-notes.txt", "replaced-notes.json"]);
    fs::remove_file(&like).unwrap();
    assert!(c.path("atlas", "coupons").exists());
    // Without other files, the folder goes too, and a new start works.
    fs::remove_file(&mine).unwrap();
    give(&c, PERSON, |w, s| off(w, s, true));
    assert!(!c.dir().exists());
    c.tree("atlas", "nav", true);
    c.at(4 * DAY + HOUR);
    turn_on(&c);
    assert!(!c.path("atlas", "nav").exists());
}

#[test]
fn off_everything_waits_for_folders_that_did_not_go_back() {
    let c = Computer::new(Kind::Systemd);
    let checkout = c.path("atlas", "checkout");
    turn_on(&c);
    // Something else took its place.
    fs::create_dir_all(&checkout).unwrap();
    fs::write(checkout.join("other.txt"), "mine").unwrap();
    let said = give(&c, PERSON, |w, s| off(w, s, true));
    assert_eq!(
        said.error.clone().unwrap(),
        "Some worktrees are still set aside"
    );
    assert!(said.asked.is_empty());
    said.has(&["not everything went back", "botmop history"]);
    let held = c.dir().join(&c.state().receipts[0].id);
    for everything in [true, false] {
        let said = give(&c, PERSON, |w, s| off(w, s, everything));
        assert!(said.error.unwrap().contains("still set aside"));
        assert!(said.asked.is_empty() && held.join("page.txt").is_file());
    }
    // Once its place is free, the same command finishes.
    fs::rename(&checkout, c.root.join("other")).unwrap();
    let said = give(&c, SCRIPT, |w, s| off(w, s, false));
    said.has(&["Automatic cleanup is off. 1 worktree went back."]);
    assert!(said.error.is_none() && checkout.join("page.txt").is_file());
}

#[test]
fn off_everything_waits_for_missing_local_files() {
    let c = Computer::new(Kind::Systemd);
    let checkout = c.path("atlas", "checkout");
    fs::write(checkout.join("test.log"), "passed").unwrap();
    c.at(4 * DAY + HOUR);
    turn_on(&c);
    // A check stopped while it deleted the worktree, and the copy it had made
    // of the local files isn't complete any more.
    let mut j = open(&c.world()).unwrap();
    let r = j.data.receipts[0].clone();
    let staged = j.stage(&r.id);
    let tree = git::lookup(&r.tree.repo, &staged).unwrap();
    let saved = copies::save(&j.dir, &r.id, &tree, &|_| false, r.changed, &mut || Ok(()))
        .unwrap()
        .saved;
    assert!(saved.is_some());
    j.data.receipts[0].phase = Phase::Removing;
    j.save().unwrap();
    drop(j);
    fs::remove_file(staged.join("test.log")).unwrap();
    fs::remove_dir_all(copies::folder(&c.dir(), &r.id).join("files")).unwrap();
    let said = give(&c, PERSON, |w, s| off(w, s, true));
    said.has(&["not everything went back. 1 worktree went back."]);
    said.has(&["  Stopped partway", "Run botmop restore R000001 again"]);
    let error = said.error.clone().unwrap();
    assert!(error.contains("without all of their files"), "{error}");
    assert!(said.asked.is_empty() && c.state().auto.is_none());
    // That holds later too: the copy is all there is of those files.
    let said = give(&c, PERSON, |w, s| off(w, s, true));
    assert!(said.asked.is_empty() && said.error.unwrap().contains("without all of"));
    let j = open(&c.world()).unwrap();
    assert!(copies::partly_back(&c.dir(), &j.data.receipts[0]));
    assert!(j.erase().is_err());
    // So it does for a worktree that a person removed and restored.
    let mut j = open(&c.world()).unwrap();
    j.data.receipts[0].phase = Phase::Restored;
    j.data.receipts[0].retirement.as_mut().unwrap().grant = None;
    assert!(copies::unfinished(&c.dir(), &j.data.receipts[0]));
    j.save().unwrap();
    drop(j);
    let said = give(&c, PERSON, |w, s| off(w, s, true));
    let error = said.error.unwrap();
    assert!(error.contains("or give them up with botmop discard R000001"));
    assert!(said.asked.is_empty() && c.state().receipts.len() == 1);
    assert!(checkout.join("page.txt").is_file() && c.state().receipts.len() == 1);
}

#[test]
fn on_and_off_name_the_line_for_cron() {
    let c = Computer::new(Kind::Cron);
    let said = turn_on(&c);
    said.has(&["Add this line with crontab -e"]);
    let line = said.out.lines().last().unwrap().to_string();
    assert!(line.contains(" * * * *"), "{line}");
    let said = give(&c, PERSON, |w, s| off(w, s, false));
    said.has(&["Delete this line with crontab -e:", &line]);
    assert!(said.error.is_none());
    // A script gets the line too.
    let json = Who {
        json: true,
        ..PERSON
    };
    let value = give(&c, json, |w, s| on(w, s, &YES)).json();
    assert!(value["on"] == true && value["cron"].is_string());
    let value = give(&c, json, |w, s| off(w, s, false)).json();
    assert!(value["on"] == false && value["cron"].is_string());
    let value = give(&c, json, |w, s| off(w, s, false)).json();
    assert!(value["cron"].is_null());
}

#[test]
fn off_everything_names_the_line_for_cron_that_a_rule_needed() {
    let c = Computer::new(Kind::Cron);
    turn_on(&c);
    let mut j = open(&c.world()).unwrap();
    let auto = j.data.auto.clone().unwrap();
    j.data.rules.push(Rule {
        id: "A000001".into(),
        auto: false,
        ..auto.rule(&auto.projects[0])
    });
    j.save().unwrap();
    drop(j);
    let line = Job::load(&c.dir()).unwrap().cron();
    let said = give(&c, PERSON, |w, s| off(w, s, false));
    assert!(said.error.is_none() && !said.out.contains(&line));
    let said = give(&c, PERSON, |w, s| off(w, s, true));
    assert!(said.error.is_none(), "{:?}", said.error);
    said.has(&["Delete this line with crontab -e:", &line, "Deleted."]);
}

#[test]
fn off_everything_keeps_the_history_until_git_is_done() {
    let c = Computer::new(Kind::Systemd);
    turn_on(&c);
    c.hourly();
    c.hourly();
    let repo = c.root.join("dev/atlas");
    let head = c.state().receipts[0].tree.head.clone();
    let refs = || c.git(&repo, &["for-each-ref", "--format=%(refname)"]);
    let saved = "refs/botmop/recovery/R000001";
    assert!(refs().contains(saved));
    // Another Git command is at work on that reference.
    let lock = repo.join(".git").join(format!("{saved}.lock"));
    fs::create_dir_all(lock.parent().unwrap()).unwrap();
    fs::write(&lock, "").unwrap();
    let said = give(&c, PERSON, |w, s| off(w, s, true));
    let error = said.error.unwrap();
    assert!(error.contains("Nothing was deleted"), "{error}");
    assert!(c.state().receipts.len() == 1 && refs().contains(saved));
    fs::remove_file(&lock).unwrap();
    // Nobody else has this commit, so it stays, under a name of its own.
    c.git(&repo, &["checkout", "-q", "--orphan", "fresh"]);
    c.git(&repo, &["commit", "-qm", "Start over"]);
    let coupons = c.path("atlas", "coupons");
    c.git(&repo, &["worktree", "remove", coupons.to_str().unwrap()]);
    let all = ["branch", "-qD", "main", "claude/checkout", "claude/coupons"];
    c.git(&repo, &all);
    let said = give(&c, PERSON, |w, s| off(w, s, true));
    let kept = format!("refs/botmop/kept/{head}");
    said.has(&[&kept, "Deleted."]);
    assert!(refs().contains(&kept) && !refs().contains(saved));
    assert!(!c.dir().exists());
}

#[test]
fn a_yes_to_an_old_list_changes_nothing() {
    let c = Computer::new(Kind::Systemd);
    turn_on(&c);
    give(&c, PERSON, |w, s| off(w, s, false));
    let checkout = c.path("atlas", "checkout");
    c.later(HOUR);
    let said = give(&c, PERSON, |w, s| {
        // Someone turns it on in another window, for longer.
        let ask = |_: &str| {
            let days = On {
                days: Some(30),
                ..ALL
            };
            assert!(give(&c, PERSON, |w, s| on(w, s, &days)).error.is_none());
            Ok(true)
        };
        let (json, terminal, find) = (s.json, s.terminal, s.find);
        let out = &mut *s.out;
        let mut other = Shell {
            out,
            json,
            terminal,
            live: Shown::Not,
            ask: &ask,
            find,
        };
        on(w, &mut other, &ALL)
    });
    let error = said.error.unwrap();
    assert!(error.contains("changed in another window"), "{error}");
    assert_eq!(c.state().auto.unwrap().days, 30);
    assert!(checkout.exists());
}

#[test]
fn status_says_what_the_screen_shows() {
    let c = Computer::new(Kind::Systemd);
    assert_eq!(
        status(&facts(&c)),
        ["Automatic cleanup is off. Turn it on with botmop on."]
    );
    assert_eq!(status_json(&facts(&c)), serde_json::json!({"on": false}));
    turn_on(&c);
    let text = status(&facts(&c)).join("\n");
    for part in [
        "Automatic cleanup is on for atlas.",
        "Turned on    Today ",
        "Waits for    3 days without use",
        "Last run     Today ",
        "1 set aside",
        "Next run     ",
        "Set aside 1 worktree",
        "atlas / claude/checkout   botmop restore R000001",
        "Waiting\n  atlas / claude/coupons   1 commit isn't merged",
    ] {
        assert!(text.contains(part), "lost {part:?}:\n{text}");
    }
    assert!(!text.contains(" by "), "{text}");
    let value = status_json(&facts(&c));
    assert_eq!(value["set_aside"][0]["receipt"], "R000001");
    let at = value["set_aside"][0]["deleted_at"].as_u64().unwrap();
    assert!(at > c.now.load(Relaxed) && at <= c.now.load(Relaxed) + 2 * HOUR);
    assert!(value["problem"].is_null() && value["by"].is_null());
    c.hourly();
    c.hourly();
    let value = status_json(&facts(&c));
    assert!(value["removed"] == 1 && value["set_aside"] == serde_json::json!([]));
    assert!(
        status(&facts(&c))
            .join("\n")
            .contains("Removed      1 worktree")
    );
}

/// One that waits for a decision about a file isn't set aside any more.
#[test]
fn one_that_is_back_without_a_local_file_is_not_called_set_aside() {
    let c = Computer::new(Kind::Systemd);
    fs::write(c.path("atlas", "checkout").join("test.log"), "passed").unwrap();
    c.at(4 * DAY + HOUR);
    turn_on(&c);
    let before = botmop::report::before(&c.state());
    // Another check can have died in the middle of the removal, and then only
    // where the worktree is changes.
    let mut j = open(&c.world()).unwrap();
    let phase = std::mem::replace(&mut j.data.receipts[0].phase, Phase::Removing);
    let removing = botmop::report::before(&j.data);
    j.data.receipts[0].phase = phase;
    drop(j);
    c.cut_off();
    c.hourly();
    let changes = |before, told: &[&str]| {
        let told = told.iter().map(|id| id.to_string()).collect();
        botmop::report::changes(before, &told, &c.state())
    };
    let text = changes(&before, &[]);
    assert_eq!(changes(&removing, &[]), text);
    // It says so once. A run can have stopped right after it put the worktree
    // back, and then the next one says so.
    let now = botmop::report::before(&c.state());
    c.hourly();
    assert_eq!(changes(&now, &["R000001"]), "");
    assert_eq!(changes(&now, &[]), text);
    let partly = botmop::report::partly(&c.state());
    assert!(partly.iter().eq(["R000001"]));
    let title = "**Botmop put back 1 worktree without all of its files** · see `botmop status`";
    assert!(text.starts_with(title), "{text}");
    let line = "- `atlas / checkout` · `botmop restore R000001`";
    assert!(text.contains(line) && !text.contains("review"), "{text}");
    let text = status(&facts(&c)).join("\n");
    let part = "\n1 worktree is back, but not all of its local files are.\n  atlas / claude/checkout   botmop restore R000001\n";
    assert!(text.contains(part), "{text}");
    assert!(
        text.contains("claude/checkout   Back without all of its files"),
        "{text}"
    );
    assert!(!text.to_lowercase().contains("set aside"), "{text}");
    let value = status_json(&facts(&c));
    assert_eq!(value["set_aside"], serde_json::json!([]));
    assert_eq!(value["partly_back"][0]["receipt"], "R000001");
    // Turning it off tries again, also a second time.
    for _ in 0..2 {
        let said = give(&c, PERSON, |w, s| off(w, s, false));
        said.has(&[
            "Automatic cleanup is off, but not everything went back.",
            "R000001  Stopped partway · Restored the worktree, but not all of its local files.",
        ]);
        assert!(!said.out.contains("aside"), "{}", said.out);
        let error = said.error.unwrap();
        assert_eq!(error, "Some worktrees came back without all of their files");
    }
    // A rule leaves one open too, and the history can't go before that ends.
    let mut j = open(&c.world()).unwrap();
    let retirement = j.data.receipts[0].retirement.as_mut().unwrap();
    retirement.grant = Some("A000001".into());
    j.save().unwrap();
    drop(j);
    let error = give(&c, PERSON, |w, s| off(w, s, true)).error.unwrap();
    assert!(
        error.contains("came back without all of its local files"),
        "{error}"
    );
    assert!(error.contains("botmop discard R000001"), "{error}");
}

/// Whoever closes one of those has decided about it, also on the day it came back.
/// The copy still has the file for `botmop restore`.
#[test]
fn discard_ends_a_cleanup_that_is_back_in_part() {
    let c = Computer::new(Kind::Systemd);
    let checkout = c.path("atlas", "checkout");
    fs::write(checkout.join("test.log"), "passed").unwrap();
    c.at(4 * DAY + HOUR);
    turn_on(&c);
    c.cut_off();
    c.hourly();
    let mut j = open(&c.world()).unwrap();
    assert!(maintenance::left(&j.dir, &j.data.receipts[0]));
    let now = c.now.load(Relaxed);
    let host = c.world().host;
    maintenance::discard(&mut j, "R000001", &*host, now).unwrap();
    drop(j);
    let ended = |c: &Computer| {
        let r = c.state().receipts[0].clone();
        assert!(r.closed && r.phase == Phase::Restored, "{r:?}");
        assert!(!maintenance::left(&c.dir(), &r));
        assert!(copies::unfinished(&c.dir(), &r));
    };
    ended(&c);
    // The worktree is still a finished one, so the next check sets it aside
    // again. That is a cleanup of its own.
    c.hourly();
    ended(&c);
    assert_eq!(c.state().receipts[1].phase, Phase::Staged);
    let said = give(&c, PERSON, |w, s| off(w, s, false));
    assert!(said.error.is_none(), "{:?}", said.error);
    assert!(
        !said.out.contains("not everything went back"),
        "{}",
        said.out
    );
    ended(&c);
    // The file that was in the way is still the person's.
    let mine = checkout.join("test.log");
    assert_eq!(fs::read_to_string(&mine).unwrap(), "someone's");
    // They can still change their mind, and then it's open until that is done.
    let mut j = open(&c.world()).unwrap();
    maintenance::restore(&mut j, "R000001", now).unwrap_err();
    assert!(!j.data.receipts[0].closed);
    fs::remove_file(&mine).unwrap();
    maintenance::restore(&mut j, "R000001", now).unwrap();
    assert_eq!(fs::read_to_string(&mine).unwrap(), "passed");
    assert!(!maintenance::left(&j.dir, &j.data.receipts[0]));
}

#[test]
fn status_names_the_problem_and_on_repairs_it() {
    let c = Computer::new(Kind::Systemd);
    turn_on(&c);
    c.hourly();
    let moved = c.root.join("bin/moved");
    fs::rename(c.root.join("bin/botmop"), &moved).unwrap();
    *c.program.lock().unwrap() = Ok(moved.clone());
    let lines = status(&facts(&c));
    assert!(
        lines[1].ends_with("Botmop was moved. Repair with botmop on."),
        "{lines:?}"
    );
    let value = status_json(&facts(&c));
    assert!(value["problem"].is_string() && value["next_run"].is_null());
    assert!(lines.contains(&"Next run     Once it's repaired".into()));
    // The setting is still the person's, so anyone can repair the job.
    let said = give(&c, AGENT, |w, s| on(w, s, &ALL));
    said.has(&["Automatic cleanup runs again."]);
    assert!(said.error.is_none() && facts(&c).trouble.is_none());
    assert_eq!(Job::load(&c.dir()).unwrap().program, moved);
    assert!(c.state().auto.unwrap().by.is_none());
}

#[test]
fn a_program_in_a_passing_place_or_a_pause_stops_on() {
    let c = Computer::new(Kind::Systemd);
    let why = "Botmop runs from /tmp, a temporary folder";
    *c.program.lock().unwrap() = Err(why.into());
    let said = give(&c, PERSON, |w, s| on(w, s, &YES));
    assert!(said.error.clone().unwrap().contains("a temporary folder"));
    let said = give(&c, PERSON, |w, s| on(w, s, &ALL));
    assert!(said.error.is_some() && said.asked.is_empty());
    // An agent or a script can still look at the list.
    for who in [AGENT, SCRIPT] {
        let said = give(&c, who, |w, s| on(w, s, &ALL));
        assert!(said.error.is_none(), "{:?}", said.error);
        said.has(&["Turn on automatic cleanup", "Nothing changed."]);
    }
    untouched(&c);
    *c.program.lock().unwrap() = Ok(c.root.join("bin/botmop"));
    let mut j = open(&c.world()).unwrap();
    j.data.paused = true;
    j.save().unwrap();
    drop(j);
    let said = give(&c, PERSON, |w, s| on(w, s, &YES));
    assert!(said.error.clone().unwrap().contains("Cleanup is paused"));
    assert!(c.state().auto.is_none() && c.path("atlas", "checkout").exists());
    // Nor does a repair remove anything while it's paused.
    let mut j = open(&c.world()).unwrap();
    j.data.paused = false;
    j.save().unwrap();
    drop(j);
    turn_on(&c);
    let mut j = open(&c.world()).unwrap();
    j.data.paused = true;
    j.save().unwrap();
    drop(j);
    fs::remove_file(c.root.join("timer-on")).unwrap();
    assert!(facts(&c).trouble.is_some());
    let said = give(&c, PERSON, |w, s| on(w, s, &ALL));
    assert!(said.error.unwrap().contains("Cleanup is paused"));
}

const CLEAN: &str = "{\n  \"model\": \"x\"\n}\n";

#[test]
fn a_yes_takes_over_the_older_rules_and_hooks() {
    let c = Computer::new(Kind::Systemd);
    c.tree("studio", "brand-colors", true);
    let notes = c.tree("notes", "quick-search", true);
    c.at(4 * DAY + HOUR);
    c.rule("atlas", "", 3);
    c.rule("studio", "", 7);
    let files = c.hooks();
    // A hook reported a chat that started, and nobody will report its end.
    let mut j = open(&c.world()).unwrap();
    j.data.sessions.insert(notes.clone(), ["one".into()].into());
    j.save().unwrap();
    drop(j);
    let before = files.clone().map(|f| fs::read_to_string(f).unwrap());

    let no = Who {
        agrees: false,
        ..PERSON
    };
    let said = give(&c, no, |w, s| on(w, s, &ALL));
    said.has(&[
        "Goes now: 2 worktrees",
        "notes / claude/quick-search",
        "Replaces your rules for atlas and studio. studio still waits 7 days.",
        "Removes Botmop's old hooks from Claude Code and Codex.",
    ]);
    // Nothing changes without the yes.
    let state = c.state();
    assert!(state.rules.len() == 2 && state.sessions.len() == 1 && state.auto.is_none());
    assert_eq!(
        files.clone().map(|f| fs::read_to_string(f).unwrap()),
        before
    );
    let json = Who {
        json: true,
        ..SCRIPT
    };
    let value = give(&c, json, |w, s| on(w, s, &ALL)).json();
    assert_eq!(value["replaces"].as_array().unwrap().len(), 2);
    assert_eq!(value["hooks"][1]["removes"], true);

    let said = turn_on(&c);
    said.has(&["Automatic cleanup is on."]);
    assert!(!said.out.contains("commit"), "{}", said.out);
    let state = c.state();
    assert!(state.rules.is_empty() && state.sessions.is_empty());
    let auto = state.auto.unwrap();
    let own = |name: &str| {
        let mut all = auto.projects.iter();
        all.find(|p| p.repo.ends_with(name)).unwrap().days
    };
    assert_eq!(
        (own("atlas"), own("studio"), own("notes")),
        (None, Some(7), None)
    );
    assert_eq!(
        files.map(|f| fs::read_to_string(f).unwrap()),
        [CLEAN, CLEAN]
    );
    assert!(!notes.exists() && !c.path("atlas", "checkout").exists());
    // The one with the longer wait goes when that is over.
    let brand = c.path("studio", "brand-colors");
    c.hourly();
    assert!(brand.exists());
    let text = status(&facts(&c)).join("\n");
    assert!(text.contains("3 days without use, studio 7 days"), "{text}");
    assert!(text.contains("4 of 7 days quiet"), "{text}");
    c.at(8 * DAY);
    c.hourly();
    c.hourly();
    assert!(!brand.exists());
}

#[test]
fn rules_that_do_something_else_stay_with_their_hooks() {
    let c = Computer::new(Kind::Systemd);
    let some = c.rule("atlas", "claude/", 3);
    let files = c.hooks();
    let said = turn_on(&c);
    assert!(
        !said.out.contains("Replaces") && !said.out.contains("hooks"),
        "{}",
        said.out
    );
    assert_eq!(c.state().rules[0].id, some);
    assert!(
        fs::read_to_string(&files[0])
            .unwrap()
            .contains("botmop hook")
    );
    // Turning it off changes nothing about them either.
    let said = give(&c, PERSON, |w, s| off(w, s, false));
    said.has(&["Rules and folders you approved before still count."]);
    assert!(c.state().rules.len() == 1 && c.root.join("jobs/botmop.timer").exists());
    assert!(
        fs::read_to_string(&files[0])
            .unwrap()
            .contains("botmop hook")
    );

    // So does a rule for another project, for another main branch or for
    // build folders. Only the last one here needs no hooks.
    let c = Computer::new(Kind::Systemd);
    c.tree("studio", "brand-colors", true);
    c.at(4 * DAY + HOUR);
    let (atlas, studio) = (c.root.join("dev/atlas"), c.root.join("dev/studio"));
    c.rule("studio", "", 3);
    let base = c.add_rule(&atlas, &atlas.join(".claude"), |remote| Action::Merged {
        remote,
        base: "next".into(),
        prefix: String::new(),
        existing: true,
        generated: true,
        agents: Some(botmop::journal::Agents {
            prefix: String::new(),
            days: 3,
        }),
        local: true,
        ignored: false,
    });
    let place = c.root.join("own");
    fs::create_dir(&place).unwrap();
    let builds = c.add_rule(&studio, &place, |_| Action::Outputs {
        paths: vec!["dist".into()],
        downloads: false,
        method: Method::Permanent,
        days: 3,
    });
    let files = c.hooks();
    let one = [atlas];
    let ask = On {
        projects: &one,
        ..ALL
    };
    let said = give(&c, PERSON, |w, s| on(w, s, &ask));
    assert!(!said.out.contains("Replaces"), "{}", said.out);
    let ids = |c: &Computer| {
        let state = c.state();
        state.rules.iter().map(|r| r.id.clone()).collect::<Vec<_>>()
    };
    assert_eq!(ids(&c).len(), 3);
    assert!(
        fs::read_to_string(&files[0])
            .unwrap()
            .contains("botmop hook")
    );
    // Adding the other project takes over its rule.
    let one = [studio];
    let ask = On {
        projects: &one,
        ..ALL
    };
    let said = give(&c, PERSON, |w, s| on(w, s, &ask));
    said.has(&["Replaces your rule for studio."]);
    assert_eq!(ids(&c), [base, builds.clone()]);
    assert!(
        fs::read_to_string(&files[0])
            .unwrap()
            .contains("botmop hook")
    );
    // A rule for build folders in the whole project covers a worktree that an
    // agent makes there later.
    let state = c.state();
    let mut wide = state.rules.iter().find(|r| r.id == builds).unwrap().clone();
    assert!(!wide.needs_hooks());
    wide.root.clone_from(&wide.repo);
    assert!(wide.needs_hooks());
    // Without the rule that needs them, the hooks go too.
    let mut j = open(&c.world()).unwrap();
    j.data.rules.retain(|r| r.id == builds);
    j.save().unwrap();
    drop(j);
    let said = give(&c, PERSON, |w, s| off(w, s, false));
    said.has(&["Removed Botmop's old hooks from Claude Code and Codex."]);
    assert_eq!(fs::read_to_string(&files[1]).unwrap(), CLEAN);
}

#[test]
fn what_an_older_rule_took_goes_back_first() {
    // It waits for its hour, or a check held it and only a person could get
    // it back.
    for phase in [Phase::Staged, Phase::Held] {
        let c = Computer::new(Kind::Systemd);
        let checkout = c.path("atlas", "checkout");
        let id = c.rule("atlas", "", 3);
        turn_on(&c);
        assert!(!checkout.exists());
        // As if the older rule had taken it.
        let mut j = open(&c.world()).unwrap();
        j.set_auto(None).unwrap();
        let r = &mut j.data.receipts[0];
        r.retirement.as_mut().unwrap().grant = Some(id.clone());
        r.phase = phase;
        j.save().unwrap();
        drop(j);
        assert_eq!(c.rule("atlas", "", 3), id);
        let said = turn_on(&c);
        said.has(&["Replaces your rule for atlas.", "Goes now: nothing"]);
        let state = c.state();
        assert!(checkout.join("page.txt").is_file() && state.rules.is_empty());
        assert!(state.receipts[0].phase == Phase::Restored && state.pins.is_empty());
        // The setting takes it in its own time.
        c.hourly();
        c.hourly();
        assert!(!checkout.exists());
    }
}

#[test]
fn a_worktree_that_cannot_go_back_is_named_and_never_deleted() {
    let c = Computer::new(Kind::Systemd);
    let checkout = c.path("atlas", "checkout");
    let id = c.rule("atlas", "", 3);
    turn_on(&c);
    let mut j = open(&c.world()).unwrap();
    j.set_auto(None).unwrap();
    let retirement = j.data.receipts[0].retirement.as_mut().unwrap();
    retirement.grant = Some(id);
    j.save().unwrap();
    drop(j);
    c.rule("atlas", "", 3);
    // Something else has its place now.
    fs::create_dir(&checkout).unwrap();
    fs::write(checkout.join("mine"), "").unwrap();
    turn_on(&c).has(&["Automatic cleanup is on.", "R000001  Held"]);
    assert!(c.state().rules.is_empty());
    c.at(9 * DAY);
    c.hourly();
    c.hourly();
    let j = open(&c.world()).unwrap();
    let r = &j.data.receipts[0];
    assert!(r.pending() && j.stage(&r.id).join("page.txt").is_file());
    assert!(checkout.join("mine").is_file());
}

#[test]
fn hooks_it_cannot_remove_are_left_with_their_lines() {
    let c = Computer::new(Kind::Systemd);
    let checkout = c.path("atlas", "checkout");
    let [claude, codex] = c.hooks();
    let text = fs::read_to_string(&claude).unwrap() + "// mine\n";
    fs::write(&claude, &text).unwrap();
    // The other file is a link into a repository of dotfiles.
    let dotfiles = c.root.join("dotfiles");
    fs::create_dir(&dotfiles).unwrap();
    let real = dotfiles.join("hooks.json");
    fs::rename(&codex, &real).unwrap();
    std::os::unix::fs::symlink(&real, &codex).unwrap();
    for args in [&["init", "-q"][..], &["add", "."]] {
        c.git(&dotfiles, args);
    }
    let mut j = open(&c.world()).unwrap();
    j.data
        .sessions
        .insert(checkout.clone(), ["one".into()].into());
    j.save().unwrap();
    drop(j);
    let said = turn_on(&c);
    said.has(&[
        "Removes Botmop's old hooks from Codex.",
        "Botmop's old hooks stay in ",
        "claude/settings.json, because it isn't valid JSON. Delete the entries in lines 4 and 5 yourself.",
        "Automatic cleanup is on.",
        "dotfiles has a change to commit, without Botmop's old hooks.",
    ]);
    assert_eq!(fs::read_to_string(&claude).unwrap(), text);
    assert!(codex.is_symlink() && fs::read_to_string(&real).unwrap() == CLEAN);
    // The hook still reports, so its word still counts.
    assert!(checkout.exists() && c.state().sessions.len() == 1);
    // A script reads the same.
    give(&c, PERSON, |w, s| off(w, s, false));
    let json = Who {
        json: true,
        ..PERSON
    };
    let value = give(&c, json, |w, s| on(w, s, &YES)).json();
    let notes = value["notes"].as_array().unwrap();
    let text = notes[0].as_str().unwrap();
    assert!(notes.len() == 1 && text.contains("isn't valid JSON"));
    // Turning it off names them each time, until they're gone.
    for _ in 0..2 {
        let said = give(&c, PERSON, |w, s| off(w, s, false));
        said.has(&["Automatic cleanup is off.", "lines 4 and 5 yourself."]);
    }
    let text = fs::read_to_string(&claude).unwrap();
    fs::write(&claude, text.replace("// mine\n", "")).unwrap();
    let said = give(&c, PERSON, |w, s| off(w, s, false));
    said.has(&["Removed Botmop's old hooks from Claude Code."]);
    let said = give(&c, PERSON, |w, s| off(w, s, false));
    assert_eq!(said.out, "Automatic cleanup is off.\n");
}

#[test]
fn off_everything_removes_the_hooks_too() {
    let c = Computer::new(Kind::Systemd);
    c.rule("atlas", "claude/", 3);
    let files = c.hooks();
    let said = give(&c, PERSON, |w, s| off(w, s, true));
    said.has(&["settings, 1 rule, its history of 0 cleanups.", "Deleted."]);
    said.has(&["Removed Botmop's old hooks from Claude Code and Codex."]);
    assert_eq!(
        files.map(|f| fs::read_to_string(f).unwrap()),
        [CLEAN, CLEAN]
    );
    assert!(!c.dir().exists());
}
