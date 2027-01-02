//! HarnessPort Core: политика прав, журнал событий, реестр метаданных,
//! супервизия plugin-процессов и локальный headless API.

pub mod api;
pub mod auth;
pub mod events;
pub mod grants;
pub mod plugin_process;
pub mod ports;
pub mod r7;
pub mod r7_config;
pub mod r8a;
pub mod registry;
pub mod remote;
pub mod remote_adapter;
#[cfg(unix)]
pub mod state_dir;
mod state_lock;
#[cfg(windows)]
pub mod win_acl;
