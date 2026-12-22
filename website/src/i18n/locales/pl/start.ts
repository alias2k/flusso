export default {
  title: "Uruchomisz w\u00a0*dziesięć minut*.",
  body: "Quickstart stawia Postgresa, OpenSearch i\u00a0przykładowy sklep. Potem zmieniasz wiersz i\u00a0znajdujesz go w\u00a0wyszukiwarce.",
  tabs: { label: "Sposób instalacji", cargo: "Cargo", docker: "Docker", source: "Ze źródeł" },
  needs: {
    cargo: "Wymaga toolchaina Rusta. Instaluje polecenie `flusso`.",
    docker: "Obraz nie zawiera konfiguracji: zamontuj własny `flusso.toml`.",
    source: "Wymaga Dockera z\u00a0Compose, toolchaina Rusta i\u00a0`just`. Uruchamia przykładowy sklep.",
  },
  copyCommands: "Kopiuj polecenia",
  quickstart: "Zacznij od quickstartu",
  guidesLabel: "Przewodniki",
  guides: {
    author: "Napisz schemat",
    deploy: "Wdróż",
    operate: "Utrzymuj na produkcji",
    query: "Odpytuj indeks",
    reference: "Sprawdź klucz lub flagę",
  },
};
