//! Linux's own part of the platform layer: what is ported so far. The app takes the stand-ins of
//! systems Arke isn't ported to for the rest (`crates/app/src/platform/unported`).

pub mod apps;
pub mod clipboard;
pub mod dav;
pub mod desktop;
pub mod disks;
pub mod env;
pub mod file_actions;
pub mod file_manager;
pub mod file_ops;
pub mod gettext;
pub mod http;
pub mod icons;
pub mod instance;
pub mod locale;
pub mod mime;
pub mod mount_watch;
pub mod mounts;
pub mod system;
pub mod terminal;
pub mod time;
pub mod trash;
pub mod user_dirs;
pub mod xdg;
