//! Pair the daemon with another machine, separately from mux credentials.

use crate::{daemon_cli, machine, paths::Paths};
use clap::Subcommand;
use eyre::{Result, bail};
use hl_core::{Machine, MachineId};
use hl_daemon::client::Client;
use hl_daemon::protocol::{Call, Invitation};

#[derive(Debug, Subcommand)]
pub enum PeerCommand {
    #[command(about = "List paired machines and their last update")]
    List,
    #[command(about = "Listen for peers and issue a one-time code valid for ten minutes")]
    Invite,
    #[command(
        about = "Pair with a Tailscale address, ssh://user@host, or machine:name. Read the code from stdin"
    )]
    Join { address: String },
    #[command(about = "Revoke a direct pairing and forget its cached data")]
    Unpair { machine: MachineId },
}

fn address(paths: &Paths, text: String) -> Result<String> {
    let Some(selector) = text.strip_prefix("machine:") else {
        return Ok(text);
    };
    let host = machine::resolve_machine(paths, selector)?;
    if host.endpoint.starts_with("ssh://") {
        return Ok(host.endpoint);
    }
    if let Some(endpoint) = host.endpoint.strip_prefix("tcp://")
        && let Some((name, _)) = endpoint.rsplit_once(':')
    {
        return Ok(name.into());
    }
    bail!("supply this machine's Tailscale address or SSH login")
}

pub async fn run(paths: &Paths, command: PeerCommand) -> Result<()> {
    let mut client = Client::connect(&daemon_cli::home(paths)).await?;
    match command {
        PeerCommand::List => {
            let machines: Vec<Machine> = client.call(Call::Machines).await?;
            for machine in machines.into_iter().skip(1) {
                let state = if machine.online {
                    "online".into()
                } else if let Some(seen) = machine.last_seen {
                    format!("last seen {seen}")
                } else {
                    "offline".into()
                };
                let name: String = machine.name.chars().filter(|c| !c.is_control()).collect();
                println!("{}  {name}  {state}", machine.id);
            }
        }
        PeerCommand::Invite => {
            let invitation: Invitation = client.call(Call::Invite).await?;
            println!("Peer connections enabled. Run on the other machine");
            for address in invitation.addresses {
                println!("  hyperlattice peer join {address}");
            }
            println!("  hyperlattice peer join ssh://user@host");
            println!(
                "One-time code (expires {})\n{}",
                invitation.expires_at, invitation.code
            );
        }
        PeerCommand::Join { address: text } => {
            let address = address(paths, text)?;
            eprintln!("Enter the one-time code");
            let mut code = String::new();
            std::io::stdin().read_line(&mut code)?;
            let machine: Machine = client.call(Call::Join { address, code }).await?;
            println!("Paired with {}. Peer connections enabled.", machine.id);
        }
        PeerCommand::Unpair { machine } => {
            client.call::<()>(Call::Unpair { machine }).await?;
            println!("Removed {machine}.");
        }
    }
    Ok(())
}
