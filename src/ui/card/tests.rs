//! Reads of a project whose Git stops answering or changes meanwhile.
use super::*;
use crate::sample::{Computer, stop, stuck};
use botmop::{
    activity::Activity,
    git::{self, Owner},
    inventory::Options,
    job::Kind,
    journal::State,
};
use std::time::{Duration, Instant};

/// The worktrees of the project `atlas`, each as the scan found it.
fn rows(c: &Computer) -> Vec<Row> {
    let project = c.root.join("dev/atlas");
    let trees = git::list(&project).unwrap();
    let options = Options {
        at: (c.world().now)(),
        ..Options::default()
    };
    let row = |t| inventory::inspect(&t, &options, &State::default(), &Activity::default());
    trees.map(|t| row(t.unwrap()).unwrap()).collect()
}
fn reader(patience: u64) -> Reader {
    let cache = Comparisons::default().patient(Duration::from_secs(patience));
    Reader {
        cache: Arc::new(cache),
        ..Reader::default()
    }
}
/// Look for answers as an open screen does, until none are on their way. The
/// screen draws and reads keys between two looks, so none may take long.
fn wait(reads: &mut Reader) -> Duration {
    let began = Instant::now();
    loop {
        let look = Instant::now();
        let more = reads.poll();
        assert!(look.elapsed() < Duration::from_millis(500));
        if !more {
            return began.elapsed();
        }
        assert!(began.elapsed() < Duration::from_secs(50), "still reading");
        std::thread::sleep(Duration::from_millis(20));
    }
}
fn note(reads: &Reader, rows: &[Row], branch: &str) -> Option<String> {
    let named = |r: &&Row| r.tree.branch.as_deref() == Some(branch);
    let note = reads.note(rows.iter().find(named).unwrap())?;
    let (name, note) = note.split_once("  ·  ").unwrap();
    assert_eq!(name, format!("atlas / {branch}"));
    Some(note.into())
}
const ONLY_HERE: &str = "1 commit not in main, only on this computer";

#[test]
fn a_read_that_git_never_ends_is_named_and_holds_up_nothing_else() {
    let c = Computer::new(Kind::Systemd);
    let lost = c.tree("atlas", "lost", false);
    let rows = rows(&c);
    // Git waits for good when it opens this commit, and only this one.
    let head = c.git(&lost, &["rev-parse", "HEAD"]);
    let (folder, name) = head.trim().split_at(2);
    let commit = c.root.join("dev/atlas/.git/objects").join(folder);
    let _pipe = stuck(&commit.join(name));

    let mut reads = reader(2);
    // It has every place there is, so the others come after it.
    reads.limit = 1;
    for (i, row) in rows.iter().enumerate() {
        reads.want(&row.tree, i == 0 || row.tree.path == lost);
    }
    assert!(reads.poll());
    let checking = Some("Checking commits…".to_owned());
    assert_eq!(note(&reads, &rows, "claude/lost"), checking);
    assert!(wait(&mut reads) < Duration::from_secs(20));
    let unread = Some("Botmop couldn't read its commits".to_owned());
    assert_eq!(note(&reads, &rows, "claude/lost"), unread);
    assert_eq!(
        note(&reads, &rows, "claude/coupons").as_deref(),
        Some(ONLY_HERE)
    );
    assert_eq!(note(&reads, &rows, "claude/checkout"), None);
}

#[test]
fn branches_that_git_never_lists_leave_every_worktree_unread() {
    let c = Computer::new(Kind::Systemd);
    let rows = rows(&c);
    let _pipe = stuck(&c.root.join("dev/atlas/.git/packed-refs"));
    let mut reads = reader(1);
    for row in &rows {
        reads.want(&row.tree, false);
    }
    assert!(wait(&mut reads) < Duration::from_secs(20));
    let unread = Some("Botmop couldn't read its commits".to_owned());
    for branch in ["claude/coupons", "claude/checkout"] {
        assert_eq!(note(&reads, &rows, branch), unread);
    }
}

#[test]
fn a_slow_count_still_gives_its_warning() {
    let c = Computer::new(Kind::Systemd);
    let rows = rows(&c);
    // Git reads this file before it counts commits. An empty one changes
    // nothing.
    let pipe = stuck(&c.root.join("dev/atlas/.git/shallow"));
    let mut reads = reader(30);
    reads.limit = 1;
    let coupons = |r: &&Row| r.tree.branch.as_deref() == Some("claude/coupons");
    reads.want(&rows.iter().find(coupons).unwrap().tree, true);
    let slow = Duration::from_secs(6);
    let end = std::thread::spawn(move || {
        std::thread::sleep(slow);
        stop(pipe);
    });
    assert!(wait(&mut reads) >= slow);
    end.join().unwrap();
    assert_eq!(
        note(&reads, &rows, "claude/coupons").as_deref(),
        Some(ONLY_HERE)
    );
}

#[test]
#[allow(clippy::disallowed_methods)] // Every file is in the sample computer's own folder.
fn a_review_reads_the_commits_again_and_says_when_it_can_not() {
    let c = Computer::new(Kind::Systemd);
    let commit = |tree: &std::path::Path, file: &str| {
        std::fs::write(tree.join(file), "new").unwrap();
        c.git(tree, &["add", "."]);
        c.git(tree, &["commit", "-qm", "Add a file"]);
    };
    // This one is on no branch, so only the worktree itself has its commit.
    let loose = c.tree("atlas", "loose", true);
    c.git(&loose, &["checkout", "-q", "--detach"]);
    let rows = rows(&c);
    let loose_note = |reads: &Reader| {
        let row = rows.iter().find(|r| r.tree.path == loose).unwrap();
        let note = reads.note(row)?;
        Some(note.split_once("  ·  ").unwrap().1.to_owned())
    };
    let trees: Vec<_> = rows.iter().map(|r| &r.tree).collect();
    let mut reads = reader(2);
    for tree in &trees {
        reads.want(tree, false);
    }
    wait(&mut reads);
    let merged = "claude/checkout";
    assert_eq!(note(&reads, &rows, merged), None);
    assert_eq!(loose_note(&reads), None);

    // Both get a commit after the scan.
    let checkout = rows
        .iter()
        .find(|r| r.tree.branch.as_deref() == Some(merged));
    commit(&checkout.unwrap().tree.path, "late");
    commit(&loose, "loose");
    reads.refresh(&trees);
    let checking = Some("Checking commits…".to_owned());
    assert_eq!(note(&reads, &rows, merged), checking);
    // What is known stays while Git looks.
    let coupons = "claude/coupons";
    let newer = Some(format!("{ONLY_HERE}  ·  Checking for newer ones…"));
    assert_eq!(note(&reads, &rows, coupons), newer);
    wait(&mut reads);
    assert_eq!(note(&reads, &rows, merged).as_deref(), Some(ONLY_HERE));
    assert_eq!(loose_note(&reads).as_deref(), Some(ONLY_HERE));

    // Main gets one of them. Then Git can't list anything any more.
    let project = c.root.join("dev/atlas");
    c.git(&project, &["merge", "-q", "--no-edit", merged]);
    reads.refresh(&trees);
    wait(&mut reads);
    assert_eq!(note(&reads, &rows, merged), None);
    let pipe = stuck(&project.join(".git/packed-refs"));
    reads.refresh(&trees);
    assert!(wait(&mut reads) < Duration::from_secs(20));
    let unsure = "Botmop couldn't check for new commits";
    assert_eq!(note(&reads, &rows, merged).as_deref(), Some(unsure));
    let more = format!("{ONLY_HERE}  ·  Botmop couldn't check for newer ones");
    assert_eq!(note(&reads, &rows, coupons), Some(more.clone()));
    assert_eq!(loose_note(&reads), Some(more));
    // The next review asks once more.
    std::fs::remove_file(pipe).unwrap();
    reads.refresh(&trees);
    wait(&mut reads);
    assert_eq!(note(&reads, &rows, merged), None);
    assert_eq!(note(&reads, &rows, coupons).as_deref(), Some(ONLY_HERE));
}

/// Someone left the review while Git was slow, made a commit and opened it again.
#[test]
#[allow(clippy::disallowed_methods)] // Every file is in the sample computer's own folder.
fn a_listing_for_an_earlier_review_changes_nothing() {
    let c = Computer::new(Kind::Systemd);
    let rows = rows(&c);
    let trees: Vec<_> = rows.iter().map(|r| &r.tree).collect();
    let mut reads = reader(20);
    let merged = "claude/checkout";
    let row = |r: &&Row| r.tree.branch.as_deref() == Some(merged);
    let path = rows.iter().find(row).unwrap().tree.path.clone();
    let project = c.root.join("dev/atlas");
    let early = reads.cache.list(&project).unwrap();
    std::fs::write(path.join("late"), "new").unwrap();
    c.git(&path, &["add", "."]);
    c.git(&path, &["commit", "-qm", "Add a file"]);
    reads.refresh(&trees);
    wait(&mut reads);
    assert_eq!(note(&reads, &rows, merged).as_deref(), Some(ONLY_HERE));

    // The answer to the first review comes only now.
    let all = trees.iter().map(|t| (*t).clone()).collect();
    let answer = Answer::Listed(Some(early), all, reads.round - 1);
    reads.tx.send(answer).unwrap();
    reads.running += 1;
    wait(&mut reads);
    assert_eq!(note(&reads, &rows, merged).as_deref(), Some(ONLY_HERE));
    let now = git::list(&project)
        .unwrap()
        .map(Result::unwrap)
        .find(|t| t.path == path)
        .unwrap();
    assert_eq!(reads.cache.history(&now).unwrap().unwrap().ahead, 1);
}

#[test]
fn an_older_answer_never_replaces_a_newer_one() {
    let mut reads = Reader::default();
    let history = |ahead| History {
        base: "main".into(),
        tip: String::new(),
        ahead,
        behind: 0,
        commits: vec![],
        remote: false,
        landed: (ahead > 0).then_some(git::Landed::Missing),
        held: None,
    };
    let ahead = |reads: &Reader| match reads.get("W1") {
        Some(Commits::Read(h)) => Some(h.ahead),
        _ => None,
    };
    reads.know("W1", Commits::Reading);
    reads.round = 1;
    reads.again.insert("W1".into(), Again::Reading);
    reads.answered("W1".into(), Commits::Read(history(2)), 1);
    assert!(reads.again.is_empty());
    // The first read took longer than the one the review asked for.
    reads.answered("W1".into(), Commits::Read(history(0)), 0);
    assert_eq!(ahead(&reads), Some(2));
    reads.answered("W1".into(), Commits::Failed, 1);
    assert_eq!(ahead(&reads), Some(2));
}

#[test]
fn a_card_whose_commits_git_did_not_give_says_so() {
    let mut reads = Reader::default();
    let row = Row::waiting(&Tree {
        repo: "/dev/app".into(),
        path: "/trees/site".into(),
        branch: Some("feature".into()),
        head: "0123456789abcdef".into(),
        admin: "/git/worktrees/site".into(),
        root_id: Default::default(),
        admin_id: Default::default(),
        repo_id: Default::default(),
        locked: false,
        owner: Owner::Git,
    });
    assert_eq!(reads.note(&row), None);
    for (commits, said) in [
        (Commits::Reading, Some("Checking commits…")),
        (Commits::Failed, Some("Botmop couldn't read its commits")),
        (Commits::NoBase, None),
    ] {
        reads.know(&row.id, commits);
        let line = said.map(|said| format!("app / feature  ·  {said}"));
        assert_eq!(reads.note(&row), line);
    }
}
