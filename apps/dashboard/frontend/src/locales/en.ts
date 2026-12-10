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
  "health.sinkFailed": "Sink {sink} failed; flusso restarts it",
  "health.errorsGrew": "{count, plural, one {# new engine error} other {# new engine errors}} in the last 15 minutes",
  "health.quarantined": "{count, plural, one {# document} other {# documents}} quarantined on {sink}",
  "health.laneParked": "{index} on {sink} is {health}",
  "health.laneDetached": "{index} on {sink} is detached",
  "health.phase": "Phase {phase}",
  "health.visibilityWait": "A transaction has waited {seconds} s to become visible",
  "health.lagGrowing": "The slot lag grew at every sample of the last 15 minutes",
  "health.scriptFailures": "{count, plural, one {# document} other {# documents}} of {index} failed to build",
  "health.laneRestaging": "{index} on {sink} is being staged again",
  "health.laneAttaching": "{index} on {sink} waits to be attached",
  "health.laneRebuilding": "{index} on {sink} is being rebuilt",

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

  // problems
  "problems.title": "{count, plural, one {# problem} other {# problems}}",
  "problem.unreachable": "The instance doesn't answer",
  "problem.timeout": "No answer in time.",
  "problem.lastError": "Last engine error",
  "problem.quarantined":
    '{count, plural, one {# document} other {# documents}} quarantined on {sink}: dropped under on_error = "skip"',
  "problem.lane": "{index} on {sink}:",
  "problem.stalled": "nothing written for {duration}",
  "problem.readsFrozen": "Reads of this index on this sink are frozen until it is rebuilt or reattached.",
  "problem.script": "{count, plural, one {# document} other {# documents}} of {index} failed to build",
  "problem.scriptLast": "Last: document {id}, field {field}, at {time}",
  "problem.scriptPosition": "line {line}:{column}",
};
