export default {
  title: "Running in *ten minutes*.",
  body: "The quickstart brings up Postgres, OpenSearch and a sample store, then lets you change a row and search for it.",
  tabs: { label: "Install with", cargo: "Cargo", docker: "Docker", source: "From source" },
  needs: {
    cargo: "Needs a Rust toolchain. Installs the `flusso` command.",
    docker: "The image holds no config: mount your own `flusso.toml`.",
    source: "Needs Docker with Compose, a Rust toolchain and `just`. Runs the sample store.",
  },
  copyCommands: "Copy commands",
  quickstart: "Start the quickstart",
  guidesLabel: "Guides",
  guides: {
    author: "Write a schema",
    deploy: "Deploy it",
    operate: "Run it in production",
    query: "Query the index",
    reference: "Look up a key or flag",
  },
};
