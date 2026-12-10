//! Linux's glue: what is ported so far ([`shell`], [`sys`]), over the stand-ins of
//! `unported.rs` for everything else, under the same names. As more is ported, the stand-ins
//! taken from there give way to modules of Linux's own.

mod clipboard;
mod file_ops;
pub(crate) mod http;
mod icons;
mod instance;
pub(crate) mod shell;
pub(crate) mod sys;
mod trash;

pub(crate) use super::unported::{SharedTexture, VirtualDrop, takeover, tray};
pub(crate) use shell::SystemShell;
