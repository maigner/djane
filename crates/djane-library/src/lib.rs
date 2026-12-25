//! The music library: finding audio files under one folder, reading their
//! tags, searching them, and keeping playlists and settings on disk.
//!
//! Nothing here touches audio devices or the UI.

pub mod arrange;
pub mod meta;
pub mod playlist;
pub mod scan;
pub mod search;
pub mod settings;

pub use meta::TrackMeta;
pub use arrange::{Arrangement, Group, Order, Part};
pub use search::{Library, Query};
