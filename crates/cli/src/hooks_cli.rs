//! `hyperlattice hooks`: installs and removes the hooks that warn agents, and runs them.

use crate::paths::Paths;
use clap::Subcommand;
use eyre::{Result, bail};

#[derive(Debug, Subcommand)]
pub enum HooksCommand {
    #[command(about = "Show which tools have the hooks")]
    Status,
}

pub async fn run(_paths: &Paths, _command: HooksCommand) -> Result<()> {
    bail!("this command is not built yet")
}
