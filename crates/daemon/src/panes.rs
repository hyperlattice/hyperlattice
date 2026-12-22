//! Mux labels associate local desktop shells with the thread that opened them.

use crate::{core::Message, server::Shared};
use hl_core::SessionId;
use hl_mux::{
    client::MuxClient,
    model::PaneActivity,
    wire::{Request, Response},
};
use std::{collections::BTreeSet, sync::Arc, time::Duration};

pub fn start(shared: &Arc<Shared>) {
    let root = shared.home.data.join("mux");
    let weak = Arc::downgrade(shared);
    tokio::spawn(async move {
        let mut client = None;
        let mut previous = BTreeSet::new();
        while weak.strong_count() > 0 {
            tokio::time::sleep(Duration::from_secs(2)).await;
            if client.is_none() {
                client = MuxClient::connect_root(&root, false).await.ok();
            }
            let mut blocked = BTreeSet::<SessionId>::new();
            if let Some(mux) = &client {
                match mux
                    .request(Request::ListPanes {
                        session: None,
                        since_revision: None,
                    })
                    .await
                {
                    Ok(Response::Panes(panes)) => {
                        for pane in panes {
                            if matches!(
                                pane.activity,
                                PaneActivity::WaitingForApproval | PaneActivity::WaitingForInput
                            ) && let Some(id) = pane
                                .label
                                .as_deref()
                                .and_then(|s| s.strip_prefix("hyperlattice-"))
                                .and_then(|id| id.parse().ok())
                            {
                                blocked.insert(id);
                            }
                        }
                    }
                    _ => client = None,
                }
            }
            if previous != blocked
                && let Some(shared) = weak.upgrade()
            {
                previous = blocked.clone();
                if shared.core.send(Message::Blocked(blocked)).is_err() {
                    break;
                }
            }
        }
    });
}
