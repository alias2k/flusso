//! `docs/src/query/read-time-fields.md`.
use flusso_query::chrono::{DateTime, Utc};
use flusso_query::rules::Rules;
use flusso_query::{Client, FlussoRoot, FlussoValue, Sortable};
use serde::Deserialize;

#[derive(Clone, Copy, PartialEq, PartialOrd, serde::Serialize, Deserialize, FlussoValue)]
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
#[derive(Clone)]
struct Viewing { now: DateTime<Utc>, viewer: String, rate: f64 }

#[derive(Clone, Deserialize, FlussoRoot)]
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

async fn rule_field(cx: Viewing, client: Client) -> crate::Fallible {
// ANCHOR: rule_field
let state = Contract::state(&cx);                    // the rule field, for this context

Contract::query(&cx)
    .filter(state.eq(ContractState::Expiring))       // also ne, any_of, lt, lte, gt, gte, between
    .sort(state.asc())
    .send(&client).await?;                           // every hit's `state` is decided too

let tabs = state.counts(&Contract::query(&cx), &client).await?;   // [(Draft, 3), (Closed, 12), …]
// ANCHOR_END: rule_field
    Ok(())
}

// ANCHOR: computed
#[derive(Deserialize)]
struct Term { ends_at: DateTime<Utc>, state: ContractState }

fn days_left(term: &Term, cx: &Viewing) -> i64 {
    (term.ends_at - cx.now).num_days()
}
// ANCHOR_END: computed
