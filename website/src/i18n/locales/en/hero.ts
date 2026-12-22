export default {
  title: "One source. Every sink, *live*.",
  lede: "flusso follows every change in Postgres, rebuilds the documents it touches, and streams them to all your sinks as it happens. You describe the documents in YAML. There is no sync code to write.",
  start: "Start the quickstart",
  how: "See how it works",
  stream: {
    label:
      "An animation of data in motion. Changes from three Postgres tables run together into documents, and the documents fan out to three sinks.",
    documents: "Documents, built as rows change",
    sinks: { search: "OpenSearch", backup: "OpenSearch, second cluster", pipe: "stdout, to your bus" },
    hold: "Pause this sink",
    release: "Resume this sink",
    commit: "Commit a change",
    hint: "Pause a sink on the right. Its documents wait for it, and the others keep going.",
    pause: "Stop the motion",
    play: "Start the motion",
  },
};
