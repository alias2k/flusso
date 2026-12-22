export default {
  title: "*Rapide*, et mesuré pour le rester.",
  body: "flusso est développé en Rust, construit plusieurs documents à la fois et mène plusieurs écritures de front vers chaque sink. Voici ce que ça donne.",
  units: { latency: "ms", memory: "Mio" },
  latency: "entre un commit dans Postgres et un document trouvable par la recherche, pour la moitié des changements",
  backfill: "documents chargés par seconde au premier remplissage d’un index",
  burst: "changements traités par seconde quand ils arrivent en rafale",
  memory: "de mémoire au pic",
  caption:
    "Médianes des 30 dernières exécutions de notre benchmark de référence, jusqu’au 18\u00a0décembre 2026\u202f: trois index et un seul sink OpenSearch, avec Postgres, OpenSearch et flusso sur un même runner GitHub à 4 cœurs. À 20 changements par seconde, 99 sur 100 étaient trouvables en 217\u00a0ms au plus. Prenez ces chiffres comme une tendance et faites vos propres mesures.",
  history: "Voir toutes les exécutions",
};
