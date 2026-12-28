//! Reports never reach a real service here. A stand-in for curl records what
//! Botmop would send.
#![allow(clippy::disallowed_methods)]
use botmop::{disposable, report::Channel};
use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    process::{Command, Output, Stdio},
};

const URL: &str = "https://discord.example.invalid/api/webhooks/12345/secret-token_1";

struct Setup {
    _tmp: tempfile::TempDir,
    dir: PathBuf,
}
impl Setup {
    fn new() -> Self {
        let tmp = disposable::folder().unwrap();
        let dir = tmp.path().canonicalize().unwrap();
        fs::create_dir(dir.join("bin")).unwrap();
        fs::create_dir(dir.join("home")).unwrap();
        let s = Self { _tmp: tmp, dir };
        s.curl(0);
        s
    }
    /// Replace the stand-in. It saves its arguments and input, then exits.
    fn curl(&self, code: u8) {
        let dir = self.dir.display();
        let next = self.dir.join("bin/next");
        // Another process writes the script, so no test holds it open.
        let mut child = Command::new("sh")
            .args(["-c", "cat > \"$0\" && chmod 755 \"$0\" && mv \"$0\" \"$1\""])
            .args([&next, &self.dir.join("bin/curl")])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        write!(
            child.stdin.take().unwrap(),
            "#!/bin/sh\necho \"$@\" > '{dir}/args'\ncat >> '{dir}/sent'\necho 'curl: (22) refused' >&2\nexit {code}\n"
        )
        .unwrap();
        assert!(child.wait().unwrap().success());
    }
    fn botmop(&self, args: &[&str], input: &str) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_botmop"))
            .args(args)
            .env("PATH", format!("{}/bin:/usr/bin:/bin", self.dir.display()))
            .env("HOME", self.dir.join("home"))
            .env("XDG_STATE_HOME", self.dir.join("state"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        let out = child.wait_with_output().unwrap();
        let shown = text(&out);
        assert!(!shown.contains("secret-token"), "{shown}");
        out
    }
    fn state(&self) -> PathBuf {
        self.dir.join("state/botmop")
    }
    /// Return the messages sent since the last call.
    fn sent(&self) -> Vec<String> {
        let path = self.dir.join("sent");
        let all = fs::read_to_string(&path).unwrap_or_default();
        let _ = fs::remove_file(&path);
        all.lines()
            .filter_map(|line| line.strip_prefix("data-raw = \"")?.strip_suffix('"'))
            .map(|raw| {
                // Undo curl's quoting, which escapes one character at a time.
                let mut json = String::new();
                let mut chars = raw.chars();
                while let Some(c) = chars.next() {
                    json.push(if c == '\\' { chars.next().unwrap() } else { c });
                }
                let body: serde_json::Value = serde_json::from_str(&json).unwrap();
                assert_eq!(body["allowed_mentions"], serde_json::json!({"parse": []}));
                body["content"].as_str().unwrap().to_owned()
            })
            .collect()
    }
}
fn text(out: &Output) -> String {
    String::from_utf8_lossy(&[out.stdout.as_slice(), &out.stderr].concat()).into_owned()
}

#[test]
fn the_address_is_tested_kept_private_and_forgotten() {
    let s = Setup::new();
    // A refused test message saves nothing.
    s.curl(22);
    let out = s.botmop(&["config", "reports"], URL);
    assert!(!out.status.success() && text(&out).contains("nothing was saved"));
    assert!(Channel::load(&s.state()).unwrap().is_none());
    s.sent();

    s.curl(0);
    let out = s.botmop(&["config", "reports"], &format!("{URL}\n"));
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(s.sent().len(), 1);
    let args = fs::read_to_string(s.dir.join("args")).unwrap();
    assert!(args.contains("--config -") && !args.contains("secret-token"));
    let file = s.state().join("webhook.json").metadata().unwrap();
    assert_eq!(file.mode() & 0o777, 0o600);
    assert!(text(&s.botmop(&["status"], "")).contains("Reports  discord.example.invalid"));
    s.botmop(&["status", "--json"], "");

    let out = s.botmop(&["config", "reports", "--remove"], "");
    assert!(text(&out).contains("Reports are off."));
    let saved = fs::read_to_string(s.state().join("webhook.json")).unwrap();
    assert!(!saved.contains("secret-token"));
    s.botmop(&["run"], "");
    assert!(s.sent().is_empty());
}
#[test]
fn a_quiet_check_sends_nothing_and_a_repeated_failure_is_sent_once() {
    let s = Setup::new();
    assert!(s.botmop(&["config", "reports"], URL).status.success());
    s.sent();
    assert!(s.botmop(&["run"], "").status.success());
    assert!(s.sent().is_empty());

    let journal = s.state().join("journal.json");
    let good = fs::read(&journal).unwrap();
    fs::write(&journal, "broken").unwrap();
    for expected in [1, 0] {
        assert!(!s.botmop(&["run"], "").status.success());
        let sent = s.sent();
        assert_eq!(sent.len(), expected, "{sent:?}");
        assert!(sent.iter().all(|m| m.contains("scheduled check failed")));
    }
    // Once it works again, the same failure is news again.
    fs::write(&journal, good).unwrap();
    assert!(s.botmop(&["run"], "").status.success());
    assert!(s.sent().is_empty());
    fs::write(&journal, "broken").unwrap();
    assert!(!s.botmop(&["run"], "").status.success());
    assert_eq!(s.sent().len(), 1);
}
/// A message has room for the first reasons only. When the ones it leaves out change,
/// that is news too.
#[test]
fn a_long_failure_is_sent_again_only_when_a_reason_changes() {
    let s = Setup::new();
    assert!(s.botmop(&["config", "reports"], URL).status.success());
    s.sent();
    for (last, expected) in [("one", 1), ("one", 0), ("two", 1), ("two", 0)] {
        // The error quotes it.
        let text = format!("{}{last}", "reason ".repeat(200));
        let journal = serde_json::json!({ "version": text }).to_string();
        fs::write(s.state().join("journal.json"), journal).unwrap();
        assert!(!s.botmop(&["run"], "").status.success());
        let sent = s.sent();
        assert_eq!(sent.len(), expected, "{last}: {sent:?}");
        let ending = "reason …\nRun `botmop run` to try again.";
        assert!(sent.iter().all(|m| m.ends_with(ending)), "{sent:?}");
    }
}
/// Two long failures can have the same words in a message. When the first waits for a
/// connection, the second waits too, also when everything works again by then.
#[test]
fn each_failure_that_waited_for_a_connection_is_sent_once() {
    for over in [false, true] {
        let s = Setup::new();
        assert!(s.botmop(&["config", "reports"], URL).status.success());
        assert!(s.botmop(&["run"], "").status.success());
        s.sent();
        let journal = s.state().join("journal.json");
        let good = fs::read(&journal).unwrap();
        let fail = |last: &str| {
            let text = format!("{}{last}", "reason ".repeat(200));
            let broken = serde_json::json!({ "version": text }).to_string();
            fs::write(&journal, broken).unwrap();
        };
        let run = |works: bool| {
            assert_eq!(s.botmop(&["run"], "").status.success(), works);
            s.sent()
        };
        s.curl(22);
        for last in ["one", "two", "two"] {
            fail(last);
            // The first one is refused, so the second isn't tried.
            assert_eq!(run(false).len(), 1, "{last}");
        }
        if over {
            fs::write(&journal, good).unwrap();
        }
        s.curl(0);
        let sent = run(over);
        assert_eq!(sent.len(), 2, "{over}: {sent:?}");
        // Each message has one failure, and all that fits of it.
        for message in sent {
            assert_eq!(message.matches("check failed**").count(), 1, "{message}");
            assert!(message.ends_with("reason …\nRun `botmop run` to try again."));
        }
        assert!(run(over).is_empty(), "{over}");
    }
}
/// A failure can come after so much other news that the message has no room for it.
/// Then it gets one of its own, now or once there is a connection.
#[test]
fn a_failure_that_does_not_fit_gets_a_message_of_its_own() {
    for (refused, over) in [(false, false), (true, false), (true, true)] {
        let s = Setup::new();
        assert!(s.botmop(&["config", "reports"], URL).status.success());
        assert!(s.botmop(&["run"], "").status.success());
        s.sent();
        let file = s.state().join("webhook.json");
        let saved = fs::read(&file).unwrap();
        let mut saved: serde_json::Value = serde_json::from_slice(&saved).unwrap();
        let waiting = ["- `app / fix` · 1 MB"; 90].join("\n");
        saved["unsent"] = waiting.clone().into();
        fs::write(&file, saved.to_string()).unwrap();
        let journal = s.state().join("journal.json");
        let good = fs::read(&journal).unwrap();
        fs::write(&journal, "broken").unwrap();
        let run = |works: bool| {
            assert_eq!(s.botmop(&["run"], "").status.success(), works);
            s.sent()
        };
        if refused {
            s.curl(22);
            assert_eq!(run(false), [waiting.as_str()]);
            s.curl(0);
        }
        if over {
            fs::write(&journal, good).unwrap();
        }
        let sent = run(over);
        assert_eq!(sent.len(), 2, "{refused} {over}: {sent:?}");
        assert_eq!(sent[0], waiting);
        assert!(sent[1].starts_with("**Botmop’s scheduled check failed**"));
        assert!(sent[1].ends_with("Run `botmop run` to try again."));
        assert!(run(over).is_empty(), "{refused} {over}");
    }
}
#[test]
fn only_a_complete_webhook_address_is_accepted() {
    assert_eq!(Channel::new(URL).unwrap().host(), "discord.example.invalid");
    for bad in [
        "",
        "http://discord.example.invalid/api/webhooks/1/token",
        "https://discord.example.invalid/channels/1/2",
        "https://discord.example.invalid/api/webhooks/1",
        "https:///api/webhooks/1/token",
        "https://me@discord.example.invalid/api/webhooks/1/token",
        "https://discord.example.invalid/api/webhooks/1/to\"ken",
        "https://discord.example.invalid/api/webhooks/1/token\nurl=x",
    ] {
        assert!(Channel::new(bad).is_err(), "{bad}");
    }
}
/// A run can stop right after it put a worktree back in part. So a report names
/// each one until a check has told it, and then not again.
#[test]
fn a_worktree_that_is_back_in_part_is_told_once() {
    let s = Setup::new();
    // The command makes the private folder that this is kept in.
    s.botmop(&["config", "reports"], URL);
    s.sent();
    let dir = s.state();
    let load = || Channel::load(&dir).unwrap().unwrap();
    let told = || load().told().clone();
    assert!(told().is_empty());
    let one: BTreeSet<_> = ["R000001".to_string()].into();
    // As a report that named it leaves the file.
    let file = dir.join("webhook.json");
    let mut saved: serde_json::Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    saved["partly"] = serde_json::json!(one);
    fs::write(&file, saved.to_string()).unwrap();
    assert_eq!(told(), one);
    let mut channel = load();
    // Nothing else is new, so this sends nothing.
    let mut check = |partly| channel.deliver(&dir, "", partly, None).unwrap();
    // No report named the second one, so it's no news that anyone heard.
    let two = one.iter().cloned().chain(["R000002".to_string()]);
    check(Some(two.collect()));
    assert_eq!(told(), one);
    // A check that couldn't look says nothing about it.
    check(None);
    assert_eq!(told(), one);
    check(Some(BTreeSet::new()));
    assert!(told().is_empty() && s.sent().is_empty());
}
