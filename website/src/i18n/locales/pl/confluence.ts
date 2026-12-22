export default {
  title: "Zmień jeden wiersz. *Ruszą* tylko jego dokumenty.",
  body: "Dokument to nie wiersz. Tutaj to klient razem z\u00a0zamówieniami, adresem i\u00a0policzonymi sumami. Gdy zmienia się wiersz, flusso znajduje dokumenty, które z\u00a0niego korzystają, i\u00a0każdy buduje od nowa, tylko raz. Ten sam gotowy dokument trafia do wszystkich sinków.",
  try: "Zatwierdź zmianę",
  tables: { label: "Tabele w\u00a0Postgresie", unread: "Żaden dokument nie używa kolumny `note`." },
  documents: { label: "Dokumenty budowane po zmianie wiersza" },
  sinks: {
    label: "Sinki, każdy dostaje to samo",
    primary: { name: "OpenSearch", note: "główny klaster" },
    backup: { name: "OpenSearch", note: "drugi klaster" },
    stdout: { name: "stdout", note: "JSON, linia po linii" },
  },
  actions: {
    pay: "Podnieś kwotę zamówienia 11",
    insert: "Dodaj zamówienie dla Grace",
    move: "Przenieś zamówienie 12 od Grace do Ady",
    moveBack: "Przenieś zamówienie 12 z\u00a0powrotem do Grace",
    remove: "Usuń zamówienie 10",
    rename: "Zmień nazwisko Ady",
    relocate: "Przeprowadź Grace do innego miasta",
    unread: "Zmień kolumnę, której nie używa żaden dokument",
  },
  outcome: {
    idle: "Wybierz zmianę i\u00a0zobacz, których dokumentów dotyczy i\u00a0dokąd one trafią.",
    one: "1\u00a0dokument zbudowany raz i\u00a0wysłany do 3\u00a0sinków: {documents}.",
    moved:
      "2\u00a0dokumenty, każdy zbudowany raz i\u00a0wysłany do 3\u00a0sinków: ten, z\u00a0którego zamówienie zniknęło, i\u00a0ten, do którego trafiło.",
    none: "Nic nie zbudowano i\u00a0nic nie wysłano. Żaden dokument nie używa tej kolumny.",
    reset: "Wszystkie tabele wróciły do stanu początkowego.",
  },
  reset: "Zacznij od nowa",
};
