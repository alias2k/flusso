export default {
  title: "Ogni sink al suo ritmo. *Senza saltare niente.*",
  body: "Ogni documento viene costruito una volta sola e inviato a tutti i sink, e ogni sink scrive per conto suo. Se uno si ferma, i suoi documenti aspettano in memoria e gli altri continuano a scrivere, finché quella memoria non è piena. Il replication slot aspetta il più lento: dopo un crash una modifica può essere scritta di nuovo, ma non viene mai saltata.",
  drawing:
    "Le modifiche da tre tabelle Postgres arrivano in un unico punto, dove ogni documento viene costruito una volta sola. Da lì tre corsie portano gli stessi documenti a tre sink. Quando un sink è fermo, i suoi documenti si accumulano lì davanti, mentre le altre corsie continuano a muoversi.",
  build: "Costruito una volta",
  sinks: {
    primary: { name: "OpenSearch", note: "Il cluster su cui fai le ricerche" },
    backup: { name: "OpenSearch, secondo\u00a0cluster", note: "Una copia sempre aggiornata, come backup" },
    stdout: { name: "stdout", note: "JSON da mandare in pipe dove vuoi" },
  },
  stop: "Ferma",
  start: "Riavvia",
  stopNamed: "Ferma {sink}",
  startNamed: "Riavvia {sink}",
  landed: "Scritti",
  waiting: "In attesa",
  read: "Ultima modifica letta",
  confirmed: "Slot confermato a",
  state: {
    flowing: "Tutti i sink tengono il passo e lo slot è subito dietro.",
    stopped: "Lo slot aspetta {sink}. I sink attivi continuano a scrivere.",
    draining: "{sink} sta recuperando in batch e lo slot lo segue.",
    allStopped: "Tutti i sink sono fermi, quindi lo slot resta dov’è.",
  },
  points: {
    fenceTitle: "Rileggi subito quello che hai scritto",
    fence:
      "Fai il commit, poi chiedi a flusso di aspettare che sia visibile alle ricerche. Niente sleep, niente tentativi a caso.",
    fenceLink: "Come aspettare un commit",
    seedTitle: "Il primo caricamento riparte da dov’era",
    seed: "Mentre copia le righe esistenti, flusso registra a che punto è arrivato. Dopo un riavvio riparte\u00a0da\u00a0lì.",
    seedLink: "Come si popola un indice la prima volta",
    reindexTitle: "Reindex senza fermare le ricerche",
    reindex: "Il nuovo indice viene costruito accanto a quello attivo, poi l’alias passa al nuovo in un colpo solo.",
    reindexLink: "Come fare un reindex",
  },
};
