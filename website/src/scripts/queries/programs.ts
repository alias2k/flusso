/**
 * The three programs of the queries section and what `cargo check` said about each.
 *
 * Every output is a real one, with an ellipsis where cargo's closing lines are left out: each program was compiled as it
 * stands against the `CONFIG` and `SCHEMA` the page shows (`scripts/schema/samples.ts`). Compile all three again before
 * changing a line of any of them.
 */
export interface Program {
  readonly code: string;
  /** The part of the code the compiler refuses, for the underline. */
  readonly refused?: string;
  readonly message: string;
  readonly detail: string;
}

const WORKS = `use flusso_query::{Client, FlussoRoot, Result, SearchResponse};

#[derive(serde::Deserialize, FlussoRoot)]
#[serde(rename_all = "camelCase")]
#[flusso(index = "users")]
pub struct User {
    pub email: String,
    pub full_name: Option<String>,
}

pub async fn find_ada(client: &Client) -> Result<SearchResponse<User>> {
    User::query()
        .query(User::full_name().matches("ada"))
        .filter(User::email().prefix("ada@"))
        .send(client)
        .await
}`;

export const PROGRAMS = {
  works: {
    code: WORKS,
    message: "    Finished `dev` profile [unoptimized + debuginfo] target(s) …",
    detail: "",
  },
  field: {
    code: WORKS.replace("pub email: String", "pub nickname: String"),
    refused: "nickname",
    message: "error: no field `nickname` in index `users` — known fields: email, fullName, orderCount, orders",
    detail: ` --> src/lib.rs:7:9
  |
7 |     pub nickname: String,
  |         ^^^^^^^^
…`,
  },
  operator: {
    code: WORKS.replace("User::full_name()", "User::email()"),
    refused: "matches",
    message:
      "error[E0599]: no method named `matches` found for struct `flusso_query::Keyword<S, Sub>` in the current scope",
    detail: `  --> src/lib.rs:13:30
   |
13 |         .query(User::email().matches("ada"))
   |                              ^^^^^^^ method not found in \`flusso_query::Keyword\`
…`,
  },
} satisfies Record<string, Program>;
