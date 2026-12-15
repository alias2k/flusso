//! The connection URL's dialect: every key a flusso connection URL may carry,
//! read by flusso and never by `tokio_postgres::Config::from_str`.
//!
//! That parser would refuse `sslrootcert` and the `verify-*` modes, and would
//! honour keys flusso leaves alone (`keepalives=0`, `target_session_attrs`),
//! so a URL could turn keepalive off or reach another server than the
//! replication stream. No libpq environment variable is read either; the first parse of a
//! process names the ones that are set and would have mattered. Until the last sqlx pool
//! goes, the heartbeat, the replication-stream check and the document builder connect
//! through this layer: the capture's queries still read those variables.

use std::collections::BTreeSet;
use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use source::SourceError;

/// The port a URL without one connects to.
const DEFAULT_PORT: u16 = 5432;

/// How many statements a connection keeps prepared: enough for every query an
/// index's builder repeats, few enough that the server's memory per session
/// stays small. `statement-cache-capacity` overrides it.
const DEFAULT_STATEMENT_CAPACITY: usize = 100;

/// Where a URL without a host looks for a server's socket, in order: Debian's
/// directory, Homebrew's, the default.
const SOCKET_DIRECTORIES: &[&str] = &["/var/run/postgresql", "/private/tmp", "/tmp"];

/// Everything a connection to the source is opened with, read once from the
/// connection URL.
#[derive(Clone)]
pub(crate) struct ConnectSpec {
    target: Target,
    user: Option<String>,
    password: Option<String>,
    database: Option<String>,
    application_name: Option<String>,
    options: Option<String>,
    tls: TlsSettings,
    statement_capacity: usize,
    /// The URL keys given, for naming the libpq variables they leave out.
    given: BTreeSet<&'static str>,
}

/// Where the server is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    /// `host` names the server, for TLS too; `address`, from `hostaddr`, is
    /// where to connect instead.
    Tcp {
        host: String,
        address: Option<IpAddr>,
        port: u16,
    },
    /// The directory holding the server's socket, `.s.PGSQL.<port>`.
    Unix { directory: PathBuf, port: u16 },
}

/// What TLS a connection negotiates, and with which files.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct TlsSettings {
    pub(crate) mode: SqlSslMode,
    pub(crate) root_cert: Option<PathBuf>,
    pub(crate) client_cert: Option<PathBuf>,
    pub(crate) client_key: Option<PathBuf>,
}

/// The `sslmode` the SQL side reads: `allow` is its own mode here
/// (plaintext), where the replication stream reads it as `prefer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SqlSslMode {
    Disable,
    Allow,
    #[default]
    Prefer,
    Require,
    VerifyCa,
    VerifyFull,
}

/// What a server's certificate must prove.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verification {
    /// Nothing: the handshake's signatures are still checked.
    Nothing,
    /// A chain to a trusted root, whatever name it was issued for.
    Chain,
    /// A chain to a trusted root, issued for the name connected to.
    ChainAndName,
}

/// A libpq variable that is set, or a password file that exists, and that the
/// layer does not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Ignored {
    /// The variable, or [`PASSWORD_FILE`] for the default password file.
    pub(crate) variable: &'static str,
    /// The URL key that does what it would do.
    pub(crate) url_key: &'static str,
    pub(crate) found: Found,
}

/// What made an [`Ignored`] setting count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Found {
    /// The variable is set.
    Set,
    /// The default password file exists.
    Exists,
}

/// Where libpq clients look for a password file when `PGPASSFILE` names none.
#[cfg(not(windows))]
pub(crate) const PASSWORD_FILE: &str = "~/.pgpass";

/// Where libpq clients look for a password file when `PGPASSFILE` names none.
#[cfg(windows)]
pub(crate) const PASSWORD_FILE: &str = "%APPDATA%\\postgresql\\pgpass.conf";

impl SqlSslMode {
    /// What tokio-postgres negotiates: `disable` and `allow` send no
    /// `SSLRequest`, `prefer` stays plaintext when the server says no, and
    /// every other mode fails then.
    pub(crate) fn negotiation(self) -> tokio_postgres::config::SslMode {
        use tokio_postgres::config::SslMode;
        match self {
            Self::Disable | Self::Allow => SslMode::Disable,
            Self::Prefer => SslMode::Prefer,
            Self::Require | Self::VerifyCa | Self::VerifyFull => SslMode::Require,
        }
    }

    /// What the server's certificate must prove.
    pub(crate) fn verification(self) -> Verification {
        match self {
            Self::Disable | Self::Allow | Self::Prefer | Self::Require => Verification::Nothing,
            Self::VerifyCa => Verification::Chain,
            Self::VerifyFull => Verification::ChainAndName,
        }
    }

    fn parse(token: &str) -> Result<Self, SourceError> {
        Ok(match &*token.to_ascii_lowercase() {
            "disable" => Self::Disable,
            "allow" => Self::Allow,
            "prefer" => Self::Prefer,
            "require" => Self::Require,
            "verify-ca" => Self::VerifyCa,
            "verify-full" => Self::VerifyFull,
            _ => {
                return Err(setup(format!(
                    "unknown sslmode {token:?} in the connection URL: expected one of disable, \
                     allow, prefer, require, verify-ca, verify-full"
                )));
            }
        })
    }
}

impl Target {
    /// The name a certificate is checked against: the host without IPv6
    /// brackets, or the socket directory.
    pub(crate) fn server_name(&self) -> String {
        match self {
            Self::Tcp { host, .. } => host.trim_matches(['[', ']']).to_owned(),
            Self::Unix { directory, .. } => directory.display().to_string(),
        }
    }
}

impl fmt::Display for Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Tcp {
                host,
                address: Some(address),
                port,
            } => write!(f, "{host} at {address}:{port}"),
            Self::Tcp { host, port, .. } => write!(f, "{host}:{port}"),
            Self::Unix { directory, port } => {
                write!(
                    f,
                    "{}",
                    directory.join(format!(".s.PGSQL.{port}")).display()
                )
            }
        }
    }
}

/// The host part read so far: a socket directory, once given, wins over every
/// TCP host and `hostaddr`.
#[derive(Default)]
struct Host {
    socket: Option<PathBuf>,
    tcp: Option<String>,
    address: Option<IpAddr>,
    port: Option<u16>,
}

impl ConnectSpec {
    /// Read `connection_url`.
    ///
    /// # Errors
    ///
    /// `SourceError::Setup` naming what cannot be read: the URL itself, an
    /// unknown `sslmode`, a `port`, `hostaddr` or `statement-cache-capacity`
    /// that isn't a number or an address, a user, password, database or socket
    /// directory that isn't UTF-8 once percent-decoded.
    pub(crate) fn parse(connection_url: &str) -> Result<Self, SourceError> {
        let spec = Self::parse_probing(connection_url, SOCKET_DIRECTORIES)?;
        spec.name_ignored_environment_once();
        Ok(spec)
    }

    /// [`parse`](Self::parse), probing `directories` for a socket when the URL
    /// names no host.
    fn parse_probing(connection_url: &str, directories: &[&str]) -> Result<Self, SourceError> {
        let url = ::url::Url::parse(connection_url)
            .map_err(|error| setup(format!("invalid connection URL: {error}")))?;
        let mut given = BTreeSet::new();
        let mut host = Host::default();
        if let Some(raw) = url.host_str() {
            given.insert("host");
            let names_a_directory = raw.starts_with('/')
                || raw
                    .get(..3)
                    .is_some_and(|start| start.eq_ignore_ascii_case("%2f"));
            if names_a_directory {
                host.socket = Some(PathBuf::from(decode(raw, "socket directory")?));
            } else {
                host.tcp = Some(raw.to_owned());
            }
        }
        host.port = url.port();
        if host.port.is_some() {
            given.insert("port");
        }
        let mut spec = Self {
            target: Target::Unix {
                directory: PathBuf::new(),
                port: DEFAULT_PORT,
            },
            user: None,
            password: None,
            database: None,
            application_name: None,
            options: None,
            tls: TlsSettings::default(),
            statement_capacity: DEFAULT_STATEMENT_CAPACITY,
            given,
        };
        if !url.username().is_empty() {
            spec.user = Some(decode(url.username(), "user")?);
            spec.given.insert("user");
        }
        if let Some(password) = url.password() {
            spec.password = Some(decode(password, "password")?);
            spec.given.insert("password");
        }
        let path = url.path().trim_start_matches('/');
        if !path.is_empty() {
            spec.database = Some(decode(path, "database")?);
            spec.given.insert("dbname");
        }
        for (key, value) in url.query_pairs() {
            spec.read_key(&key, value.into_owned(), &mut host)?;
        }
        spec.target = target(host, directories);
        Ok(spec)
    }

    fn read_key(&mut self, key: &str, value: String, host: &mut Host) -> Result<(), SourceError> {
        match key {
            "sslmode" | "ssl-mode" => {
                self.tls.mode = SqlSslMode::parse(&value)?;
                self.given.insert("sslmode");
            }
            "sslrootcert" | "ssl-root-cert" | "ssl-ca" => {
                self.tls.root_cert = Some(PathBuf::from(value));
                self.given.insert("sslrootcert");
            }
            "sslcert" | "ssl-cert" => {
                self.tls.client_cert = Some(PathBuf::from(value));
                self.given.insert("sslcert");
            }
            "sslkey" | "ssl-key" => {
                self.tls.client_key = Some(PathBuf::from(value));
                self.given.insert("sslkey");
            }
            "statement-cache-capacity" => {
                self.statement_capacity = value
                    .parse()
                    .map_err(|_| setup(invalid("statement-cache-capacity", &value)))?;
            }
            "host" => {
                if value.starts_with('/') {
                    host.socket = Some(PathBuf::from(value));
                } else {
                    host.tcp = Some(value);
                }
                self.given.insert("host");
            }
            "hostaddr" => {
                host.address = Some(
                    value
                        .parse()
                        .map_err(|_| setup(invalid("hostaddr", &value)))?,
                );
                self.given.insert("hostaddr");
            }
            "port" => {
                host.port = Some(value.parse().map_err(|_| setup(invalid("port", &value)))?);
                self.given.insert("port");
            }
            "dbname" => {
                self.database = Some(value);
                self.given.insert("dbname");
            }
            "user" => {
                self.user = Some(value);
                self.given.insert("user");
            }
            "password" => {
                self.password = Some(value);
                self.given.insert("password");
            }
            "application_name" => {
                self.application_name = Some(value);
                self.given.insert("application_name");
            }
            "options" => {
                self.push_option(&value);
                self.given.insert("options");
            }
            other if other.starts_with("options[") => {
                if let Some(name) = other
                    .strip_prefix("options[")
                    .and_then(|rest| rest.strip_suffix(']'))
                {
                    self.push_option(&format!("-c {}", escaped(&format!("{name}={value}"))));
                    self.given.insert("options");
                }
            }
            other => tracing::warn!(key = other, "ignoring unrecognized connect parameter"),
        }
        Ok(())
    }

    fn push_option(&mut self, option: &str) {
        match &mut self.options {
            Some(options) => {
                options.push(' ');
                options.push_str(option);
            }
            None => self.options = Some(option.to_owned()),
        }
    }

    /// The libpq variables `var` finds set whose URL key the URL leaves out,
    /// and the password file when the URL has no password: a libpq client
    /// would read each, and this layer reads none. The TLS ones first, since
    /// ignoring them can lower `verify-full` to `prefer`. `var` reads one
    /// variable and `default_password_file` is [`default_password_file`]'s
    /// answer; tests pass their own.
    pub(crate) fn ignored_environment(
        &self,
        var: impl Fn(&str) -> Option<String>,
        default_password_file: Option<PathBuf>,
    ) -> Vec<Ignored> {
        const VARIABLES: &[(&str, &str)] = &[
            ("PGSSLMODE", "sslmode"),
            ("PGSSLROOTCERT", "sslrootcert"),
            ("PGSSLCERT", "sslcert"),
            ("PGSSLKEY", "sslkey"),
            ("PGHOST", "host"),
            ("PGHOSTADDR", "hostaddr"),
            ("PGPORT", "port"),
            ("PGUSER", "user"),
            ("PGPASSWORD", "password"),
            ("PGPASSFILE", "password"),
            ("PGDATABASE", "dbname"),
            ("PGAPPNAME", "application_name"),
            ("PGOPTIONS", "options"),
        ];
        let mut ignored: Vec<Ignored> = VARIABLES
            .iter()
            .filter(|(variable, url_key)| {
                !self.given.contains(url_key)
                    && var(variable).is_some_and(|value| !value.is_empty())
            })
            .map(|&(variable, url_key)| Ignored {
                variable,
                url_key,
                found: Found::Set,
            })
            .collect();
        let default_file_exists = default_password_file.is_some_and(|file| file.exists());
        if !self.given.contains("password") && default_file_exists {
            ignored.push(Ignored {
                variable: PASSWORD_FILE,
                url_key: "password",
                found: Found::Exists,
            });
        }
        ignored
    }

    /// Warn, once a process, about the libpq variables the environment sets
    /// and the layer ignores.
    fn name_ignored_environment_once(&self) {
        static NAMED: AtomicBool = AtomicBool::new(false);
        let ignored =
            self.ignored_environment(|name| std::env::var(name).ok(), default_password_file());
        if ignored.is_empty() || NAMED.swap(true, Ordering::Relaxed) {
            return;
        }
        let variables = ignored
            .iter()
            .map(|ignored| ignored.variable)
            .collect::<Vec<_>>()
            .join(", ");
        let url_keys = ignored
            .iter()
            .map(|ignored| format!("{} → {}", ignored.variable, ignored.url_key))
            .collect::<Vec<_>>()
            .join(", ");
        // TODO(#614): once the last sqlx pool goes, say that no SQL connection of flusso
        // reads these.
        tracing::warn!(
            variables,
            url_keys,
            "flusso's heartbeat, replication-stream check and document builder do not read these \
             libpq variables (the capture's SQL connections still do). Put each setting in the \
             connection URL",
        );
    }

    /// The tokio-postgres settings of the startup: who, which database, and
    /// whether to ask for TLS. The socket is flusso's, so no host, port,
    /// keepalive or timeout is set here.
    pub(crate) fn config(&self) -> tokio_postgres::Config {
        let mut config = tokio_postgres::Config::new();
        if let Some(user) = &self.user {
            config.user(user);
        }
        if let Some(password) = &self.password {
            config.password(password);
        }
        if let Some(database) = &self.database {
            config.dbname(database);
        }
        if let Some(name) = &self.application_name {
            config.application_name(name);
        }
        if let Some(options) = &self.options {
            config.options(options);
        }
        config.ssl_mode(self.tls.mode.negotiation());
        config
    }

    /// Where the server is.
    pub(crate) fn target(&self) -> &Target {
        &self.target
    }

    /// The TLS a connection negotiates.
    pub(crate) fn tls(&self) -> &TlsSettings {
        &self.tls
    }

    /// How many statements a connection keeps prepared.
    pub(crate) fn statement_capacity(&self) -> usize {
        self.statement_capacity
    }
}

impl fmt::Debug for ConnectSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnectSpec")
            .field("target", &self.target)
            .field("user", &self.user)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("database", &self.database)
            .field("application_name", &self.application_name)
            .field("options", &self.options)
            .field("tls", &self.tls)
            .field("statement_capacity", &self.statement_capacity)
            .finish()
    }
}

/// Where `host` says to connect; with no host at all, the first of
/// `directories` holding a server's socket, else `localhost`.
fn target(host: Host, directories: &[&str]) -> Target {
    let port = host.port.unwrap_or(DEFAULT_PORT);
    if let Some(directory) = host.socket {
        return Target::Unix { directory, port };
    }
    if let Some(name) = host.tcp {
        return Target::Tcp {
            host: name,
            address: host.address,
            port,
        };
    }
    // The probe looks for the default port's socket whatever port the URL
    // names; the connection then uses the URL's port.
    let probed = format!(".s.PGSQL.{DEFAULT_PORT}");
    match directories
        .iter()
        .find(|directory| Path::new(directory).join(&probed).exists())
    {
        Some(directory) => Target::Unix {
            directory: PathBuf::from(directory),
            port,
        },
        None => Target::Tcp {
            host: "localhost".to_owned(),
            address: host.address,
            port,
        },
    }
}

/// The password file a libpq client reads when `PGPASSFILE` names none, or
/// names one without the entry: `~/.pgpass`, the home directory found through
/// `HOME` or, without it, the user's account.
#[cfg(not(windows))]
pub(crate) fn default_password_file() -> Option<PathBuf> {
    std::env::home_dir().map(|home| home.join(".pgpass"))
}

/// The password file a libpq client reads when `PGPASSFILE` names none, or
/// names one without the entry: `%APPDATA%\postgresql\pgpass.conf`.
#[cfg(windows)]
pub(crate) fn default_password_file() -> Option<PathBuf> {
    use etcetera::BaseStrategy;

    etcetera::base_strategy::Windows::new()
        .ok()
        .map(|directories| {
            directories
                .data_dir()
                .join("postgresql")
                .join("pgpass.conf")
        })
}

/// `raw`, percent-decoded, as UTF-8.
fn decode(raw: &str, part: &str) -> Result<String, SourceError> {
    percent_decode(raw).map_err(|_| {
        setup(format!(
            "the connection URL's {part} is not UTF-8 once decoded"
        ))
    })
}

fn percent_decode(raw: &str) -> Result<String, std::string::FromUtf8Error> {
    let bytes = raw.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut rest = bytes.iter().copied();
    while let Some(byte) = rest.next() {
        if byte != b'%' {
            decoded.push(byte);
            continue;
        }
        let mut lookahead = rest.clone();
        match (
            lookahead.next().and_then(hex),
            lookahead.next().and_then(hex),
        ) {
            (Some(high), Some(low)) => {
                decoded.push(high << 4 | low);
                rest = lookahead;
            }
            _ => decoded.push(byte),
        }
    }
    String::from_utf8(decoded)
}

fn hex(digit: u8) -> Option<u8> {
    char::from(digit)
        .to_digit(16)
        .and_then(|value| u8::try_from(value).ok())
}

/// `text` with every space and backslash escaped by a backslash, as Postgres
/// reads the startup `options`.
fn escaped(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        if matches!(character, ' ' | '\\') {
            escaped.push('\\');
        }
        escaped.push(character);
    }
    escaped
}

fn invalid(key: &str, value: &str) -> String {
    format!("the connection URL's {key} {value:?} cannot be read")
}

fn setup(message: String) -> SourceError {
    SourceError::Setup(message)
}

#[cfg(test)]
mod tests;
