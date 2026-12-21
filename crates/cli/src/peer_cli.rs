//! `hyperlattice peer`: pairing with other machines.

use crate::paths::Paths;
use clap::Subcommand;
use eyre::{Result, bail};

#[derive(Debug, Subcommand)]
pub enum PeerCommand {
    #[command(about = "List paired machines")]
    List,
}

pub async fn run(_paths: &Paths, _command: PeerCommand) -> Result<()> {
    bail!("this command is not built yet")
}
