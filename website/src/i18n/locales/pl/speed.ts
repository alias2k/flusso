export default {
  title: "*Szybko*. A\u00a0benchmarki pilnują, żeby tak zostało.",
  body: "flusso jest napisane w\u00a0Ruście. Buduje kilka dokumentów naraz i\u00a0do każdego sinka wysyła kilka zapisów jednocześnie. Oto, co z\u00a0tego wychodzi.",
  units: { latency: "ms", memory: "MiB" },
  latency: "od commitu w\u00a0Postgresie do chwili, gdy dokument da się wyszukać, dla połowy wszystkich zmian",
  backfill: "dokumentów na sekundę przy pierwszym wypełnianiu indeksu",
  burst: "zmian na sekundę, gdy przychodzi ich dużo naraz",
  memory: "pamięci w\u00a0szczytowym momencie",
  caption:
    "Mediany z\u00a0ostatnich 30\u00a0przebiegów naszego benchmarku referencyjnego, stan na 18\u00a0grudnia 2026: trzy indeksy i\u00a0jeden sink OpenSearch, a\u00a0Postgres, OpenSearch i\u00a0flusso dzielą jeden 4-rdzeniowy runner GitHuba. Przy 20\u00a0zmianach na sekundę 99\u00a0na 100\u00a0dało się wyszukać w\u00a0ciągu 217\u00a0ms. Patrz na trend, a\u00a0wydajność zmierz u\u00a0siebie.",
  history: "Zobacz wszystkie przebiegi",
};
