export default {
  title: "Ändere eine Zeile. Nur ihre Dokumente *ziehen nach*.",
  body: "Ein Dokument ist keine Zeile. Hier ist es eine Kundin mit ihren Bestellungen, ihrer Adresse und den Summen daraus. Ändert sich eine Zeile, findet flusso die Dokumente, die sie lesen, und baut jedes davon genau einmal neu. Dieses eine Ergebnis geht an alle Sinks.",
  try: "Committe eine Änderung",
  tables: { label: "Postgres-Tabellen", unread: "Kein Dokument liest die Spalte `note`." },
  documents: { label: "Dokumente, bei jeder Änderung neu gebaut" },
  sinks: {
    label: "Sinks, alle mit demselben Stand",
    primary: { name: "OpenSearch", note: "Hauptcluster" },
    backup: { name: "OpenSearch", note: "zweiter Cluster" },
    stdout: { name: "stdout", note: "JSON Lines" },
  },
  actions: {
    pay: "Betrag von Bestellung 11 erhöhen",
    insert: "Bestellung für Grace anlegen",
    move: "Bestellung 12 von Grace zu Ada verschieben",
    moveBack: "Bestellung 12 zurück zu Grace verschieben",
    remove: "Bestellung 10 löschen",
    rename: "Ada umbenennen",
    relocate: "Grace umziehen lassen",
    unread: "Eine Spalte ändern, die kein Dokument liest",
  },
  outcome: {
    idle: "Wähle eine Änderung und sieh, welche Dokumente sie erreicht und wohin sie gehen.",
    one: "1 Dokument einmal gebaut und an 3 Sinks geschickt: {documents}.",
    moved:
      "2 Dokumente je einmal gebaut und an 3 Sinks geschickt: Eines hat die Bestellung abgegeben, das andere hat sie bekommen.",
    none: "Nichts gebaut, nichts verschickt. Kein Dokument liest diese Spalte.",
    reset: "Alle Tabellen sind wieder auf dem Ausgangsstand.",
  },
  reset: "Von vorn beginnen",
};
