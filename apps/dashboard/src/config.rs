//! The dashboard's configuration: one TOML file naming the flusso instances,
//! with `listen`, `assets` and `ca_file` overridable by flag or environment; or
//! no file, and one instance given by flag or environment.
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
//! Choosing between the file and the given instance, reading the file, laying
//! the overrides over either, and refusing what the proxy could not serve: no
//! instance, a repeated name, a URL that is not a plain `http://` or
//! `https://` base.
//!
//! # Not here
//!
//! Reading the flags and the `FLUSSO_DASHBOARD_*` variables is `crate::cli`'s;
//! it hands their values in as [`GivenInstance`] and [`Overrides`]. Reading the certificates in
//! `ca_file` is the router's (`crate::proxy`), when it builds its client.

use std::collections::HashSet;
use std::io::ErrorKind;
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
/// build writes it, beside the config file, or in the working directory when
/// there is none.
pub const DEFAULT_ASSETS: &str = "dist";

/// The name of the instance given by flag or environment when nothing names
/// it: with one instance, nothing needs telling apart.
pub const DEFAULT_NAME: &str = "flusso";

const PUBLIC_URL: &str = "FLUSSO_DASHBOARD_PUBLIC_URL (--public-url)";
const PRIVATE_URL: &str = "FLUSSO_DASHBOARD_PRIVATE_URL (--private-url)";
const NAME: &str = "FLUSSO_DASHBOARD_NAME (--name)";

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

/// One instance given by flag or environment, in place of a config file.
///
/// Both URLs make one; neither leaves the instances to the file.
#[derive(Clone, Debug, Default)]
pub struct GivenInstance {
    /// The base URL of its public surface.
    pub public_url: Option<String>,
    /// The base URL of its private surface.
    pub private_url: Option<String>,
    /// Its name, [`DEFAULT_NAME`] when absent.
    pub name: Option<String>,
}

/// Values given by flag or environment, which win over the file's.
#[derive(Clone, Debug, Default)]
pub struct Overrides {
    /// Replaces the file's `listen`.
    pub listen: Option<SocketAddr>,
    /// Replaces the file's `assets`; a relative path is taken from the
    /// working directory, not the config file's folder.
    pub assets: Option<PathBuf>,
    /// Replaces the file's `ca_file`; a relative path is taken from the
    /// working directory, not the config file's folder.
    pub ca_file: Option<PathBuf>,
}

/// Why a configuration could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file could not be read.
    #[error(
        "reading the dashboard config {} (FLUSSO_DASHBOARD_CONFIG, --config)",
        path.display()
    )]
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
    /// No instance is given, and no file holds one.
    #[error(
        "no flusso to watch: there is no config file at {}{} (FLUSSO_DASHBOARD_CONFIG, --config). \
         Write one, or set {PUBLIC_URL} and {PRIVATE_URL} to watch one flusso",
        path.display(),
        if *folder { ", which is a folder" } else { "" }
    )]
    Unconfigured {
        /// Where the file was looked for.
        path: PathBuf,
        /// Whether a folder is there instead.
        folder: bool,
    },
    /// An instance is given, and there is a config file too.
    #[error(
        "{PUBLIC_URL} and {PRIVATE_URL} name the one flusso to watch, and there is a config file \
         at {} too: remove one or the other",
        path.display()
    )]
    GivenTwice {
        /// The file.
        path: PathBuf,
    },
    /// One URL of the given instance is missing.
    #[error("{given} is set but {missing} is not: one flusso needs both")]
    MissingUrl {
        /// The flag and variable that are set.
        given: &'static str,
        /// The flag and variable that are not.
        missing: &'static str,
    },
    /// A name is given without the instance it names.
    #[error("{NAME} is set but {PUBLIC_URL} and {PRIVATE_URL} are not: set both, or remove it")]
    NameWithoutUrls,
    /// The given instance's name is empty.
    #[error("{NAME} is empty")]
    EmptyGivenName,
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
    #[error("{}{key} is not a URL", in_instance(instance.as_deref()))]
    InvalidUrl {
        /// The file's instance, or `None` for the given one.
        instance: Option<String>,
        /// `public_url` or `private_url`, or the given one's flag and
        /// variable.
        key: &'static str,
        /// What parsing it answered.
        #[source]
        source: url::ParseError,
    },
    /// An instance URL parses but is not a plain HTTP base. The URL itself is
    /// left out: it may hold a password, and the error is logged.
    #[error("{}{key} {problem}", in_instance(instance.as_deref()))]
    UnsupportedUrl {
        /// The file's instance, or `None` for the given one.
        instance: Option<String>,
        /// `public_url` or `private_url`, or the given one's flag and
        /// variable.
        key: &'static str,
        /// What is wrong with it.
        problem: &'static str,
    },
}

/// The start of an error about a URL: the file's instance it belongs to, if any.
fn in_instance(instance: Option<&str>) -> String {
    instance.map_or_else(String::new, |name| format!("instance {name:?}: "))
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

impl GivenInstance {
    /// The instance, checked, or `None` when nothing of it is given.
    fn check(self) -> Result<Option<Instance>, ConfigError> {
        let (public_url, private_url) = match (self.public_url, self.private_url) {
            (Some(public_url), Some(private_url)) => (public_url, private_url),
            (Some(_), None) => {
                return Err(ConfigError::MissingUrl {
                    given: PUBLIC_URL,
                    missing: PRIVATE_URL,
                });
            }
            (None, Some(_)) => {
                return Err(ConfigError::MissingUrl {
                    given: PRIVATE_URL,
                    missing: PUBLIC_URL,
                });
            }
            (None, None) if self.name.is_some() => return Err(ConfigError::NameWithoutUrls),
            (None, None) => return Ok(None),
        };
        let name = self.name.unwrap_or_else(|| DEFAULT_NAME.to_owned());
        if name.is_empty() {
            return Err(ConfigError::EmptyGivenName);
        }
        Ok(Some(Instance {
            name,
            public_url: base_url(None, PUBLIC_URL, &public_url)?,
            private_url: base_url(None, PRIVATE_URL, &private_url)?,
        }))
    }
}

impl Config {
    /// The config of the one `given` instance, or else of the file at `path`,
    /// with `overrides` laid over it. A relative `assets` or `ca_file` in the
    /// file is taken from the file's folder.
    ///
    /// # Errors
    ///
    /// - [`ConfigError::MissingUrl`], [`ConfigError::NameWithoutUrls`] and
    ///   [`ConfigError::EmptyGivenName`] when `given` is half an instance, and
    ///   the URL errors of [`Config::parse`] for its URLs.
    /// - [`ConfigError::GivenTwice`] when `given` is an instance and `path` is
    ///   a file too, [`ConfigError::Unconfigured`] when neither is.
    /// - [`ConfigError::Read`] when the file can't be read, and every error of
    ///   [`Config::parse`].
    pub fn load(
        path: &Path,
        given: GivenInstance,
        overrides: Overrides,
    ) -> Result<Self, ConfigError> {
        match (given.check()?, holds_file(path)?) {
            (Some(instance), false) => Ok(Self::of_one(instance, overrides)),
            (None, true) => Self::read(path, overrides),
            (Some(_), true) => Err(ConfigError::GivenTwice {
                path: path.to_owned(),
            }),
            (None, false) => Err(ConfigError::Unconfigured {
                path: path.to_owned(),
                folder: path.is_dir(),
            }),
        }
    }

    fn of_one(instance: Instance, overrides: Overrides) -> Self {
        Self {
            listen: overrides.listen.unwrap_or(DEFAULT_LISTEN),
            assets: overrides
                .assets
                .unwrap_or_else(|| PathBuf::from(DEFAULT_ASSETS)),
            ca_file: overrides.ca_file,
            instances: vec![instance],
        }
    }

    fn read(path: &Path, overrides: Overrides) -> Result<Self, ConfigError> {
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
            let public_url = base_url(Some(&instance.name), "public_url", &instance.public_url)?;
            let private_url = base_url(Some(&instance.name), "private_url", &instance.private_url)?;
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
            ca_file: overrides
                .ca_file
                .or_else(|| file.ca_file.map(|path| folder.join(path))),
            instances,
        })
    }
}

/// Whether `path` holds a file. A folder is none: a container runtime makes one
/// where a bind-mounted file is missing.
fn holds_file(path: &Path) -> Result<bool, ConfigError> {
    match std::fs::metadata(path) {
        Ok(found) => Ok(!found.is_dir()),
        Err(failure)
            if matches!(
                failure.kind(),
                ErrorKind::NotFound | ErrorKind::NotADirectory
            ) =>
        {
            Ok(false)
        }
        Err(source) => Err(ConfigError::Read {
            path: path.to_owned(),
            source,
        }),
    }
}

/// `written` as a base URL the proxy appends flusso's paths to.
fn base_url(instance: Option<&str>, key: &'static str, written: &str) -> Result<Url, ConfigError> {
    let unsupported = |problem| ConfigError::UnsupportedUrl {
        instance: instance.map(str::to_owned),
        key,
        problem,
    };
    let url = Url::parse(written).map_err(|source| ConfigError::InvalidUrl {
        instance: instance.map(str::to_owned),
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
