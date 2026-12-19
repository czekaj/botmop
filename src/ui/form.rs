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
        let y = if roomy { 3 } else { 2 };
        let amount = self
            .total
            .map(|n| format!("{} selected", bytes(n)))
            .unwrap_or_default();
        pair(
            f,
            row(r, y),
            Line::from(span("How should Botmop clean up?", t.title)),
            Line::from(span(amount, t.accent)),
        );
        f.render_widget(span(self.scope, t.muted), row(r, y + 1));
        let top = y + if roomy { 3 } else { 2 };
        let h = if roomy { 4 } else { 3 };
        for (i, m) in [Method::Trash, Method::Permanent].into_iter().enumerate() {
            let active = self.current == m;
            let trash = m == Method::Trash;
            let a = Rect::new(
                r.x,
                r.y + top + i as u16 * (h + u16::from(roomy)),
                r.width,
                h,
            );
            f.render_widget(panel(t, active), a);
            let body = inner(a);
            let mut name = Line::from(vec![
                span(
                    if active { "◉  " } else { "○  " },
                    if active { t.accent } else { t.muted },
                ),
                span(m.label(), t.title),
            ]);
            if self.saved == Some(m) {
                name.push_span(span("  ·  default", t.muted))
            }
            let impact = if trash {
                String::from("↶ Recoverable")
            } else if let Some(n) = self.total {
                format!("≈ {} now", bytes(n))
            } else {
                "No undo".into()
            };
            pair(
                f,
                row(body, 0),
                name,
                Line::from(span(impact, if trash { t.accent } else { t.danger })),
            );
            if roomy {
                let detail = match (trash, r.width >= 65) {
                    (true, true) => "   Restore until emptied. Disk space stays in use.",
                    (true, false) => "   Uses space until Trash is emptied.",
                    (false, true) => "   Free space now. Any edits inside will be lost.",
                    (false, false) => "   Free space now. No undo.",
                };
                f.render_widget(span(detail, t.muted), row(body, 1));
            }
        }
        let note_y = top + h * 2 + u16::from(roomy);
        let note = if self.can_save {
            Line::from(vec![
                span(if self.remember { "◆ " } else { "◇ " }, t.accent),
                span("Save as my default", t.title),
                span("   space to toggle", t.muted),
            ])
        } else {
            Line::from(span(
                if batch {
                    "This choice applies to this cleanup."
                } else {
                    "Existing rules and queued jobs stay unchanged."
                },
                t.muted,
            ))
        };
        if !roomy {
            let hint = if self.current == Method::Trash {
                "Space stays in use until Trash is emptied."
            } else {
                "Permanent removal includes any edits."
            };
            f.render_widget(span(hint, t.muted), row(r, note_y));
        }
        f.render_widget(note, row(r, note_y + 1));
        keys(
            f,
            r,
            t,
            &[
                ("↑↓", "choose"),
                ("↵", "review"),
                ("esc", if batch { "back" } else { "cancel" }),
                ("q", "quit"),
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

pub(super) fn review(
    ui: &mut Ui,
    title: &str,
    phrase: &str,
    summary: &str,
    body: &[String],
    // The steps of the cleanup this review ends, when it ends one.
    steps: Option<&[&str]>,
) -> Result<Decision<()>> {
    let batch = steps.is_some();
    let mut input = String::new();
    let mut offset = 0;
    let mut last = 0;
    let mut invalid = false;
    loop {
        let key = ui.key(|f, r, t| {
            let head = match steps {
                Some(steps) => tabs(t, steps, steps.len() - 1),
                None => Line::from(span("Review", t.muted)),
            };
            header(f, r, t, title, head);
            let tone = if matches!(phrase, "CLEAN" | "REMOVE") {
                t.danger
            } else {
                t.accent
            };
            let [_, label, content, entry, _] = Layout::vertical([
                Length(if r.height >= 18 { 3 } else { 2 }),
                Length(2),
                Min(2),
                Length(3),
                Length(2),
            ])
            .areas(r);
            f.render_widget(span(summary, tone), label);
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
                Line::from(span("↓  Scroll to review the remaining details", t.wait))
            } else {
                Line::from(vec![
                    span(if invalid { "Expected " } else { "Type " }, t.muted),
                    span(phrase, tone),
                    span(" to confirm   ›  ", t.muted),
                    span(&input, t.title),
                    span("▏", t.accent),
                ])
            };
            f.render_widget(panel(t, false), entry);
            f.render_widget(prompt, inner(entry));
            keys(
                f,
                r,
                t,
                &[
                    ("↵", "confirm"),
                    ("esc", if batch { "back" } else { "cancel" }),
                    ("↑↓", "scroll"),
                    ("q", "quit"),
                ],
            )
        })?;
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
        Ok(matches!(
            review(&mut self.ui, title, phrase, summary, body, None)?,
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
                let [_, area, preview, _] =
                    Layout::vertical([Length(6), Min(1), Length(4), Length(2)]).areas(r);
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
                f.render_widget(panel(t, false), preview);
                f.render_widget(
                    Paragraph::new(if choices[index].len() + 6 >= r.width as usize {
                        choices[index].as_str()
                    } else {
                        hint
                    })
                    .style(t.muted)
                    .wrap(Wrap { trim: false }),
                    inner(preview),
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
                let input = Rect::new(r.x, r.y + 6, r.width, r.height.saturating_sub(9).min(6));
                f.render_widget(panel(t, true), input);
                let content = if value.is_empty() {
                    span(format!("▏{default}"), t.muted)
                } else {
                    span(format!("{value}▏"), t.title)
                };
                let widget = Paragraph::new(Line::from(content)).wrap(Wrap { trim: false });
                let body = inner(input);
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
