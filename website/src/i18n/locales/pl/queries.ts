export default {
  title: "Błąd w\u00a0zapytaniu wychodzi *przy kompilacji*, nie\u00a0na\u00a0produkcji.",
  body: "`flusso-query` czyta ten sam schemat, z\u00a0którego powstał indeks. Kompilator porównuje z\u00a0nim twoje struktury w\u00a0Ruście, a\u00a0każde pole udostępnia tylko te operatory, które obsługuje jego typ.",
  tabs: {
    label: "Ten sam program w\u00a0trzech wersjach",
    works: "Kompiluje się",
    field: "Złe pole",
    operator: "Zły operator",
  },
  compiler: "Co mówi kompilator",
  passes: "Kompiluje się bez uruchomionej bazy danych.",
  more: "Przeczytaj przewodnik po zapytaniach",
};
