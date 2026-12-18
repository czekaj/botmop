//! Two phases: a spinner when the amount of work is unknown, a gauge
//! once Git has enumerated the worktrees. The UI never delays real work.
use super::*;
use botmop::inventory::{Report, Scan, Tally};
use ratatui::widgets::LineGauge;
use std::{
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc,
    },
    time::Instant,
};
use throbber_widgets_tui::{BRAILLE_EIGHT, Throbber, ThrobberState, WhichUse};

/// What the screen says about the work so far.
#[derive(Default)]
pub(super) struct Status {
    pub title: String,
    /// How far along, such as `3 of 8`.
    pub count: Option<String>,
    /// The share that is done, and what was done last.
    pub gauge: Option<(f64, String)>,
    /// What `q` does, when a key ends the work.
    pub key: Option<&'static str>,
    /// What the screen says in place of the key once it was pressed.
    pub note: Option<&'static str>,
}
impl Status {
    pub fn of(tally: &Tally) -> Self {
        let some = |n: usize, one: &str, many: &str| {
            (n > 0).then(|| format!("{n} {}", if n == 1 { one } else { many }))
        };
        let Some(trees) = &tally.trees else {
            return Self {
                title: "Finding worktrees".into(),
                count: some(tally.listed, "worktree", "worktrees")
                    .or_else(|| some(tally.repos, "repository", "repositories")),
                gauge: None,
                key: Some("quit"),
                note: None,
            };
        };
        let latest = tally.latest.and_then(|i| trees.get(i));
        Self {
            title: "Checking worktrees".into(),
            count: Some(format!("{} of {}", tally.checked, trees.len())),
            gauge: Some((
                tally.checked as f64 / trees.len().max(1) as f64,
                latest.map_or_else(String::new, |t| human_path(&t.path)),
            )),
            key: Some("quit"),
            note: None,
        }
    }
    /// A cleanup of `total` folders. `place` is the folder it is on, counted
    /// from 0, and that folder's path.
    pub fn cleaning(place: Option<(usize, String)>, total: usize, stopping: bool) -> Self {
        Self {
            title: "Rechecking and cleaning folders".into(),
            count: place.as_ref().map(|(i, _)| format!("{} of {total}", i + 1)),
            gauge: place.map(|(i, path)| (i as f64 / total.max(1) as f64, path)),
            key: (!stopping).then_some("stop"),
            note: stopping.then_some("Stopping after this folder"),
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
    let width = a.width.saturating_sub(4).min(68);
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
    if let Some((ratio, latest)) = &status.gauge {
        let gauge = LineGauge::default()
            .ratio(ratio.clamp(0., 1.))
            .label("")
            .filled_symbol("━")
            .unfilled_symbol("─")
            .filled_style(t.accent)
            .unfilled_style(t.edge);
        f.render_widget(gauge, row(r, y + 2));
        f.render_widget(span(latest.clone(), t.muted), row(r, y + 3));
    }
    if let Some(note) = status.note {
        pair(
            f,
            row(r, y + 4),
            Line::default(),
            Line::from(span(note, t.wait)),
        );
    } else if let Some(word) = status.key {
        let hint = Line::from(vec![span("q ", t.accent), span(word, t.muted)]);
        pair(f, row(r, y + 4), Line::default(), hint);
    }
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
        let status = Status::of(&scan.tally);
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

/// Show a cleanup while `work` runs. `q`, Esc or Ctrl-C sets the flag that
/// `work` is given, and `work` decides where it is safe to end. `work` reports
/// the folder it is on, counted from 0, with the folder's path.
pub fn clean<T>(
    enabled: bool,
    motion: bool,
    total: usize,
    work: impl FnOnce(&AtomicBool, &mut dyn FnMut(usize, &Path)) -> T,
) -> T {
    let stop = AtomicBool::new(false);
    if !enabled {
        return work(&stop, &mut |_, _| {});
    }
    let place = Mutex::new(None);
    // Closes when the work ends, even if it panics.
    let (tx, rx) = mpsc::channel::<()>();
    std::thread::scope(|scope| {
        // The screen's thread owns the receiving end and borrows the rest.
        let (shown, asked) = (&place, &stop);
        scope.spawn(move || {
            let Ok(mut ui) = Ui::open() else { return };
            let mut spin = ThrobberState::default();
            let mut frame = 0;
            let working = || rx.try_recv() == Err(mpsc::TryRecvError::Empty);
            while working() {
                let at = shown.lock().ok().and_then(|at| at.clone());
                let status = Status::cleaning(at, total, asked.load(Relaxed));
                if ui
                    .terminal
                    .draw(|f| draw(f, ui.theme, &status, &mut spin, frame, motion))
                    .is_err()
                {
                    return;
                }
                spin.calc_next();
                frame += 1;
                // Look for a key often, so the end of the work isn't kept
                // waiting for a frame.
                let next = Instant::now() + tick(motion);
                while working() && Instant::now() < next {
                    if stopped(Duration::from_millis(25)).unwrap_or(false) {
                        asked.store(true, Relaxed);
                        break;
                    }
                }
            }
        });
        let done = work(&stop, &mut |i, path| {
            if let Ok(mut at) = place.lock() {
                *at = Some((i, human_path(path)));
            }
        });
        drop(tx);
        done
    })
}
