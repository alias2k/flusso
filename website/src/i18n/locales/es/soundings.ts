export default {
  title: "*Rápido*, y medido para que siga siéndolo.",
  body: "flusso está escrito en Rust, construye varios documentos a la vez y escribe en todos los sinks en paralelo. Este es el resultado.",
  units: { latency: "ms", memory: "MiB" },
  latency: "desde el commit en Postgres hasta que el documento aparece en las búsquedas",
  backfill: "documentos cargados por segundo al llenar un índice por primera vez",
  burst: "cambios procesados por segundo cuando llegan muchos de golpe",
  memory: "de memoria en el pico de uso",
  caption:
    "Medianas de las últimas 30 ejecuciones de nuestro benchmark de referencia, hasta el 18 de diciembre de 2026. Mantiene tres índices al día, con Postgres, OpenSearch y flusso en un mismo runner de GitHub de 4\u00a0núcleos. Toma las cifras como una tendencia y mide en tu propio entorno.",
  history: "Ver todas las ejecuciones",
};
