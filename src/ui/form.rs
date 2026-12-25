use super::*;

pub(super) enum Decision<T> {
    Next(T),
    Back,
    Cancel,
}
use Decision::*;

pub(super) struct MethodPrompt<'a> {
    pub title: &'a str,
    pub scope: &'a str,
    pub total: Option<u64>,
    pub saved: Option<Method>,
    pub current: Method,
    pub remember: bool,
    pub can_save: bool,
}
impl MethodPrompt<'_> {
    pub(super) fn draw(&self, f: &mut Frame, r: Rect, t: Theme) {
        let batch = self.total.is_some();
        let roomy = r.height >= 18;
        let head = if batch {
            tabs(t, &STEPS, 1)
        } else {
            Line::from(span("Generated files", t.muted))
        };
        header(f, r, t, self.title, head);
        let amount = self
            .total
            .map(|n| format!("{} selected", bytes(n)))
            .unwrap_or_default();
        pair(
            f,
            row(r, 2),
            Line::from(span(self.scope, t.title)),
            Line::from(span(amount, t.muted)),
        );
        let start = if roomy { 5 } else { 4 };
        for (i, method) in [Method::Trash, Method::Permanent].into_iter().enumerate() {
            let y = start + i as u16 * if roomy { 4 } else { 2 };
            let active = self.current == method;
            let style = if active { t.accent } else { t.muted };
            let mut choice = Line::from(vec![
                span(if active { "◉  " } else { "○  " }, style),
                span(method.label(), if active { t.title } else { t.muted }),
            ]);
            if self.saved == Some(method) {
                choice.push_span(span("   default", t.muted));
            }
            let (impact, detail) = match method {
                Method::Trash => ("Recoverable", "Space stays in use until you empty Trash."),
                Method::Permanent => (
                    "No undo",
                    "Free space immediately. Any edits inside are lost.",
                ),
            };
            pair(
                f,
                row(r, y),
                choice,
                Line::from(span(
                    impact,
                    if method == Method::Trash {
                        t.muted
                    } else {
                        t.danger
                    },
                )),
            );
            if roomy {
                let text = match (method, r.width >= 55) {
                    (_, true) => detail,
                    (Method::Trash, false) => "Uses space until emptied.",
                    (Method::Permanent, false) => "Free space now. No undo.",
                };
                f.render_widget(span(format!("   {text}"), t.muted), row(r, y + 1));
            }
        }
        if self.can_save {
            f.render_widget(
                Line::from(vec![
                    span(if self.remember { "✓  " } else { "□  " }, t.accent),
                    span("Save as my default", t.title),
                ]),
                row(r, if roomy { 13 } else { 8 }),
            );
        }
        keys(
            f,
            r,
            t,
            &[
                ("↵", "review"),
                ("esc", if batch { "back" } else { "cancel" }),
                ("space", if self.can_save { "save" } else { "" }),
                ("↑↓", "choose"),
            ],
        );
    }
    pub fn run(&mut self, ui: &mut Ui) -> Result<Decision<(Method, bool)>> {
        loop {
            match ui.key(|f, r, t| self.draw(f, r, t))? {
                Key::Null | Key::Char('q') => return Ok(Cancel),
                Key::Esc => return Ok(Back),
                Key::Up | Key::Left | Key::Char('k') => self.current = Method::Trash,
                Key::Down | Key::Right | Key::Char('j') => self.current = Method::Permanent,
                Key::Tab | Key::BackTab => {
                    self.current = if self.current == Method::Permanent {
                        Method::Trash
                    } else {
                        Method::Permanent
                    }
                }
                Key::Char(' ') if self.can_save => self.remember = !self.remember,
                Key::Enter => return Ok(Next((self.current, self.remember))),
                _ => {}
            }
        }
    }
}

impl Wizard {
    pub fn choose_method(
        &mut self,
        title: &str,
        scope: &str,
        saved: Option<Method>,
        can_save: bool,
    ) -> Result<Option<(Method, bool)>> {
        let mut prompt = MethodPrompt {
            title,
            scope,
            saved,
            total: None,
            current: saved.unwrap_or(Method::Trash),
            can_save,
            remember: can_save,
        };
        match prompt.run(&mut self.ui)? {
            Next(answer) => Ok(Some(answer)),
            _ => Ok(None),
        }
    }
}

/// The lines of a review, and when to look again while some can still change.
pub(super) type Body<'a> = &'a mut dyn FnMut() -> (Vec<String>, Option<Duration>);
pub(super) fn review(
    ui: &mut Ui,
    title: &str,
    phrase: &str,
    summary: &str,
    body: Body,
    // The steps of the cleanup this review ends, when it ends one.
    steps: Option<&[&str]>,
) -> Result<Decision<()>> {
    let batch = steps.is_some();
    let mut input = String::new();
    let mut offset = 0;
    let mut last = 0;
    let mut invalid = false;
    loop {
        let (body, wait) = body();
        let key = ui.turn(wait, &mut |f, r, t| {
            let head = match steps {
                Some(steps) => tabs(t, steps, steps.len() - 1),
                None => Line::from(span("Review", t.muted)),
            };
            header(f, r, t, title, head);
            let tone = if phrase == "CLEAN" {
                t.danger
            } else {
                t.accent
            };
            let [_, label, content, entry, _] = Layout::vertical([
                Length(if r.height >= 18 { 3 } else { 2 }),
                Length(2),
                Min(2),
                Length(if r.height >= 14 { 3 } else { 2 }),
                Length(1),
            ])
            .areas(r);
            f.render_widget(
                Paragraph::new(span(summary, tone)).wrap(Wrap { trim: false }),
                label,
            );
            let lines = body
                .iter()
                .map(|s| {
                    Line::from(span(
                        s,
                        if s.starts_with("  ") {
                            t.muted
                        } else {
                            Style::default()
                        },
                    ))
                })
                .collect();
            last = scroll(f, content, t, lines, &mut offset);
            let prompt = if last > usize::from(u16::MAX) {
                Line::from(span("Too many paths. Select a smaller batch.", t.wait))
            } else if last > offset {
                Line::from(span("↓  Scroll for more", t.wait))
            } else {
                Line::from(vec![
                    span(if invalid { "Expected " } else { "Type " }, t.muted),
                    span(phrase, tone),
                    span("   ›  ", t.muted),
                    span(&input, t.title),
                    span("▏", t.accent),
                ])
            };
            f.render_widget(prompt, row(entry, 1));
            keys(
                f,
                r,
                t,
                &[
                    ("↵", "confirm"),
                    ("esc", if batch { "back" } else { "cancel" }),
                    ("↑↓", if last > 0 { "scroll" } else { "" }),
                ],
            )
        })?;
        let Some(key) = key else {
            continue;
        };
        if !matches!(key, Key::Char(_)) && move_by(key, &mut offset, last + 1, 6) {
            continue;
        }
        match key {
            Key::Null | Key::Char('q') => return Ok(Cancel),
            Key::Esc => return Ok(Back),
            Key::Enter if offset < last => offset = (offset + 6).min(last),
            Key::Enter if input == phrase && last <= usize::from(u16::MAX) => return Ok(Next(())),
            Key::Enter if input.is_empty() => return Ok(Cancel),
            Key::Enter => {
                invalid = true;
                input.clear()
            }
            Key::Char(c) if offset == last && input.len() <= phrase.len() && !c.is_control() => {
                invalid = false;
                input.push(c)
            }
            Key::Backspace => {
                input.pop();
            }
            _ => {}
        }
    }
}
impl Wizard {
    pub fn confirm(
        &mut self,
        title: &str,
        phrase: &str,
        summary: &str,
        body: &[String],
    ) -> Result<bool> {
        let mut body = || (body.to_vec(), None);
        Ok(matches!(
            review(&mut self.ui, title, phrase, summary, &mut body, None)?,
            Next(())
        ))
    }
}

/// Repository onboarding uses the same keyboard model as the cleanup flow.
pub struct Wizard {
    ui: Ui,
    scope: String,
}
impl Wizard {
    pub fn open(scope: String) -> Result<Self> {
        Ok(Self {
            ui: Ui::open()?,
            scope,
        })
    }
    pub fn select(
        &mut self,
        title: &str,
        choices: &[String],
        multiple: bool,
        hint: &str,
    ) -> Result<Option<Vec<usize>>> {
        let mut index = 0;
        let mut selected = std::collections::BTreeSet::new();
        loop {
            let key = self.ui.key(|f, r, t| {
                header(
                    f,
                    r,
                    t,
                    "Set up a rule",
                    Line::from(span("No files removed", t.muted)),
                );
                f.render_widget(span(&self.scope, t.muted), row(r, 2));
                f.render_widget(span(title, t.title), row(r, 4));
                let [_, area, preview, _] = Layout::vertical([
                    Length(6),
                    Min(1),
                    Length(if r.height >= 15 { 3 } else { 2 }),
                    Length(1),
                ])
                .areas(r);
                let items = choices.iter().enumerate().map(|(i, c)| {
                    let checked = if multiple {
                        selected.contains(&i)
                    } else {
                        index == i
                    };
                    let symbol = match (multiple, checked) {
                        (true, true) => "✓",
                        (true, false) => "□",
                        (false, true) => "◉",
                        _ => "○",
                    };
                    ListItem::new(Line::from(vec![
                        span(
                            format!(" {symbol}  "),
                            if checked { t.accent } else { t.muted },
                        ),
                        span(c, Style::default()),
                    ]))
                });
                let mut state = ListState::default().with_selected(Some(index));
                f.render_stateful_widget(
                    List::new(items)
                        .highlight_style(t.focus)
                        .highlight_symbol("▌"),
                    area,
                    &mut state,
                );
                f.render_widget(
                    Paragraph::new(if choices[index].len() + 6 >= r.width as usize {
                        choices[index].as_str()
                    } else {
                        hint
                    })
                    .style(t.muted)
                    .wrap(Wrap { trim: false }),
                    preview,
                );
                keys(
                    f,
                    r,
                    t,
                    if multiple {
                        &[
                            ("↑↓", "move"),
                            ("space", "toggle"),
                            ("↵", "next"),
                            ("esc", "cancel"),
                        ]
                    } else {
                        &[("↑↓", "choose"), ("↵", "next"), ("esc", "cancel")]
                    },
                )
            })?;
            if move_by(key, &mut index, choices.len(), 6) {
                continue;
            }
            match key {
                Key::Null | Key::Esc | Key::Char('q') => return Ok(None),
                Key::Char(' ') if multiple => {
                    if !selected.remove(&index) {
                        selected.insert(index);
                    }
                }
                Key::Enter => {
                    if !multiple || selected.is_empty() {
                        selected.insert(index);
                    }
                    return Ok(Some(selected.into_iter().collect()));
                }
                _ => {}
            }
        }
    }
    pub fn input(&mut self, title: &str, default: &str) -> Result<Option<String>> {
        let mut value = String::new();
        loop {
            match self.ui.key(|f, r, t| {
                header(
                    f,
                    r,
                    t,
                    "Set up a rule",
                    Line::from(span("No files removed", t.muted)),
                );
                f.render_widget(span(&self.scope, t.muted), row(r, 2));
                f.render_widget(span(title, t.title), row(r, 4));
                let body = Rect::new(r.x, r.y + 6, r.width, r.height.saturating_sub(7));
                let content = if value.is_empty() {
                    span(format!("▏{default}"), t.muted)
                } else {
                    span(format!("{value}▏"), t.title)
                };
                let widget = Paragraph::new(Line::from(content)).wrap(Wrap { trim: false });
                let offset = widget
                    .line_count(body.width)
                    .saturating_sub(body.height as usize);
                f.render_widget(widget.scroll((offset as u16, 0)), body);
                keys(f, r, t, &[("↵", "next"), ("esc", "cancel")]);
            })? {
                Key::Null | Key::Esc => return Ok(None),
                Key::Enter => {
                    return Ok(Some(if value.trim().is_empty() {
                        default.to_owned()
                    } else {
                        value.trim().to_owned()
                    }));
                }
                Key::Backspace => {
                    value.pop();
                }
                Key::Char(c) if !c.is_control() && value.len() < 4096 => value.push(c),
                _ => {}
            }
        }
    }
}
