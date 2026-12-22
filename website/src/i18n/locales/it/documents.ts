export default {
  title: "Cambi una riga. Si\u00a0aggiornano solo *i suoi documenti*.",
  body: "Un documento non è una riga. Qui è un cliente con i suoi ordini, il suo indirizzo e i totali calcolati sugli ordini. Quando una riga cambia, flusso trova i documenti che la leggono e ricostruisce ciascuno una volta sola. Il risultato va a ogni sink.",
  try: "Fai il commit di una modifica",
  tables: { label: "Tabelle Postgres", unread: "Nessun documento legge la colonna `note`." },
  documents: { label: "Documenti, ricostruiti quando cambia una riga" },
  sinks: {
    label: "Sink, tutti con lo stesso documento",
    primary: { name: "OpenSearch", note: "cluster principale" },
    backup: { name: "OpenSearch", note: "secondo cluster" },
    stdout: { name: "stdout", note: "righe JSON" },
  },
  actions: {
    pay: "Aumenta il totale dell’ordine 11",
    insert: "Aggiungi un ordine per Grace",
    move: "Sposta l’ordine 12 da Grace ad Ada",
    moveBack: "Riporta l’ordine 12 a Grace",
    remove: "Elimina l’ordine 10",
    rename: "Cambia il nome di Ada",
    relocate: "Trasferisci Grace in un’altra città",
    unread: "Modifica una colonna che nessun documento legge",
  },
  outcome: {
    idle: "Scegli una modifica per vedere quali documenti raggiunge e dove vanno.",
    one: "1 documento ({documents}) costruito una volta sola e inviato a 3 sink.",
    moved:
      "2 documenti costruiti una volta ciascuno e inviati a 3 sink: quello che l’ordine ha lasciato e quello in cui è arrivato.",
    none: "Niente da costruire e niente da inviare. Nessun documento legge quella colonna.",
    reset: "Tutte le tabelle sono tornate allo stato iniziale.",
  },
  reset: "Ricomincia",
};
