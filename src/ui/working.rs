//! The list of what Botmop works on. It fills up as the work goes on, and
//! stays as the result.
use super::*;
use crate::live;
use botmop::progress::{Item, Progress, State};
use std::time::Instant;
use unicode_width::UnicodeWidthStr;

/// The line that someone moved to. Otherwise the list follows the work.
#[derive(Default)]
pub(super) struct Place(Option<(usize, Instant)>);
/// How long a line stays chosen while the work goes on.
const CHOSEN: Duration = Duration::from_secs(10);
impl Place {
    /// Take a key that moves in the list.
    pub fn key(&mut self, key: Key, progress: &Progress) -> bool {
        let items = progress.items();
        let mut at = self.0.map_or_else(|| current(&items), |(at, _)| at);
        let moved = move_by(key, &mut at, items.len(), 8);
        if moved {
            self.0 = Some((at, Instant::now()));
        }
        moved
    }
    /// The one that someone moved to, while its line stays chosen.
    pub fn chosen(&self, progress: &Progress) -> Option<Item> {
        let (at, _) = self.0.filter(|(_, since)| since.elapsed() <= CHOSEN)?;
        progress.items().into_iter().nth(at)
    }
}
/// The one that is worked on, or the next one.
fn current(items: &[Item]) -> usize {
    let works = |i: &Item| matches!(i.state, State::Works(_));
    let next = || items.iter().position(|i| !i.state.over());
    items.iter().position(works).or_else(next).unwrap_or(0)
}

pub(super) struct Screen<'a> {
    pub head: &'a str,
    pub title: String,
    pub progress: &'a Progress,
    /// What the result says in the place of the bar, once the work is over.
    pub over: Option<String>,
    /// What else there is to know. A small window shows only the first ones.
    pub notes: Vec<(String, Style)>,
    pub keys: &'a [(&'a str, &'a str)],
    pub motion: bool,
}
impl Screen<'_> {
    pub fn draw(&self, f: &mut Frame, area: Rect, t: Theme, place: &mut Place) {
        const SPIN: [&str; 8] = ["⣷", "⣯", "⣟", "⡿", "⢿", "⣻", "⣽", "⣾"];
        header(f, area, t, self.head, Line::default());
        let began = self.progress.began().elapsed();
        let spin = match self.motion {
            true => SPIN[began.as_millis() as usize / 100 % SPIN.len()],
            false => "▸",
        };
        let items = self.progress.items();
        let now = current(&items);
        let working = matches!(items.get(now).map(|i| &i.state), Some(State::Works(_)));
        let over = self.over.is_some();
        if let Some((_, since)) = place.0
            && !over
            && since.elapsed() > CHOSEN
        {
            place.0 = None;
        }
        let (gap, wide) = (u16::from(area.height >= 16), area.width >= 62);
        let mut title = Line::from(span(self.title.clone(), t.title));
        let (done, all) = self.progress.count();
        let count = match (over, wide) {
            (true, _) => String::new(),
            _ if !working && done < all.max(1) => {
                title.spans.insert(0, span(format!("{spin} "), t.accent));
                String::new()
            }
            (_, true) => live::overall(self.progress),
            _ => format!("{done} of {all}"),
        };
        let mut y = 1 + gap;
        pair(f, row(area, y), title, Line::from(span(count, t.muted)));
        y += 1;
        match &self.over {
            Some(text) => {
                let (text, height) = wrapped(text.clone(), t.accent, area.width);
                f.render_widget(
                    text,
                    Rect {
                        height,
                        ..row(area, y)
                    }
                    .intersection(area),
                );
                y += height;
            }
            None if all > 0 => {
                bar(f, row(area, y), self.progress.ratio(), t);
                y += 1;
            }
            None => {}
        }
        if all > 0 {
            y += gap;
        }

        // The list comes first, then what fits of the rest.
        let mut room = area.height.saturating_sub(y + 1);
        let (chosen, at) = match place.0 {
            Some((at, _)) => (true, at.min(all.saturating_sub(1))),
            None if over => (false, 0),
            None => (false, now),
        };
        let columns = Columns::new(&items, area.width);
        let about = items.get(at).map(|item| live::fate(&item.state));
        let about = about.filter(|text| !wide || text.width() > columns.fate);
        let least = (all as u16).min(3);
        let mut below = vec![];
        let about = about.map(|text| (fit(&text, area.width.into()), t.muted));
        for (text, style) in about.into_iter().chain(self.notes.iter().cloned()) {
            let (text, height) = wrapped(text, style, area.width);
            let space = if below.is_empty() { gap } else { 0 };
            if room < least + height + space {
                break;
            }
            room -= height + space;
            below.push((text, height));
        }
        let list = Rect {
            height: (all as u16).min(room),
            ..row(area, y)
        };
        let lines = items.iter().enumerate().map(|(i, item)| {
            let works = (i == now && working).then_some(spin);
            columns.line(item, works, t)
        });
        follow(f, list, t, at, chosen, lines.collect());
        y += list.height + if all > 0 { gap } else { 0 };
        for (text, height) in below {
            f.render_widget(
                text,
                Rect {
                    height,
                    ..row(area, y)
                }
                .intersection(area),
            );
            y += height;
        }
        keys(f, area, t, self.keys);
    }
}
/// How wide each part of a line is.
struct Columns {
    name: usize,
    size: usize,
    fate: usize,
}
impl Columns {
    fn new(items: &[Item], width: u16) -> Self {
        // The longest step with its numbers.
        const FATE: usize = 35;
        let size = if items.iter().any(|i| i.bytes > 0) {
            9
        } else {
            0
        };
        let room = usize::from(width).saturating_sub(2 + size);
        let fate = if width >= 62 { FATE } else { 0 };
        let widest = live::widest(items);
        let name = match fate {
            0 => room,
            _ => widest.min(room.saturating_sub(fate)),
        };
        Self {
            name,
            size,
            fate: if fate > 0 {
                room.saturating_sub(name + 2)
            } else {
                0
            },
        }
    }
    /// `works` is the sign for the one that Botmop is on.
    fn line(&self, item: &Item, works: Option<&str>, t: Theme) -> Line<'static> {
        let (tone, style) = match &item.state {
            State::Works(_) if works.is_some() => (t.accent, t.title),
            State::Left | State::Works(_) => (t.muted, t.muted),
            State::Stays(_) | State::Held => (t.wait, Style::default()),
            _ => (t.accent, Style::default()),
        };
        let mark = works.unwrap_or(match &item.state {
            State::Works(_) => "◌",
            other => live::mark(other),
        });
        let size = match item.bytes {
            0 => String::new(),
            n => bytes(n),
        };
        let mut line = Line::from(vec![
            span(format!("{mark} "), tone),
            span(fit_path(&live::title(item), self.name), style),
            span(format!("{size:>0$}", self.size), style),
        ]);
        if self.fate > 0 {
            let fate = fit(&live::fate(&item.state), self.fate);
            let style = match item.state {
                State::Works(_) if works.is_some() => Style::default(),
                _ => t.muted,
            };
            line.push_span(span(format!("  {fate}"), style));
        }
        line
    }
}
