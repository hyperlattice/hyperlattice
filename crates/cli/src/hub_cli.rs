//! Organization administration through the local daemon, or a standalone relay.
use crate::{daemon_cli::home, paths::Paths};
use clap::Subcommand;
use eyre::{Result, eyre};
use hl_core::{MachineId, Role};
use hl_daemon::{
    client::Client,
    protocol::{Call, HubStatus},
};
use hl_hub::{
    client::{Management, Member},
    link::Address,
    roster::Grant,
};
use std::{
    io::{self, IsTerminal as _, Write as _},
    net::SocketAddr,
    path::PathBuf,
};

fn role(input: &str) -> Result<Role, String> {
    match input.to_ascii_lowercase().as_str() {
        "viewer" => Ok(Role::Viewer),
        "participant" => Ok(Role::Participant),
        "editor" => Ok(Role::Editor),
        "admin" => Ok(Role::Admin),
        _ => Err("choose viewer, participant, editor or admin".into()),
    }
}
#[derive(Debug, Subcommand)]
pub enum HubCommand {
    /// Show the active organization and connection status.
    Status,
    /// Run a WebSocket relay. Use a TLS reverse proxy on public networks.
    Serve {
        #[arg(long, default_value = "127.0.0.1:47420")]
        listen: SocketAddr,
        #[arg(long)]
        data: PathBuf,
        #[arg(long)]
        anyone_can_create: bool,
    },
    /// Create an organization. Reads the setup token from stdin.
    Create { address: Address, name: String },
    /// Print a single-use invitation. Keep the link private.
    Invite {
        #[arg(long,value_parser=role,conflicts_with="my_machine")]
        role: Option<Role>,
        #[arg(long)]
        my_machine: bool,
    },
    /// Paste a private invitation on stdin to avoid saving it in shell history.
    Join { link: Option<String> },
    /// List account IDs, roles and machines.
    Members,
    /// Change a person's role by name or account ID.
    Role {
        person: String,
        #[arg(value_parser=role)]
        role: Role,
    },
    /// Remove a person and all their machines.
    Remove { person: String },
    /// Revoke just one machine.
    RemoveMachine { machine: MachineId },
    /// Remove this machine from the organization.
    Leave,
}
fn prompt(label: &str) -> Result<String> {
    if io::stdin().is_terminal() {
        eprint!("{label}: ");
        io::stderr().flush()?;
    }
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}
fn show(status: HubStatus) {
    println!(
        "{}  {}  {}",
        status.organization,
        status.address,
        if status.connected {
            "connected"
        } else {
            "disconnected"
        }
    );
}
pub async fn run(paths: &Paths, command: HubCommand) -> Result<()> {
    if let HubCommand::Serve {
        listen,
        data,
        anyone_can_create,
    } = command
    {
        return hl_hub::server::serve(listen, &data, anyone_can_create)
            .await
            .map_err(|e| eyre!(e));
    }
    let mut client = Client::connect(&home(paths)).await?;
    let request = match command {
        HubCommand::Serve { .. } => unreachable!(),
        HubCommand::Status => {
            match client.call::<Option<HubStatus>>(Call::Hub).await? {
                Some(status) => show(status),
                None => println!("No organization joined."),
            }
            return Ok(());
        }
        HubCommand::Create { address, name } => {
            let token = prompt("Setup token (blank for an open hub)")?;
            let request = Management::Create {
                address,
                name,
                token: (!token.is_empty()).then_some(token),
            };
            show(client.call(Call::ManageHub { request }).await?);
            return Ok(());
        }
        HubCommand::Join { link } => {
            let link = match link {
                Some(link) => link,
                None => prompt("Invitation link")?,
            };
            show(client.call(Call::JoinHub { link }).await?);
            return Ok(());
        }
        HubCommand::Leave => {
            client.call::<()>(Call::LeaveHub).await?;
            return Ok(());
        }
        HubCommand::Invite { role, my_machine } => {
            let grant = if my_machine {
                Grant::Machine
            } else {
                Grant::Person(role.unwrap_or(Role::Viewer))
            };
            let link: String = client
                .call(Call::ManageHub {
                    request: Management::Invite { grant },
                })
                .await?;
            println!("{link}");
            return Ok(());
        }
        HubCommand::Members => {
            let members: Vec<Member> = client
                .call(Call::ManageHub {
                    request: Management::Members,
                })
                .await?;
            for m in members {
                println!(
                    "{}  {}  {:?}  {}  {}  {}",
                    m.person,
                    m.account,
                    m.role,
                    m.name,
                    m.machine,
                    if m.online { "online" } else { "offline" }
                );
            }
            return Ok(());
        }
        HubCommand::Role { person, role } => Management::Role { person, role },
        HubCommand::Remove { person } => Management::Remove { person },
        HubCommand::RemoveMachine { machine } => Management::RemoveMachine { machine },
    };
    client.call::<()>(Call::ManageHub { request }).await?;
    Ok(())
}
