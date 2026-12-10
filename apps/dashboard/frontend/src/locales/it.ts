// Italian catalog. Same keys as the English base; any missing key falls back to English.
export const it: Record<string, string> = {
  // app
  "app.title": "dashboard di flusso",
  "app.loading": "Caricamento delle istanze…",
  "app.loadFailed": "Impossibile leggere l'elenco delle istanze: {error}",
  "app.retry": "Riprova",
  "app.noInstances": "Nessuna istanza configurata. Aggiungi un [[instance]] al file di configurazione della dashboard.",
  "page.title": "{name}",

  // rail
  "rail.instances": "Istanze",
  "rail.toggleTheme": "Passa dal tema scuro a quello chiaro",
  "rail.language": "Lingua",

  // health levels
  "level.red": "Non in salute",
  "level.amber": "Da controllare",
  "level.green": "In salute",
  "level.unknown": "In attesa della prima risposta",

  // why a health isn't green
  "health.unreachable": "Non risponde",
  "health.sinkFailed": "Il sink {sink} è fallito; flusso lo riavvia",
  "health.errorsGrew":
    "{count, plural, one {# nuovo errore del motore} other {# nuovi errori del motore}} negli ultimi 15 minuti",
  "health.quarantined": "{count, plural, one {# documento} other {# documenti}} in quarantena su {sink}",
  "health.laneParked": "{index} su {sink} è {health}",
  "health.laneDetached": "{index} su {sink} è staccato",
  "health.phase": "Fase {phase}",
  "health.visibilityWait": "Una transazione attende da {seconds} s di diventare visibile",
  "health.lagGrowing": "Il ritardo dello slot è cresciuto a ogni campione degli ultimi 15 minuti",
  "health.scriptFailures":
    "{count, plural, one {# documento} other {# documenti}} di {index} non {count, plural, one {è stato costruito} other {sono stati costruiti}}",
  "health.laneRestaging": "{index} su {sink} viene preparato di nuovo",
  "health.laneAttaching": "{index} su {sink} attende di essere riattaccato",
  "health.laneRebuilding": "{index} su {sink} è in ricostruzione",

  // header strip
  "header.label": "Riepilogo dell'istanza",
  "header.none": "nessuno",
  "header.waiting": "In attesa della prima risposta…",
  "header.lastAnswer": "Mostra l'ultima risposta, delle {time}",
  "header.phase": "Fase",
  "header.pid": "PID",
  "header.uptime": "Attivo da",
  "header.slotLag": "Ritardo dello slot",
  "header.pinnedBy": "Trattenuto da",
  "header.pinnedLane": "{index} su {sink}",
  "header.pinnedBacklog": "arretrato di {index}",
  "header.visibilityWait": "Attesa di visibilità",
  "header.applied": "Applicato",
  "header.searchable": "Ricercabile",
  "header.trails": "{bytes} dietro l'applicato",

  // problems
  "problems.title": "{count, plural, one {# problema} other {# problemi}}",
  "problem.unreachable": "L'istanza non risponde",
  "problem.timeout": "Nessuna risposta in tempo.",
  "problem.lastError": "Ultimo errore del motore",
  "problem.quarantined":
    '{count, plural, one {# documento} other {# documenti}} in quarantena su {sink}: scartati con on_error = "skip"',
  "problem.lane": "{index} su {sink}:",
  "problem.stalled": "niente scritto da {duration}",
  "problem.readsFrozen":
    "Le letture di questo indice su questo sink sono ferme finché non viene ricostruito o riattaccato.",
  "problem.script":
    "{count, plural, one {# documento} other {# documenti}} di {index} non {count, plural, one {è stato costruito} other {sono stati costruiti}}",
  "problem.scriptLast": "Ultimo: documento {id}, campo {field}, alle {time}",
  "problem.scriptPosition": "riga {line}:{column}",
};
