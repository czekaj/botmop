//! What Botmop is doing, in the words that every screen and every line in a
//! terminal shares, and the line that a command shows while it works.
use crate::automatic::{brief, count, worktrees};
use crate::console::{bytes, fit, name};
use botmop::{
    progress::{self, Far, Item, Progress, State, Step, Work},
    safe, signals,
};
use std::{
    io::{IsTerminal, Write},
    sync::{Arc, mpsc},
    time::Duration,
};
use unicode_width::UnicodeWidthStr;

/// A step that shows nothing else says how long it takes from then on.
const SLOW: Duration = Duration::from_secs(3);

/// How much of a step is done, such as `1.2 of 2.4 GB`.
fn far(work: &Work) -> String {
    match work.far() {
        Far::Bytes(done, total) if total >= 1_000_000 => of(done, total),
        Far::Files(done, Some(total)) => format!("{} of {}", number(done), number(total)),
        Far::Files(done, None) => number(done),
        // It only waits for its turn.
        _ if work.step() == Step::Next => String::new(),
        _ if work.since() >= SLOW => format!("{} s", work.since().as_secs()),
        _ => String::new(),
    }
}
fn of(done: u64, total: u64) -> String {
    // Both in the unit of the total, so the first one counts up evenly.
    let (scale, places) = match total {
        1_000_000_000.. => (1e9, 1),
        _ => (1e6, 0),
    };
    let unit = if places == 1 { "GB" } else { "MB" };
    let [done, total] = [done, total].map(|n| format!("{:.places$}", n as f64 / scale));
    format!("{done} of {total} {unit}")
}
/// A number with a comma for each thousand.
fn number(n: u64) -> String {
    let digits = n.to_string();
    let mut text = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            text.push(',');
        }
        text.push(digit);
    }
    text
}
/// What happens to one right now, such as `Comparing files  1.2 of 2.4 GB`.
pub fn doing(work: &Work) -> String {
    let (step, far) = (work.step().text(), far(work));
    match far.as_str() {
        "" => step.into(),
        far => format!("{step}  {far}"),
    }
}
/// What became of one, in a few words.
pub fn fate(state: &State) -> String {
    match state {
        State::Left | State::Checked => String::new(),
        State::Works(work) => doing(work),
        State::Aside => "Set aside".into(),
        State::Removed => "Removed".into(),
        State::Trashed => "In Trash".into(),
        State::Back => "Back in its place".into(),
        State::Stays(why) => format!("Stays · {}", brief(&why.code, &why.text).0),
        State::Held => "Kept aside".into(),
    }
}
/// The sign in front of it, with one that stands for work.
pub fn mark(state: &State) -> &'static str {
    match state {
        State::Left => "·",
        State::Works(work) if work.step() == Step::Next => "◌",
        State::Works(_) => "▸",
        State::Stays(_) => "−",
        State::Held => "!",
        _ => "✓",
    }
}
/// The worktree, or the folder in it.
pub fn title(item: &Item) -> String {
    let tree = name(&item.tree);
    match &item.rel {
        Some(rel) => safe(&format!("{tree} / {}", rel.display())),
        None => tree,
    }
}
/// The one that Botmop is on, and what it does with it.
pub fn now(progress: &Progress) -> Option<String> {
    let (item, work) = progress.now()?;
    Some(format!("{}  ·  {}", title(&item), doing(&work)))
}
/// About how long is left, when that is known.
pub fn left(progress: &Progress) -> Option<String> {
    let seconds = progress.left()?.as_secs();
    Some(match seconds {
        0..60 => "less than a minute left".into(),
        _ => format!("about {} min left", seconds.div_ceil(60)),
    })
}
/// How many of them are done, and how long the rest takes.
pub fn overall(progress: &Progress) -> String {
    let (done, all) = progress.count();
    let left = left(progress).map(|left| format!("  ·  {left}"));
    format!("{done} of {all} done{}", left.unwrap_or_default())
}
/// What the whole list came to, such as `Set aside 8 worktrees · 61 GB`.
pub fn result(items: &[Item]) -> String {
    let some = |test: fn(&State) -> bool| items.iter().filter(move |i| test(&i.state));
    let aside = some(|s| matches!(s, State::Aside));
    let size = aside.clone().map(|i| i.bytes).sum();
    let held = match some(|s| matches!(s, State::Held)).count() {
        0 => String::new(),
        n => format!(" · {n} couldn't go back"),
    };
    let back = match some(|s| matches!(s, State::Back)).count() {
        0 => String::new(),
        n => format!(" · {n} came back"),
    };
    let went = match (aside.count(), items.len()) {
        (0, _) if !back.is_empty() => "Nothing is set aside".into(),
        (0, _) => "Nothing was set aside".into(),
        (n, all) if n < all => {
            format!("Set aside {n} of {} · {}", worktrees(all), bytes(size))
        }
        (n, _) => format!("Set aside {} · {}", worktrees(n), bytes(size)),
    };
    went + &back + &held
}

/// How a command shows its progress. Only a person at a terminal needs it, and
/// what other programs read stays as it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    Not,
    /// One line that changes in its place.
    Line,
    /// A new line for each one that is over.
    Lines,
}
impl Shown {
    pub fn here(json: bool, still: bool) -> Self {
        let dumb = std::env::var("TERM").map_or(true, |term| term == "dumb");
        if json || !std::io::stderr().is_terminal() {
            Self::Not
        } else if still || dumb {
            Self::Lines
        } else {
            Self::Line
        }
    }
}
/// The same for work that moves files, which finishes with the one it is on
/// before Ctrl-C or a closed window ends it.
pub fn work<T>(shown: Shown, what: &str, progress: &Arc<Progress>, work: impl FnOnce() -> T) -> T {
    let _hold = signals::hold();
    let _shown = progress::show(progress);
    watch(shown, what, progress, work)
}
/// Show how far `progress` is while `work` runs. `what` says what it is for.
pub fn watch<T>(shown: Shown, what: &str, progress: &Arc<Progress>, work: impl FnOnce() -> T) -> T {
    if shown == Shown::Not {
        return work();
    }
    // Closes when the work ends, even if it panics.
    let (tx, rx) = mpsc::channel::<()>();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let mut line = Printer::new(shown, what);
            let tick = Duration::from_millis(if shown == Shown::Line { 120 } else { 250 });
            loop {
                let over = rx.recv_timeout(tick) != Err(mpsc::RecvTimeoutError::Timeout);
                line.show(progress, over);
                if over {
                    break;
                }
            }
        });
        let done = work();
        drop(tx);
        done
    })
}
struct Printer<'a> {
    shown: Shown,
    what: &'a str,
    /// Which ones have their own line already.
    said: Vec<bool>,
    began: bool,
    wrote: bool,
    turn: usize,
}
impl<'a> Printer<'a> {
    fn new(shown: Shown, what: &'a str) -> Self {
        Self {
            shown,
            what,
            said: vec![],
            began: false,
            wrote: false,
            turn: 0,
        }
    }
    fn show(&mut self, progress: &Progress, over: bool) {
        let mut out = std::io::stderr().lock();
        let width = crossterm::terminal::size().map_or(80, |s| usize::from(s.0));
        let text = match self.shown {
            Shown::Line => self.line(progress, over, width),
            _ => self.lines(progress, over),
        };
        // The window may be gone, and the work goes on without it.
        out.write_all(text.as_bytes()).ok();
        out.flush().ok();
    }
    fn line(&mut self, progress: &Progress, over: bool, width: usize) -> String {
        const SPIN: [&str; 8] = ["⣷", "⣯", "⣟", "⡿", "⢿", "⣻", "⣽", "⣾"];
        if over {
            let clear = std::mem::take(&mut self.wrote);
            return if clear {
                "\r\x1b[K".into()
            } else {
                String::new()
            };
        }
        // Work that is over at once needs no line.
        if !self.wrote && progress.began().elapsed() < Duration::from_millis(500) {
            return String::new();
        }
        self.wrote = true;
        self.turn += 1;
        let text = format!("{} {}", SPIN[self.turn % SPIN.len()], self.now(progress));
        format!("\r{}\x1b[K", fit(&text, width.saturating_sub(1)).trim_end())
    }
    fn now(&self, progress: &Progress) -> String {
        let (done, all) = progress.count();
        let mut text = self.what.to_string();
        if all > 1 {
            text += &format!("  {done} of {all}");
        }
        if progress.stopping() {
            text += "  ·  Stopping";
        }
        if let Some(now) = now(progress) {
            text += &format!("  ·  {now}");
        }
        text
    }
    fn lines(&mut self, progress: &Progress, over: bool) -> String {
        let mut text = String::new();
        let slow = progress.began().elapsed() >= Duration::from_secs(1);
        if !self.began && (slow || over && self.wrote) {
            self.began = true;
            text += &format!("{}…\n", self.what);
        }
        if !self.began {
            return text;
        }
        let items = progress.items();
        self.said.resize(items.len(), false);
        let all = items.len();
        for (item, said) in items.iter().zip(&mut self.said) {
            if *said || !item.state.over() || matches!(item.state, State::Checked) {
                continue;
            }
            *said = true;
            let size = if item.bytes > 0 {
                format!("  {}", bytes(item.bytes))
            } else {
                String::new()
            };
            let (mark, fate) = (mark(&item.state), fate(&item.state));
            text += &format!("{mark} {}{size}  {fate}\n", title(item));
        }
        // Looking at many takes a while without anything to say about each.
        let checked = items.iter().filter(|i| matches!(i.state, State::Checked));
        let checked = checked.count();
        let part = all.div_ceil(4).max(1);
        if checked / part > self.turn {
            self.turn = checked / part;
            text += &format!("{checked} of {}\n", count(all, "worktree", "worktrees"));
        }
        text
    }
}
/// How wide the longest name is.
pub fn widest(items: &[Item]) -> usize {
    items.iter().map(|i| title(i).width()).max().unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn amounts_share_the_unit_of_the_total() {
        assert_eq!(of(0, 2_410_000_000), "0.0 of 2.4 GB");
        assert_eq!(of(1_249_000_000, 2_410_000_000), "1.2 of 2.4 GB");
        assert_eq!(of(90_000_000, 340_000_000), "90 of 340 MB");
        assert_eq!(
            [7, 1_000, 61_204, 1_234_567].map(number),
            ["7", "1,000", "61,204", "1,234,567"]
        );
    }
}
