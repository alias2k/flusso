export default {
  title: "Każdy sink w\u00a0swoim tempie. *Nic nie ginie.*",
  body: "Każdy dokument powstaje raz i\u00a0trafia do wszystkich sinków, a\u00a0każdy sink zapisuje niezależnie. Gdy jeden stanie, jego dokumenty czekają w\u00a0pamięci, a\u00a0pozostałe sinki zapisują dalej, dopóki ta pamięć się nie zapełni. Slot replikacji czeka na najwolniejszy, więc po awarii zmiana może zostać zapisana drugi raz, ale nigdy nie zostanie pominięta.",
  drawing:
    "Zmiany z\u00a0trzech tabel w\u00a0Postgresie spotykają się w\u00a0jednym punkcie, w\u00a0którym każdy dokument jest budowany raz. Stamtąd trzy tory prowadzą te same dokumenty do trzech sinków. Gdy sink jest zatrzymany, jego dokumenty gromadzą się przed nim, a\u00a0na pozostałych torach ruch trwa.",
  build: "Jeden build",
  sinks: {
    primary: { name: "OpenSearch", note: "Klaster, z\u00a0którego korzysta wyszukiwarka" },
    backup: { name: "OpenSearch (drugi\u00a0klaster)", note: "Kopia zapasowa, aktualizowana na bieżąco" },
    stdout: { name: "stdout", note: "JSON, który przekierujesz, dokąd chcesz" },
  },
  stop: "Zatrzymaj",
  start: "Wznów",
  stopNamed: "Zatrzymaj {sink}",
  startNamed: "Wznów {sink}",
  landed: "Zapisane",
  waiting: "Oczekujące",
  read: "Ostatnia odczytana zmiana",
  confirmed: "Slot potwierdzony do",
  state: {
    flowing: "Wszystkie sinki nadążają, a\u00a0slot jest tuż za nimi.",
    stopped: "Slot czeka na {sink}. Działające sinki zapisują dalej.",
    draining: "{sink} nadrabia zaległości partiami, a\u00a0slot przesuwa się za nim.",
    allStopped: "Wszystkie sinki są zatrzymane, więc slot stoi w\u00a0miejscu.",
  },
  points: {
    fenceTitle: "Odczyt własnych zapisów",
    fence:
      "Zrób commit i\u00a0poproś flusso, żeby poczekało, aż zmiana będzie widoczna w\u00a0wyszukiwaniu. Bez sleepów i\u00a0zgadywania.",
    fenceLink: "Jak poczekać na commit",
    seedTitle: "Pierwsze ładowanie da się wznowić",
    seed: "Gdy flusso kopiuje istniejące wiersze, zapisuje, dokąd dotarło. Po restarcie zaczyna od tego miejsca.",
    seedLink: "Jak indeks wypełnia się po raz pierwszy",
    reindexTitle: "Reindeksacja bez przestoju",
    reindex: "Nowy indeks powstaje obok działającego, a\u00a0potem alias przełącza się na niego w\u00a0jednym kroku.",
    reindexLink: "Jak reindeksować",
  },
};
