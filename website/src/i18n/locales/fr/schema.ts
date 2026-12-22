export default {
  title: "Deux fichiers. Aucun code de synchro.",
  body: "`flusso.toml` indique d’où viennent les lignes et où vont les documents. Un schéma par index décrit à quoi ressemble un document. Chaque champ déclare son type\u202f: tout le mapping de l’index découle du fichier.",
  schema: "Vous écrivez le schéma",
  mapping: "flusso en déduit le mapping",
  hint: "Survolez un champ pour le suivre de l’autre côté.",
  hintTouch: "Touchez un champ pour le suivre de l’autre côté.",
  trimmed: "Chaque … remplace des réglages que flusso renseigne et que nous avons omis ici.",
  config: "Tout le déploiement",
  configBody:
    "Une source, deux sinks, un index. Quelques lignes suffisent pour en ajouter un autre. Les mots de passe restent dans l’environnement, et `flusso check --offline` valide les deux fichiers sans base de données.",
  notes: {
    email: "Espaces retirés aux deux bouts, passage en minuscules, puis recherche sur la valeur exacte.",
    fullName: "Analysé mot par mot\u202f: `ada` trouve *Ada Lovelace*.",
    orders: "Une table liée, imbriquée dans le document sous forme de tableau. Les commandes annulées n’y entrent pas.",
    total: "Le mapping indique double, mais le document garde tous les chiffres du decimal de Postgres.",
    orderCount:
      "Le nombre de commandes du client, sans compter les annulées. Il reste juste quand des commandes arrivent, disparaissent ou changent de statut.",
  },
};
