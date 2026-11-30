//! `docs/src/query/sorting.md`.
use flusso_query::{Client, FlussoRoot, GeoPoint, Result, Search, SortOrder};
use serde_json::json;

use crate::stub::stub;

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "users")]
struct User {
    id: i32,
}

fn tuned() -> Search<User> {
// ANCHOR: tuning
use flusso_query::Sortable;

User::query()
    .sort(User::created_at().desc().missing_first())
    .sort(User::full_name().asc())
// ANCHOR_END: tuning
}

struct Params {
    order: Option<SortOrder>,
    center: Option<GeoPoint>,
    q: Option<String>,
}

async fn search(client: Client, params: Params) -> Result<()> {
use flusso_query::Sortable;
// ANCHOR: builder
use flusso_query::SortBuilder;

let sorts = SortBuilder::new()
    .by(User::created_at(), params.order)        // Option<dir> skips itself
    .near(User::location(), params.center)       // optional geo distance
    .score_if(params.q.is_some())
    .tiebreak(User::id())
    .or_default(User::created_at().desc())
    .build();

User::query().sorts(sorts).send(&client).await?;
// ANCHOR_END: builder
    Ok(())
}

mod own_direction {
use flusso_query::OrderBy;

pub(super) enum Direction {
    Asc,
    Desc,
}

// ANCHOR: direction
impl From<Direction> for OrderBy {
    fn from(direction: Direction) -> Self {
        match direction {
            Direction::Asc => OrderBy::asc().missing_last(),
            Direction::Desc => OrderBy::desc().missing_first(),
        }
    }
}
// ANCHOR_END: direction
}

#[test]
fn a_tuned_sort_puts_missing_values_first_then_sorts_text_case_insensitively() {
    assert_eq!(
        tuned().body()["sort"],
        json!([
            { "createdAt": { "order": "desc", "missing": "_first" } },
            { "fullName.keyword_lowercase": { "order": "asc" } },
        ])
    );
}

/// "With no sort in the request, this builds `created_at desc, id asc`."
#[tokio::test]
async fn with_no_sort_in_the_request_the_builder_sorts_by_created_at_desc_then_id_asc() {
    let (client, sent) = stub().await;
    let params = Params { order: None, center: None, q: None };
    search(client, params).await.unwrap();
    assert_eq!(
        sent.only().json()["sort"],
        json!([
            { "createdAt": { "order": "desc" } },
            { "id": { "order": "asc" } },
        ])
    );
}

/// A direction of the request's own type goes in bare or in an `Option`,
/// beside `SortOrder` and `OrderBy` (issue #525), and keeps its `missing`.
#[test]
fn a_direction_of_your_own_goes_in_bare_or_in_an_option() {
    use flusso_query::{OrderBy, SortBuilder};
    use own_direction::Direction;

    let sorts = SortBuilder::new()
        .by(User::created_at(), Direction::Desc)
        .by(User::email(), Some(Direction::Asc))
        .by(User::team(), None::<Direction>)
        .by(User::id(), SortOrder::Asc)
        .by(User::full_name().keyword(), Some(SortOrder::Desc))
        .by(User::active(), OrderBy::asc())
        .by(User::order_count(), Some(OrderBy::desc()))
        .build();
    let body = User::query().sorts(sorts).body();
    let sort = body["sort"].as_array().unwrap();
    assert_eq!(sort.len(), 6, "{sort:?}");
    assert_eq!(sort[0], json!({ "createdAt": { "order": "desc", "missing": "_first" } }));
    assert_eq!(sort[1], json!({ "email": { "order": "asc", "missing": "_last" } }));
}
