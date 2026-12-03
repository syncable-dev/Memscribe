//! A local, read-only web explorer over a Memscribe capture store.
#![forbid(unsafe_code)]

pub mod api;
pub mod assets;
pub mod catalog;
pub mod highlight;
pub mod live;
pub mod overview;
pub mod query;
pub mod server;
pub mod store;
pub mod views;

#[cfg(test)]
mod sample;

pub use server::{Explorer, ExplorerError};
pub use store::{CaptureStore, StoreError};
