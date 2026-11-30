//! `docs/src/query/read-time-fields.md`.
use flusso_query::{Client, FlussoValue};

use crate::stub::stub;

#[derive(Debug, Clone, Copy, PartialEq, PartialOrd, serde::Serialize, serde::Deserialize, FlussoValue)]
#[serde(rename_all = "lowercase")]
#[flusso(keyword)]
enum ContractState {
    Draft,
    Active,
    Expiring,
    Suspended,
    Closed,
    Terminated,
}

// ANCHOR: context
use flusso_query::chrono::{DateTime, Utc};
use flusso_query::FlussoRoot;
use serde::Deserialize;

#[derive(Clone)]
struct Viewing { now: DateTime<Utc>, viewer: String, rate: f64 }

#[derive(Deserialize, FlussoRoot)]
#[flusso(index = "contracts", context = Viewing)]
struct Contract {
    id: String,
    #[flusso(rules = visible_state)]
    state: ContractState,
    #[flusso(computed = days_left)]
    days_left: i64,
}
// ANCHOR_END: context

async fn entry_points(cx: Viewing, client: Client) -> crate::Fallible {
// ANCHOR: entry_points
let page = Contract::query(&cx).send(&client).await?;
let one = Contract::get(&cx, &client, "c1").await?;
// ANCHOR_END: entry_points
    Ok(())
}

// ANCHOR: rules
use flusso_query::rules::Rules;

fn visible_state(cx: &Viewing) -> Rules<ContractState> {
    let doc = Contract::doc();
    Rules::when(doc.signed_at().missing())
        .then(ContractState::Draft)
        .when(doc.state().eq(ContractState::Terminated).or(doc.ends_at().lt(cx.now)))
        .then(ContractState::Closed)
        .when(doc.notice_starts_at().lte(cx.now).and(doc.auto_renew().eq(false)))
        .then(ContractState::Expiring)
        .otherwise(doc.state())
}
// ANCHOR_END: rules

async fn rule_field(cx: Viewing, client: Client) -> crate::Fallible<Vec<(ContractState, u64)>> {
// ANCHOR: rule_field
use flusso_query::Sortable;

let state = Contract::state(&cx);                    // the rule field, for this context

Contract::query(&cx)
    .filter(state.eq(ContractState::Expiring))       // also ne, any_of, lt, lte, gt, gte, between
    .sort(state.asc())
    .send(&client).await?;                           // every hit's `state` is decided too

let tabs = state.counts(&Contract::query(&cx), &client).await?;   // [(Active, 12), (Suspended, 1), …]
// ANCHOR_END: rule_field
    Ok(tabs)
}

// ANCHOR: computed
#[derive(Deserialize)]
struct Term { ends_at: DateTime<Utc>, state: ContractState }

fn days_left(term: &Term, cx: &Viewing) -> i64 {
    (term.ends_at - cx.now).num_days()
}
// ANCHOR_END: computed

/// "Without it the order is the `variants:` of the stored `enum` field it
/// replaces, followed by every other fixed value in the order the rules name
/// them": counted in one `_msearch`, one search per value.
#[tokio::test]
async fn counts_come_in_the_stored_variants_then_the_values_the_rules_name() {
    use ContractState::{Active, Closed, Draft, Expiring, Suspended, Terminated};

    let (client, sent) = stub().await;
    let cx = Viewing { now: DateTime::<Utc>::UNIX_EPOCH, viewer: "u1".to_owned(), rate: 1.0 };
    let state = Contract::state(&cx);
    let expiring_first = Contract::query(&cx)
        .filter(state.eq(Expiring))
        .sort(flusso_query::Sortable::asc(&state))
        .body();
    let tabs = rule_field(cx, client).await.unwrap();
    let order: Vec<ContractState> = tabs.into_iter().map(|(state, _)| state).collect();
    assert_eq!(order, [Active, Suspended, Terminated, Draft, Closed, Expiring]);
    let all = sent.all();
    assert_eq!(all.len(), 2, "{all:?}");
    assert_eq!(all[0].json(), expiring_first, "the search filters the expiring and sorts by state");
    assert!(all[1].line.contains("/_msearch"), "{all:?}");
    assert_eq!(all[1].lines().len(), 2 * order.len());
}
