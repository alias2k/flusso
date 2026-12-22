export default {
  title: "Ogni sink al suo ritmo. *Senza saltare niente.*",
  body: "Ogni documento viene costruito una volta sola e inviato a tutti i sink, e ogni sink scrive per conto suo. Se uno si ferma per un po’, gli altri continuano a scrivere. Il replication slot aspetta il più lento: dopo un crash una modifica può essere scritta di nuovo, ma non viene mai saltata.",
  drawing:
    "Le modifiche da tre tabelle Postgres arrivano in un unico punto, dove ogni documento viene costruito una volta sola. Da lì tre corsie portano gli stessi documenti a tre sink. Quando un sink è fermo, i suoi documenti si accumulano davanti a lui, mentre le altre corsie continuano a muoversi.",
  build: "Costruito una volta",
  sinks: {
    primary: { name: "OpenSearch", note: "Il cluster su cui fai le ricerche" },
    backup: { name: "OpenSearch, secondo cluster", note: "Una copia sempre aggiornata, come backup" },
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
    draining: "Recupero in batch per {sink}: lo slot avanza di pari passo.",
    allStopped: "Tutti i sink sono fermi, quindi lo slot resta dov’è.",
  },
  points: {
    fenceTitle: "Rileggi subito quello che hai scritto",
    fence:
      "Fai il commit, poi chiedi a flusso di aspettare finché una ricerca non lo vede. Senza sleep e senza tirare a indovinare.",
    fenceLink: "Come aspettare un commit",
    seedTitle: "Il primo caricamento riprende da dove era rimasto",
    seed: "Mentre copia le righe che hai già, flusso registra a che punto è arrivato. Dopo un riavvio riparte da lì.",
    seedLink: "Come si popola un indice la prima volta",
    reindexTitle: "Reindex senza fermare le ricerche",
    reindex: "Il nuovo indice viene costruito accanto a quello attivo, poi l’alias passa al nuovo in un colpo solo.",
    reindexLink: "Come fare un reindex",
  },
};
