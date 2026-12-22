export default {
  title: "Dwa pliki. Zero kodu do synchronizacji.",
  body: "`flusso.toml` określa, skąd biorą się wiersze i\u00a0dokąd trafiają dokumenty. Każdy indeks ma swój schemat, który opisuje pojedynczy dokument. Każde pole ma zadeklarowany typ, więc cały mapping indeksu wynika z\u00a0pliku.",
  schema: "Ty piszesz schemat",
  mapping: "flusso tworzy z\u00a0niego mapping",
  hint: "Najedź na pole, żeby zobaczyć, co z\u00a0niego powstaje.",
  hintTouch: "Dotknij pola, żeby zobaczyć, co z\u00a0niego powstaje.",
  trimmed: "Znak … zastępuje ustawienia, które flusso uzupełnia samo, a\u00a0które tu pominęliśmy.",
  config: "Całe wdrożenie",
  configBody:
    "Jedno źródło, dwa sinki, jeden indeks. Kolejny sink to kilka dodatkowych linijek. Hasła zostają w\u00a0zmiennych środowiskowych, a\u00a0`flusso check --offline` sprawdza oba pliki bez bazy danych.",
  notes: {
    email: "Bez spacji na brzegach i\u00a0małymi literami, a\u00a0potem dopasowywany dokładnie, jako jedna wartość.",
    fullName: "Analizowane słowo po słowie, więc `ada` znajdzie *Ada Lovelace*.",
    orders: "Powiązana tabela, osadzona w\u00a0dokumencie jako tablica typu nested. Anulowane zamówienia są pomijane.",
    total: "W\u00a0mappingu jest double, ale dokument zachowuje wszystkie cyfry liczby decimal z\u00a0Postgresa.",
    orderCount:
      "Liczba zamówień klienta, bez anulowanych. Zawsze aktualna, gdy zamówienia dochodzą, znikają lub zmieniają status.",
  },
};
