#[cfg(target_os = "linux")]
#[global_allocator]
static ALLOCATOR: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

pub mod app;
#[cfg(test)]
mod architecture_tests;
pub(crate) mod clipboard;
pub(crate) mod commands;
pub(crate) mod composer;
pub(crate) mod dialog;
pub mod export;
pub(crate) mod header;
pub mod headless;
pub(crate) mod help;
pub(crate) mod inspector;
pub(crate) mod keymap;
pub(crate) mod layout;
pub(crate) mod model;
pub(crate) mod notices;
pub mod output;
pub(crate) mod palette;
pub mod paths;
pub(crate) mod picker;
pub(crate) mod prefs;
pub(crate) mod prompt_history;
pub(crate) mod review;
pub mod runtime;
pub(crate) mod settings;
pub mod settings_transfer;
pub mod setup;
pub(crate) mod sidebar;
pub mod terminal;
pub mod testing;
pub(crate) mod theme;
pub(crate) mod transcript;
pub(crate) mod tree;
pub(crate) mod ui;
