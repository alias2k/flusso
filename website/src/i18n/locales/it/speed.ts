export default {
  title: "*Veloce*, e misurato perché resti tale.",
  body: "flusso è scritto in Rust. Costruisce più documenti alla volta e manda a ogni sink più scritture in parallelo. Ecco il risultato.",
  units: { latency: "ms", memory: "MiB" },
  latency: "dal commit in Postgres al documento ricercabile, per metà delle modifiche",
  backfill: "documenti caricati al secondo quando un indice si popola per la prima volta",
  burst: "modifiche smaltite al secondo quando ne arrivano tante insieme",
  memory: "di memoria al picco",
  caption:
    "Mediane delle ultime 30 esecuzioni del nostro benchmark di riferimento, fino al 18\u00a0dicembre 2026. Tre indici e un solo sink OpenSearch, con Postgres, OpenSearch e flusso sullo stesso runner GitHub a 4\u00a0core. Con 20\u00a0modifiche al secondo, 99 su 100 erano ricercabili entro 217\u00a0ms. Leggi questi numeri come una tendenza e fai le tue misurazioni.",
  history: "Guarda tutte le esecuzioni",
};
