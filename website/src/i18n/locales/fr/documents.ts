export default {
  title: "Modifiez une ligne. Seuls ses documents *changent*.",
  body: "Un document n’est pas une ligne. Ici, c’est un client avec ses commandes, son adresse et les totaux qui en découlent. Quand une ligne change, flusso retrouve les documents qui la lisent et reconstruit chacun d’eux une seule fois. Le résultat part vers tous les sinks.",
  try: "Commiter un changement",
  tables: { label: "Tables Postgres", unread: "Aucun document ne lit la colonne `note`." },
  documents: { label: "Documents, construits quand une ligne change" },
  sinks: {
    label: "Sinks, qui reçoivent tous le même document",
    primary: { name: "OpenSearch", note: "cluster principal" },
    backup: { name: "OpenSearch", note: "second cluster" },
    stdout: { name: "stdout", note: "lignes JSON" },
  },
  actions: {
    pay: "Augmenter le total de la commande\u00a011",
    insert: "Ajouter une commande pour Grace",
    move: "Passer la commande\u00a012 de Grace à Ada",
    moveBack: "Rendre la commande\u00a012 à Grace",
    remove: "Supprimer la commande\u00a010",
    rename: "Renommer Ada",
    relocate: "Faire déménager Grace",
    unread: "Modifier une colonne qu’aucun document ne lit",
  },
  outcome: {
    idle: "Choisissez un changement pour voir quels documents il touche et où ils partent.",
    one: "1\u00a0document construit une seule fois et envoyé à 3\u00a0sinks\u202f: {documents}.",
    moved:
      "2\u00a0documents construits une seule fois chacun et envoyés à 3\u00a0sinks\u202f: celui que la commande a quitté et celui qu’elle a rejoint.",
    none: "Rien à construire, rien à envoyer. Aucun document ne lit cette colonne.",
    reset: "Toutes les tables sont revenues à leur état de départ.",
  },
  reset: "Recommencer",
};
