export default {
  title: "Jedno źródło. Każdy sink *na żywo*.",
  lede: "flusso śledzi każdą zmianę w\u00a0Postgresie, buduje od nowa dokumenty, których ona dotyczy, i\u00a0od razu wysyła je do wszystkich sinków. Ty opisujesz dokumenty w\u00a0YAML-u. Kodu do synchronizacji nie piszesz wcale.",
  start: "Zacznij od quickstartu",
  how: "Zobacz, jak to działa",
  stream: {
    label:
      "Animacja pokazująca dane w\u00a0ruchu. Zmiany z\u00a0trzech tabel w\u00a0Postgresie łączą się w\u00a0dokumenty, a\u00a0każdy dokument trafia do trzech sinków.",
    documents: "Dokumenty budowane po zmianie wiersza",
    sinks: { search: "OpenSearch", backup: "OpenSearch (drugi\u00a0klaster)", pipe: "stdout, np. do kolejki" },
    hold: "Wstrzymaj ten sink",
    release: "Wznów ten sink",
    commit: "Zatwierdź zmianę",
    hint: "Wstrzymaj któryś sink po prawej. Jego dokumenty poczekają, a\u00a0pozostałe sinki będą działać dalej.",
    pause: "Zatrzymaj animację",
    play: "Włącz animację",
  },
};
