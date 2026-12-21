//! `hyperlattice hub`: joining an organization, and serving a hub.

use crate::paths::Paths;
use clap::Subcommand;
use eyre::{Result, bail};

#[derive(Debug, Subcommand)]
pub enum HubCommand {
    #[command(about = "Show the hub this machine has joined")]
    Status,
}

pub async fn run(_paths: &Paths, _command: HubCommand) -> Result<()> {
    bail!("this command is not built yet")
}
