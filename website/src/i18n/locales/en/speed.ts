export default {
  title: "*Fast*, and measured to stay that way.",
  body: "flusso is written in Rust. It builds several documents at once and sends each sink several writes at once. This is what that adds up to.",
  units: { latency: "ms", memory: "MiB" },
  latency: "from a commit in Postgres to a document you can search, for half of all changes",
  backfill: "documents loaded per second when an index is first filled",
  burst: "changes worked through per second when many arrive at once",
  memory: "of memory at the peak",
  caption:
    "Medians of the last 30 runs of our reference benchmark, up to 18 December 2026: three indexes and one OpenSearch sink, with Postgres, OpenSearch and flusso sharing a 4-core GitHub runner. At 20 changes a second, 99 in 100 were searchable within 217 ms. Read the numbers as a trend and measure your own.",
  history: "See every run",
};
