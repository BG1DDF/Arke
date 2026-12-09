//! [`Shell`] on Linux: local time is ported; everything else is still `unported/shell.rs`'s
//! answer, passed on to it.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use arke_platform::linux::time::{LocalTime, local_time};

use super::super::unported::SystemShell as Unported;
use crate::shell::{
    ClipboardFiles, FileOp, OpOutcome, OpProgress, Place, SettledOp, Shell, ShellError, ShellMenu,
    Undo, WallClock, WindowRef, short_time_text,
};

/// The operating system's shell on Linux. What isn't ported yet, [`Unported`] answers.
#[derive(Default)]
pub(crate) struct SystemShell;

/// `time` on the local clock; `None` before 1970 or out of the C library's range.
fn local(time: SystemTime) -> Option<LocalTime> {
    let secs = time.duration_since(UNIX_EPOCH).ok()?.as_secs();
    local_time(i64::try_from(secs).ok()?)
}

const fn wall(t: LocalTime) -> WallClock {
    WallClock {
        year: t.year as i64,
        month: t.month,
        day: t.day,
        hour: t.hour,
        minute: t.minute,
    }
}

impl Shell for SystemShell {
    fn format_time(&self, time: SystemTime) -> String {
        local(time).map_or_default(|t| {
            format!(
                "{:04}-{:02}-{:02} {:02}:{:02}",
                t.year, t.month, t.day, t.hour, t.minute
            )
        })
    }

    fn format_time_short(&self, time: SystemTime) -> String {
        let (Some(then), Some(now)) = (local(time), local(SystemTime::now())) else {
            return String::new();
        };
        short_time_text(wall(then), wall(now))
    }

    fn local_parts(&self, time: SystemTime) -> Option<[u16; 6]> {
        let t = local(time)?;
        Some([
            u16::try_from(t.year).ok()?,
            u16::try_from(t.month).ok()?,
            u16::try_from(t.day).ok()?,
            u16::try_from(t.hour).ok()?,
            u16::try_from(t.minute).ok()?,
            u16::try_from(t.second).ok()?,
        ])
    }

    // Not ported yet.

    fn load_places(&self) -> Vec<Place> {
        Unported.load_places()
    }

    fn open(&self, path: &Path, sort: Option<arke_core::SortSpec>) -> Result<(), ShellError> {
        Unported.open(path, sort)
    }

    fn expand_env(&self, input: &str) -> String {
        Unported.expand_env(input)
    }

    fn file_op(&self, op: &FileOp, owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        Unported.file_op(op, owner)
    }

    fn file_op_settled(
        &self,
        op: &SettledOp,
        owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        Unported.file_op_settled(op, owner, progress)
    }

    fn set_clipboard_files(&self, files: &ClipboardFiles) -> Result<u32, ShellError> {
        Unported.set_clipboard_files(files)
    }

    fn clipboard_files(&self) -> Result<Option<(ClipboardFiles, u32)>, ShellError> {
        Unported.clipboard_files()
    }

    fn clear_clipboard_if(&self, seq: u32) {
        Unported.clear_clipboard_if(seq);
    }

    fn clipboard_seq(&self) -> u32 {
        Unported.clipboard_seq()
    }

    fn clipboard_has_files(&self) -> bool {
        Unported.clipboard_has_files()
    }

    fn is_local_disk(&self, path: &Path) -> bool {
        Unported.is_local_disk(path)
    }

    fn is_fixed_disk(&self, path: &Path) -> bool {
        Unported.is_fixed_disk(path)
    }

    fn file_icon(&self, path: &Path, size: u32) -> Option<arke_core::thumbs::Thumbnail> {
        Unported.file_icon(path, size)
    }

    fn shell_menu(
        &self,
        paths: &[PathBuf],
        background: bool,
        extended: bool,
    ) -> Result<ShellMenu, ShellError> {
        Unported.shell_menu(paths, background, extended)
    }

    fn invoke_shell_menu(
        &self,
        session: u64,
        id: u32,
        client_point: (i32, i32),
        owner: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        Unported.invoke_shell_menu(session, id, client_point, owner)
    }

    fn release_shell_menu(&self, session: u64) {
        Unported.release_shell_menu(session);
    }

    fn set_clipboard_text(&self, text: &str) -> Result<(), ShellError> {
        Unported.set_clipboard_text(text)
    }

    fn reveal_in_explorer(&self, path: &Path, select: bool) -> Result<(), ShellError> {
        Unported.reveal_in_explorer(path, select)
    }

    fn decode_ansi(&self, bytes: &[u8]) -> String {
        Unported.decode_ansi(bytes)
    }
}
