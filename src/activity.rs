//! Current-user process evidence. Missing visibility is a veto.
use crate::{chats::Chats, disk, git::Owner};
use anyhow::Result;
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

#[derive(Debug, Default, Clone)]
pub struct Activity {
    /// Where programs run and the files they have open.
    pub paths: BTreeSet<PathBuf>,
    pub codex: bool,
    pub claude: bool,
    /// An agent whose files we can't see could be working anywhere.
    hidden_agent: bool,
    pub unavailable: bool,
    /// What the agents' own records say about their chats.
    pub chats: Chats,
}
/// What the system reports about the current user's processes.
#[derive(Debug, Default)]
struct Seen {
    paths: BTreeSet<PathBuf>,
    codex: bool,
    claude: bool,
    hidden_agent: bool,
}
impl Seen {
    fn name(&mut self, name: &str, hidden: bool) {
        let name = name.to_lowercase();
        let (codex, claude) = (name.contains("codex"), name.contains("claude"));
        self.codex |= codex;
        self.claude |= claude;
        self.hidden_agent |= hidden && (codex || claude);
    }
}

// Tests build both readers so each system checks the other's parsing.
#[cfg(any(not(target_os = "macos"), test))]
#[cfg_attr(target_os = "macos", allow(dead_code))]
mod linux;
#[cfg(any(target_os = "macos", test))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod macos;
#[cfg(not(target_os = "macos"))]
use linux::processes;
#[cfg(target_os = "macos")]
use macos::processes;

impl Activity {
    pub fn observe() -> Self {
        Self::inspect().unwrap_or_else(|_| Self::unknown())
    }
    /// Nothing could be seen, which holds every worktree back.
    pub fn unknown() -> Self {
        Self {
            unavailable: true,
            ..Self::default()
        }
    }
    fn inspect() -> Result<Self> {
        let seen = processes(disk::uid())?;
        Ok(Self {
            chats: Chats::read(&seen.paths),
            paths: seen.paths,
            codex: seen.codex,
            claude: seen.claude,
            hidden_agent: seen.hidden_agent,
            unavailable: false,
        })
    }
    /// Forget which agent apps are open. Files in use still count, and so does
    /// an agent whose files we can't see.
    pub fn without_apps(self) -> Self {
        Self {
            codex: false,
            claude: false,
            ..self
        }
    }
    pub fn using(&self, path: &Path) -> bool {
        self.paths
            .range(path.to_owned()..)
            .next()
            .is_some_and(|p| p.starts_with(path))
    }
    pub fn reason(&self, path: &Path, owner: Owner) -> Option<&'static str> {
        if self.unavailable {
            return Some("activity_unavailable");
        }
        if self.using(path) {
            return Some("in_use");
        }
        match owner {
            _ if self.hidden_agent => Some("app_open"),
            Owner::Codex if self.codex => Some("app_open"),
            Owner::Claude if self.claude => Some("app_open"),
            Owner::Unknown => Some("owner_unknown"),
            _ if self.chats.open(path) => Some("chat_open"),
            _ => None,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn respects_component_boundaries() {
        let a = Activity {
            paths: ["/tmp/w2", "/tmp/a/project/server"]
                .map(PathBuf::from)
                .into(),
            codex: true,
            ..Default::default()
        };
        assert!(!a.using(Path::new("/tmp/w")));
        assert!(a.using(Path::new("/tmp/a/project")));
        assert_eq!(
            a.reason(Path::new("/tmp/w"), Owner::Codex),
            Some("app_open")
        );
    }
    #[test]
    fn an_open_app_can_be_forgotten_but_a_hidden_agent_cannot() {
        let mut a = Activity {
            codex: true,
            claude: true,
            ..Default::default()
        }
        .without_apps();
        for owner in [Owner::Codex, Owner::Claude] {
            assert_eq!(a.reason(Path::new("/tmp/w"), owner), None);
        }
        a.hidden_agent = true;
        assert_eq!(
            a.without_apps().reason(Path::new("/tmp/w"), Owner::Claude),
            Some("app_open")
        );
    }
}
