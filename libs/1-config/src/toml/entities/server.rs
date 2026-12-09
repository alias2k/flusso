//! The `[server]` table: bind addresses for the operational HTTP surfaces.

use std::net::SocketAddr;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// The shape of a socket address, for the editor schema: an IPv4 address or a
/// bracketed IPv6 one, then a port. Looser than [`SocketAddr`]'s parser (an
/// octet past 255 passes, and so does a port past 65535: the parser takes
/// leading zeros, so the port has no length to count), never stricter.
const SOCKET_ADDRESS: &str = r"^([0-9]{1,3}(\.[0-9]{1,3}){3}|\[[0-9A-Fa-f:.%]+\]):[0-9]+$";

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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::net::SocketAddr;

    use schema_check::Schema;
    use serde_json::json;

    use super::SOCKET_ADDRESS;

    const IPV4: &[&str] = &[
        "0.0.0.0",
        "127.0.0.1",
        "255.255.255.255",
        "256.0.0.1",
        "1.2.3",
        "1.2.3.4.5",
        "010.0.0.1",
        "localhost",
        "",
    ];

    const IPV6: &[&str] = &[
        "::",
        "::1",
        "fe80::1",
        "FE80::ABCD",
        "2001:db8::8a2e:370:7334",
        "1:2:3:4:5:6:7:8",
        "::ffff:192.0.2.1",
        "1:2:3:4:5:6:7:8:9",
        "g::1",
    ];

    const ZONES: &[&str] = &["", "%1", "%42", "%eth0"];

    const PORTS: &[&str] = &[
        "0", "80", "080", "000080", "9464", "65535", "0065535", "65536", "99999", "100000", "",
        "-1", "http",
    ];

    /// Addresses of every shape the parser may be given: each host with each
    /// port, an IPv6 one with and without its brackets and with each zone.
    fn addresses() -> Vec<String> {
        let bracketed = IPV6
            .iter()
            .flat_map(|host| ZONES.iter().map(move |zone| format!("[{host}{zone}]")));
        let hosts = IPV4
            .iter()
            .chain(IPV6)
            .map(|host| (*host).to_owned())
            .chain(bracketed);
        let with_ports = hosts.flat_map(|host| {
            let lone = host.clone();
            PORTS
                .iter()
                .map(move |port| format!("{host}:{port}"))
                .chain([lone])
        });
        with_ports.collect()
    }

    #[test]
    fn the_address_pattern_takes_every_address_the_parser_takes() {
        let schema = Schema::draft07(json!({
            "$schema": "http://json-schema.org/draft-07/schema#",
            "type": "string",
            "pattern": SOCKET_ADDRESS,
        }))
        .unwrap();
        let passes = |address: &str| schema.refusal(&json!(address)).is_none();
        let parsed: Vec<String> = addresses()
            .into_iter()
            .filter(|address| address.parse::<SocketAddr>().is_ok())
            .collect();

        let refused: Vec<&String> = parsed.iter().filter(|address| !passes(address)).collect();

        assert!(refused.is_empty(), "the pattern refuses {refused:?}");
        let parsed_some = |what: &str, of: &dyn Fn(&str) -> bool| {
            assert!(parsed.iter().any(|address| of(address)), "no {what} parsed");
        };
        parsed_some("IPv4 address", &|address| address.starts_with("127."));
        parsed_some("IPv6 address", &|address| address.starts_with("[fe80::1]"));
        parsed_some("zoned address", &|address| address.contains('%'));
        parsed_some("port with leading zeros", &|address| {
            address.ends_with(":000080")
        });
        for shapeless in [
            "localhost:9464",
            "127.0.0.1",
            "::1:9464",
            "[::1]",
            "1.2.3.4:http",
        ] {
            assert!(!passes(shapeless), "the pattern takes {shapeless:?}");
        }
    }
}
