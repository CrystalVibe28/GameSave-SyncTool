pub mod api;
pub mod backup_location;
pub mod backup_restore;
mod bandwidth;
pub mod catalog;
pub mod catalog_client;
pub mod confirmation;
pub mod detection;
mod disk_space;
pub mod engine;
mod error;
pub mod events;
pub mod hashing;
pub mod manifest;
pub mod scanner;
pub mod store;
pub mod store_readonly;
pub mod sync_planner;
pub mod versioning;

pub use error::{Error, Result};

pub const APP_DIR: &str = ".savehub";
