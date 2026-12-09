//! Linux's answers to the system queries (`platform/sys.rs`). Those defined or imported here are
//! ported; the glob takes `unported/sys.rs`'s stand-ins for the rest, which the names here shadow.

use std::sync::atomic::{AtomicBool, Ordering};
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

/// Re-reads the desktop's settings Arke follows: its UI and monospace fonts, through the desktop
/// portal (`arke_platform::linux::desktop`). On a thread of its own, as the portal may be slow to
/// start or missing; a change shows when each window next syncs its look (on activation).
pub(crate) fn refresh_ui_settings() {
    /// A read is under way: a second would only answer the same.
    static READING: AtomicBool = AtomicBool::new(false);
    if READING.swap(true, Ordering::AcqRel) {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("desktop-settings".into())
        .spawn(|| {
            let fonts = arke_platform::linux::desktop::fonts();
            if crate::theme::set_system_fonts(fonts.ui.as_deref(), fonts.mono.as_deref()) {
                log::info!("desktop fonts: {:?}, {:?}", fonts.ui, fonts.mono);
            }
            READING.store(false, Ordering::Release);
        });
    if spawned.is_err() {
        READING.store(false, Ordering::Release);
    }
}

/// [`refresh_ui_settings`], and the animation setting applied to GPUI, as on Windows.
pub(crate) fn sync_ui_settings(cx: &mut gpui::App) {
    refresh_ui_settings();
    cx.set_reduce_motion(!crate::motion::enabled());
}
