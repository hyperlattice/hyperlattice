use crate::{
    app, composer, dialog, help, inspector, notices, palette, review, settings, sidebar, terminal,
    transcript, tree,
};
use hl_core::SessionId;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Command {
    pub id: String,
    pub arg: Option<String>,
    pub target: Option<SessionId>,
}

impl Command {
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            arg: None,
            target: None,
        }
    }

    pub fn with_arg(id: impl Into<String>, arg: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            arg: Some(arg.into()),
            target: None,
        }
    }

    pub fn for_session(mut self, session: SessionId) -> Self {
        self.target = Some(session);
        self
    }

    pub fn namespace(&self) -> &str {
        self.id.split('.').next().unwrap_or_default()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandSpec {
    pub id: String,
    pub title: String,
    pub(crate) listed: bool,
}

impl CommandSpec {
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            listed: true,
        }
    }

    pub(crate) fn hidden(mut self) -> Self {
        self.listed = false;
        self
    }
}

#[derive(Clone, Debug, Default)]
pub struct Registry {
    specs: Vec<CommandSpec>,
    revision: u64,
}

impl Registry {
    pub fn builtin() -> Self {
        let specs = [
            app::commands(),
            sidebar::commands(),
            transcript::commands(),
            composer::commands(),
            dialog::commands(),
            inspector::commands(),
            palette::commands(),
            terminal::commands(),
            settings::commands(),
            review::commands(),
            notices::commands(),
            help::commands(),
            tree::commands(),
        ]
        .concat();
        Self { specs, revision: 0 }
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    pub fn specs(&self) -> &[CommandSpec] {
        &self.specs
    }

    pub fn get(&self, id: &str) -> Option<&CommandSpec> {
        self.specs.iter().find(|spec| spec.id == id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keymap::Keymap;
    use std::collections::HashSet;

    #[test]
    fn command_ids_are_unique() {
        let registry = Registry::builtin();
        let ids: HashSet<&str> = registry
            .specs()
            .iter()
            .map(|spec| spec.id.as_str())
            .collect();
        assert_eq!(ids.len(), registry.specs().len());
    }

    #[test]
    fn listed_command_titles_are_unique() {
        let registry = Registry::builtin();
        let mut titles = HashSet::new();
        for spec in registry.specs().iter().filter(|spec| spec.listed) {
            assert!(
                titles.insert(spec.title.as_str()),
                "duplicate command title {}",
                spec.title
            );
        }
    }

    #[test]
    fn every_default_key_points_at_a_registered_command() {
        let registry = Registry::builtin();
        for binding in Keymap::defaults().bindings() {
            assert!(
                registry.get(&binding.command.id).is_some(),
                "{} is bound but not registered",
                binding.command.id
            );
        }
    }

    #[test]
    fn modules_register_only_the_namespaces_they_own() {
        let cases: &[(&str, Vec<CommandSpec>, &[&str])] = &[
            (
                "app",
                app::commands(),
                &[
                    "app",
                    "session",
                    "project",
                    "turn",
                    "permission",
                    "focus",
                    "usage",
                    "accounts",
                    "chat",
                    "git",
                ],
            ),
            ("sidebar", sidebar::commands(), &["sidebar"]),
            ("transcript", transcript::commands(), &["transcript"]),
            ("composer", composer::commands(), &["composer"]),
            ("dialog", dialog::commands(), &["dialog"]),
            ("inspector", inspector::commands(), &["inspector"]),
            ("palette", palette::commands(), &["palette"]),
            ("terminal", terminal::commands(), &["terminal"]),
            ("settings", settings::commands(), &["settings"]),
            ("review", review::commands(), &["review"]),
            ("notices", notices::commands(), &["notices"]),
            ("help", help::commands(), &["help"]),
            ("tree", tree::commands(), &["session"]),
        ];
        for (module, specs, namespaces) in cases {
            for spec in specs {
                let namespace = spec.id.split('.').next().unwrap_or_default();
                assert!(
                    namespaces.contains(&namespace),
                    "{module} registers {} outside its namespaces",
                    spec.id
                );
            }
        }
    }
}
