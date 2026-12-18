//! A compact result stays in scrollback after the interactive screens close.
use super::*;
use botmop::journal::{Phase, Receipt, Target};
use crossterm::style::{Attribute, Color as TermColor, Stylize};
fn paint(text: &str, style: Style) -> String {
    let mut result = text.stylize();
    if style.add_modifier.contains(Modifier::BOLD) {
        result = result.attribute(Attribute::Bold)
    }
    result = match style.fg {
        Some(Color::Rgb(r, g, b)) => result.with(TermColor::Rgb { r, g, b }),
        Some(Color::Indexed(index)) => result.with(TermColor::AnsiValue(index)),
        _ => result,
    };
    result.to_string()
}
pub fn receipts(
    log: &[String],
    items: &[Receipt],
    method: Method,
    queued: usize,
    remember: bool,
) -> Result<()> {
    let t = Theme::new();
    let done = items
        .iter()
        .filter(|r| matches!(r.phase, Phase::Removed | Phase::Trashed))
        .count();
    let tracked = items
        .iter()
        .filter_map(|r| r.observed_delta)
        .collect::<Vec<_>>();
    let gone = |phase| {
        items
            .iter()
            .filter(move |r| r.phase == phase)
            .filter_map(|r| r.output.as_ref())
    };
    let (summary, note) = match method {
        Method::Trash => (
            format!(
                "{} in Trash  ·  0 B reclaimed",
                bytes(Target::together(gone(Phase::Trashed)))
            ),
            None,
        ),
        Method::Permanent => crate::console::freed(
            gone(Phase::Removed).count(),
            Target::together(gone(Phase::Removed)),
            (!tracked.is_empty()).then(|| tracked.iter().sum()),
        ),
    };
    let issues = log
        .iter()
        .any(|s| s.starts_with("Held") || s.starts_with("Skipped"));
    let (title, style) = if issues {
        ("!  Review needed", t.wait)
    } else if log.iter().any(|s| s.starts_with("Stopped")) {
        ("■  Stopped", t.wait)
    } else if done == 0 && queued > 0 {
        ("◷  Queued", t.wait)
    } else {
        (
            if method == Method::Trash {
                "✓  Moved to Trash"
            } else {
                "✓  Cleaned"
            },
            t.accent,
        )
    };
    println!(
        "\n  {}   {}\n",
        paint(title, style),
        paint(&summary, t.title)
    );
    for item in items
        .iter()
        .filter(|r| matches!(r.phase, Phase::Removed | Phase::Trashed))
    {
        let Some(target) = &item.output else { continue };
        println!(
            "  {}  {:>9}  {}",
            paint(&item.id, t.accent),
            bytes(target.bytes),
            human_path(&item.source())
        );
    }
    if let Some(note) = note {
        println!();
        for line in note.lines() {
            println!("  {}", paint(line, t.muted))
        }
    }
    let warnings = log
        .iter()
        .filter(|s| !items.iter().any(|r| s.starts_with(&r.id)))
        .cloned()
        .collect::<Vec<_>>();
    crate::write_log(&warnings, false)?;
    // What to do next stands apart from what was done.
    println!();
    if queued > 0 {
        println!("  ◷ {queued} queued for up to 24h  ·  Run botmop run after apps quit.")
    }
    if remember {
        println!("  Default saved  ·  {}", method.label())
    }
    if method == Method::Trash && done > 0 {
        println!("  Restore before emptying Trash with botmop restore <ID>.")
    }
    println!(
        "  {}\n",
        paint("View receipts with botmop history", t.muted)
    );
    Ok(())
}
