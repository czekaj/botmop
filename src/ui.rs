//! Full-screen UI. Only confirmed choices cross the boundary into the CLI.
mod automatic;
mod browser;
mod card;
mod receipts;
#[cfg(test)]
mod tests;
pub use receipts::receipts;
mod cleanup;
mod form;
pub mod progress;
mod projects;
mod working;

use super::console::{SHARED, bytes, fit, fit_path, human_path};
use anyhow::Result;
use botmop::{removal::Method, safe, signals};
pub use browser::{Outcome, Start, browse};
pub use cleanup::Approved;
use crossterm::event::{self, Event, KeyCode as Key, KeyEventKind, KeyModifiers};
pub use form::Wizard;
use std::time::Duration;

use ratatui::{
    Frame,
    layout::{Constraint::*, Layout, Margin, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{List, ListItem, ListState, Paragraph, Wrap},
};

pub fn enabled(cli: &super::Cli) -> bool {
    super::tty() && !cli.plain && !cli.json && std::env::var("TERM").is_ok_and(|v| v != "dumb")
}
#[derive(Clone, Copy)]
struct Theme {
    accent: Style,
    wait: Style,
    danger: Style,
    /// Something more a person can choose to clean.
    offer: Style,
    muted: Style,
    edge: Style,
    focus: Style,
    title: Style,
}
impl Theme {
    fn new() -> Self {
        let color = std::env::var_os("NO_COLOR").is_none();
        let rgb = std::env::var("COLORTERM")
            .is_ok_and(|v| matches!(v.as_str(), "truecolor" | "24bit"))
            || std::env::var("TERM").is_ok_and(|v| v.contains("ghostty"));
        let light = std::env::var("COLORFGBG")
            .ok()
            .and_then(|v| v.split(';').next_back()?.parse::<u8>().ok())
            .is_some_and(|n| matches!(n, 7 | 15 | 231 | 250..=255));
        Self::palette(color, rgb, light)
    }
    fn palette(color: bool, rgb: bool, light: bool) -> Self {
        let tone = |dark: u32, pale: u32, index: u8, light_index: u8| {
            if rgb {
                let v = if light { pale } else { dark };
                Color::Rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
            } else {
                Color::Indexed(if light { light_index } else { index })
            }
        };
        let base = Style::default();
        let fg = |c| if color { base.fg(c) } else { base };
        let accent = fg(tone(0x5ce1c3, 0x006958, 79, 29));
        let title = base.bold();
        Self {
            accent: accent.bold(),
            wait: fg(tone(0xf3bd72, 0x905000, 215, 130)),
            danger: fg(tone(0xff918b, 0xae3240, 210, 124)).bold(),
            offer: fg(tone(0x8fb8ff, 0x2456a6, 111, 25)),
            edge: fg(tone(0x485569, 0x8a96a3, 240, 246)),
            muted: fg(tone(0x9baac0, 0x525e71, 248, 240)),
            focus: if color {
                base.bg(tone(0x173932, 0xd8f5ed, 23, 194))
                    .fg(tone(0xeefffb, 0x163934, 231, 23))
            } else {
                title.add_modifier(Modifier::UNDERLINED)
            },
            title,
        }
    }
}

/// Keep a margin without wasting wide terminals. Each view adapts its own
/// secondary information to the space inside.
fn viewport(screen: Rect) -> Option<Rect> {
    if screen.width < 36 || screen.height < 10 {
        return None;
    }
    Some(screen.inner(Margin {
        horizontal: if screen.width < 44 {
            0
        } else {
            screen.width / 24
        },
        vertical: screen.height / 20,
    }))
}

struct Ui {
    terminal: ratatui::DefaultTerminal,
    theme: Theme,
}
impl Drop for Ui {
    fn drop(&mut self) {
        // The window may be gone, and then there is nothing to put right.
        ratatui::try_restore().ok();
    }
}
impl Ui {
    fn open() -> Result<Self> {
        Ok(Self {
            terminal: ratatui::try_init()?,
            theme: Theme::new(),
        })
    }

    /// Keep resize and keyboard handling consistent, even inside a text field.
    fn key(&mut self, mut render: impl FnMut(&mut Frame, Rect, Theme)) -> Result<Key> {
        loop {
            if let Some(key) = self.turn(None, &mut render)? {
                return Ok(key);
            }
        }
    }

    /// Draw once, then wait for a key. With `wait`, give up after that long so
    /// the caller can show what changed meanwhile.
    fn turn(
        &mut self,
        wait: Option<Duration>,
        render: &mut impl FnMut(&mut Frame, Rect, Theme),
    ) -> Result<Option<Key>> {
        let mut small = false;
        self.terminal.draw(|f| {
            let screen = f.area();
            let Some(area) = viewport(screen) else {
                small = true;
                f.render_widget(
                    Paragraph::new("Resize to 36 × 10 or larger. Press q to quit.")
                        .wrap(Wrap { trim: true }),
                    screen,
                );
                return;
            };
            render(f, area, self.theme);
        })?;
        if signals::asked() {
            // The window closes. What still goes on has to end first.
            std::thread::sleep(Duration::from_millis(50));
            return Ok(Some(Key::Null));
        }
        if let Some(wait) = wait
            && !event::poll(wait)?
        {
            return Ok(None);
        }
        let Event::Key(key) = event::read()? else {
            return Ok(None);
        };
        if key.kind == KeyEventKind::Release {
            return Ok(None);
        }
        if interrupts(&key) || small && matches!(key.code, Key::Char('q') | Key::Esc) {
            return Ok(Some(Key::Null));
        }
        Ok((!small).then_some(key.code))
    }
}
/// The terminal passes Ctrl-C on as a key while a screen is open.
fn interrupts(key: &event::KeyEvent) -> bool {
    key.code == Key::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL)
}

fn move_by(key: Key, pos: &mut usize, len: usize, page: usize) -> bool {
    let last = len.saturating_sub(1);
    *pos = match key {
        Key::Up | Key::Char('k') => pos.saturating_sub(1),
        Key::Down | Key::Char('j') => pos.saturating_add(1).min(last),
        Key::PageDown => pos.saturating_add(page).min(last),
        Key::PageUp => pos.saturating_sub(page),
        Key::Home => 0,
        Key::End => last,
        _ => return false,
    };
    true
}
fn row(area: Rect, y: u16) -> Rect {
    Rect::new(area.x, area.y + y, area.width, u16::from(y < area.height))
}
fn span(text: impl Into<String>, style: Style) -> Span<'static> {
    Span::styled(text.into(), style)
}
fn pair(f: &mut Frame, area: Rect, left: Line, right: Line) {
    let w = (right.width() as u16).min(area.width);
    if left.width() + right.width() < area.width as usize {
        let [a, b] = Layout::horizontal([Min(0), Length(w)]).areas(area);
        f.render_widget(left, a);
        f.render_widget(right, b)
    } else {
        f.render_widget(left, area)
    }
}
/// The steps of a one-time cleanup where a method can be chosen.
const STEPS: [&str; 3] = ["Folders", "Method", "Review"];
/// The steps where only one method exists, so nothing is left to choose.
const FIXED_STEPS: [&str; 2] = ["Folders", "Review"];
fn tabs(t: Theme, steps: &[&str], active: usize) -> Line<'static> {
    Line::from(span(
        format!("{}   {} of {}", steps[active], active + 1, steps.len()),
        t.muted,
    ))
}
fn gauge(ratio: f64, t: Theme) -> ratatui::widgets::LineGauge<'static> {
    ratatui::widgets::LineGauge::default()
        .label("")
        .ratio(ratio.clamp(0., 1.))
        .filled_symbol("━")
        .unfilled_symbol("─")
        .filled_style(t.accent)
        .unfilled_style(t.edge)
}
/// A gauge that starts where the text above it starts.
fn bar(f: &mut Frame, area: Rect, ratio: f64, t: Theme) {
    // The widget leaves a gap for a label in front, even for an empty one.
    let gap = area.x.min(1);
    let area = Rect {
        x: area.x - gap,
        width: area.width + gap,
        ..area
    };
    f.render_widget(gauge(ratio, t), area);
}
fn header(f: &mut Frame, area: Rect, t: Theme, title: &str, right: Line) {
    let mut left = Line::default();
    if area.width >= 64 {
        left.push_span(span("◆ botmop    ", t.accent));
    }
    left.push_span(span(title, t.title));
    pair(f, row(area, 0), left, right);
}

/// A gap between choices when all of them fit with one. The cursor highlights
/// only the text row, leaving the gap clear.
fn choices(
    f: &mut Frame,
    area: Rect,
    t: Theme,
    index: usize,
    items: impl ExactSizeIterator<Item = Line<'static>>,
) {
    let roomy = area.height >= 10 && items.len() * 2 <= usize::from(area.height) + 1;
    let stride = if roomy { 2 } else { 1 };
    let count = usize::from(area.height.div_ceil(stride));
    let start = index
        .saturating_sub(count / 2)
        .min(items.len().saturating_sub(count));
    if items.len() > count && area.right() < f.area().right() {
        let rail = Rect::new(area.right(), area.top(), 1, area.height);
        scrollbar(f, rail, t, start, items.len() - count);
    }
    for (i, line) in items.skip(start).take(count).enumerate() {
        let line = if start + i == index {
            line.style(t.focus)
        } else {
            line
        };
        f.render_widget(line, row(area, i as u16 * stride));
    }
}

fn keys(f: &mut Frame, area: Rect, t: Theme, items: &[(&str, &str)]) {
    let mut out = Line::default();
    for &(key, action) in items {
        if action.is_empty() {
            continue;
        }
        let gap = if out.width() == 0 || area.width < 50 {
            " "
        } else {
            "   "
        };
        let entry = Line::from(vec![
            span(format!("{gap}{key} "), t.accent),
            span(action, t.muted),
        ]);
        if out.width() + entry.width() <= area.width as usize {
            out.spans.extend(entry.spans)
        }
    }
    f.render_widget(out, row(area, area.height - 1))
}
fn scroll(f: &mut Frame, area: Rect, t: Theme, lines: Vec<Line>, offset: &mut usize) -> usize {
    let [body, gutter] = Layout::horizontal([Min(0), Length(1)]).areas(area);
    let text = Paragraph::new(lines).wrap(Wrap { trim: false });
    let total = text.line_count(body.width);
    let max = total.saturating_sub(body.height as usize);
    *offset = (*offset).min(max);
    f.render_widget(
        text.scroll(((*offset).min(u16::MAX as usize) as u16, 0)),
        body,
    );
    if max > 0 {
        scrollbar(f, gutter, t, *offset, max);
    }
    max
}

fn scrollbar(f: &mut Frame, gutter: Rect, t: Theme, offset: usize, max: usize) {
    use ratatui::widgets::{Scrollbar, ScrollbarState};
    let mut state = ScrollbarState::new(max + 1).position(offset);
    f.render_stateful_widget(
        Scrollbar::default()
            .begin_symbol(None)
            .end_symbol(None)
            .track_symbol(Some("│"))
            .track_style(t.edge)
            .thumb_style(t.accent),
        gutter,
        &mut state,
    )
}
/// A list with one line each, and a bar beside it when there are more.
fn table(f: &mut Frame, area: Rect, t: Theme, index: Option<usize>, lines: Vec<Line>) {
    follow(f, area, t, index.unwrap_or(0), index.is_some(), lines)
}
/// The same with line `at` in sight, which someone may have chosen.
fn follow(f: &mut Frame, area: Rect, t: Theme, at: usize, chosen: bool, lines: Vec<Line>) {
    let page = area.height as usize;
    let start = at.saturating_sub(page / 2);
    let start = start.min(lines.len().saturating_sub(page));
    if lines.len() > page && area.right() < f.area().right() {
        let rail = Rect::new(area.right(), area.top(), 1, area.height);
        scrollbar(f, rail, t, start, lines.len() - page);
    }
    for (y, (i, line)) in lines.into_iter().enumerate().skip(start).enumerate() {
        let focus = chosen && at == i;
        f.render_widget(
            if focus { line.style(t.focus) } else { line },
            row(area, y as u16),
        );
    }
}
fn cursor(focus: bool, t: Theme) -> Span<'static> {
    span(if focus { "› " } else { "  " }, t.accent)
}
fn wrapped(text: impl Into<String>, style: Style, width: u16) -> (Paragraph<'static>, u16) {
    let text: String = text.into();
    let lines = text
        .split('\n')
        .map(|l| Line::from(span(l.to_owned(), style)));
    let text = Paragraph::new(lines.collect::<Vec<_>>()).wrap(Wrap { trim: true });
    let height = text.line_count(width) as u16;
    (text, height)
}

/// The rows between the first `top` and the last `bottom` ones.
fn inside(area: Rect, top: u16, bottom: u16) -> Rect {
    let [_, body, _] = Layout::vertical([Length(top), Min(0), Length(bottom)]).areas(area);
    body
}
