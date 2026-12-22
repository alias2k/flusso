export default {
  title: "Un origen. Todos los sinks, *al instante*.",
  lede: "flusso sigue cada cambio en Postgres, reconstruye los documentos afectados y los envía al momento a todos tus sinks. Tú describes los documentos en YAML y te ahorras el código de sincronización.",
  start: "Empezar con la guía rápida",
  how: "Ver cómo funciona",
  stream: {
    label:
      "Animación de datos en movimiento. Los cambios de tres tablas de Postgres se juntan en documentos, y los documentos se reparten entre tres sinks.",
    documents: "Documentos, construidos al cambiar las filas",
    sinks: { search: "OpenSearch", backup: "OpenSearch (segundo clúster)", pipe: "stdout, hacia tu bus" },
    hold: "Pausar este sink",
    release: "Reanudar este sink",
    commit: "Hacer commit de un cambio",
    hint: "Pausa un sink de la derecha: sus documentos lo esperan y los demás siguen a lo suyo.",
    pause: "Detener la animación",
    play: "Reproducir la animación",
  },
};
