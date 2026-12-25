//! Administrative loop commands. Output is JSON so posts cannot inject terminal controls.
use crate::{daemon_cli::home, paths::Paths};
use chrono::Utc;
use clap::{Subcommand, ValueEnum};
use eyre::Result;
use hl_core::{ClaimId, LoopAction, LoopId, MachineId, PostId, RepoId, RequestId, Role, SessionId};
use hl_daemon::{
    client::Client,
    protocol::{Call, Status},
};

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Access {
    Viewer,
    Participant,
    Editor,
    Admin,
}
#[derive(Debug, Subcommand)]
pub enum LoopCommand {
    List,
    Create {
        repo: RepoId,
        name: String,
        #[arg(long, default_value = "")]
        brief: String,
    },
    Edit {
        id: LoopId,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        brief: Option<String>,
    },
    Join {
        id: LoopId,
    },
    Member {
        id: LoopId,
        machine: MachineId,
        name: String,
        #[arg(value_enum)]
        role: Access,
    },
    Remove {
        id: LoopId,
        machine: MachineId,
    },
    Claim {
        id: LoopId,
        thread: SessionId,
        #[arg(required = true)]
        globs: Vec<String>,
        #[arg(long, default_value = "")]
        note: String,
    },
    Release {
        id: LoopId,
        claim: ClaimId,
    },
    Post {
        id: LoopId,
        text: String,
    },
    Inbox,
    Approve {
        post: PostId,
    },
    Reject {
        post: PostId,
    },
    Trust {
        id: LoopId,
        #[arg(long)]
        off: bool,
    },
    /// Read your Exa key from standard input. An empty line removes it.
    SearchKey,
}
pub async fn run(paths: &Paths, command: LoopCommand) -> Result<()> {
    let mut client = Client::connect(&home(paths)).await?;
    let status: Status = client.call(Call::Status).await?;
    let machine = status.machine.id;
    let act = |loop_id, action| Call::Act {
        request: RequestId::new(uuid::Uuid::new_v4().to_string()),
        loop_id,
        action,
    };
    use LoopCommand::*;
    let call = match command {
        List => Call::Loops,
        Create { repo, name, brief } => {
            let id = LoopId::random();
            let _: () = client
                .call(act(id, LoopAction::Create { repo, name, brief }))
                .await?;
            println!("{id}");
            return Ok(());
        }
        Edit { id, name, brief } => act(id, LoopAction::Edit { name, brief }),
        Join { id } => Call::JoinLoop { loop_id: id },
        Member {
            id,
            machine,
            name,
            role,
        } => act(
            id,
            LoopAction::SetMember {
                member: hl_core::Member {
                    machine,
                    name,
                    role: match role {
                        Access::Viewer => Role::Viewer,
                        Access::Participant => Role::Participant,
                        Access::Editor => Role::Editor,
                        Access::Admin => Role::Admin,
                    },
                },
                seen: None,
            },
        ),
        Remove { id, machine } => act(
            id,
            LoopAction::RemoveMember {
                machine,
                seen: None,
            },
        ),
        Claim {
            id,
            thread,
            globs,
            note,
        } => act(
            id,
            LoopAction::Claim(hl_core::Claim {
                id: ClaimId::random(),
                thread,
                machine,
                globs,
                note,
                expires_at: Utc::now() + chrono::Duration::hours(2),
            }),
        ),
        Release { id, claim } => act(id, LoopAction::Release { claim }),
        Post { id, text } => act(
            id,
            LoopAction::Post(hl_core::Post {
                id: PostId::random(),
                machine,
                thread: None,
                text,
                to: vec![],
                at: Utc::now(),
            }),
        ),
        Inbox => Call::Inbox,
        Approve { post } => Call::Decide {
            post,
            approve: true,
        },
        Reject { post } => Call::Decide {
            post,
            approve: false,
        },
        Trust { id, off } => Call::Trust {
            loop_id: id,
            trusted: !off,
        },
        SearchKey => {
            let mut key = String::new();
            std::io::stdin().read_line(&mut key)?;
            Call::SetSearchKey { key }
        }
    };
    let value: serde_json::Value = client.call(call).await?;
    if !value.is_null() {
        println!("{}", serde_json::to_string_pretty(&value)?)
    }
    Ok(())
}
