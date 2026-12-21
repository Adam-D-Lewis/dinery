//! The fleet's state on its control plane: one SQLite database (`db`)
//! whose secrets are sealed with a key kept apart from it (`key`).

mod db;
mod key;
mod sealed;

pub use db::{Conflict, Db, DbError, Import, TranscriptRow, TranscriptWrite};
pub use key::{CREDENTIAL, Key, KeySource};
pub use sealed::{IDENTITY, MAGIC, PRIVATE_FILES, Sealed, seal_after};
