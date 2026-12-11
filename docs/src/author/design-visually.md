# Design a schema visually

Open the designer on a live database, build an index from its tables on a node-graph canvas, preview the document it produces, and save clean `*.schema.yml` and `flusso.toml` files.

## When to use this

You'd rather pick tables and columns than type the grammar, or you want a sample document from real data before committing to a shape. The designer is a view over the files, not a separate model: what it saves is what `flusso check` and `flusso run` read. A save writes your edit into the existing file, so hand-written comments and layout stay; see [what a save keeps](designer-reference.md#what-a-save-keeps).

## Open the designer

Run it in the folder that holds your `flusso.toml`. No `flusso.toml` yet? An empty project opens, and the first save creates it.

### On your machine

```sh
cargo install flusso-design
flusso-design
```

A browser tab opens at `http://127.0.0.1:7700`. Ctrl-C stops it.

No Rust toolchain? On Linux and macOS, install the prebuilt program instead (on Windows, take the `.zip` from the [releases page](https://github.com/alias2k/flusso/releases/latest)):

```sh
curl --proto '=https' --tlsv1.2 -LsSf \
  https://github.com/alias2k/flusso/releases/latest/download/flusso-design-installer.sh | sh
```

### With Docker

```sh
docker run --rm -p 127.0.0.1:7700:7700 \
  -v "$PWD:/config" --user "$(id -u):$(id -g)" \
  -v my-project-design:/state \
  -e FLUSSO_DESIGN_PASSWORD=pick-a-password \
  alias2k/flusso-design:latest
```

Open `http://localhost:7700` and log in as `admin` with that password. What each line is for: [Image](../reference/flusso-design.md#image).

**Reach your database.** In a container, `localhost` is the container itself, so a connection URL that names it finds nothing:

| Postgres runs | Add to the command |
| --- | --- |
| on this machine, under Docker Desktop | `-e SOURCE_POSTGRES_CONNECTION_URL=postgres://user:password@host.docker.internal:5432/app` |
| on this machine, under Linux | `--network host -e FLUSSO_DESIGN_ADDRESS=127.0.0.1:7700`, in place of `-p` and the password: the container then sees the machine's `localhost`, and only this machine reaches the designer |
| in another container | `--network <its network>`, and `-e SOURCE_POSTGRES_CONNECTION_URL=…` with the container's name as the host |
| anywhere else | nothing |

The variable replaces a URL written in `flusso.toml`. If the file says `connection_url = { env = "PG_URL" }`, pass `PG_URL` instead.

### On a remote machine

Start it there with `flusso-design --no-open`, and forward its port from yours:

```sh
ssh -N -L 7700:localhost:7700 you@the-machine
```

Then open `http://localhost:7700`. Nothing is exposed, so there's no password to set. To let others reach it instead, see [Over a network](../reference/flusso-design.md#over-a-network).

## Steps

1. **Check the connection.** The top bar shows a DB chip: **DB connected** or **DB offline**. Offline, editing and saving still work; column pickers, suggested types, and validation don't. In a new project, set the source under **Deployment** in the sidebar, then click the chip to connect.

2. **Create an index.** In the sidebar, **New index**: name it, pick its root table from the catalog, then choose the directory and file name for its schema. The canvas shows one node, the root, listing the table's columns.

3. **Include columns.** Check a column to include it. Each included column shows its required state: a muted `*` means required and the column is `NOT NULL`; an accent `*` means required over a nullable column; `=` means a default is set. Shift-click a checkbox to range-select; the funnel filters wide tables; **include all** / **clear all** do the lot.

4. **Shape a field in the inspector.** Click a column row. The inspector reads source to document: **From the database** states the column, SQL type, and nullability; a bridge line spells out the rule (`NOT NULL → required by default`); **In the document** holds the name, flusso type, transforms, required, and default. Rename chips offer the column as-is, its camelCase, or a join's singular. The type shows a **suggested** chip only when your pick diverges from what the SQL type implies.

5. **Fold a related table in.** On a node, **+ join** lists the foreign keys pointing to and from its table. Pick one and the verb is inferred from the key's direction (`belongs_to`, `has_one`, `has_many`, or `many_to_many` through a detected junction); a child node appears, connected by an edge. Aggregates, `geo`, `map`, `custom`, and `constant` come from **+ field** and land on the node as leaf fields.

6. **Preview.** The **Preview** panel has three tabs. **YAML** is the file that would be written. **Mapping** is the derived OpenSearch mapping, the same `flusso show mapping` prints. **Sample** builds a document from one live row, exactly what the sink would write, or synthesizes example data when the table is empty.

7. **Validate.** **Validate** checks every field's column, type, and nullability, and every table and column a relation names, against the database and highlights offending fields on the canvas with the message on hover.

8. **Save.** **Save** (or `⌘/Ctrl+S`) opens a review of every file that would change, grouped by folder and tagged as a write, a move, or a new file. Uncheck a file to leave it alone; `flusso.toml` and the files of a new, renamed or moved index go together. Every check runs before anything is written ([what a save refuses](designer-reference.md#what-a-save-refuses)).

## Options and variations

- **Edit the deployment too.** The sidebar's **Deployment** panel edits the source connection and TLS, the sinks and their index tuning, the index prefix, `on_error`, and the server addresses.
- **Code mode** swaps the canvas for a YAML editor over the same index, with problems, folding, optional auto-format, and VIM keybindings. Edits sync into the project as you type.
- **The command palette** (`⌘/Ctrl+K`) searches actions, indexes, fields, tables and columns, and settings; on-screen results rank first.
- **Undo and redo** (`⌘/Ctrl+Z`, `⇧⌘Z`) cover the whole document. An unsaved dot marks each dirty index and the app warns before you navigate away.
- **Light or dark, English or Italian**, both remembered in your browser.

- **In flusso's own repository**, `just design` opens it on the dev stack. So does `docker compose --profile design up -d --build design`, built as a container, at `http://localhost:7701` (`admin` / `flusso`).

The full control list is in [Designer reference](designer-reference.md).

## Related

- [Your first schema](first-schema.md) for the same job by hand.
- [flusso-design](../reference/flusso-design.md) for its flags, login and image.
- [Schema top-level keys](../reference/schema-top-level.md) for what each inspector control writes.
