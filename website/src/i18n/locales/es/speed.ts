export default {
  title: "*Rápido*, y\u00a0medido para que siga siéndolo.",
  body: "flusso está escrito en Rust. Construye varios documentos a la vez y envía a cada sink varias escrituras en paralelo. Este es el resultado.",
  units: { latency: "ms", memory: "MiB" },
  latency: "desde el commit en Postgres hasta que el documento aparece en las búsquedas, en la mitad de los cambios",
  backfill: "documentos cargados por segundo al llenar un índice por primera vez",
  burst: "cambios procesados por segundo cuando llegan muchos de golpe",
  memory: "de memoria en el pico de uso",
  caption:
    "Medianas de las últimas 30 ejecuciones de nuestro benchmark de referencia, hasta el 18 de diciembre de 2026. Son tres índices y un sink de OpenSearch, con Postgres, OpenSearch y flusso en un mismo runner de GitHub de 4\u00a0núcleos. Con 20\u00a0cambios por segundo, 99 de cada 100 aparecieron en las búsquedas en menos de 217\u00a0ms. Toma las cifras como una tendencia y mide en tu propio entorno.",
  history: "Ver todas las ejecuciones",
};
