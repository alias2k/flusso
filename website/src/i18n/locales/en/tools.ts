export default {
  // The no-break spaces keep each instruction on one line.
  title: "Draw\u00a0it, watch\u00a0it, ship\u00a0it.",
  designer: {
    title: "Draw the schema",
    body: "The designer reads your database, lets you connect tables on a canvas, and writes the same files you'd write by hand. It keeps your comments, and says so before saving if one can't stay.",
    alt: "The flusso designer with the users index open: the users table joined to account, profile and addresses on a canvas, and a panel that sets how orderCount counts orders.",
    link: "Design visually",
  },
  dashboard: {
    title: "Watch it run",
    body: "One page for every flusso you run: which index is behind, by how much, and what is holding it. It comes with the next release.",
    alt: "The flusso dashboard for a healthy deployment, with charts of throughput, changes in flight, slot lag and flush latency.",
    link: "Read about the dashboard",
  },
  ship: {
    title: "Ship it your way",
    body: "Run a single binary, a container image or a Helm chart. Prometheus metrics and OpenTelemetry are built in.",
    links: "Ways to run flusso",
    docker: "Run it with Docker",
    helm: "Install the Helm chart",
    metrics: "See the metrics",
  },
};
