//! What surrounds a profiled backfill (issue #654): flusso's own step
//! recorder (`GET /profile`), Postgres's `pg_stat_statements`, OpenSearch's
//! index and node statistics, and the CPU time of the three processes and of
//! the machine, each read right before flusso starts and right after the
//! backfill is seeded.
//!
//! Everything is best effort: a read that fails is recorded as `null` with
//! its reason, never failing the run.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::flusso::Flusso;
use crate::services::Services;

const STATEMENTS: &str = "SELECT coalesce(json_agg(t), '[]')::text FROM ( \
    SELECT left(regexp_replace(query, '\\s+', ' ', 'g'), 400) AS query, calls, plans, rows, \
           total_exec_time AS exec_ms, total_plan_time AS plan_ms, \
           mean_exec_time AS mean_exec_ms, max_exec_time AS max_exec_ms, \
           shared_blks_hit, shared_blks_read, temp_blks_written, length(query) AS query_chars \
    FROM pg_stat_statements \
    ORDER BY total_exec_time + total_plan_time DESC LIMIT 40) t";

const DATABASE: &str = "SELECT json_build_object( \
    'xact_commit', xact_commit, 'blks_read', blks_read, 'blks_hit', blks_hit, \
    'tup_returned', tup_returned, 'tup_fetched', tup_fetched, \
    'temp_files', temp_files, 'temp_bytes', temp_bytes)::text \
    FROM pg_stat_database WHERE datname = current_database()";

fn unix_nanos() -> String {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos())
        .to_string()
}

/// What was read before flusso started.
#[derive(Debug)]
pub(crate) struct Before {
    statements_ready: Result<(), String>,
    opensearch: Value,
    cpu: Value,
    spawn_unix_nanos: String,
}

/// Reset the statement statistics and read every counter a delta is taken of.
pub(crate) async fn before(
    admin: &(impl test_postgres::sql::Executor + ?Sized),
    services: &Services,
) -> Before {
    let statements_ready = test_postgres::sql::raw_sql(
        "CREATE EXTENSION IF NOT EXISTS pg_stat_statements; \
         SELECT pg_stat_statements_reset(); SELECT pg_stat_reset();",
    )
    .execute(admin)
    .await
    .map_err(|error| error.to_string());
    Before {
        statements_ready,
        opensearch: opensearch(&services.os_url).await,
        cpu: machine_and_containers(services).await,
        spawn_unix_nanos: unix_nanos(),
    }
}

/// Read everything again, flusso's own recorder first, and return the lot.
pub(crate) async fn after(
    before: Before,
    child: &Flusso,
    admin: &(impl test_postgres::sql::Executor + ?Sized),
    services: &Services,
    backfill_seconds: f64,
) -> Value {
    let seeded_unix_nanos = unix_nanos();
    let flusso = child.profile().await;
    let flusso_cpu = process_cpu(child.pid());
    let cpu_after = machine_and_containers(services).await;
    let statements = match &before.statements_ready {
        Ok(()) => scalar_json(admin, STATEMENTS).await,
        Err(error) => json!({ "error": error }),
    };
    let database = scalar_json(admin, DATABASE).await;
    let opensearch_after = opensearch(&services.os_url).await;
    json!({
        "spawn_unix_nanos": before.spawn_unix_nanos,
        "seeded_unix_nanos": seeded_unix_nanos,
        "backfill_seconds": backfill_seconds,
        "flusso": flusso,
        "pg_statements": statements,
        "pg_database": database,
        "opensearch": { "before": before.opensearch, "after": opensearch_after },
        "cpu": {
            "before": before.cpu,
            "after": cpu_after,
            "flusso": flusso_cpu,
            "runner": runner(),
        },
    })
}

async fn scalar_json(admin: &(impl test_postgres::sql::Executor + ?Sized), sql: &str) -> Value {
    match test_postgres::sql::query_scalar::<String>(sql)
        .fetch_one(admin)
        .await
    {
        Ok(text) => serde_json::from_str(&text)
            .unwrap_or_else(|error| json!({ "error": error.to_string() })),
        Err(error) => json!({ "error": error.to_string() }),
    }
}

async fn get(url: String) -> Value {
    let read = async {
        reqwest::Client::new()
            .get(&url)
            .send()
            .await?
            .json::<Value>()
            .await
    };
    match read.await {
        Ok(value) => value,
        Err(error) => json!({ "error": error.to_string() }),
    }
}

async fn opensearch(base: &str) -> Value {
    json!({
        "stats": get(format!("{base}/_stats")).await,
        "nodes": get(format!("{base}/_nodes/stats/indices,thread_pool,jvm,os,process")).await,
    })
}

async fn machine_and_containers(services: &Services) -> Value {
    json!({
        "machine": machine_cpu(),
        "postgres": container_cpu(services.pg_container.as_deref()).await,
        "opensearch": container_cpu(services.os_container.as_deref()).await,
    })
}

/// `/proc/stat`'s first line, in clock ticks: user, nice, system, idle,
/// iowait, irq, softirq, steal.
fn machine_cpu() -> Value {
    let Ok(text) = std::fs::read_to_string("/proc/stat") else {
        return Value::Null;
    };
    let ticks: Vec<u64> = text
        .lines()
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .skip(1)
        .filter_map(|field| field.parse().ok())
        .collect();
    let names = [
        "user", "nice", "system", "idle", "iowait", "irq", "softirq", "steal",
    ];
    Value::Object(
        names
            .iter()
            .zip(ticks)
            .map(|(name, ticks)| ((*name).to_owned(), json!(ticks as f64 / 100.0)))
            .collect(),
    )
}

/// A process's user and system CPU seconds so far, from `/proc/<pid>/stat`.
fn process_cpu(pid: u32) -> Value {
    let Ok(text) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return Value::Null;
    };
    // The command name may hold spaces: the fields are counted after its `)`.
    let Some((_, rest)) = text.rsplit_once(')') else {
        return Value::Null;
    };
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let ticks = |at: usize| {
        fields
            .get(at)
            .and_then(|field| field.parse::<f64>().ok())
            .map(|ticks| ticks / 100.0)
    };
    json!({ "user_seconds": ticks(11), "system_seconds": ticks(12) })
}

/// A container's CPU seconds so far: its cgroup's `cpu.stat`, else the
/// Docker API's one-shot statistics.
async fn container_cpu(id: Option<&str>) -> Value {
    let Some(id) = id else {
        return Value::Null;
    };
    for path in [
        format!("/sys/fs/cgroup/system.slice/docker-{id}.scope/cpu.stat"),
        format!("/sys/fs/cgroup/docker/{id}/cpu.stat"),
    ] {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let micros = |name: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(name))
                .and_then(|rest| rest.trim().parse::<f64>().ok())
                .map(|micros| micros / 1e6)
        };
        return json!({
            "source": "cgroup",
            "seconds": micros("usage_usec "),
            "user_seconds": micros("user_usec "),
            "system_seconds": micros("system_usec "),
            "throttled_seconds": micros("throttled_usec "),
        });
    }
    let output = tokio::process::Command::new("curl")
        .args([
            "-s",
            "--max-time",
            "5",
            "--unix-socket",
            "/var/run/docker.sock",
        ])
        .arg(format!(
            "http://localhost/containers/{id}/stats?stream=false&one-shot=true"
        ))
        .output()
        .await;
    let Ok(output) = output else {
        return json!({ "error": "no cgroup file and curl could not run" });
    };
    let Ok(stats) = serde_json::from_slice::<Value>(&output.stdout) else {
        return json!({ "error": "no cgroup file and the Docker API answered no JSON" });
    };
    let nanos = |name: &str| {
        stats
            .get("cpu_stats")
            .and_then(|cpu| cpu.get("cpu_usage"))
            .and_then(|usage| usage.get(name))
            .and_then(Value::as_f64)
            .map(|nanos| nanos / 1e9)
    };
    json!({
        "source": "docker api",
        "seconds": nanos("total_usage"),
        "user_seconds": nanos("usage_in_usermode"),
        "system_seconds": nanos("usage_in_kernelmode"),
    })
}

/// The machine's cores, CPU model and memory.
fn runner() -> Value {
    let cpuinfo = std::fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let model = cpuinfo
        .lines()
        .find_map(|line| line.strip_prefix("model name"))
        .and_then(|rest| rest.split_once(':'))
        .map(|(_, model)| model.trim().to_owned());
    let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let memory_gib = meminfo
        .lines()
        .find_map(|line| line.strip_prefix("MemTotal:"))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|kib| kib.parse::<f64>().ok())
        .map(|kib| kib / 1024.0 / 1024.0);
    json!({
        // The machine's, not the harness's own: the rig pins the harness.
        "cores": cpuinfo
            .lines()
            .filter(|line| line.starts_with("processor"))
            .count(),
        "model": model,
        "memory_gib": memory_gib,
    })
}
