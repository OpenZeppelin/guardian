// diesel_derives 2.2's `QueryableByName` expands to `Self { field: field }` under the
// field's own span, which clippy flags from Rust 1.100 on.
#![allow(clippy::redundant_field_names)]

pub use guardian_shared::{FromJson, ToJson};

pub mod ack;
pub mod api;
pub mod audit;
pub mod build_info;
pub mod builder;
pub mod config;
pub mod coordination;
pub mod dashboard;
pub mod middleware;

#[cfg(feature = "postgres")]
mod schema;
pub use builder::block_watch;
pub use builder::canonicalization;
pub use builder::clock;
pub use builder::logging;
pub use builder::release_sweep;
pub use builder::state;
pub mod delta_object;
pub mod delta_summary;
pub mod error;
#[cfg(feature = "evm")]
pub mod evm;
pub mod jobs;
pub mod metadata;
pub mod metrics;
pub mod modules;
pub mod network;
pub mod openapi;
pub(crate) mod secret;
pub mod services;
pub mod session;
pub mod state_object;
pub mod storage;
mod utils;

#[cfg(test)]
pub mod testing;
