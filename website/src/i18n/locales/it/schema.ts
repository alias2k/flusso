export default {
  title: "Due file. Zero\u00a0codice di sync.",
  body: "`flusso.toml` dice da dove arrivano le righe e dove vanno i documenti. Uno schema per indice dice com’è fatto un documento. Ogni campo dichiara il proprio tipo, quindi il file basta a determinare tutto il mapping.",
  schema: "Tu scrivi lo schema",
  mapping: "flusso ricava il mapping",
  hint: "Passa il cursore su un campo per ritrovarlo dall’altra parte.",
  hintTouch: "Tocca un campo per ritrovarlo dall’altra parte.",
  trimmed: "Ogni … indica impostazioni che flusso aggiunge da sé e che qui abbiamo omesso.",
  config: "L’intero deployment",
  configBody:
    "Una sorgente, due sink, un indice. Per un altro sink bastano poche righe. Le password restano nell’ambiente e `flusso check --offline` valida entrambi i file senza database.",
  notes: {
    email: "In ingresso perde gli spazi ai bordi e diventa minuscolo; poi si cerca come valore esatto.",
    fullName: "Analizzato parola per parola: `ada` trova *Ada Lovelace*.",
    orders: "Una tabella collegata, inclusa come array nested. Gli ordini annullati restano fuori.",
    total: "Il mapping dice double, ma il documento conserva ogni cifra del decimal di Postgres.",
    orderCount:
      "Quanti ordini ha il cliente, esclusi quelli annullati. Resta corretto quando un ordine si aggiunge, sparisce o cambia stato.",
  },
};
