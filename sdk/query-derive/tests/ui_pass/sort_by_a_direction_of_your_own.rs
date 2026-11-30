//! A consumer's own direction enum, converted once into `OrderBy`, goes into
//! `SortBuilder::by` bare or in an `Option`, beside `SortOrder` and `OrderBy`
//! bare or in an `Option` (issue #525).
use flusso_query::{FlussoRoot, OrderBy, SortBuilder, SortOrder};

#[derive(serde::Deserialize, FlussoRoot)]
#[flusso(index = "users")]
struct User {
    id: i32,
}

enum Direction {
    Asc,
    Desc,
}

impl From<Direction> for OrderBy {
    fn from(direction: Direction) -> Self {
        match direction {
            Direction::Asc => OrderBy::asc().missing_last(),
            Direction::Desc => OrderBy::desc().missing_first(),
        }
    }
}

fn main() {
    let sorts = SortBuilder::new()
        .by(User::created_at(), Direction::Desc)
        .by(User::email(), Some(Direction::Asc))
        .by(User::tier(), None::<Direction>)
        .by(User::id(), SortOrder::Asc)
        .by(User::full_name().keyword(), Some(SortOrder::Desc))
        .by(User::owner_id(), OrderBy::asc())
        .by(User::tier(), Some(OrderBy::desc()))
        .build();

    assert_eq!(sorts.len(), 6);
}
