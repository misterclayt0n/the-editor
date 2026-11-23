//! Editing primitives for the-editor: text positions, selections, changes,
//! history, movement, search, and fuzzy matching.
//!
//! Everything here is synchronous and free of IO. Positions are char indices
//! into a [`ropey::Rope`], and they always sit on grapheme boundaries.

pub mod fuzzy;
pub mod history;
pub mod movement;
pub mod object;
pub mod search;
pub mod selection;
pub mod text;
pub mod transaction;

pub use history::{History, Revision};
pub use selection::{Range, Selection};
pub use transaction::{Assoc, Change, ChangeSet};

pub use ropey::{Rope, RopeSlice};
