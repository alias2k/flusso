export default {
  title: "Des requêtes qui échouent *à la compilation*, pas en production.",
  body: "`flusso-query` lit le schéma dont votre index est issu et vérifie, dès la compilation, que vos structs Rust y correspondent. Chaque champ ne propose que les opérateurs que son type accepte.",
  tabs: {
    label: "Le même programme, en trois versions",
    works: "Ça compile",
    field: "Mauvais champ",
    operator: "Mauvais opérateur",
  },
  compiler: "Ce que dit le compilateur",
  passes: "Ça compile, sans base de données à lancer.",
  more: "Lire le guide des requêtes",
};
