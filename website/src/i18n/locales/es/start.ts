export default {
  title: "En marcha en *diez minutos*.",
  body: "La guía rápida levanta Postgres, OpenSearch y una tienda de ejemplo. Después cambias una fila y la buscas.",
  tabs: { label: "Instalar con", cargo: "Cargo", docker: "Docker", source: "Desde el código" },
  needs: {
    cargo: "Necesita un toolchain de Rust e instala el comando `flusso`.",
    docker: "La imagen no trae configuración: monta tu propio `flusso.toml`.",
    source: "Necesita Docker con Compose, un toolchain de Rust y `just`. Arranca la tienda de ejemplo.",
  },
  copyCommands: "Copiar los comandos",
  quickstart: "Empezar con la guía rápida",
  guidesLabel: "Guías",
  guides: {
    author: "Escribir un esquema",
    deploy: "Desplegar flusso",
    operate: "Operar en producción",
    query: "Consultar el índice",
    reference: "Buscar una clave o un flag",
  },
};
