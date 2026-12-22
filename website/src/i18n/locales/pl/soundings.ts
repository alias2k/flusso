export default {
  title: "*Szybko*. Pilnują tego benchmarki.",
  body: "flusso jest napisane w\u00a0Ruście, buduje kilka dokumentów naraz i\u00a0zapisuje do wszystkich sinków równolegle. Oto, co z\u00a0tego wychodzi.",
  units: { latency: "ms", memory: "MiB" },
  latency: "od commitu w\u00a0Postgresie do chwili, gdy dokument da się wyszukać",
  backfill: "dokumentów na sekundę przy pierwszym wypełnianiu indeksu",
  burst: "zmian na sekundę, gdy przychodzi ich dużo naraz",
  memory: "pamięci w\u00a0szczytowym momencie",
  caption:
    "Mediany z\u00a0ostatnich 30\u00a0przebiegów naszego benchmarku referencyjnego, stan na 18\u00a0grudnia 2026. flusso aktualizuje w\u00a0nim na bieżąco trzy indeksy, a\u00a0Postgres, OpenSearch i\u00a0flusso dzielą jeden 4-rdzeniowy runner GitHuba. Patrz na trend, a\u00a0wydajność zmierz u\u00a0siebie.",
  history: "Zobacz wszystkie przebiegi",
};
