//! Two phases of a scan: a spinner when the amount of work is unknown, a gauge
//! once Git has enumerated the worktrees. A cleanup shows its list instead.
//! The UI never delays real work.
use super::*;
use crate::live;
use botmop::{
    inventory::{Report, Scan, Tally},
    progress::Progress,
};
use std::sync::{Arc, atomic::Ordering::Relaxed, mpsc};
use throbber_widgets_tui::{BRAILLE_EIGHT, Throbber, ThrobberState, WhichUse};

/// What the screen says about the work so far.
#[derive(Default)]
pub(super) struct Status {
    pub title: String,
    /// How far along, such as `3 of 8`.
    pub count: Option<String>,
    /// The share that is done, and what is being done.
    pub gauge: Option<(f64, String)>,
}
impl Status {
    pub fn of(tally: &Tally, progress: &Progress) -> Self {
        let some = |n: usize, one: &str, many: &str| {
            (n > 0).then(|| format!("{n} {}", if n == 1 { one } else { many }))
        };
        let Some(trees) = &tally.trees else {
            return Self {
                title: "Finding worktrees".into(),
                count: some(tally.listed, "worktree", "worktrees")
                    .or_else(|| some(tally.repos, "repository", "repositories")),
                gauge: None,
            };
        };
        Self {
            title: "Checking worktrees".into(),
            count: Some(format!("{} of {}", tally.checked, trees.len())),
            gauge: Some((
                tally.checked as f64 / trees.len().max(1) as f64,
                live::now(progress).unwrap_or_default(),
            )),
        }
    }
}
/// How long a frame stays up.
pub(super) fn tick(motion: bool) -> Duration {
    Duration::from_millis(if motion { 85 } else { 250 })
}
/// The handle pivots around the gripper. Its lower end and the mop head
/// share a position, so the strands follow the stroke on every frame.
fn mascot(f: &mut Frame, r: Rect, t: Theme, frame: usize) {
    let sweep = [0i16, 1, 2, 3, 4, 5, 5, 4, 3, 2, 1, 0][frame % 12];
    let origin = r.x + (r.width - 38) / 2;
    let mut write = |x: u16, y: u16, text: &str, style: Style| {
        f.render_widget(span(text, style), Rect::new(origin + x, r.y + y, 38 - x, 1));
    };
    let ink = t.title;
    write(12, 0, "●", t.wait);
    write(8, 1, "╭───┴───╮", ink);
    write(7, 2, "▐│       │▌", ink);
    write(
        10,
        2,
        if frame % 25 == 8 {
            "─   ─"
        } else {
            "●   ●"
        },
        t.accent,
    );
    write(8, 3, "╰───┬───╯", ink);
    let hand = 19 + sweep / 2;
    write(7, 4, "╭╴╭──┴──╮╶", ink);
    write(17, 4, &"─".repeat(hand as usize - 17), ink);
    write(7, 5, "● ╰─────╯", ink);
    write(12, 5, "▰", t.accent);
    write(10, 6, "▟▙ ▟▙", t.muted);
    let tip = 19 + sweep;
    for y in 1..=6i16 {
        let x = hand + (y - 4) * (tip - hand) / 3;
        let shaft = if tip - hand < 2 { "│" } else { "╲" };
        write(x as u16, y as u16, shaft, t.wait);
    }
    write(hand as u16, 4, "◉", ink);
    write(0, 8, "──────────────────────────────────────", t.edge);
    write(tip as u16 - 3, 7, "▗▄▄▄▄▄▖", t.accent);
    write(
        tip as u16 - 3,
        8,
        if frame % 12 < 6 {
            "╱╱╱╱╱╱╱"
        } else {
            "╲╲╲╲╲╲╲"
        },
        t.accent,
    );
    for (x, y, phase) in [(3, 6, 0), (27, 4, 1), (32, 7, 2), (5, 2, 3)] {
        write(
            x,
            y,
            ["✦", "·", " ", "✧"][(frame / 2 + phase) % 4],
            if phase == 1 { t.wait } else { t.accent },
        )
    }
}

/// 24 poses sampled from the same moving 3D model as the README. Each
/// row is prefixed with a guide so leading spaces survive text formatting.
fn portrait(f: &mut Frame, r: Rect, t: Theme, frame: usize) {
    let x = r.x + (r.width - 43) / 2;
    // Upper and lower half-blocks preserve two vertical samples per cell.
    let color = |c: u8| {
        let rgb = matches!(t.accent.fg, Some(Color::Rgb(..)));
        let swatch = |r, g, b, i| {
            if rgb {
                Color::Rgb(r, g, b)
            } else {
                Color::Indexed(i)
            }
        };
        match c {
            b'!' => swatch(255, 185, 90, 215),
            b'O' => swatch(82, 249, 209, 86),
            b'o' => swatch(26, 174, 162, 37),
            b'@' => swatch(235, 246, 255, 255),
            b'#' => swatch(186, 209, 234, 152),
            b'*' => swatch(126, 160, 199, 110),
            b'%' => swatch(90, 124, 169, 67),
            b'+' => swatch(72, 92, 131, 60),
            b'=' => swatch(57, 78, 108, 60),
            b'-' => swatch(45, 63, 85, 238),
            b':' | b'.' => swatch(23, 38, 60, 235),
            _ => Color::Reset,
        }
    };
    let mut lines = include_str!("mop.txt").lines().skip(frame % 24 * 32);
    for y in 0..16 {
        let upper = lines.next().unwrap_or_default().as_bytes();
        let lower = lines.next().unwrap_or_default().as_bytes();
        let mut row = Line::default();
        for i in 1..=43 {
            let a = color(upper.get(i).copied().unwrap_or_default());
            let b = color(lower.get(i).copied().unwrap_or_default());
            row.push_span(match (a, b) {
                (Color::Reset, Color::Reset) => Span::raw(" "),
                (Color::Reset, _) => span("▄", Style::new().fg(b)),
                _ if a == b => span("█", Style::new().fg(a)),
                _ => span("▀", Style::new().fg(a).bg(b)),
            });
        }
        f.render_widget(row, Rect::new(x, r.y + y, 43, 1));
    }
    for (xoff, y, phase) in [(1, 10, 0), (36, 2, 1), (41, 8, 2), (4, 4, 3)] {
        f.render_widget(
            span(["✦", "·", " ", "✧"][(frame / 2 + phase) % 4], t.accent),
            Rect::new(x + xoff, r.y + y, 1, 1),
        );
    }
}

pub(super) fn draw(
    f: &mut Frame,
    t: Theme,
    status: &Status,
    spin: &mut ThrobberState,
    frame: usize,
    motion: bool,
) {
    let a = f.area();
    let width = viewport(a).map_or(a.width.saturating_sub(4), |view| view.width);
    let animated = motion && a.height >= 17 && width >= 40;
    let detailed = animated && a.height >= 22 && width >= 43 && t.accent.fg.is_some();
    let height = if detailed {
        21
    } else if animated {
        15
    } else {
        5
    };
    if a.height < height || width < 12 {
        return;
    }
    let r = Rect::new(
        (a.width - width) / 2,
        (a.height - height) / 2,
        width,
        height,
    );
    let y = height - 5;
    if detailed {
        portrait(f, r, t, frame)
    } else if animated {
        mascot(f, r, t, frame)
    }
    if motion {
        let widget = Throbber::default()
            .label(format!(" {}", status.title))
            .style(t.title)
            .throbber_style(t.accent)
            .throbber_set(BRAILLE_EIGHT)
            .use_type(WhichUse::Spin);
        f.render_stateful_widget(widget, row(r, y + 1), spin);
    } else {
        f.render_widget(span(status.title.clone(), t.title), row(r, y + 1))
    }
    if let Some(count) = &status.count {
        pair(
            f,
            row(r, y + 1),
            Line::default(),
            Line::from(span(count.clone(), t.muted)),
        );
    }
    if let Some((ratio, now)) = &status.gauge {
        bar(f, row(r, y + 2), *ratio, t);
        let now = fit(now, r.width.into());
        f.render_widget(span(now, t.muted), row(r, y + 3));
    }
    let hint = Line::from(vec![span("q ", t.accent), span("quit", t.muted)]);
    pair(f, row(r, y + 4), Line::default(), hint);
}

/// Show a scan until it ends. `None` means the person stopped it.
pub fn watch(mut scan: Scan, motion: bool) -> Result<Option<Report>> {
    // A terminal that refuses the screen still gets its report.
    let Ok(mut ui) = Ui::open() else {
        return scan.wait().map(Some);
    };
    let mut spin = ThrobberState::default();
    let mut frame = 0;
    loop {
        scan.poll()?;
        if scan.tally.finished() {
            return Ok(Some(scan.report()));
        }
        let status = Status::of(&scan.tally, &scan.progress);
        ui.terminal
            .draw(|f| draw(f, ui.theme, &status, &mut spin, frame, motion))?;
        spin.calc_next();
        frame += 1;
        if stopped(tick(motion))? {
            return Ok(None);
        }
    }
}
/// Wait one frame. Returns whether the person pressed a key that stops.
pub(super) fn stopped(wait: Duration) -> Result<bool> {
    if !event::poll(wait)? {
        return Ok(false);
    }
    let Event::Key(key) = event::read()? else {
        return Ok(false);
    };
    Ok(key.kind != KeyEventKind::Release
        && (interrupts(&key) || matches!(key.code, Key::Char('q') | Key::Esc)))
}

/// What a list of folders or worktrees says around it.
pub struct Words<'a> {
    pub head: &'a str,
    pub title: String,
    /// What becomes of the files.
    pub safe: String,
}
/// Show the list of a cleanup while `work` runs. `q`, Esc or Ctrl-C asks the
/// work to stop, and the work decides where it is safe to end.
pub fn clean<T>(
    motion: bool,
    words: &Words,
    progress: &Arc<Progress>,
    work: impl FnOnce() -> T,
) -> T {
    // Closes when the work ends, even if it panics.
    let (tx, rx) = mpsc::channel::<()>();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let Ok(mut ui) = Ui::open() else { return };
            let works = || rx.try_recv() == Err(mpsc::TryRecvError::Empty);
            // Without its screen, the work still goes on.
            list(&mut ui, motion, words, progress, works).ok();
        });
        let done = work();
        drop(tx);
        done
    })
}
/// Show the list for as long as something `works`.
pub(super) fn list(
    ui: &mut Ui,
    motion: bool,
    words: &Words,
    progress: &Progress,
    mut works: impl FnMut() -> bool,
) -> Result<()> {
    let mut place = working::Place::default();
    while works() {
        let stopping = progress.stopping();
        let key = ui.turn(Some(tick(motion)), &mut |f, area, t| {
            let leave = match stopping {
                true => ("Stopping after this one. The rest stays as it is.", t.wait),
                false => ("Quit any time. The rest stays as it is.", t.muted),
            };
            let mut notes = vec![(words.safe.clone(), t.muted)];
            notes.push((leave.0.into(), leave.1));
            notes.retain(|(text, _)| !text.is_empty());
            let screen = working::Screen {
                head: words.head,
                title: words.title.clone(),
                progress,
                over: None,
                notes,
                keys: if stopping { &[] } else { &[("q", "stop")] },
                motion,
            };
            screen.draw(f, area, t, &mut place);
        })?;
        match key {
            Some(Key::Null | Key::Esc | Key::Char('q')) => progress.stop.store(true, Relaxed),
            Some(key) => drop(place.key(key, progress)),
            None => {}
        }
    }
    Ok(())
}
