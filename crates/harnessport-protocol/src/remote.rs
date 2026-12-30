//! R8b remote hosts and containers: additive wire contracts.
//!
//! These DTOs are only used by the additive `/v1/r8b` and
//! `/v1/remote-hosts...` routes and by the remote connector protocol. Legacy
//! event/environment payloads stay unchanged.

use crate::identity::{EnvironmentId, HostOs};
use serde::{Deserialize, Serialize};

/// Version of the remote host API and connector line protocol.
pub const R8B_PROTOCOL_VERSION: &str = "r8b/1";
/// Additive API version reported by `/v1/r8b`.
pub const R8B_API_VERSION: &str = "r8b/1";

/// Explicit lifecycle state of an operator-configured remote host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum RemoteHostState {
    /// Configured but never explicitly connected.
    Configured,
    /// SSH/connector process is being launched.
    Connecting,
    /// Handshake and pinned peer identity are being verified.
    Authenticating,
    /// Verified online session is available.
    Online,
    /// Active session was lost and bounded backoff is running.
    Reconnecting,
    /// Explicitly disconnected or reconnect attempts exhausted.
    Offline,
    /// Pinned host key or connector identity did not match.
    IdentityMismatch,
    /// SSH authentication failed.
    AuthFailed,
    /// Protocol version is not compatible.
    Incompatible,
    /// Other bounded failure without automatic retry.
    Failed,
}

impl RemoteHostState {
    /// Stable snake_case name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Configured => "configured",
            Self::Connecting => "connecting",
            Self::Authenticating => "authenticating",
            Self::Online => "online",
            Self::Reconnecting => "reconnecting",
            Self::Offline => "offline",
            Self::IdentityMismatch => "identity_mismatch",
            Self::AuthFailed => "auth_failed",
            Self::Incompatible => "incompatible",
            Self::Failed => "failed",
        }
    }
}

/// Sanitized typed error attached to host status/events.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RemoteError {
    /// Machine code.
    pub code: crate::errors::ErrorCode,
    /// Sanitized human-readable explanation (no paths, credentials or stderr).
    pub message: String,
}

/// Status of one configured remote host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RemoteHostStatus {
    /// Operator host id.
    pub host_id: String,
    /// Environment id bound to the host.
    pub environment_id: EnvironmentId,
    /// Explicit state.
    pub state: RemoteHostState,
    /// Last successful peer contact in RFC 3339 UTC.
    pub last_seen_at: Option<String>,
    /// Start of the current online period in RFC 3339 UTC.
    pub connected_since: Option<String>,
    /// Current reconnect attempt (1-based while reconnecting).
    pub attempt: u32,
    /// Next bounded reconnect time in RFC 3339 UTC.
    pub next_retry_at: Option<String>,
    /// Sanitized last error.
    pub last_error: Option<RemoteError>,
}

/// Capability flags reported by `/v1/r8b`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RemoteCapabilities {
    /// Remote host registry and explicit lifecycle.
    pub remote_hosts: bool,
    /// Pinned outbound SSH transport.
    pub ssh_transport: bool,
    /// Read-only remote runtime inventory.
    pub remote_runtime_inventory: bool,
    /// Core-side observe attach/detach records for remote containers.
    pub remote_container_observe: bool,
    /// Remote engine adapter relay.
    pub remote_adapter_relay: bool,
    /// Durable at-most-once dispatch journal.
    pub remote_dispatch_journal: bool,
    /// Scoped remote event subscriptions.
    pub remote_subscriptions: bool,
    /// Bounded reconnect with explicit states.
    pub reconnect: bool,
    /// Remote container mutation (always false in R8b).
    pub remote_container_mutation: bool,
    /// Remote probe exec (always false in R8b).
    pub remote_probe_exec: bool,
    /// Remote MCP provisioning/tools (always false in R8b).
    pub remote_mcp: bool,
    /// Multi-user access (always false in R8b).
    pub multi_user: bool,
    /// Public listener (always false in R8b).
    pub public_listener: bool,
}

impl Default for RemoteCapabilities {
    fn default() -> Self {
        Self {
            remote_hosts: true,
            ssh_transport: true,
            remote_runtime_inventory: true,
            remote_container_observe: true,
            remote_adapter_relay: true,
            remote_dispatch_journal: true,
            remote_subscriptions: true,
            reconnect: true,
            remote_container_mutation: false,
            remote_probe_exec: false,
            remote_mcp: false,
            multi_user: false,
            public_listener: false,
        }
    }
}

/// Response of `/v1/r8b`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct R8bMeta {
    /// Protocol version.
    pub protocol_version: String,
    /// API version.
    pub api_version: String,
    /// Capability flags.
    pub capabilities: RemoteCapabilities,
    /// Expected host OS from connector handshake (no secrets).
    pub host_os: Option<HostOs>,
}

/// One sanitized remote event from a bounded connector journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct RemoteEvent {
    /// Event protocol version.
    pub protocol_version: String,
    /// Stable event id used for dedupe.
    pub event_id: String,
    /// Logical stream: `host`, `runtime` or `adapter:<id>`.
    pub stream: String,
    /// Monotonic cursor within the connector epoch.
    pub cursor: u64,
    /// Connector journal epoch.
    pub journal_epoch: u64,
    /// Environment bound to the event.
    pub environment_id: EnvironmentId,
    /// Operator host id.
    pub host_id: String,
    /// Normalized event kind.
    pub kind: String,
    /// Sanitized bounded data (never prompt/history/secrets).
    pub data: serde_json::Value,
}

/// Successful initialize handshake of a remote connector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteHandshake {
    /// Protocol version.
    pub protocol_version: String,
    /// Environment id claimed by the connector.
    pub environment_id: EnvironmentId,
    /// Connector instance id.
    pub connector_id: String,
    /// Host OS claimed by the connector.
    pub host_os: HostOs,
    /// Allowed remote capabilities/features.
    pub capabilities: Vec<String>,
    /// Durable journal epoch.
    pub journal_epoch: u64,
}

impl RemoteHandshake {
    /// Validate version and basic shape before comparing pinned identity.
    pub fn validate(&self) -> Result<(), crate::errors::PortError> {
        if self.protocol_version != R8B_PROTOCOL_VERSION {
            return Err(crate::errors::PortError::new(
                crate::errors::ErrorCode::IncompatibleVersion,
                "remote connector protocol version несовместим",
            ));
        }
        if self.connector_id.trim().is_empty()
            || self.connector_id.len() > 128
            || self.connector_id.chars().any(|ch| ch.is_whitespace())
            || self.environment_id.as_str().trim().is_empty()
        {
            return Err(crate::errors::PortError::new(
                crate::errors::ErrorCode::IdentityMismatch,
                "remote connector identity невалиден",
            ));
        }
        Ok(())
    }
}
