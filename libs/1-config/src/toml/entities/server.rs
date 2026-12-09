//! The `[server]` table: bind addresses for the operational HTTP surfaces.

use std::net::SocketAddr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The shape of a socket address, for the editor schema: an IPv4 address or a
/// bracketed IPv6 one, then a port. Looser than [`SocketAddr`]'s parser (an
/// octet past 255 passes), never stricter.
const SOCKET_ADDRESS: &str = r"^(\d{1,3}(\.\d{1,3}){3}|\[[0-9A-Fa-f:.%]+\]):\d{1,5}$";

/// Bind addresses for the two operational HTTP surfaces, from a `flusso.toml`
/// `[server]` table. Both are optional — the binary layers `FLUSSO_*` env vars
/// and CLI flags on top (which win), falling back to built-in defaults when all
/// are absent. Each is a `host:port` socket address, parsed and validated at
/// config-read time by [`SocketAddr`]'s own deserializer.
#[derive(Debug, Clone, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Server {
    /// Public, read-only surface (`/healthz`, `/readyz`, `/status`, `/metrics`,
    /// `/wait`, `/indexes/<name>/status`), e.g. `0.0.0.0:9464`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("pattern" = SOCKET_ADDRESS))]
    pub public_address: Option<SocketAddr>,
    /// Private, Basic-auth control surface (`/indexes`,
    /// `/indexes/<name>/reindex`), e.g. `0.0.0.0:9465`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("pattern" = SOCKET_ADDRESS))]
    pub private_address: Option<SocketAddr>,
}

impl Server {
    /// True when no address is set, so serialization can omit the whole
    /// `[server]` table rather than emit an empty one.
    pub fn is_empty(&self) -> bool {
        self.public_address.is_none() && self.private_address.is_none()
    }
}
