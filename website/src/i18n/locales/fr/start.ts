export default {
  title: "Ça tourne en *dix minutes*.",
  body: "Le guide de démarrage rapide lance Postgres, OpenSearch et une boutique d’exemple. À vous ensuite de modifier une ligne et de la retrouver par la recherche.",
  tabs: { label: "Installer avec", cargo: "Cargo", docker: "Docker", source: "Depuis les sources" },
  needs: {
    cargo: "Nécessite une toolchain Rust. Installe la commande `flusso`.",
    docker: "L’image ne contient aucune configuration\u202f: montez votre propre `flusso.toml`.",
    source: "Nécessite Docker avec Compose, une toolchain Rust et `just`. Lance la boutique d’exemple.",
  },
  copyCommands: "Copier les commandes",
  quickstart: "Démarrage rapide",
  guidesLabel: "Guides",
  guides: {
    author: "Écrire un schéma",
    deploy: "Déployer flusso",
    operate: "L’exploiter en production",
    query: "Interroger l’index",
    reference: "Chercher une clé ou une option",
  },
};
