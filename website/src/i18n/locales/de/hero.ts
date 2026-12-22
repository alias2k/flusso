export default {
  title: "Eine Quelle. Alle Sinks, *live*.",
  lede: "flusso folgt jeder Änderung in Postgres, baut die betroffenen Dokumente neu und streamt sie sofort an alle deine Sinks. Du beschreibst die Dokumente in YAML. Sync-Code musst du keinen schreiben.",
  start: "Zum Quickstart",
  how: "So funktioniert es",
  stream: {
    label:
      "Animation von Daten in Bewegung. Änderungen aus drei Postgres-Tabellen laufen zu Dokumenten zusammen, und jedes Dokument geht an drei Sinks.",
    documents: "Dokumente, bei jeder Änderung neu gebaut",
    sinks: { search: "OpenSearch", backup: "OpenSearch, zweiter Cluster", pipe: "stdout, an deinen Event-Bus" },
    hold: "Diesen Sink anhalten",
    release: "Diesen Sink weiterlaufen lassen",
    commit: "Änderung committen",
    hint: "Halte rechts einen Sink an. Seine Dokumente warten auf ihn, die anderen Sinks laufen weiter.",
    pause: "Animation anhalten",
    play: "Animation starten",
  },
};
