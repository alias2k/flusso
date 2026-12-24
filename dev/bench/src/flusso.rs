//! The child `flusso` process: spawn, read `/status` and `/metrics`, sample its
//! resident set and CPU time, stop it.

use std::net::{SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use tokio::process::{Child, Command};

/// What [`Flusso::wait_drained`] waits for, stamped on each drain point's
/// `extra.images.drain`: every sink's `changes_in_flight` at 0, which since
/// ADR 0012 stage 8a means every lane of every sink landed every change.
/// Points measured before (a sink's first lane of a batch counted it) have
/// none, so the step between them restarts the series' window instead of
/// mixing two levels.
pub(crate) const DRAINED: &str = "every-lane-landed";

/// Peak resident set and CPU time so far, from `ps`.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub(crate) struct Resources {
    pub(crate) peak_rss_mib: f64,
    pub(crate) cpu_seconds: f64,
}

#[derive(Debug)]
pub(crate) struct Flusso {
    child: Child,
    pid: u32,
    public: SocketAddr,
    client: reqwest::Client,
    resources: Arc<Mutex<Resources>>,
    rss_breached: Arc<AtomicBool>,
    sampler: tokio::task::JoinHandle<()>,
    pub(crate) log_path: PathBuf,
}

/// The image flusso runs from as a container (`BENCH_FLUSSO_IMAGE`), when
/// the rig asks for one instead of a child process.
fn image() -> Option<String> {
    std::env::var("BENCH_FLUSSO_IMAGE")
        .ok()
        .filter(|image| !image.is_empty())
}

/// Whether flusso runs as a container.
pub(crate) fn in_container() -> bool {
    image().is_some()
}

fn container_name() -> String {
    std::env::var("BENCH_FLUSSO_CONTAINER").unwrap_or_else(|_| "flusso-rig-flusso".to_owned())
}

fn free_port() -> Result<SocketAddr> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    Ok(listener.local_addr()?)
}

impl Flusso {
    /// Start `bin run` on `config`, with the source and sink pointed at the
    /// given URLs through their override variables, and `extra` after the
    /// harness's own flags. Logs go to `workdir/flusso.log`, the lock to
    /// `workdir/flusso.lock`.
    pub(crate) async fn spawn(
        bin: &Path,
        config: &Path,
        workdir: &Path,
        pg_url: &str,
        os_url: &str,
        rss_cap_mib: u64,
        extra: &[&str],
    ) -> Result<Self> {
        if let Some(image) = image() {
            return Self::spawn_container(&image, config, workdir, pg_url, os_url, extra).await;
        }
        let public = free_port()?;
        let private = free_port()?;
        let log_path = workdir.join("flusso.log");
        let log = std::fs::File::create(&log_path)?;
        let child = Command::new(bin)
            .arg("run")
            .arg("--config")
            .arg(config)
            .arg("--lock")
            .arg(workdir.join("flusso.lock"))
            .arg("--public-address")
            .arg(public.to_string())
            .arg("--private-address")
            .arg(private.to_string())
            .args(extra)
            .env("SOURCE_POSTGRES_CONNECTION_URL", pg_url)
            .env("PRIMARY_OPENSEARCH_URL", os_url)
            .env(
                "RUST_LOG",
                std::env::var("FLUSSO_LOG").unwrap_or_else(|_| "info".into()),
            )
            .current_dir(workdir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("spawning {}", bin.display()))?;
        let pid = child.id().context("the child has no pid")?;
        let resources = Arc::new(Mutex::new(Resources::default()));
        let rss_breached = Arc::new(AtomicBool::new(false));
        let sampler = tokio::spawn(sample_forever(
            pid,
            Arc::clone(&resources),
            Arc::clone(&rss_breached),
            rss_cap_mib as f64,
        ));
        tracing::info!(pid, %public, log = %log_path.display(), "flusso started");
        Ok(Self {
            child,
            pid,
            public,
            client: reqwest::Client::new(),
            resources,
            rss_breached,
            sampler,
            log_path,
        })
    }

    /// flusso as a container of `image` (the rig): `docker run` in the
    /// foreground is the child, so its end is the container's and its output
    /// the log. The scenario's folder tree is mounted read-only, the public
    /// surface published on a free loopback port, and the pid is flusso's own
    /// on the host, so `ps` and `/proc` read the process as they do a child's.
    async fn spawn_container(
        image: &str,
        config: &Path,
        workdir: &Path,
        pg_url: &str,
        os_url: &str,
        extra: &[&str],
    ) -> Result<Self> {
        const TREE: &str = "/flusso-dev";
        let tree = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .canonicalize()
            .context("finding the dev folder")?;
        let config = config.canonicalize()?;
        let in_container = match config.strip_prefix(&tree) {
            Ok(relative) => Path::new(TREE).join(relative),
            // A config the harness wrote (`--sink-set`): its schema paths are
            // the host's, so a copy naming the mounted tree goes beside the lock.
            Err(_) => {
                let text = std::fs::read_to_string(&config)?;
                let mounted = text
                    .replace(&tree.display().to_string(), TREE)
                    .replace(&workdir.canonicalize()?.display().to_string(), "/work")
                    .replace(&workdir.display().to_string(), "/work");
                std::fs::write(workdir.join("flusso.container.toml"), mounted)?;
                PathBuf::from("/work/flusso.container.toml")
            }
        };
        let name = container_name();
        let public = free_port()?;
        // Kept beside the run's results when the rig names a place.
        let log_path = std::env::var_os("BENCH_FLUSSO_LOG")
            .map_or_else(|| workdir.join("flusso.log"), PathBuf::from);
        let log = std::fs::File::create(&log_path)?;
        let docker_args = std::env::var("BENCH_FLUSSO_DOCKER_ARGS").unwrap_or_default();
        let child = Command::new("docker")
            .args(["run", "--rm", "--name", &name])
            .args(docker_args.split_whitespace())
            .arg("-p")
            .arg(format!("127.0.0.1:{}:9464", public.port()))
            .arg("-v")
            .arg(format!("{}:{TREE}:ro", tree.display()))
            .arg("-v")
            .arg(format!("{}:/work", workdir.display()))
            .arg("-e")
            .arg(format!("SOURCE_POSTGRES_CONNECTION_URL={pg_url}"))
            .arg("-e")
            .arg(format!("PRIMARY_OPENSEARCH_URL={os_url}"))
            .arg("-e")
            .arg(format!(
                "RUST_LOG={}",
                std::env::var("FLUSSO_LOG").unwrap_or_else(|_| "info".into())
            ))
            .arg(image)
            .arg("run")
            .arg("--config")
            .arg(in_container)
            .args(["--lock", "/work/flusso.lock"])
            .args(["--public-address", "0.0.0.0:9464"])
            .args(["--private-address", "127.0.0.1:9465"])
            .args(extra)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            .kill_on_drop(true)
            .spawn()
            .context("spawning docker run")?;
        let mut flusso = Self {
            child,
            pid: 0,
            public,
            client: reqwest::Client::new(),
            resources: Arc::new(Mutex::new(Resources::default())),
            rss_breached: Arc::new(AtomicBool::new(false)),
            sampler: tokio::spawn(async {}),
            log_path,
        };
        let waiting = Instant::now();
        flusso.pid = loop {
            flusso
                .check_alive()
                .map_err(|error| error.context(flusso.log_tail()))?;
            let inspected = Command::new("docker")
                .args(["inspect", "-f", "{{.State.Pid}}", &name])
                .stderr(Stdio::null())
                .output()
                .await?;
            match String::from_utf8_lossy(&inspected.stdout).trim().parse() {
                Ok(pid) if pid > 0 => break pid,
                _ if waiting.elapsed() > Duration::from_secs(60) => {
                    bail!("the container {name} did not start within a minute")
                }
                _ => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        };
        flusso.sampler = tokio::spawn(sample_forever(
            flusso.pid,
            Arc::clone(&flusso.resources),
            Arc::clone(&flusso.rss_breached),
            // The container's own memory limit is the cap.
            f64::INFINITY,
        ));
        tracing::info!(pid = flusso.pid, container = %name, %public, log = %flusso.log_path.display(), "flusso started in a container");
        Ok(flusso)
    }

    /// The last lines of the child's log, for a failure's message.
    pub(crate) fn log_tail(&self) -> String {
        let text = std::fs::read_to_string(&self.log_path).unwrap_or_default();
        let lines: Vec<&str> = text.lines().collect();
        let tail = lines.len().saturating_sub(30);
        let kept = lines.get(tail..).unwrap_or_default().join("\n");
        format!("flusso's log ended with:\n{kept}")
    }

    pub(crate) fn resources(&self) -> Resources {
        *self
            .resources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Fails if the child exited or its resident set crossed the cap.
    fn check_alive(&mut self) -> Result<()> {
        if let Some(status) = self.child.try_wait()? {
            bail!(
                "flusso exited early with {status}; see {}",
                self.log_path.display()
            );
        }
        if self.rss_breached.load(Ordering::Relaxed) {
            bail!(
                "flusso crossed the RSS cap (peak {:.0} MiB)",
                self.resources().peak_rss_mib
            );
        }
        Ok(())
    }

    pub(crate) async fn status(&self) -> Result<serde_json::Value> {
        let url = format!("http://{}/status", self.public);
        Ok(self.client.get(url).send().await?.json().await?)
    }

    /// The child's pid.
    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    /// The child's own step recorder (`GET /profile`, issue #654); `null`
    /// from a binary without one.
    pub(crate) async fn profile(&self) -> serde_json::Value {
        let url = format!("http://{}/profile", self.public);
        let read = async {
            self.client
                .get(url)
                .send()
                .await?
                .error_for_status()?
                .json::<serde_json::Value>()
                .await
        };
        read.await.unwrap_or(serde_json::Value::Null)
    }

    pub(crate) async fn metrics(&self) -> Result<String> {
        let url = format!("http://{}/metrics", self.public);
        Ok(self.client.get(url).send().await?.text().await?)
    }

    /// Wait until the deployment is `live` with every index seeded. Returns the
    /// time from spawn to that moment.
    pub(crate) async fn wait_seeded(
        &mut self,
        started: Instant,
        cap: Duration,
    ) -> Result<Duration> {
        loop {
            self.check_alive()?;
            if let Ok(status) = self.status().await {
                let live = status.get("phase").and_then(|p| p.as_str()) == Some("live");
                let seeded = status
                    .get("indexes")
                    .and_then(|i| i.as_object())
                    .is_some_and(|indexes| {
                        !indexes.is_empty()
                            && indexes.values().all(|s| s.as_str() == Some("seeded"))
                    });
                if live && seeded {
                    return Ok(started.elapsed());
                }
            }
            if started.elapsed() > cap {
                bail!("the backfill did not finish within {cap:?}");
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Wait until the deployment is `live` with every index seeded, as
    /// [`Self::wait_seeded`] does. Returns, per index, the time from
    /// `started` to the first poll that read it `seeded`.
    pub(crate) async fn wait_each_seeded(
        &mut self,
        started: Instant,
        cap: Duration,
    ) -> Result<std::collections::BTreeMap<String, Duration>> {
        let mut seeded = std::collections::BTreeMap::new();
        loop {
            self.check_alive()?;
            if let Ok(status) = self.status().await {
                let live = status.get("phase").and_then(|p| p.as_str()) == Some("live");
                let indexes = status.get("indexes").and_then(|i| i.as_object());
                let elapsed = started.elapsed();
                for (index, state) in indexes.into_iter().flatten() {
                    if state.as_str() == Some("seeded") {
                        seeded.entry(index.clone()).or_insert(elapsed);
                    }
                }
                let every = indexes.is_some_and(|indexes| {
                    !indexes.is_empty() && indexes.values().all(|s| s.as_str() == Some("seeded"))
                });
                if live && every {
                    return Ok(seeded);
                }
            }
            if started.elapsed() > cap {
                bail!("the backfill did not finish within {cap:?}");
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    /// Wait until `/status` reports `live`, seeded or not. Returns the time
    /// from `started` to that moment.
    pub(crate) async fn wait_live(&mut self, started: Instant, cap: Duration) -> Result<Duration> {
        loop {
            self.check_alive()?;
            if let Ok(status) = self.status().await
                && status.get("phase").and_then(|p| p.as_str()) == Some("live")
            {
                return Ok(started.elapsed());
            }
            if started.elapsed() > cap {
                bail!("flusso was not live within {cap:?}");
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// `changes_captured` right now — the baseline before a burst.
    pub(crate) async fn captured(&self) -> Result<u64> {
        let status = self.status().await?;
        Ok(status
            .get("changes_captured")
            .and_then(|c| c.as_u64())
            .unwrap_or(0))
    }

    /// Wait until at least `expected` more changes than `baseline` have been
    /// captured and every sink has nothing in flight ([`DRAINED`]). Returns
    /// the instant that first held.
    pub(crate) async fn wait_drained(
        &mut self,
        baseline: u64,
        expected: u64,
        cap: Duration,
    ) -> Result<Instant> {
        let started = Instant::now();
        loop {
            self.check_alive()?;
            let status = self.status().await?;
            let now = Instant::now();
            let captured = status
                .get("changes_captured")
                .and_then(|c| c.as_u64())
                .unwrap_or(0);
            let idle = status
                .get("sinks")
                .and_then(|s| s.as_object())
                .is_some_and(|sinks| {
                    sinks.values().all(|sink| {
                        sink.get("changes_in_flight").and_then(|v| v.as_u64()) == Some(0)
                    })
                });
            if captured >= baseline + expected && idle {
                return Ok(now);
            }
            if started.elapsed() > cap {
                bail!(
                    "the burst did not drain within {cap:?} (captured {} of {expected}, idle {idle})",
                    captured.saturating_sub(baseline)
                );
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// SIGTERM, wait out flusso's drain (its default deadline, 30 s, plus a
    /// margin), then kill.
    pub(crate) async fn stop(mut self) -> Result<Resources> {
        self.sampler.abort();
        let _ = Command::new("kill")
            .arg("-TERM")
            .arg(self.pid.to_string())
            .status()
            .await;
        match tokio::time::timeout(STOP_WAIT, self.child.wait()).await {
            Ok(status) => {
                tracing::info!(?status, "flusso stopped");
            }
            Err(_) => {
                tracing::warn!(after = ?STOP_WAIT, "flusso did not stop after SIGTERM; killing it");
                self.child.kill().await?;
            }
        }
        Ok(self.resources())
    }
}

/// How long [`Flusso::stop`] waits after SIGTERM: flusso's default stop
/// deadline (30 s) and a margin.
const STOP_WAIT: Duration = Duration::from_secs(40);

/// Every 500 ms: `ps -o rss= -o cputime= -p PID`, portable across macOS and
/// Linux. RSS is reported in KiB on both.
async fn sample_forever(
    pid: u32,
    resources: Arc<Mutex<Resources>>,
    breached: Arc<AtomicBool>,
    cap_mib: f64,
) {
    let mut ticker = tokio::time::interval(Duration::from_millis(500));
    loop {
        ticker.tick().await;
        let Ok(output) = Command::new("ps")
            .args(["-o", "rss=", "-o", "cputime=", "-p", &pid.to_string()])
            .output()
            .await
        else {
            continue;
        };
        let text = String::from_utf8_lossy(&output.stdout);
        let mut fields = text.split_whitespace();
        let (Some(rss), Some(cputime)) = (fields.next(), fields.next()) else {
            continue;
        };
        let rss_mib = rss.parse::<f64>().unwrap_or(0.0) / 1024.0;
        let cpu = parse_cputime(cputime);
        let mut guard = resources
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.peak_rss_mib = guard.peak_rss_mib.max(rss_mib);
        guard.cpu_seconds = cpu;
        if rss_mib > cap_mib {
            breached.store(true, Ordering::Relaxed);
        }
    }
}

/// `[[dd-]hh:]mm:ss[.cc]` → seconds.
fn parse_cputime(text: &str) -> f64 {
    let (days, rest) = match text.split_once('-') {
        Some((d, rest)) => (d.parse::<f64>().unwrap_or(0.0), rest),
        None => (0.0, text),
    };
    let parts: Vec<f64> = rest
        .split(':')
        .map(|p| p.parse::<f64>().unwrap_or(0.0))
        .collect();
    let seconds = parts.iter().fold(0.0, |acc, part| acc * 60.0 + part);
    days * 86_400.0 + seconds
}

#[cfg(test)]
mod tests {
    use super::parse_cputime;

    #[test]
    fn cputime_forms() {
        assert_eq!(parse_cputime("00:05"), 5.0);
        assert_eq!(parse_cputime("01:02:03"), 3723.0);
        assert_eq!(parse_cputime("1-00:00:01"), 86_401.0);
        assert_eq!(parse_cputime("0:01.50"), 1.5);
    }
}
