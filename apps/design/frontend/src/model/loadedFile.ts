// The file an index was loaded from, found by the index's row: a rename keeps
// the row and changes the name.
//
// ```ts
// const files = withRowIds(project.indexes, config.index);
// loadedFile(files, renamed, "new_name"); // the file the old name loaded
// ```

import type { IndexEntry, IndexFile } from "../api";

/// `files` carrying the ids of the config's `rows`, which list the same
/// indexes in the same order.
export const withRowIds = (files: IndexFile[], rows: IndexEntry[]): IndexFile[] =>
  files.map((file, i) => ({ ...file, id: rows[i]?.id }));

/// What was loaded for the row of `rows` now named `name`; nothing for a row
/// added since.
export function loadedFile(files: IndexFile[], rows: IndexEntry[], name: string): IndexFile | undefined {
  const id = rows.find((row) => row.name === name)?.id;
  return id === undefined ? undefined : files.find((file) => file.id === id);
}
