export default {
  title: "Two files. No sync code.",
  body: "`flusso.toml` says where rows come from and where documents go. A schema per index says what one document looks like. Every field declares its type, so the whole index mapping follows from the file.",
  schema: "You write the schema",
  mapping: "flusso derives the mapping",
  hint: "Point at a field to follow it across.",
  hintTouch: "Tap a field to follow it across.",
  trimmed: "Each … stands for settings flusso fills in and we left out here.",
  config: "The whole deployment",
  configBody:
    "One source, two sinks, one index. Another sink is a few more lines. The passwords stay in the environment, and `flusso check --offline` validates both files with no database.",
  notes: {
    email: "Trimmed and lowercased on the way in, then matched as one exact value.",
    fullName: "Analysed word by word, so `ada` finds *Ada Lovelace*.",
    orders: "A related table, folded in as a nested array. Cancelled orders stay out.",
    total: "The mapping says double, but the document keeps every digit of the Postgres decimal.",
    orderCount:
      "How many orders the customer has, cancelled ones left out. It stays right as orders come, go or change status.",
  },
};
