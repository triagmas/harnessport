//! HarnessPort Core contracts: identity, capabilities, events and plugin IPC.
//!
//! Этот crate — единственный владелец wire/domain-типов V2. Он не знает про
//! конкретные движки (DSH/Pi/OpenCode/Codex) и не читает нативные сессии.

pub mod capability;
pub mod errors;
pub mod events;
pub mod history;
pub mod identity;
pub mod ipc;
pub mod remote;
pub mod schema;
pub mod task;
