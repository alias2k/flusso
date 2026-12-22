export default {
  title: "In *zehn\u00a0Minuten* startklar.",
  body: "Der Quickstart startet Postgres, OpenSearch und einen Beispiel-Shop. Dann änderst du eine Zeile und suchst danach.",
  tabs: { label: "Installieren mit", cargo: "Cargo", docker: "Docker", source: "Aus dem Quellcode" },
  needs: {
    cargo: "Braucht eine Rust-Toolchain. Installiert den Befehl `flusso`.",
    docker: "Das Image enthält keine Konfiguration: Mounte deine eigene `flusso.toml`.",
    source: "Braucht Docker mit Compose, eine Rust-Toolchain und `just`. Startet den Beispiel-Shop.",
  },
  copyCommands: "Befehle kopieren",
  quickstart: "Zum Quickstart",
  guidesLabel: "Anleitungen",
  guides: {
    author: "Ein Schema schreiben",
    deploy: "flusso deployen",
    operate: "In Produktion betreiben",
    query: "Den Index abfragen",
    reference: "Key oder Flag nachschlagen",
  },
};
