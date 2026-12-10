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
  "health.unreadable": "La sua risposta non è leggibile",
  "health.indexDown": "L'indice {index} è fermo; flusso lo riavvia",
  "health.sinkFailed": "Il sink {sink} è fallito; flusso lo riavvia",
  "health.errorsGrew":
    "{count, plural, one {# nuovo errore del motore} other {# nuovi errori del motore}} negli ultimi 15 minuti",
  "health.quarantined": "{count, plural, one {# documento} other {# documenti}} in quarantena su {sink}",
  "health.lane": "{index} su {sink} è {health}",
  "health.phase": "Fase: {phase}",
  "health.visibilityWait": "Una transazione attende da {seconds} s di diventare visibile",
  "health.lagGrowing": "Il ritardo dello slot continua a crescere",
  "health.scriptFailures":
    "{count, plural, one {# documento} other {# documenti}} di {index} non {count, plural, one {è stato costruito} other {sono stati costruiti}}",
  "health.laneAttaching": "{index} su {sink} attende di essere riattaccato",
  "health.laneRebuilding": "{index} su {sink} è in ricostruzione",
  "health.backfillRetrying": "Il backfill di {index} è fallito; flusso lo riprova",
  "health.unknownPhase": "Stato sconosciuto {word}",
  "health.unknownSinkPhase": "Il sink {sink} è in uno stato sconosciuto {word}",
  "health.unknownLane": "{index} su {sink} è in uno stato sconosciuto {word}",
  "health.unknownIndexState": "{index} è in uno stato sconosciuto {word}",
  "health.unknownBackfillState": "Il backfill di {index} è in uno stato sconosciuto {word}",

  // le parole di stato di flusso
  "phase.starting": "avvio",
  "phase.backfilling": "in caricamento iniziale",
  "phase.live": "in tempo reale",
  "phase.stopping": "arresto in corso",
  "phase.stopped": "arrestato",
  "lane.open": "aperto",
  "lane.refused": "rifiutato",
  "lane.blocked": "bloccato",
  "lane.restaging": "in nuova preparazione",
  "lane.detached": "staccato",

  // unità
  "unit.bytes": "{n} B",
  "unit.kibibytes": "{n} KiB",
  "unit.mebibytes": "{n} MiB",
  "unit.gibibytes": "{n} GiB",
  "unit.tebibytes": "{n} TiB",
  "unit.seconds": "{n}s",
  "unit.minutes": "{n}m",
  "unit.hours": "{n}h",
  "unit.days": "{n}g",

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
  "header.unknown": "sconosciuto",
  "header.errors": "Errori del motore",
  "header.lastError": "Ultimo errore del motore",

  // problems
  "problems.title": "{count, plural, one {# problema} other {# problemi}}",
  "problem.timeout": "Nessuna risposta in tempo.",
  "problem.notAnObject": "La risposta non è un oggetto JSON.",
  "problem.unreadableField": "{field} non è come lo scrive flusso.",
  "problem.downSince": "Fermo dalle {time}",
  "problem.retryAt": "Previsto alle {time}",
  "problem.lastError": "Ultimo errore del motore",
  "problem.quarantinedNote": 'Scartati con on_error = "skip".',
  "problem.stalled": "niente scritto da {duration}",
  "problem.readsFrozen":
    "Le letture di questo indice su questo sink sono ferme finché non viene ricostruito o riattaccato.",
  "problem.scriptLast": "Ultimo: documento {id}, campo {field}, alle {time}",
  "problem.scriptPosition": "riga {line}:{column}",
};
