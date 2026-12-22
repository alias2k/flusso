export default {
  title: "Dos archivos. Cero código de sincronización.",
  body: "`flusso.toml` dice de dónde salen las filas y adónde van los documentos. Un esquema por índice dice cómo es cada documento. Cada campo declara su tipo, así que el mapping entero sale del archivo.",
  schema: "Tú escribes el esquema",
  mapping: "flusso deriva el mapping",
  hint: "Pasa el cursor por un campo para ver su equivalente al otro lado.",
  hintTouch: "Toca un campo para ver su equivalente al otro lado.",
  trimmed: "Cada … representa ajustes que añade flusso y que aquí hemos omitido.",
  config: "El despliegue completo",
  configBody:
    "Un origen, dos sinks, un índice. Añadir otro sink son unas pocas líneas. Las contraseñas se quedan en el entorno, y `flusso check --offline` valida los dos archivos sin base de datos.",
  notes: {
    email: "Se guarda en minúsculas y sin espacios en los extremos, y se busca como un único valor exacto.",
    fullName: "Se analiza palabra por palabra: `ada` encuentra *Ada Lovelace*.",
    orders: "Una tabla relacionada, integrada como array anidado. Los pedidos cancelados se quedan fuera.",
    total: "El mapping dice double, pero el documento conserva todos los dígitos del decimal de Postgres.",
    orderCount:
      "Cuántos pedidos tiene el cliente, sin contar los cancelados. Se mantiene correcto cuando un pedido se crea, se borra o cambia de estado.",
  },
};
