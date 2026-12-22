export default {
  title: "Cada sink a su ritmo. *Nada se pierde.*",
  body: "Cada documento se construye una sola vez y se envía a todos los sinks, y cada sink escribe por su cuenta. Si uno se detiene, sus documentos esperan en memoria y los demás siguen escribiendo hasta que esa memoria se llena. El slot de replicación espera al más lento: tras una caída, puede que algún cambio se escriba otra vez, pero nunca se omite ninguno.",
  drawing:
    "Los cambios de tres tablas de Postgres llegan a un mismo punto, donde cada documento se construye una sola vez. De ahí salen tres carriles que llevan los mismos documentos a tres sinks. Cuando un sink se para, sus documentos se acumulan delante de él mientras los otros carriles siguen avanzando.",
  build: "Construido una vez",
  sinks: {
    primary: { name: "OpenSearch", note: "El clúster que atiende tus búsquedas" },
    backup: { name: "OpenSearch (segundo clúster)", note: "Una copia de respaldo, siempre al día" },
    stdout: { name: "stdout", note: "JSON para enviarlo adonde quieras" },
  },
  stop: "Parar",
  start: "Reanudar",
  stopNamed: "Parar {sink}",
  startNamed: "Reanudar {sink}",
  landed: "Entregados",
  waiting: "En espera",
  read: "Último cambio leído",
  confirmed: "Slot confirmado en",
  state: {
    flowing: "Todos los sinks van al día y el slot los sigue de cerca.",
    stopped: "El slot espera a {sink}. Los sinks en marcha siguen escribiendo.",
    draining: "{sink} se pone al día por lotes y el slot va detrás.",
    allStopped: "Todos los sinks están parados, así que el slot no se mueve.",
  },
  points: {
    fenceTitle: "Lee lo que acabas de escribir",
    fence: "Haz commit y pídele a flusso que espere hasta que aparezca en las búsquedas. Sin sleeps ni suposiciones.",
    fenceLink: "Cómo esperar a un commit",
    seedTitle: "La carga inicial sigue donde se quedó",
    seed: "Mientras copia las filas que ya tienes, flusso anota por dónde va. Si se reinicia, continúa desde ahí.",
    seedLink: "Cómo se llena un índice por primera vez",
    reindexTitle: "Reindexa sin parar las búsquedas",
    reindex:
      "El índice nuevo se construye junto al que está en uso y, al terminar, un alias pasa a él en un solo paso.",
    reindexLink: "Cómo reindexar",
  },
};
