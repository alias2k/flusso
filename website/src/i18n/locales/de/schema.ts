export default {
  title: "Zwei Dateien. Kein Sync-Code.",
  body: "In `flusso.toml` steht, woher die Zeilen kommen und wohin die Dokumente gehen. Ein Schema pro Index legt fest, wie ein Dokument aussieht. Jedes Feld deklariert seinen Typ, und so ergibt sich das gesamte Index-Mapping aus der Datei.",
  schema: "Du schreibst das Schema",
  mapping: "flusso leitet das Mapping ab",
  hint: "Zeig auf ein Feld, um sein Gegenstück zu sehen.",
  hintTouch: "Tipp auf ein Feld, um sein Gegenstück zu sehen.",
  trimmed: "Jedes … steht für Einstellungen, die flusso ergänzt und die wir hier weggelassen haben.",
  config: "Das ganze Deployment",
  configBody:
    "Eine Quelle, zwei Sinks, ein Index. Für einen weiteren Sink reichen ein paar Zeilen. Die Passwörter bleiben in der Umgebung, und `flusso check --offline` prüft beide Dateien ganz ohne Datenbank.",
  notes: {
    email: "Beim Einlesen getrimmt und kleingeschrieben. Danach zählt nur noch der exakte Wert.",
    fullName: "Wort für Wort analysiert, deshalb findet `ada` auch *Ada Lovelace*.",
    orders: "Eine verknüpfte Tabelle, als Nested-Array eingebettet. Stornierte Bestellungen bleiben draußen.",
    total: "Im Mapping steht double, aber das Dokument behält jede Stelle des Postgres-Decimals.",
    orderCount:
      "Wie viele Bestellungen die Kundin hat, ohne die stornierten. Die Zahl stimmt auch dann noch, wenn Bestellungen dazukommen, wegfallen oder ihren Status ändern.",
  },
};
