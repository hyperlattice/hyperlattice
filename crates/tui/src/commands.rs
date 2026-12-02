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
        Self { specs }
    }

    pub fn specs(&self) -> &[CommandSpec] {
        &self.specs
    }

    pub fn get(&self, id: &str) -> Option<&CommandSpec> {
        self.specs.iter().find(|spec| spec.id == id)
    }

    pub fn register(&mut self, spec: CommandSpec) {
        match self.specs.iter_mut().find(|known| known.id == spec.id) {
            Some(known) => *known = spec,
            None => self.specs.push(spec),
        }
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
}
