use super::{
    form::{Decision::*, MethodPrompt, review},
    *,
};
use botmop::journal::Target;
use ratatui::widgets::LineGauge;

pub struct Approved {
    pub ready: Vec<Target>,
    pub waiting: Vec<Target>,
    pub method: Method,
    pub remember: bool,
}
pub(super) struct Folders<'a> {
    items: Vec<&'a Target>,
    now: usize,
    method_locked: bool,
    pub(super) selected: Vec<bool>,
    index: usize,
}
impl<'a> Folders<'a> {
    pub(super) fn new(ready: &'a [Target], waiting: &'a [Target], method_locked: bool) -> Self {
        let items = ready.iter().chain(waiting).collect::<Vec<_>>();
        Self {
            selected: vec![true; items.len()],
            items,
            now: ready.len(),
            method_locked,
            index: 0,
        }
    }
    fn total(&self) -> (usize, u64) {
        let selected = self.items.iter().zip(&self.selected);
        let selected = selected.filter(|(_, yes)| **yes).map(|(item, _)| *item);
        (selected.clone().count(), Target::together(selected))
    }
    pub(super) fn draw(&self, f: &mut Frame, r: Rect, t: Theme, method: Option<Method>) {
        let (count, total) = self.total();
        let all = Target::together(self.items.iter().copied());
        let large = r.height >= 18;
        let wide = r.width >= 66;
        header(f, r, t, "Clean once", tabs(t, 0));
        let y = if large { 3 } else { 2 };
        let [_, heading, bar, _, list, info, _] = Layout::vertical([
            Length(y),
            Length(1),
            Length(1),
            Length(1),
            Min(1),
            Length(if large { 5 } else { 3 }),
            Length(2),
        ])
        .areas(r);
        pair(
            f,
            heading,
            Line::from(vec![
                span(bytes(total), t.accent),
                span(
                    format!(" selected   ·   {count} of {} folders", self.items.len()),
                    t.title,
                ),
            ]),
            Line::from(span(
                method.map_or("Choose method next", Method::label),
                t.muted,
            )),
        );
        let ratio = if all == 0 {
            0.
        } else {
            total as f64 / all as f64
        };
        f.render_widget(
            LineGauge::default()
                .label("")
                .ratio(ratio)
                .filled_symbol("━")
                .unfilled_symbol("─")
                .filled_style(t.accent)
                .unfilled_style(t.edge),
            bar,
        );
        let entries = self.items.iter().enumerate().map(|(i, item)| {
            let selected = self.selected[i];
            let repo = item
                .tree
                .repo
                .file_name()
                .unwrap_or_default()
                .to_string_lossy();
            let branch = item.tree.branch.as_deref().unwrap_or(&item.tree.head[..8]);
            let style = if !selected {
                t.muted
            } else if i == self.index {
                t.title
            } else {
                Style::default()
            };
            let title = if wide {
                format!("{repo} / {branch}")
            } else {
                item.rel.display().to_string()
            };
            let mut parts = vec![
                span(
                    if selected { " ✓  " } else { " □  " },
                    if selected { t.accent } else { t.muted },
                ),
                span(
                    fit(&safe(&title), r.width as usize - if wide { 36 } else { 16 }),
                    style,
                ),
            ];
            if wide {
                parts.push(span(
                    fit(
                        if i >= self.now {
                            "◷ After app quits"
                        } else {
                            item.kind.label()
                        },
                        20,
                    ),
                    if i >= self.now { t.wait } else { t.muted },
                ));
            }
            parts.push(span(format!("{:>10}", bytes(item.bytes)), style));
            ListItem::new(Line::from(parts))
        });
        let mut state = ListState::default().with_selected(Some(self.index));
        f.render_stateful_widget(
            List::new(entries)
                .highlight_style(t.focus)
                .highlight_symbol("▌"),
            list,
            &mut state,
        );
        let item = self.items[self.index];
        f.render_widget(
            panel(t, false).title(span(format!(" {} ", item.kind.label()), t.accent)),
            info,
        );
        let inside = inner(info);
        let mut lines = vec![Line::from(span(human_path(&item.path()), t.title))];
        if large {
            let hint = if self.index >= self.now {
                "◷ After the app quits  ·  Approval expires in 24 hours."
            } else if item.kind.download() {
                "↻ Reinstalling may require downloads and scripts."
            } else {
                "✓ Generated files only. The worktree and branch stay."
            };
            lines.push(Line::from(span(hint, t.muted)));
            let shared = item.copies.waiting();
            if shared > 0 {
                lines.push(Line::from(span(
                    format!("Shares {} with copies in other folders.", bytes(shared)),
                    t.muted,
                )))
            }
        }
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), inside);
        keys(
            f,
            r,
            t,
            &[
                ("↑↓", "move"),
                ("space", "toggle"),
                (
                    "↵",
                    if count == 0 {
                        ""
                    } else if method.is_some() {
                        "review"
                    } else {
                        "next"
                    },
                ),
                ("q", "quit"),
                ("a", "all"),
                (
                    "m",
                    if self.method_locked || count == 0 {
                        ""
                    } else {
                        "method"
                    },
                ),
            ],
        )
    }
}

#[derive(Clone, Copy)]
enum Stage {
    Folders,
    Method,
    Review,
}

pub fn batch(
    ready: &[Target],
    waiting: &[Target],
    explicit: Option<Method>,
    saved: Option<Method>,
) -> Result<Option<Approved>> {
    Ok(
        match pick(&mut Ui::open()?, ready, waiting, explicit, saved)? {
            Next(approved) => Some(approved),
            Back | Cancel => None,
        },
    )
}
pub(super) fn pick(
    ui: &mut Ui,
    ready: &[Target],
    waiting: &[Target],
    explicit: Option<Method>,
    saved: Option<Method>,
) -> Result<form::Decision<Approved>> {
    let locked = explicit.is_some() || !cfg!(target_os = "macos");
    let mut folders = Folders::new(ready, waiting, locked);
    let mut stage = Stage::Folders;
    let mut chosen = explicit.or(saved);
    if let Some(method) = chosen {
        method.supported()?;
    }
    if !cfg!(target_os = "macos") {
        chosen = Some(Method::Permanent)
    }
    let mut remember = false;
    let mut picked = false;
    loop {
        let (count, total) = folders.total();
        match stage {
            Stage::Folders => {
                let key = ui.key(|f, r, t| folders.draw(f, r, t, chosen))?;
                if move_by(key, &mut folders.index, folders.items.len(), 7) {
                    continue;
                }
                match key {
                    Key::Null | Key::Char('q') => return Ok(Cancel),
                    Key::Esc => return Ok(Back),
                    Key::Char(' ') => folders.selected[folders.index] ^= true,
                    Key::Char('a') => folders.selected.fill(count != folders.items.len()),
                    Key::Char('m' | 'M') if count > 0 && !folders.method_locked => {
                        stage = Stage::Method
                    }
                    Key::Enter if count > 0 => {
                        stage = if chosen.is_none() {
                            Stage::Method
                        } else {
                            Stage::Review
                        }
                    }
                    _ => {}
                }
            }
            Stage::Method => {
                let names = folders
                    .items
                    .iter()
                    .zip(&folders.selected)
                    .filter(|(_, active)| **active)
                    .map(|(item, _)| item.rel.display().to_string())
                    .collect::<Vec<_>>();
                let scope = format!(
                    "{count} {}  ·  {}",
                    if count == 1 { "folder" } else { "folders" },
                    names.join("   +   ")
                );
                let mut prompt = MethodPrompt {
                    title: "Clean once",
                    scope: &scope,
                    total: Some(total),
                    saved,
                    current: chosen.unwrap_or(Method::Trash),
                    remember: if picked { remember } else { saved.is_none() },
                    can_save: true,
                };
                match prompt.run(ui)? {
                    Back => stage = Stage::Folders,
                    Cancel => return Ok(Cancel),
                    Next((method, save)) => {
                        chosen = Some(method);
                        remember = save;
                        picked = true;
                        stage = Stage::Review
                    }
                }
            }
            Stage::Review => {
                let method = chosen.expect("method selected before review");
                let keep = |i: usize| folders.selected[i];
                let ready = ready
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| keep(*i))
                    .map(|(_, v)| v.clone())
                    .collect::<Vec<_>>();
                let waiting = waiting
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| keep(i + folders.now))
                    .map(|(_, v)| v.clone())
                    .collect::<Vec<_>>();
                let mut lines = Vec::new();
                for (title, group) in [
                    ("Can clean now", &ready),
                    (
                        "Queue for up to 24 hours. Run botmop run after quitting apps.",
                        &waiting,
                    ),
                ] {
                    if group.is_empty() {
                        continue;
                    }
                    lines.push(title.to_string());
                    for v in group {
                        lines.push(format!(
                            "  {:>9}  {}",
                            bytes(v.bytes),
                            human_path(&v.path())
                        ));
                    }
                    lines.push(String::new());
                }
                let shared = Target::shared(ready.iter().chain(&waiting));
                if shared > 0 {
                    lines.push(format!("  {:>9}  {}", bytes(shared), SHARED));
                    lines.push(String::new());
                }
                let (phrase, impact) = match method {
                    Method::Trash => ("TRASH", "Space stays in use until Trash is emptied."),
                    Method::Permanent => (
                        "CLEAN",
                        "Any edits inside these folders will be lost. No undo.",
                    ),
                };
                lines.push(impact.to_owned());
                if remember {
                    lines.push(format!("New default  ·  {}", method.label()))
                }
                if ready.iter().chain(&waiting).any(|v| v.kind.download()) {
                    lines.push("Reinstallation may require downloads and scripts.".into());
                }
                lines.push("Check for pending jobs, pins and other users.".into());
                let summary = format!(
                    "{}  ·  {}  ·  {count} {}",
                    method.label(),
                    bytes(total),
                    if count == 1 { "folder" } else { "folders" }
                );
                match review(ui, "Clean once", phrase, &summary, &lines, true)? {
                    Back => {
                        stage = if picked {
                            Stage::Method
                        } else {
                            Stage::Folders
                        }
                    }
                    Cancel => return Ok(Cancel),
                    Next(()) => {
                        return Ok(Next(Approved {
                            ready,
                            waiting,
                            method,
                            remember,
                        }));
                    }
                }
            }
        }
    }
}
