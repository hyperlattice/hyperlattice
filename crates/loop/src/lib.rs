//! Loops as a fold over operations: roles, claims, warnings, and text for agents.
//!
//! Nothing here reads a file, a socket, or a clock. Every machine that has the same operations
//! and is asked about the same moment gets the same answer.

mod claims;
#[cfg(test)]
mod properties;
mod state;
mod text;
mod warnings;

pub use claims::{check_glob, covers, overlap};
pub use state::{
    CLAIM_LIMIT, LoopState, MAX_SKEW, Refused, State, check, is_current, is_safe_path, needs,
    order, slot,
};
pub use text::{HEADER, MAX_TEXT, Page, claimed, context, delivery, find, mentions, quote, warned};
pub use warnings::{Run, before_write, runs, warnings};
