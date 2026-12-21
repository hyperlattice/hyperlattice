//! `hyperlattice fork`: continues another person's thread in a tool of your own.

use crate::paths::Paths;
use clap::Subcommand;
use eyre::{Result, bail};

#[derive(Debug, Subcommand)]
pub enum ForkCommand {
    #[command(about = "Write a handoff package for a thread")]
    Create,
}

pub async fn run(_paths: &Paths, _command: ForkCommand) -> Result<()> {
    bail!("this command is not built yet")
}
