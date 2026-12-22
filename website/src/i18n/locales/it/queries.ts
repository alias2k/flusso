export default {
  title: "Query che falliscono in *compilazione*, non in produzione.",
  body: "`flusso-query` legge lo stesso schema da cui nasce il tuo indice. Durante la compilazione le tue struct Rust vengono confrontate con quello schema, e ogni campo offre solo gli operatori che il suo tipo ammette.",
  tabs: {
    label: "Lo stesso programma in tre versioni",
    works: "Compila",
    field: "Campo sbagliato",
    operator: "Operatore sbagliato",
  },
  compiler: "Cosa dice il compilatore",
  passes: "Compila, senza nessun database in esecuzione.",
  more: "Leggi la guida alle query",
};
