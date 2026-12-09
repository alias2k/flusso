#![doc = include_str!("../README.md")]

pub mod compare;
pub mod corpus;
pub mod mutate;
pub mod schema;

pub use compare::{Comparison, Gap, Known};
pub use corpus::{Candidates, Document, OnPurpose, Sorted};
pub use mutate::{Base, Case, Extras, Mutations, Site, Walk};
pub use schema::Schema;
