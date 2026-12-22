export default {
  title: "*Veloce*, e misurato perché resti tale.",
  body: "flusso è scritto in Rust, costruisce più documenti alla volta e scrive su tutti i sink in parallelo. Ecco il risultato, in numeri.",
  units: { latency: "ms", memory: "MiB" },
  latency: "dal commit in Postgres al documento ricercabile",
  backfill: "documenti caricati al secondo quando un indice si popola per la prima volta",
  burst: "modifiche smaltite al secondo quando ne arrivano tante insieme",
  memory: "di memoria al picco",
  caption:
    "Mediane delle ultime 30 esecuzioni del nostro benchmark di riferimento, fino al 18\u00a0dicembre 2026. Il benchmark tiene aggiornati tre indici, con Postgres, OpenSearch e flusso su un solo runner GitHub a 4\u00a0core. Prendi i numeri come una tendenza e fai le tue misure.",
  history: "Guarda tutte le esecuzioni",
};
