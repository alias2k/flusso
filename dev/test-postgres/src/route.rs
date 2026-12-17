//! A second network route from the host to a container, which can go silent
//! alone.
//!
//! A test reaches its Postgres over the mapped port (route A). [`Route::open`]
//! attaches the container to a network of its own and hands out the address the
//! container has there (route B). [`Route::silence`] detaches the container
//! from that network: packets the host sends to the address then reach nothing
//! and nothing answers, while nothing is closed or reset. Route A keeps
//! working, so the test can still look at the server.
//!
//! The route is at packet level on purpose: a user-space proxy keeps its own
//! socket alive and acknowledges keepalive probes, so a connection through one
//! never notices that the far side went away.
//!
//! Linux only: the host routes to a container's address on a bridge network
//! there, which Docker Desktop's virtual machine does not.

use std::net::IpAddr;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

/// Why a route step failed: the `docker` call, or what it printed.
pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// A network of its own between the host and one container.
#[derive(Debug)]
pub struct Route {
    network: String,
    container: String,
    address: IpAddr,
}

impl Route {
    /// Create a network, attach `container_id` to it, and read the address the
    /// container has there.
    ///
    /// # Errors
    ///
    /// When a `docker` call fails, with what it printed.
    pub fn open(container_id: &str) -> Result<Self, Error> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let network = format!(
            "flusso-route-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        docker(&["network", "create", &network])?;
        let route = Self {
            network,
            container: container_id.to_owned(),
            address: IpAddr::from([0, 0, 0, 0]),
        };
        docker(&["network", "connect", &route.network, &route.container])?;
        let format = format!(
            "{{{{(index .NetworkSettings.Networks \"{}\").IPAddress}}}}",
            route.network
        );
        let address = docker(&["inspect", "--format", &format, &route.container])?;
        let mut route = route;
        route.address = address.trim().parse()?;
        Ok(route)
    }

    /// The container's address on this route.
    pub fn address(&self) -> IpAddr {
        self.address
    }

    /// Detach the container from the route: what the host sends to
    /// [`address`](Self::address) is answered by nothing from now on.
    ///
    /// # Errors
    ///
    /// When the `docker` call fails, with what it printed.
    pub fn silence(&self) -> Result<(), Error> {
        docker(&["network", "disconnect", &self.network, &self.container])?;
        Ok(())
    }
}

impl Drop for Route {
    fn drop(&mut self) {
        let _detached = docker(&[
            "network",
            "disconnect",
            "--force",
            &self.network,
            &self.container,
        ]);
        let _removed = docker(&["network", "rm", &self.network]);
    }
}

/// Run `docker` with `args`; what it printed on success.
fn docker(args: &[&str]) -> Result<String, Error> {
    let output = Command::new("docker").args(args).output()?;
    if !output.status.success() {
        return Err(format!(
            "docker {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )
        .into());
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}
