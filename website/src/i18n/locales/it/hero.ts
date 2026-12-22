export default {
  title: "Una sorgente. Ogni sink *in\u00a0tempo reale*.",
  lede: "flusso segue ogni modifica in Postgres, ricostruisce i documenti interessati e li invia subito a tutti i tuoi sink. Tu descrivi i documenti in YAML. Non c’è codice di sync da scrivere.",
  start: "Inizia dal quickstart",
  how: "Guarda come funziona",
  stream: {
    label:
      "Un’animazione di dati in movimento. Le modifiche da tre tabelle Postgres si uniscono in documenti, e ogni documento parte verso tre sink.",
    documents: "Documenti, ricostruiti quando cambia una riga",
    sinks: { search: "OpenSearch", backup: "OpenSearch, secondo cluster", pipe: "stdout, verso il\u00a0tuo\u00a0bus" },
    hold: "Metti in pausa questo sink",
    release: "Fai ripartire questo sink",
    commit: "Fai il commit di una modifica",
    hint: "Metti in pausa un sink a destra: i suoi documenti lo aspettano, gli altri sink vanno avanti.",
    pause: "Ferma l’animazione",
    play: "Avvia l’animazione",
  },
};
