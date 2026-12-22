export default {
  title: "*Schnell*, und wir messen nach, damit es so bleibt.",
  body: "flusso ist in Rust geschrieben, baut mehrere Dokumente gleichzeitig und schreibt parallel in alle Sinks. Das kommt dabei heraus.",
  units: { latency: "ms", memory: "MiB" },
  latency: "vom Commit in Postgres bis zum durchsuchbaren Dokument",
  backfill: "Dokumente pro Sekunde, wenn ein Index zum ersten Mal gefüllt wird",
  burst: "Änderungen pro Sekunde, wenn viele auf einmal ankommen",
  memory: "Arbeitsspeicher in der Spitze",
  caption:
    "Mediane der letzten 30 Läufe unseres Referenz-Benchmarks, Stand 18.\u00a0Dezember 2026. Er hält drei Indizes aktuell, während sich Postgres, OpenSearch und flusso einen GitHub-Runner mit 4\u00a0Kernen teilen. Lies die Werte als Trend und miss selbst nach.",
  history: "Alle Läufe ansehen",
};
