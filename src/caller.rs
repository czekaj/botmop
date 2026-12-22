//! Whether a coding agent runs this command. Agents mark the commands they
//! start with variables. A program that wants to pass for a person can drop
//! them, so this stops accidents and an agent's own initiative, not an attack.
use std::env;

const SIGNS: [(&str, &str); 5] = [
    ("CLAUDECODE", "Claude Code"),
    ("CODEX_THREAD_ID", "Codex"),
    ("CODEX_CI", "Codex"),
    ("CODEX_SANDBOX", "Codex"),
    ("AI_AGENT", "An agent"),
];
/// The agent that started this, by name.
pub fn agent() -> Option<&'static str> {
    named(|key| env::var_os(key).is_some_and(|v| !v.is_empty()))
}
fn named(set: impl Fn(&str) -> bool) -> Option<&'static str> {
    let sign = SIGNS.iter().find(|(key, _)| set(key));
    sign.map(|(_, name)| *name)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn agents_are_known_by_the_variables_they_set() {
        assert_eq!(named(|key| key == "CLAUDECODE"), Some("Claude Code"));
        assert_eq!(named(|key| key == "CODEX_CI"), Some("Codex"));
        assert_eq!(named(|key| key == "AI_AGENT"), Some("An agent"));
        assert_eq!(named(|_| false), None);
    }
}
