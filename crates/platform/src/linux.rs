//! Linux's own part of the platform layer: what is ported so far. The app takes the stand-ins of
//! systems Arke isn't ported to for the rest (`crates/app/src/platform/unported`).

pub mod desktop;
pub mod env;
pub mod locale;
pub mod mounts;
pub mod time;
pub mod user_dirs;
