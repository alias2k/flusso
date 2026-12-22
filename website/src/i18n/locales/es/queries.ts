export default {
  title: "Consultas que fallan *al\u00a0compilar*, no en producción.",
  body: "`flusso-query` lee el mismo esquema con el que se construyó tu índice. Al compilar, tus structs de Rust se validan contra él, y cada campo ofrece solo los operadores que admite su tipo.",
  tabs: {
    label: "El mismo programa, en tres versiones",
    works: "Compila",
    field: "Campo incorrecto",
    operator: "Operador incorrecto",
  },
  compiler: "Lo que dice el compilador",
  passes: "Compila, sin ninguna base de datos en marcha.",
  more: "Leer la guía de consultas",
};
