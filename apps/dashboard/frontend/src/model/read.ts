// Reading a `/status` answer: the JSON becomes a `Status` only when every field the dashboard
// reads has the shape flusso writes (absent where flusso omits it, null where it writes null), so
// the health rules never meet a document they would throw on. A flusso older than
// `sinks.<name>.backfill`, `lanes.<index>.seed_blocked` or the per-index ingest figures
// (`documents_waiting`, `exemption`, …) writes none of them, and still reads.
// Anything else is a misfit naming the first field out of shape (`""`: the answer isn't a JSON
// object at all).
//
//   const read = readStatus(await response.json());
//   if ("misfit" in read) show(read.misfit); else use(read);

import type { Status } from "./status.ts";

type Check = (value: unknown) => boolean;

const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const number: Check = (v) => typeof v === "number";
const string: Check = (v) => typeof v === "string";
const boolean: Check = (v) => typeof v === "boolean";
const object: Check = isObject;
const nullable =
  (check: Check): Check =>
  (v) =>
    v === null || check(v);
const arrayOf =
  (check: Check): Check =>
  (v) =>
    Array.isArray(v) && v.every(check);

/// The first field of `value` out of shape, as a dotted path, or `null` when it reads.
function firstMisfit(
  value: Record<string, unknown>,
  path: string,
  fields: Record<string, Check>,
  optional: Record<string, Check> = {},
): string | null {
  for (const [key, check] of Object.entries(fields)) {
    if (!check(value[key])) return `${path}${key}`;
  }
  for (const [key, check] of Object.entries(optional)) {
    if (key in value && !check(value[key])) return `${path}${key}`;
  }
  return null;
}

/// The first misfit among the entries of the map `value` at `path`, each read by `entry`.
function firstInMap(
  value: unknown,
  path: string,
  entry: (item: Record<string, unknown>, at: string) => string | null,
): string | null {
  if (!isObject(value)) return path;
  for (const [key, item] of Object.entries(value)) {
    const at = `${path}.${key}`;
    const misfit = isObject(item) ? entry(item, `${at}.`) : at;
    if (misfit !== null) return misfit;
  }
  return null;
}

/// The first entry of the map `value` at `path` that isn't a string.
function firstNonString(value: unknown, path: string): string | null {
  if (!isObject(value)) return path;
  const key = Object.keys(value).find((k) => !string(value[k]));
  return key === undefined ? null : `${path}.${key}`;
}

const laneRef: Check = (v) => isObject(v) && string(v.index) && string(v.sink);
const slowQuery: Check = (v) => isObject(v) && number(v.seconds) && string(v.purpose);

const lane = (item: Record<string, unknown>, at: string) =>
  firstMisfit(
    item,
    at,
    { health: string, outstanding: number },
    { stall_seconds: number, reason: string, rebuilding: number, attaching: boolean, seed_blocked: boolean },
  );

const sink = (item: Record<string, unknown>, at: string) =>
  firstMisfit(
    item,
    at,
    {
      phase: string,
      documents_quarantined: number,
      changes_committed: number,
      changes_in_flight: number,
      applied_position: nullable(string),
      searchable_position: nullable(string),
    },
    { backfill: boolean },
  ) ??
  firstNonString(item.indexes, `${at}indexes`) ??
  ("lanes" in item ? firstInMap(item.lanes, `${at}lanes`, lane) : null);

const indexFailure: Check = (v) => isObject(v) && string(v.message) && string(v.at);

const ingestIndex = (item: Record<string, unknown>, at: string) =>
  firstMisfit(
    item,
    at,
    { state: string, last_error: object, backfill: nullable(object) },
    {
      down_since: string,
      documents_waiting: number,
      backlog_seconds: number,
      restarts: object,
      exemption: string,
      working: boolean,
      held_by: nullable(string),
    },
  ) ??
  ("restarts" in item
    ? firstMisfit(item.restarts as Record<string, unknown>, `${at}restarts.`, { live: number, backfill: number })
    : null) ??
  firstMisfit(item.last_error as Record<string, unknown>, `${at}last_error.`, {
    live: nullable(indexFailure),
    backfill: nullable(indexFailure),
  }) ??
  (item.backfill === null
    ? null
    : firstMisfit(item.backfill as Record<string, unknown>, `${at}backfill.`, { state: string }, { retry_at: string }));

const scriptFailure = (item: Record<string, unknown>, at: string) =>
  firstMisfit(item, at, { count: number, last: nullable(object) }) ??
  (item.last === null
    ? null
    : firstMisfit(item.last as Record<string, unknown>, `${at}last.`, {
        id: string,
        field: string,
        message: string,
        at: string,
      }));

/// `value` as a `Status`, or the first field that isn't as flusso writes it.
export function readStatus(value: unknown): Status | { misfit: string } {
  if (!isObject(value)) return { misfit: "" };
  const misfit =
    firstMisfit(
      value,
      "",
      {
        pid: number,
        phase: string,
        uptime_seconds: number,
        errors: number,
        last_error: nullable(string),
        slot_lag_bytes: nullable(number),
        visibility_wait_seconds: nullable(number),
        applied_position: nullable(string),
        searchable_position: nullable(string),
        pinned_by: nullable(object),
        ingest: object,
        sinks: object,
      },
      { detached: arrayOf(laneRef), script_failures: object, slow_query: nullable(slowQuery) },
    ) ??
    firstNonString(value.indexes, "indexes") ??
    firstInMap((value.ingest as Record<string, unknown>).indexes, "ingest.indexes", ingestIndex) ??
    ("script_failures" in value ? firstInMap(value.script_failures, "script_failures", scriptFailure) : null) ??
    firstInMap(value.sinks, "sinks", sink);
  return misfit === null ? (value as unknown as Status) : { misfit };
}
