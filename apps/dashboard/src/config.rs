//! The dashboard's configuration: one TOML file naming the flusso instances,
//! with `listen` and `assets` overridable by flag or environment.
//!
//! ```toml
//! listen = "0.0.0.0:8080"
//! assets = "dist"
//! ca_file = "private-ca.pem"
//!
//! [[instance]]
//! name = "prod"
//! public_url = "http://flusso-prod:9464"
//! private_url = "http://flusso-prod:9465"
//! ```
//!
//! ```
//! use std::path::Path;
//!
//! let text = r#"
//!     [[instance]]
//!     name = "prod"
//!     public_url = "http://flusso-prod:9464"
//!     private_url = "http://flusso-prod:9465"
//! "#;
//! let config =
//!     dashboard::Config::parse(text, Path::new("/etc/flusso"), dashboard::Overrides::default())?;
//! assert_eq!(config.listen, dashboard::DEFAULT_LISTEN);
//! assert_eq!(config.assets, Path::new("/etc/flusso/dist"));
//! # Ok::<(), dashboard::ConfigError>(())
//! ```
//!
//! # Owns
//!
//! Reading the file, laying the overrides over it, and refusing a file the
//! proxy could not serve: no instance, a repeated name, a URL that is not a
//! plain `http://` or `https://` base.
//!
//! # Not here
//!
//! Reading the flags and the `FLUSSO_DASHBOARD_*` variables is `crate::cli`'s;
//! it hands their values in as [`Overrides`]. Reading the certificates in
//! `ca_file` is the router's (`crate::proxy`), when it builds its client.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use url::Url;

/// The address the dashboard listens on when nothing names one.
///
/// Loopback, because the page drives reindexes: exposing it is a choice the
/// deployment makes (`listen = "0.0.0.0:8080"` in a container).
pub const DEFAULT_LISTEN: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 8080);

/// The folder of the built page when nothing names one: where the frontend's
/// build writes it, beside the config file.
pub const DEFAULT_ASSETS: &str = "dist";

/// A loaded, checked dashboard configuration.
#[derive(Clone, Debug)]
pub struct Config {
    /// The address the server binds.
    pub listen: SocketAddr,
    /// The folder the page is served from, `index.html` being the fallback.
    pub assets: PathBuf,
    /// A PEM bundle of private CA certificates an `https://` instance may be
    /// signed by, trusted beside the Mozilla roots.
    pub ca_file: Option<PathBuf>,
    /// The flusso instances, in the file's order, their names unique.
    pub instances: Vec<Instance>,
}

/// One flusso the dashboard reaches.
#[derive(Clone, Debug)]
pub struct Instance {
    /// The name the page addresses it by, the only part the page ever sees.
    pub name: String,
    /// The base URL of its public surface (`/status`, `/metrics`).
    pub public_url: Url,
    /// The base URL of its private surface (`/indexes` and the operations).
    pub private_url: Url,
}

/// Values given by flag or environment, which win over the file's.
#[derive(Clone, Debug, Default)]
pub struct Overrides {
    /// Replaces the file's `listen`.
    pub listen: Option<SocketAddr>,
    /// Replaces the file's `assets`; a relative path is taken from the
    /// working directory, not the config file's folder.
    pub assets: Option<PathBuf>,
}

/// Why a configuration could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file could not be read.
    #[error("reading the dashboard config {}", path.display())]
    Read {
        /// The file.
        path: PathBuf,
        /// What reading it answered.
        #[source]
        source: std::io::Error,
    },
    /// The file is not a dashboard config.
    #[error("parsing the dashboard config")]
    Parse(#[source] toml::de::Error),
    /// The file names no `[[instance]]`.
    #[error("the dashboard config names no [[instance]]")]
    NoInstance,
    /// An instance has an empty name.
    #[error("an [[instance]] has an empty name")]
    EmptyName,
    /// Two instances share a name.
    #[error("two [[instance]] entries are named {name:?}")]
    DuplicateName {
        /// The shared name.
        name: String,
    },
    /// An instance URL does not parse.
    #[error("instance {instance:?}: {key} is not a URL")]
    InvalidUrl {
        /// The instance.
        instance: String,
        /// `public_url` or `private_url`.
        key: &'static str,
        /// What parsing it answered.
        #[source]
        source: url::ParseError,
    },
    /// An instance URL parses but is not a plain HTTP base.
    #[error("instance {instance:?}: {key} {url:?} {problem}")]
    UnsupportedUrl {
        /// The instance.
        instance: String,
        /// `public_url` or `private_url`.
        key: &'static str,
        /// The URL as written.
        url: String,
        /// What is wrong with it.
        problem: &'static str,
    },
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    listen: Option<SocketAddr>,
    assets: Option<PathBuf>,
    ca_file: Option<PathBuf>,
    #[serde(default, rename = "instance")]
    instances: Vec<InstanceFile>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstanceFile {
    name: String,
    public_url: String,
    private_url: String,
}

impl Config {
    /// Reads the config at `path` and lays `overrides` over it. A relative
    /// `assets` or `ca_file` in the file is taken from the file's folder.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Read`] when the file can't be read, and every error of
    /// [`Config::parse`].
    pub fn load(path: &Path, overrides: Overrides) -> Result<Self, ConfigError> {
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_owned(),
            source,
        })?;
        let folder = path.parent().unwrap_or_else(|| Path::new(""));
        Self::parse(&text, folder, overrides)
    }

    /// Parses config `text` whose relative paths are taken from `folder`, and
    /// lays `overrides` over it.
    ///
    /// # Errors
    ///
    /// [`ConfigError::Parse`] for text that is not a dashboard config (unknown
    /// keys included), and one error per refused instance: none at all, an
    /// empty or repeated name, a URL that does not parse or is not a plain
    /// `http://`/`https://` base with no query or fragment.
    pub fn parse(text: &str, folder: &Path, overrides: Overrides) -> Result<Self, ConfigError> {
        let file: ConfigFile = toml::from_str(text).map_err(ConfigError::Parse)?;
        if file.instances.is_empty() {
            return Err(ConfigError::NoInstance);
        }
        let mut names = HashSet::new();
        let mut instances = Vec::with_capacity(file.instances.len());
        for instance in file.instances {
            if instance.name.is_empty() {
                return Err(ConfigError::EmptyName);
            }
            if !names.insert(instance.name.clone()) {
                return Err(ConfigError::DuplicateName {
                    name: instance.name,
                });
            }
            let public_url = base_url(&instance.name, "public_url", &instance.public_url)?;
            let private_url = base_url(&instance.name, "private_url", &instance.private_url)?;
            instances.push(Instance {
                name: instance.name,
                public_url,
                private_url,
            });
        }
        let assets = overrides.assets.unwrap_or_else(|| {
            folder.join(file.assets.unwrap_or_else(|| PathBuf::from(DEFAULT_ASSETS)))
        });
        Ok(Self {
            listen: overrides.listen.or(file.listen).unwrap_or(DEFAULT_LISTEN),
            assets,
            ca_file: file.ca_file.map(|path| folder.join(path)),
            instances,
        })
    }
}

/// `written` as a base URL the proxy appends flusso's paths to.
fn base_url(instance: &str, key: &'static str, written: &str) -> Result<Url, ConfigError> {
    let unsupported = |problem| ConfigError::UnsupportedUrl {
        instance: instance.to_owned(),
        key,
        url: written.to_owned(),
        problem,
    };
    let url = Url::parse(written).map_err(|source| ConfigError::InvalidUrl {
        instance: instance.to_owned(),
        key,
        source,
    })?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(unsupported("is not an http:// or https:// URL"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(unsupported("has a query or a fragment"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(unsupported(
            "carries credentials, and the dashboard holds none",
        ));
    }
    Ok(url)
}

#[cfg(test)]
mod tests;
