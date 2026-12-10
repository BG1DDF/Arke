//! [`Shell`] on Linux: local time, places and mounts, and opening files with their apps are
//! ported; everything else is still `unported/shell.rs`'s answer, passed on to it.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use arke_platform::linux::apps::{self, DesktopEntry};
use arke_platform::linux::file_manager;
use arke_platform::linux::mime::{self, MimeDb};
use arke_platform::linux::mounts::{self, Mount};
use arke_platform::linux::terminal::Terminal;
use arke_platform::linux::time::{LocalTime, local_time};
use arke_platform::linux::user_dirs::{UserDir, user_dir};
use rust_i18n::t;

use super::super::unported::SystemShell as Unported;
use crate::shell::{
    ClipboardFiles, FileOp, KnownFolder, OpOutcome, OpProgress, Place, PlaceKind, SettledOp, Shell,
    ShellError, ShellMenu, TypeApp, Undo, WallClock, WindowRef, open_groups, short_time_text,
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

/// The home folder and the user's own folders that exist, as places.
fn folder_places(home: &Path) -> Vec<Place> {
    let label = home.file_name().map_or_else(
        || t!("place.profile").into_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    let mut places = vec![Place {
        label,
        path: home.to_path_buf(),
        kind: PlaceKind::Folder(KnownFolder::Profile),
    }];
    let Some(config) = arke_platform::paths::roaming_root() else {
        return places;
    };
    let folders = [
        (UserDir::Desktop, "place.desktop", KnownFolder::Desktop),
        (UserDir::Download, "place.downloads", KnownFolder::Downloads),
        (
            UserDir::Documents,
            "place.documents",
            KnownFolder::Documents,
        ),
        (UserDir::Pictures, "place.pictures", KnownFolder::Pictures),
        (UserDir::Music, "place.music", KnownFolder::Music),
        (UserDir::Videos, "place.videos", KnownFolder::Videos),
    ];
    for (dir, label, known) in folders {
        // Only those there: a fresh account without `xdg-user-dirs` may have none.
        if let Some(path) = user_dir(dir, home, &config).filter(|p| p.is_dir()) {
            places.push(Place {
                label: t!(label).into_owned(),
                path,
                kind: PlaceKind::Folder(known),
            });
        }
    }
    places
}

/// The mounts the user browses, as drives: the file system's root first, then the rest in the
/// order they were mounted. A point mounted twice shows what is mounted last.
fn drive_places(all: &[Mount], home: &Path) -> Vec<Place> {
    let mut listed: Vec<&Mount> = Vec::new();
    for mount in all.iter().filter(|m| m.is_listed(home)) {
        listed.retain(|m| m.point != mount.point);
        listed.push(mount);
    }
    listed.sort_by_key(|m| m.point != Path::new("/"));
    listed
        .into_iter()
        .map(|mount| {
            let remote = mount.is_network();
            let label = if mount.point == Path::new("/") {
                t!("drive.root").into_owned()
            } else if remote {
                mount.source.clone()
            } else {
                mounts::device_label(&mount.source).unwrap_or_else(|| {
                    mount.point.file_name().map_or_else(
                        || t!("drive.local").into_owned(),
                        |n| n.to_string_lossy().into_owned(),
                    )
                })
            };
            // A share that doesn't answer would hold up the list, as on Windows.
            let space = (!remote).then(|| mounts::space(&mount.point)).flatten();
            Place {
                label,
                path: mount.point.clone(),
                kind: PlaceKind::Drive { remote, space },
            }
        })
        .collect()
}

/// The type of file `path` is, and the app it opens with.
fn default_entry(path: &Path) -> Option<DesktopEntry> {
    let db = MimeDb::system();
    apps::default_for(db, &db.type_of(path))
}

fn no_app() -> ShellError {
    std::io::Error::new(
        std::io::ErrorKind::NotFound,
        t!("error.no_app").into_owned(),
    )
    .into()
}

/// The command lines that open `files` with `entry`: in a terminal when it runs in one.
fn entry_lines(entry: &DesktopEntry, files: &[PathBuf]) -> Result<Vec<Vec<OsString>>, ShellError> {
    let lines = apps::command_lines(entry, files);
    if !entry.terminal {
        return Ok(lines);
    }
    let terminal = Terminal::find().ok_or_else(no_terminal)?;
    let dir = files
        .first()
        .and_then(|f| f.parent())
        .map_or_else(arke_platform::paths::home, Path::to_path_buf);
    Ok(lines.iter().map(|l| terminal.command(&dir, l)).collect())
}

fn no_terminal() -> ShellError {
    std::io::Error::new(
        std::io::ErrorKind::NotFound,
        t!("error.no_terminal").into_owned(),
    )
    .into()
}

/// Opens `files` with `entry`, each command line started in the first file's folder.
fn open_with(entry: &DesktopEntry, files: &[PathBuf]) -> Result<(), ShellError> {
    let dir = files.first().and_then(|f| f.parent());
    for line in entry_lines(entry, files)? {
        launch(&line, dir)?;
    }
    Ok(())
}

/// Starts the program `line` names with the rest as its arguments, in `dir`, on its own: in a
/// process group of its own (so it outlives Arke and doesn't get its signals), reading and
/// writing nothing of Arke's. Returns once it has started.
fn launch(line: &[OsString], dir: Option<&Path>) -> Result<(), ShellError> {
    use std::os::unix::process::CommandExt as _;
    use std::process::{Command, Stdio};
    let (program, args) = line.split_first().ok_or_else(no_app)?;
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if let Some(dir) = dir.filter(|d| d.is_dir()) {
        command.current_dir(dir);
    }
    let mut child = command.spawn()?;
    // Waited for on a thread of its own, so it doesn't stay a zombie while Arke runs.
    let reaper = std::thread::Builder::new()
        .name("launched".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let _ = child.wait();
        });
    if let Err(err) = reaper {
        log::warn!("cannot wait for a launched program: {err}");
    }
    Ok(())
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

    fn load_places(&self) -> Vec<Place> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "load_places must not run on the UI thread"
        );
        let home = arke_platform::paths::home();
        let mut places = folder_places(&home);
        places.extend(drive_places(&mounts::mounts(), &home));
        places
    }

    fn disk_spaces(&self, roots: &[PathBuf]) -> Vec<(PathBuf, (u64, u64))> {
        let all = mounts::mounts();
        roots
            .iter()
            // Never a share's: it can block.
            .filter(|root| mounts::mount_of(&all, root).is_some_and(|m| !m.is_network()))
            .filter_map(|root| Some((root.clone(), mounts::space(root)?)))
            .collect()
    }

    /// On a disk of this machine: not on a mount whose files are on another.
    fn is_local_disk(&self, path: &Path) -> bool {
        let all = mounts::mounts();
        let real = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        mounts::mount_of(&all, &real).is_some_and(|m| !m.is_network())
    }

    fn open(&self, path: &Path, _sort: Option<arke_core::SortSpec>) -> Result<(), ShellError> {
        debug_assert!(
            !arke_core::fs::is_ui_thread(),
            "open must not run on the UI thread"
        );
        let entry = default_entry(path).ok_or_else(no_app)?;
        open_with(&entry, &[path.to_path_buf()])
    }

    fn open_many(
        &self,
        paths: &[PathBuf],
        _sort: Option<arke_core::SortSpec>,
    ) -> Vec<(PathBuf, ShellError)> {
        let db = MimeDb::system();
        let mut by_type: HashMap<String, Option<DesktopEntry>> = HashMap::new();
        let mut entry_of = |path: &Path| {
            let mime = db.type_of(path);
            by_type
                .entry(mime)
                .or_insert_with_key(|mime| apps::default_for(db, mime))
                .clone()
        };
        let entries: Vec<Option<DesktopEntry>> = paths.iter().map(|p| entry_of(p)).collect();
        let entry_at = |path: &Path| {
            paths
                .iter()
                .position(|p| p == path)
                .and_then(|i| entries[i].clone())
        };
        let mut failed = Vec::new();
        for group in open_groups(paths, |p| entry_at(p).map(|e| e.id)) {
            let result = group
                .first()
                .and_then(|first| entry_at(first))
                .ok_or_else(no_app)
                .and_then(|entry| open_with(&entry, &group));
            if let Err(err) = result {
                // One error for the group, told for each of its files.
                let text = err.to_string();
                failed.extend(group.into_iter().map(|path| {
                    let error = std::io::Error::other(text.clone());
                    (path, ShellError::from(error))
                }));
            }
        }
        failed
    }

    fn default_app(&self, path: &Path) -> Option<String> {
        default_entry(path).map(|e| e.name)
    }

    fn type_apps(&self, path: &Path, _icon_px: u32) -> Vec<TypeApp> {
        let db = MimeDb::system();
        apps::all_for(db, &db.type_of(path))
            .into_iter()
            .map(|entry| TypeApp {
                id: entry.id,
                name: entry.name,
                icon: None,
            })
            .collect()
    }

    fn open_with_type_app(&self, path: &Path, id: &str) -> Result<bool, ShellError> {
        let Some(entry) = apps::find(id) else {
            return Ok(false);
        };
        open_with(&entry, &[path.to_path_buf()])?;
        Ok(true)
    }

    fn run_with_files(&self, program: &Path, files: &[PathBuf]) -> Result<(), ShellError> {
        // A desktop entry dropped on: its app opens them.
        if program.extension().is_some_and(|e| e == "desktop") {
            let text = std::fs::read_to_string(program)?;
            let id = program
                .file_name()
                .map(|n| n.to_string_lossy().into_owned());
            if let Some(entry) = apps::find(&id.unwrap_or_default())
                .filter(|e| e.path == program)
                .or_else(|| apps::parse_file(&text, program))
            {
                return open_with(&entry, files);
            }
        }
        let mut line = vec![program.as_os_str().to_owned()];
        line.extend(files.iter().map(|f| f.clone().into_os_string()));
        launch(&line, program.parent())
    }

    fn open_terminal(&self, dir: &Path) -> Result<(), ShellError> {
        let terminal = Terminal::find().ok_or_else(no_terminal)?;
        launch(&terminal.command(dir, &[]), Some(dir))
    }

    fn expand_env(&self, input: &str) -> String {
        let home = arke_platform::paths::home();
        arke_platform::linux::env::expand(
            input,
            |name| std::env::var(name).ok(),
            &home.to_string_lossy(),
        )
    }

    // Not ported yet.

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

    /// Not yet: global search would index every fixed disk, and its walk doesn't yet stay on one
    /// file system (it would go into `/proc`).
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

    /// In the desktop's file manager, over its bus interface; without one, the folder opened
    /// with the app that opens folders (not Arke itself).
    fn reveal_in_explorer(&self, path: &Path, select: bool) -> Result<(), ShellError> {
        let asked = if select {
            file_manager::show_items(&[path.to_path_buf()])
        } else {
            file_manager::show_folders(&[path.to_path_buf()])
        };
        let Err(err) = asked else {
            return Ok(());
        };
        log::info!("no file manager on the bus: {err}");
        let folder = if select {
            path.parent().unwrap_or(path)
        } else {
            path
        };
        let own = std::env::current_exe().ok();
        let entry = apps::all_for(MimeDb::system(), mime::DIRECTORY)
            .into_iter()
            .find(|e| {
                let program = apps::command_lines(e, &[folder.to_path_buf()])
                    .first()
                    .and_then(|l| l.first())
                    .and_then(|p| apps::find_program(&p.to_string_lossy()));
                own.is_none() || program.and_then(|p| std::fs::canonicalize(p).ok()) != own
            })
            .ok_or_else(no_app)?;
        open_with(&entry, &[folder.to_path_buf()])
    }

    fn decode_ansi(&self, bytes: &[u8]) -> String {
        Unported.decode_ansi(bytes)
    }
}
