//! Packages a thread so that another tool can continue it.

use crate::protocol::Forked;
use crate::server::Shared;
use hl_core::SessionId;
use std::sync::Arc;

pub async fn fork(_shared: &Arc<Shared>, _thread: SessionId) -> Result<Forked, String> {
    Err("forking a thread is not built yet".into())
}
