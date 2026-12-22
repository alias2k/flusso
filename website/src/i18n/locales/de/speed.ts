export default {
  title: "*Schnell*, und wir messen nach, damit es so bleibt.",
  body: "flusso ist in Rust geschrieben. Es baut mehrere Dokumente gleichzeitig und schickt jedem Sink mehrere Schreibvorgänge parallel. Das kommt dabei heraus.",
  units: { latency: "ms", memory: "MiB" },
  latency: "vom Commit in Postgres bis zum durchsuchbaren Dokument, bei der Hälfte aller Änderungen",
  backfill: "Dokumente pro Sekunde, wenn ein Index zum ersten Mal gefüllt wird",
  burst: "Änderungen pro Sekunde, wenn viele auf einmal ankommen",
  memory: "Arbeitsspeicher in\u00a0der\u00a0Spitze",
  caption:
    "Mediane der letzten 30 Läufe unseres Referenz-Benchmarks, Stand 18.\u00a0Dezember 2026: drei Indizes und ein OpenSearch-Sink, wobei sich Postgres, OpenSearch und flusso einen GitHub-Runner mit 4\u00a0Kernen teilen. Bei 20\u00a0Änderungen pro Sekunde waren 99 von 100 innerhalb von 217\u00a0ms durchsuchbar. Lies die Werte als Trend und miss selbst nach.",
  history: "Alle Läufe ansehen",
};
