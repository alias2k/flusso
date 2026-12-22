export default {
  title: "Queries, die beim *Kompilieren* scheitern, nicht\u00a0erst in\u00a0Produktion.",
  body: "`flusso-query` liest dasselbe Schema, aus dem dein Index gebaut wurde. Deine Rust-Structs werden beim Kompilieren dagegen geprüft, und jedes Feld bietet nur die Operatoren an, die sein Typ unterstützt.",
  tabs: {
    label: "Dasselbe Programm in drei Varianten",
    works: "Kompiliert",
    field: "Falsches Feld",
    operator: "Falscher Operator",
  },
  compiler: "Das sagt der Compiler",
  passes: "Kompiliert, ganz ohne laufende Datenbank.",
  more: "Zum Query-Guide",
};
