export default {
  title: "Queries that fail at *compile time*, not in production.",
  body: "`flusso-query` reads the same schema your index was built from. Your Rust structs are checked against it as they compile, and each field offers only the operators its type supports.",
  tabs: { label: "The same program, three ways", works: "Compiles", field: "Wrong field", operator: "Wrong operator" },
  compiler: "What the compiler says",
  passes: "Compiles, with no database running.",
  more: "Read the query guide",
};
