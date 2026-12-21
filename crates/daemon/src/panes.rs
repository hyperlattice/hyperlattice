//! Finds threads whose terminal shows a question for a person.

use crate::server::Shared;
use std::sync::Arc;

/// Starts polling the mux server, if one is running, and reports blocked threads to the core.
pub fn start(_shared: &Arc<Shared>) {}
