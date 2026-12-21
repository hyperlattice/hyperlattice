//! `hyperlattice loop`: loops, members, claims, messages, and warnings.

use crate::paths::Paths;
use clap::Subcommand;
use eyre::{Result, bail};

#[derive(Debug, Subcommand)]
pub enum LoopCommand {
    #[command(about = "List loops")]
    List,
}

pub async fn run(_paths: &Paths, _command: LoopCommand) -> Result<()> {
    bail!("this command is not built yet")
}
