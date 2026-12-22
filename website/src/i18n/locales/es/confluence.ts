export default {
  title: "Cambia una fila. Solo se *mueven* sus documentos.",
  body: "Un documento no es una fila. Aquí es un cliente con sus pedidos, su dirección y sus totales. Cuando cambia una fila, flusso busca los documentos que dependen de ella y reconstruye cada uno una sola vez. Ese mismo resultado va a todos los sinks.",
  try: "Haz commit de un cambio",
  tables: { label: "Tablas de Postgres", unread: "Ningún documento lee la columna `note`." },
  documents: { label: "Documentos, construidos al cambiar una fila" },
  sinks: {
    label: "Sinks: todos reciben lo mismo",
    primary: { name: "OpenSearch", note: "clúster principal" },
    backup: { name: "OpenSearch", note: "segundo clúster" },
    stdout: { name: "stdout", note: "líneas JSON" },
  },
  actions: {
    pay: "Subir el total del pedido 11",
    insert: "Añadir un pedido para Grace",
    move: "Pasar el pedido 12 de Grace a Ada",
    moveBack: "Devolver el pedido 12 a Grace",
    remove: "Borrar el pedido 10",
    rename: "Cambiar el nombre de Ada",
    relocate: "Mudar a Grace a otra ciudad",
    unread: "Cambiar una columna que ningún documento lee",
  },
  outcome: {
    idle: "Elige un cambio y mira a qué documentos llega y adónde van.",
    one: "1 documento, {documents}, construido una sola vez y enviado a 3 sinks.",
    moved:
      "2 documentos, construidos una sola vez cada uno y enviados a 3 sinks: el que pierde el pedido y el que lo recibe.",
    none: "No se construye ni se envía nada. Ningún documento lee esa columna.",
    reset: "Todas las tablas vuelven a estar como al principio.",
  },
  reset: "Empezar de nuevo",
};
