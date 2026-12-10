// English base catalog: symbolic key → ICU message. Other languages key off the same identifiers;
// any key missing from them falls back to here.
export const en: Record<string, string> = {
  // app
  "app.title": "flusso dashboard",
  "app.loading": "Loading the instances…",
  "app.loadFailed": "Couldn't read the instance list: {error}",
  "app.retry": "Try again",
  "app.noInstances": "No instance is configured. Add an [[instance]] to the dashboard's config file.",
  "page.title": "{name}",

  // rail
  "rail.instances": "Instances",
  "rail.toggleTheme": "Switch between dark and light",
  "rail.language": "Language",

  // health levels
  "level.red": "Unhealthy",
  "level.amber": "Needs a look",
  "level.green": "Healthy",
  "level.unknown": "Waiting for the first answer",

  // why a health isn't green
  "health.unreachable": "Doesn't answer",
  "health.unreadable": "Its answer can't be read",
  "health.indexDown": "Index {index} is down; flusso restarts it",
  "health.sinkFailed": "Sink {sink} failed; flusso restarts it",
  "health.errorsGrew": "{count, plural, one {# new engine error} other {# new engine errors}} in the last 15 minutes",
  "health.quarantined": "{count, plural, one {# document} other {# documents}} quarantined on {sink}",
  "health.lane": "{index} on {sink} is {health}",
  "health.phase": "Phase {phase}",
  "health.visibilityWait": "A transaction has waited {seconds} s to become visible",
  "health.lagGrowing": "The slot lag keeps growing",
  "health.scriptFailures": "{count, plural, one {# document} other {# documents}} of {index} failed to build",
  "health.laneAttaching": "{index} on {sink} waits to be attached",
  "health.laneRebuilding": "{index} on {sink} is being rebuilt",
  "health.backfillRetrying": "The backfill of {index} failed; flusso retries it",
  "health.unknownPhase": "Unknown state {word}",
  "health.unknownSinkPhase": "Sink {sink} is in an unknown state {word}",
  "health.unknownLane": "{index} on {sink} is in an unknown state {word}",

  // flusso's state words
  "phase.starting": "starting",
  "phase.backfilling": "backfilling",
  "phase.live": "live",
  "phase.stopping": "stopping",
  "phase.stopped": "stopped",
  "lane.open": "open",
  "lane.refused": "refused",
  "lane.blocked": "blocked",
  "lane.restaging": "being staged again",
  "lane.detached": "detached",

  // units
  "unit.bytes": "{n} B",
  "unit.kibibytes": "{n} KiB",
  "unit.mebibytes": "{n} MiB",
  "unit.gibibytes": "{n} GiB",
  "unit.tebibytes": "{n} TiB",
  "unit.seconds": "{n}s",
  "unit.minutes": "{n}m",
  "unit.hours": "{n}h",
  "unit.days": "{n}d",

  // header strip
  "header.label": "Instance summary",
  "header.none": "none",
  "header.waiting": "Waiting for the first answer…",
  "header.lastAnswer": "Showing the last answer, from {time}",
  "header.phase": "Phase",
  "header.pid": "PID",
  "header.uptime": "Uptime",
  "header.slotLag": "Slot lag",
  "header.pinnedBy": "Pinned by",
  "header.pinnedLane": "{index} on {sink}",
  "header.pinnedBacklog": "{index}'s backlog",
  "header.visibilityWait": "Visibility wait",
  "header.applied": "Applied",
  "header.searchable": "Searchable",
  "header.trails": "{bytes} behind applied",
  "header.unknown": "unknown",
  "header.errors": "Engine errors",
  "header.lastError": "Last engine error",

  // problems
  "problems.title": "{count, plural, one {# problem} other {# problems}}",
  "problem.timeout": "No answer in time.",
  "problem.notAnObject": "The answer isn't a JSON object.",
  "problem.unreadableField": "{field} isn't as flusso writes it.",
  "problem.downSince": "Down since {time}",
  "problem.retryAt": "Retries at {time}",
  "problem.lastError": "Last engine error",
  "problem.quarantinedNote": 'Dropped under on_error = "skip".',
  "problem.stalled": "nothing written for {duration}",
  "problem.readsFrozen": "Reads of this index on this sink are frozen until it is rebuilt or reattached.",
  "problem.scriptLast": "Last: document {id}, field {field}, at {time}",
  "problem.scriptPosition": "line {line}:{column}",
};
