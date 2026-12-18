//! Full-screen UI. Only confirmed choices cross the boundary into the CLI.
mod browser;
mod card;
mod receipts;
#[cfg(test)]
mod tests;
pub use receipts::receipts;
mod cleanup;
mod form;
pub mod progress;

use super::console::{SHARED, bytes, fit, human_path};
use anyhow::Result;
use botmop::{removal::Method, safe};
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
    widgets::{Block, BorderType, List, ListItem, ListState, Paragraph, Wrap},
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

struct Ui {
    terminal: ratatui::DefaultTerminal,
    theme: Theme,
}
impl Drop for Ui {
    fn drop(&mut self) {
        ratatui::restore()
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
            small = screen.width < 48 || screen.height < 14;
            if small {
                f.render_widget(
                    Paragraph::new("Resize to 48 × 14 or larger. Press q to quit.")
                        .wrap(Wrap { trim: true }),
                    screen,
                );
                return;
            }
            let width = screen.width.saturating_sub(4).min(112);
            let x = (screen.width - width) / 2;
            let y = if screen.height >= 20 { 1 } else { 0 };
            let area = Rect::new(x, y, width, screen.height - y * 2);
            render(f, area, self.theme);
        })?;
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
    let mut parts = vec![];
    for (i, name) in steps.iter().enumerate() {
        if i != 0 {
            parts.push(span(" ── ", if i <= active { t.accent } else { t.edge }))
        }
        let icon = if i < active {
            "✓"
        } else if i == active {
            "◉"
        } else {
            "○"
        };
        parts.push(span(
            format!("{icon} {name}"),
            if i <= active { t.accent } else { t.muted },
        ));
    }
    Line::from(parts)
}
/// A bar that fills from the left and starts in the same column as the text
/// above it.
fn gauge(ratio: f64, width: u16, t: Theme) -> Line<'static> {
    let width = usize::from(width);
    let filled = ((ratio.clamp(0., 1.) * width as f64).round() as usize).min(width);
    Line::from(vec![
        span("━".repeat(filled), t.accent),
        span("─".repeat(width - filled), t.edge),
    ])
}
fn header(f: &mut Frame, area: Rect, t: Theme, title: &str, right: Line) {
    let left = Line::from(vec![
        span("◈ botmop", t.accent),
        span("  /  ", t.edge),
        span(title, t.title),
    ]);
    pair(f, row(area, 0), left, right);
    f.render_widget(span("─".repeat(area.width as usize), t.edge), row(area, 1));
}
fn keys(f: &mut Frame, area: Rect, t: Theme, items: &[(&str, &str)]) {
    let mut out = Line::default();
    for &(key, action) in items {
        if action.is_empty() {
            continue;
        }
        let entry = Line::from(vec![
            span(format!(" {key} "), t.accent),
            span(format!("{action}  "), t.muted),
        ]);
        if out.width() + entry.width().saturating_sub(2) <= area.width as usize {
            out.spans.extend(entry.spans)
        }
    }
    f.render_widget(out, row(area, area.height - 1))
}
fn panel(t: Theme, focus: bool) -> Block<'static> {
    let b = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(if focus { t.accent } else { t.edge });
    if focus { b.style(t.focus) } else { b }
}
fn inner(r: Rect) -> Rect {
    r.inner(Margin {
        horizontal: 2,
        vertical: 1,
    })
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
        use ratatui::widgets::{Scrollbar, ScrollbarState};
        let mut state = ScrollbarState::new(max + 1).position(*offset);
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
    max
}
