export default {
  title: "Operativo in\u00a0*dieci minuti*.",
  body: "Il quickstart avvia Postgres, OpenSearch e un negozio di esempio, poi ti fa modificare una riga e ritrovarla con una ricerca.",
  tabs: { label: "Installa con", cargo: "Cargo", docker: "Docker", source: "Dai sorgenti" },
  needs: {
    cargo: "Serve una toolchain Rust. Installa il comando `flusso`.",
    docker: "L’immagine non contiene configurazione: monta il tuo `flusso.toml`.",
    source: "Servono Docker con Compose, una toolchain Rust e `just`. Avvia il negozio di esempio.",
  },
  copyCommands: "Copia i comandi",
  quickstart: "Inizia dal quickstart",
  guidesLabel: "Guide",
  guides: {
    author: "Scrivi uno schema",
    deploy: "Fai il deploy",
    operate: "Gestiscilo in produzione",
    query: "Interroga l’indice",
    reference: "Cerca una chiave o un flag",
  },
};
