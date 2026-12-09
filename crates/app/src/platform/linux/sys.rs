//! Linux's answers to the system queries (`platform/sys.rs`). Those defined or imported here are
//! ported; the glob takes `unported/sys.rs`'s stand-ins for the rest, which the names here shadow.

use std::time::{SystemTime, UNIX_EPOCH};

pub(crate) use super::super::unported::sys::*;
pub(crate) use arke_platform::linux::locale::{system_display_locale, ui_locale, user_locale_name};

/// The current time and the local time zone's offset, for date filters in global search.
pub(crate) fn clock() -> arke_core::index_query::Clock {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let utc_offset = arke_platform::linux::time::local_time(now).map_or(0, |t| t.utc_offset);
    arke_core::index_query::Clock {
        now,
        utc_offset: i64::from(utc_offset),
    }
}
