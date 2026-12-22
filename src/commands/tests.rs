//! `botmop on`, `off` and `status` on a made-up computer.
#![allow(clippy::disallowed_methods)]
use super::*;
use crate::sample::{Computer, HOUR};
use botmop::{
    job::{Job, Kind},
    journal::Phase,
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
    left.retain(|name| name != "lock");
    assert_eq!(left, ["my-notes.txt"]);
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
    let said = give(&c, PERSON, |w, s| off(w, s, true));
    let error = said.error.clone().unwrap();
    assert!(error.contains("still holds 1 folder"), "{error}");
    assert!(said.asked.is_empty() && c.state().receipts.len() == 1);
    let held = c.dir().join(&c.state().receipts[0].id);
    assert!(held.join("page.txt").is_file());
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
    let saved = copies::save(&j.dir, &r.id, &tree, &|_| false, r.changed).unwrap();
    assert!(saved.is_some());
    j.data.receipts[0].phase = Phase::Removing;
    j.save().unwrap();
    drop(j);
    fs::remove_file(staged.join("test.log")).unwrap();
    fs::remove_dir_all(copies::folder(&c.dir(), &r.id).join("files")).unwrap();
    let said = give(&c, PERSON, |w, s| off(w, s, true));
    said.has(&["not everything went back. 1 worktree went back.", "  Held"]);
    let error = said.error.clone().unwrap();
    assert!(error.contains("without all of their files"), "{error}");
    assert!(said.asked.is_empty() && c.state().auto.is_none());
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
