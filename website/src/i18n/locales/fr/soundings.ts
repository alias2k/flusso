export default {
  title: "*Rapide*, et mesuré pour le rester.",
  body: "flusso est développé en Rust, construit plusieurs documents à la fois et alimente tous les sinks en parallèle. Voici ce que ça donne.",
  units: { latency: "ms", memory: "Mio" },
  latency: "entre un commit dans Postgres et un document visible dans la recherche",
  backfill: "documents chargés par seconde au premier remplissage d’un index",
  burst: "changements traités par seconde quand ils arrivent en rafale",
  memory: "de mémoire au pic",
  caption:
    "Médianes des 30\u00a0dernières exécutions de notre benchmark de référence, jusqu’au\u00a018\u00a0décembre\u00a02026. Il tient trois index à jour, avec Postgres, OpenSearch et flusso sur un même runner GitHub à 4\u00a0cœurs. Prenez ces chiffres comme une tendance et faites vos propres mesures.",
  history: "Voir toutes les exécutions",
};
