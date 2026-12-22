export default {
  title: "Chaque sink à son rythme. *Rien ne se perd.*",
  body: "Chaque document est construit une seule fois, puis envoyé à tous les sinks, qui écrivent chacun de leur côté. Si l’un s’arrête, ses documents attendent en mémoire et les autres continuent d’écrire, tant que cette mémoire n’est pas pleine. Le slot de réplication attend le plus lent\u202f: après un crash, un changement peut donc être écrit une seconde fois, mais il n’est jamais sauté.",
  drawing:
    "Les changements de trois tables Postgres se rejoignent en un point, où chaque document est construit une seule fois. De là, trois voies portent les mêmes documents vers trois sinks. Quand un sink est arrêté, ses documents s’accumulent devant lui pendant que les autres voies continuent d’avancer.",
  build: "Construit une fois",
  sinks: {
    primary: { name: "OpenSearch", note: "Le cluster que votre recherche interroge" },
    backup: { name: "OpenSearch (second\u00a0cluster)", note: "Une copie toujours à jour, gardée en secours" },
    stdout: { name: "stdout", note: "Du JSON à rediriger où vous voulez" },
  },
  stop: "Arrêter",
  start: "Relancer",
  stopNamed: "Arrêter {sink}",
  startNamed: "Relancer {sink}",
  landed: "Écrits",
  waiting: "En attente",
  read: "Dernier changement lu",
  confirmed: "Slot confirmé à",
  state: {
    flowing: "Tous les sinks tiennent le rythme, et le slot suit de près.",
    stopped: "Le slot attend {sink}. Les sinks en marche continuent d’écrire.",
    draining: "{sink} rattrape son retard par lots, et le slot suit.",
    allStopped: "Tous les sinks sont arrêtés\u202f: le slot reste où il est.",
  },
  points: {
    fenceTitle: "Relisez vos propres écritures",
    fence:
      "Commitez, puis demandez à flusso d’attendre que la recherche voie le changement. Fini les sleep posés au hasard.",
    fenceLink: "Comment attendre un commit",
    seedTitle: "Le premier chargement reprend là\u00a0où\u00a0il\u00a0s’est\u00a0arrêté",
    seed: "Pendant qu’il copie vos lignes existantes, flusso note où il en est. Après un redémarrage, il repart de là.",
    seedLink: "Comment se passe le premier chargement",
    reindexTitle: "Réindexez sans interruption",
    reindex: "Le nouvel index se construit à côté de celui en service, puis un alias bascule dessus d’un seul coup.",
    reindexLink: "Comment réindexer",
  },
};
