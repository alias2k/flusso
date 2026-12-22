export default {
  title: "Une source. Tous vos sinks, *en direct*.",
  lede: "flusso suit chaque changement dans Postgres, reconstruit les documents concernés et les diffuse aussitôt vers tous vos sinks. Vous décrivez les documents en YAML, sans écrire une ligne de code de synchro.",
  start: "Démarrage rapide",
  how: "Voir comment ça marche",
  stream: {
    label:
      "Animation de données en mouvement. Les changements de trois tables Postgres se rejoignent pour former des documents, qui partent ensuite vers trois sinks.",
    documents: "Documents, construits quand une ligne change",
    sinks: { search: "OpenSearch", backup: "OpenSearch (second cluster)", pipe: "stdout, vers votre bus" },
    hold: "Mettre ce sink en pause",
    release: "Relancer ce sink",
    commit: "Commiter un changement",
    hint: "Mettez un sink en pause, à droite. Ses documents l’attendent et les autres continuent.",
    pause: "Arrêter l’animation",
    play: "Lancer l’animation",
  },
};
