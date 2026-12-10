//! A file's type as a MIME type (`image/png`), as the freedesktop shared-mime-info database
//! names it: from its name (`globs2`), else a quick look at its first bytes (text or not).
//! Types also have aliases and parents (`aliases`, `subclasses`), which the apps registered for
//! a type are looked up through; icon names (`icons`, `generic-icons`), and descriptions in each
//! language (`<type>.xml`). Which types the installed thumbnailers make pictures of comes from
//! their `*.thumbnailer` files.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::OnceLock;

use quick_xml::Reader;
use quick_xml::events::{BytesRef, BytesStart, Event};

/// What isn't recognized and holds bytes that aren't text.
pub const OCTET_STREAM: &str = "application/octet-stream";
/// A folder.
pub const DIRECTORY: &str = "inode/directory";
/// What isn't recognized but reads as text.
pub const PLAIN_TEXT: &str = "text/plain";

/// One rule of `globs2`.
#[derive(Debug)]
struct Glob {
    weight: u32,
    mime: String,
    pattern: String,
    case_sensitive: bool,
}

/// The database, read once from every `mime` folder of the XDG data folders.
#[derive(Debug, Default)]
pub struct MimeDb {
    globs: Vec<Glob>,
    aliases: HashMap<String, String>,
    parents: HashMap<String, Vec<String>>,
    /// A type's own icon name, where it isn't the type's name (`icons`).
    icons: HashMap<String, String>,
    /// The icon of the kind of file a type is (`generic-icons`: `package-x-generic`).
    generic_icons: HashMap<String, String>,
}

static SYSTEM: OnceLock<MimeDb> = OnceLock::new();

impl MimeDb {
    /// The system's database, read on first use. Reads files: not on the UI thread.
    pub fn system() -> &'static Self {
        SYSTEM.get_or_init(|| {
            let mut db = Self::default();
            // Least important first, so a user's own rules (read last) come first after sorting.
            for dir in super::xdg::data_dirs().iter().rev().map(|d| d.join("mime")) {
                let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap_or_default();
                db.add(&read("globs2"), &read("aliases"), &read("subclasses"));
                db.add_icons(&read("icons"), &read("generic-icons"));
            }
            db
        })
    }

    /// Adds one folder's icon names (`type:icon` lines); read later, so they replace earlier ones.
    fn add_icons(&mut self, icons: &str, generic_icons: &str) {
        for (into, text) in [
            (&mut self.icons, icons),
            (&mut self.generic_icons, generic_icons),
        ] {
            for line in text.lines().filter(|l| !l.starts_with('#')) {
                if let Some((mime, icon)) = line.trim().split_once(':')
                    && !icon.is_empty()
                {
                    into.insert(mime.to_owned(), icon.to_owned());
                }
            }
        }
    }

    /// The icon names of type `mime`, best first, as the spec gives them: its own icon, the type
    /// with `/` as `-` (`image-png`), then the icon of its kind (`generic-icons`, else
    /// `image-x-generic` from its media type).
    pub fn icon_names(&self, mime: &str) -> Vec<String> {
        let mime = self.canonical(mime);
        let mut names: Vec<String> = Vec::new();
        let mut add = |name: String| {
            if !name.is_empty() && !names.contains(&name) {
                names.push(name);
            }
        };
        if let Some(icon) = self.icons.get(mime) {
            add(icon.clone());
        }
        add(mime.replace('/', "-"));
        match self.generic_icons.get(mime) {
            Some(generic) => add(generic.clone()),
            None => {
                if let Some((media, _)) = mime.split_once('/') {
                    add(format!("{media}-x-generic"));
                }
            }
        }
        names
    }

    /// Whether an installed thumbnailer (`thumbnailers/*.thumbnailer` in the XDG data folders)
    /// makes pictures of files of type `mime`. The thumbnailers are read once, on first use:
    /// not on the UI thread.
    pub fn has_thumbnailer(&self, mime: &str) -> bool {
        static TYPES: OnceLock<HashSet<String>> = OnceLock::new();
        let types = TYPES.get_or_init(|| {
            let mut types = HashSet::new();
            let installed = |program: &str| super::apps::find_program(program).is_some();
            for dir in super::xdg::data_dirs() {
                let Ok(listing) = std::fs::read_dir(dir.join("thumbnailers")) else {
                    continue;
                };
                for entry in listing.flatten() {
                    let path = entry.path();
                    if path.extension().is_none_or(|e| e != "thumbnailer") {
                        continue;
                    }
                    let text = std::fs::read_to_string(&path).unwrap_or_default();
                    for mime in thumbnailer_types(&text, installed) {
                        types.insert(self.canonical(&mime).to_owned());
                    }
                }
            }
            types
        });
        types.contains(self.canonical(mime))
    }

    /// The system's database if it was read already, else `None`: for the UI thread, which may
    /// not wait for it.
    pub fn system_if_read() -> Option<&'static Self> {
        SYSTEM.get()
    }

    /// Adds one folder's files.
    fn add(&mut self, globs2: &str, aliases: &str, subclasses: &str) {
        let mut added = Vec::new();
        for line in globs2.lines().filter(|l| !l.starts_with('#')) {
            let mut fields = line.split(':');
            let (Some(weight), Some(mime), Some(pattern)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let flags = fields.next().unwrap_or_default();
            if pattern == "__NOGLOBS__" {
                // The folder's own rules replace the earlier ones for this type.
                self.globs.retain(|g| g.mime != mime);
                continue;
            }
            added.push(Glob {
                weight: weight.parse().unwrap_or(50),
                mime: mime.to_owned(),
                pattern: pattern.to_owned(),
                case_sensitive: flags.split(',').any(|f| f == "cs"),
            });
        }
        // Read later, so more important: ahead of the same weight's earlier rules.
        added.append(&mut self.globs);
        self.globs = added;
        for (alias, mime) in pairs(aliases) {
            self.aliases.insert(alias, mime);
        }
        for (child, parent) in pairs(subclasses) {
            self.parents.entry(child).or_default().push(parent);
        }
    }

    /// The type a file named `name` is, from its name alone; `None` when no rule matches.
    /// Literal names win over extensions, longer extensions over shorter ones, then weight.
    pub fn type_of_name(&self, name: &str) -> Option<&str> {
        let lower = name.to_lowercase();
        let matches = |g: &&Glob| {
            let subject = if g.case_sensitive { name } else { &lower };
            let pattern = if g.case_sensitive {
                g.pattern.clone()
            } else {
                g.pattern.to_lowercase()
            };
            glob_match(&pattern, subject)
        };
        let rank = |g: &Glob| {
            let literal = !g.pattern.contains(['*', '?', '[']);
            (g.weight, literal, g.pattern.len())
        };
        let mut best: Option<&Glob> = None;
        for glob in self.globs.iter().filter(matches) {
            // Strictly better only: of equals, the first read (more important) stays.
            if best.is_none_or(|b| rank(glob) > rank(b)) {
                best = Some(glob);
            }
        }
        best.map(|g| g.mime.as_str())
    }

    /// The type of the file at `path`: a folder's, else by name, else text or binary by its first
    /// bytes. Reads the file when its name says nothing.
    pub fn type_of(&self, path: &Path) -> String {
        if path.is_dir() {
            return DIRECTORY.to_owned();
        }
        let name = path
            .file_name()
            .map_or_else(Default::default, |n| n.to_string_lossy());
        if let Some(mime) = self.type_of_name(&name) {
            return mime.to_owned();
        }
        if looks_like_text(path) {
            PLAIN_TEXT
        } else {
            OCTET_STREAM
        }
        .to_owned()
    }

    /// `mime` under the name the database lists it by (an alias such as `application/x-pdf`
    /// becomes `application/pdf`).
    pub fn canonical<'a>(&'a self, mime: &'a str) -> &'a str {
        self.aliases.get(mime).map_or(mime, String::as_str)
    }

    /// `mime`, then what it is a kind of, nearest first: `text/x-csrc`, `text/plain`,
    /// `application/octet-stream`. Every text type is plain text and every file a stream of
    /// bytes, as the spec says, listed or not.
    pub fn lineage(&self, mime: &str) -> Vec<String> {
        let mut out = vec![self.canonical(mime).to_owned()];
        let mut i = 0;
        while let Some(current) = out.get(i).cloned() {
            let mut next: Vec<String> = self.parents.get(&current).cloned().unwrap_or_default();
            if current.starts_with("text/") && current != PLAIN_TEXT {
                next.push(PLAIN_TEXT.to_owned());
            }
            for parent in next {
                let parent = self.canonical(&parent).to_owned();
                if !out.contains(&parent) {
                    out.push(parent);
                }
            }
            i += 1;
        }
        if !mime.starts_with("inode/") && !out.iter().any(|m| m == OCTET_STREAM) {
            out.push(OCTET_STREAM.to_owned());
        }
        out
    }
}

/// `a b` lines.
fn pairs(text: &str) -> impl Iterator<Item = (String, String)> + '_ {
    text.lines().filter_map(|line| {
        let (a, b) = line.trim().split_once(' ')?;
        Some((a.to_owned(), b.trim().to_owned()))
    })
}

/// The types a thumbnailer file makes pictures of (its `MimeType` list); none when its program
/// isn't installed (`TryExec`, else the program of `Exec`, as `installed` finds it).
fn thumbnailer_types(text: &str, installed: impl Fn(&str) -> bool) -> Vec<String> {
    let mut inside = false;
    let mut fields: Vec<(&str, &str)> = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == "[Thumbnailer Entry]";
        } else if inside && let Some((k, v)) = line.split_once('=') {
            fields.push((k.trim(), v.trim()));
        }
    }
    let get = |key: &str| fields.iter().find(|(k, _)| *k == key).map(|(_, v)| *v);
    let program = get("TryExec").or_else(|| {
        let exec = get("Exec")?;
        let first = exec.split_whitespace().next()?;
        Some(first.trim_matches(|c| c == '"' || c == '\''))
    });
    let Some(program) = program.filter(|p| !p.is_empty()) else {
        return Vec::new();
    };
    if !installed(program) {
        return Vec::new();
    }
    get("MimeType").map_or_else(Vec::new, |list| {
        list.split(';')
            .map(str::trim)
            .filter(|t| t.contains('/'))
            .map(str::to_owned)
            .collect()
    })
}

/// What the database calls type `mime` (`PNG image`) in the language of `ui_locale` (Arke's
/// locale name, `zh-TW`); `None` when it has no description in that language, so a name Arke
/// translated itself isn't replaced by an English one (shared-mime-info leaves many types
/// untranslated: `text/plain` has no Chinese). Reads the type's
/// own file (`mime/image/png.xml`, which `update-mime-database` writes from the packages' XML)
/// from the most important XDG data folder that has one. Not on the UI thread.
pub fn comment(mime: &str, ui_locale: &str) -> Option<String> {
    let (media, sub) = mime.split_once('/')?;
    // A type name, not a path.
    let part = |s: &str| !s.is_empty() && !s.starts_with('.') && !s.contains(['/', '\\']);
    if !part(media) || !part(sub) {
        return None;
    }
    let languages = super::apps::locale_keys(&ui_locale.replace('-', "_"));
    super::xdg::data_dirs().iter().find_map(|dir| {
        let path = dir.join("mime").join(media).join(format!("{sub}.xml"));
        let xml = std::fs::read_to_string(path).ok()?;
        comment_in(&xml, &languages)
    })
}

/// The `<comment>` of a type's XML in the first of `languages` (`xml:lang`, `zh_TW` or `zh`)
/// it has. The one without a language is English: taken when English is asked for, or nothing
/// is.
fn comment_in(xml: &str, languages: &[String]) -> Option<String> {
    let mut reader = Reader::from_str(xml);
    // Inside a comment: its language.
    let mut current: Option<Option<String>> = None;
    let mut text = String::new();
    let mut found: Vec<(Option<String>, String)> = Vec::new();
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) if e.local_name().as_ref() == "comment" => {
                current = Some(language_of(&e));
                text.clear();
            }
            Ok(Event::Text(t)) if current.is_some() => text.push_str(&t.xml10_content()),
            Ok(Event::GeneralRef(r)) if current.is_some() => text.extend(ref_char(&r)),
            Ok(Event::End(e)) if e.local_name().as_ref() == "comment" => {
                if let Some(language) = current.take() {
                    let comment = text.trim();
                    if !comment.is_empty() {
                        found.push((language, comment.to_owned()));
                    }
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
    languages
        .iter()
        .find_map(|l| found.iter().find(|(lang, _)| lang.as_ref() == Some(l)))
        .or_else(|| {
            let english = languages.is_empty() || languages.iter().any(|l| l.starts_with("en"));
            english
                .then(|| found.iter().find(|(lang, _)| lang.is_none()))
                .flatten()
        })
        .map(|(_, comment)| comment.clone())
}

/// An element's `xml:lang`.
pub(super) fn language_of(e: &BytesStart) -> Option<String> {
    let mut attrs = e.attributes();
    attrs.with_checks(false);
    attrs
        .flatten()
        .find(|a| a.key.as_ref() == "xml:lang")
        .map(|a| a.value.into_owned())
}

/// The character a reference (`&amp;`, `&#x41;`) stands for; unknown entities are dropped.
pub(super) fn ref_char(r: &BytesRef) -> Option<char> {
    if let Ok(Some(c)) = r.resolve_char_ref() {
        return Some(c);
    }
    match &**r {
        "lt" => Some('<'),
        "gt" => Some('>'),
        "amp" => Some('&'),
        "apos" => Some('\''),
        "quot" => Some('"'),
        _ => None,
    }
}

/// Whether the file's first bytes read as text: UTF-8 without NUL (a character cut at the end
/// counts).
fn looks_like_text(path: &Path) -> bool {
    use std::io::Read as _;
    let mut head = [0u8; 512];
    let Ok(read) = std::fs::File::open(path).and_then(|mut f| f.read(&mut head)) else {
        return false;
    };
    let head = &head[..read];
    !head.contains(&0)
        && match std::str::from_utf8(head) {
            Ok(_) => true,
            Err(e) => e.error_len().is_none(),
        }
}

/// Shell-style matching: `*` any run, `?` one character, `[...]` one of a set (`[!...]` not).
pub(super) fn glob_match(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        let step = match p.get(pi) {
            Some('*') => {
                star = Some((pi, ti));
                pi += 1;
                continue;
            }
            Some('?') => Some(pi + 1),
            Some('[') => class_match(&p, pi, t[ti]),
            Some(c) if *c == t[ti] => Some(pi + 1),
            _ => None,
        };
        match (step, star) {
            (Some(next), _) => {
                pi = next;
                ti += 1;
            }
            (None, Some((sp, st))) => {
                pi = sp + 1;
                ti = st + 1;
                star = Some((sp, st + 1));
            }
            (None, None) => return false,
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// `c` against the class starting at `p[at]` (`[`): the index past it when it matches.
fn class_match(p: &[char], at: usize, c: char) -> Option<usize> {
    let mut i = at + 1;
    let negated = matches!(p.get(i), Some('!' | '^'));
    if negated {
        i += 1;
    }
    let mut found = false;
    let mut first = true;
    while let Some(&ch) = p.get(i) {
        if ch == ']' && !first {
            return (found != negated).then_some(i + 1);
        }
        if p.get(i + 1) == Some(&'-') && p.get(i + 2).is_some_and(|e| *e != ']') {
            found |= (ch..=p[i + 2]).contains(&c);
            i += 3;
        } else {
            found |= ch == c;
            i += 1;
        }
        first = false;
    }
    // No closing bracket: a literal `[`.
    (c == '[').then_some(at + 1)
}

#[cfg(test)]
mod tests {
    use super::{MimeDb, comment_in, glob_match, thumbnailer_types};

    fn db() -> MimeDb {
        let mut db = MimeDb::default();
        db.add(
            "# comment\n\
             50:image/jpeg:*.jpg\n\
             50:application/gzip:*.gz\n\
             50:application/x-compressed-tar:*.tar.gz\n\
             50:text/x-csrc:*.c:cs\n\
             50:text/x-c++src:*.C:cs\n\
             50:text/x-makefile:makefile\n\
             10:text/x-readme:README*\n\
             50:application/x-old:*.old\n",
            "application/x-pdf application/pdf\n",
            "text/x-csrc text/plain\napplication/x-compressed-tar application/gzip\n",
        );
        // A later (more important) folder: its own rule for .old, and one more glob.
        db.add(
            "50:application/x-old:__NOGLOBS__\n55:text/x-new:*.old\n",
            "",
            "",
        );
        db
    }

    #[test]
    fn names_give_their_type() {
        let db = db();
        assert_eq!(db.type_of_name("photo.JPG"), Some("image/jpeg"));
        // The longer extension wins.
        assert_eq!(
            db.type_of_name("src.tar.gz"),
            Some("application/x-compressed-tar")
        );
        assert_eq!(db.type_of_name("a.gz"), Some("application/gzip"));
        // Case counts where the rule says so.
        assert_eq!(db.type_of_name("main.c"), Some("text/x-csrc"));
        assert_eq!(db.type_of_name("main.C"), Some("text/x-c++src"));
        assert_eq!(db.type_of_name("Makefile"), Some("text/x-makefile"));
        // Weight decides between a literal and a pattern.
        assert_eq!(db.type_of_name("README.c"), Some("text/x-csrc"));
        assert_eq!(db.type_of_name("README"), Some("text/x-readme"));
        assert_eq!(db.type_of_name("a.old"), Some("text/x-new"));
        assert_eq!(db.type_of_name("noext"), None);
    }

    #[test]
    fn types_have_their_parents() {
        let db = db();
        assert_eq!(db.canonical("application/x-pdf"), "application/pdf");
        assert_eq!(
            db.lineage("text/x-csrc"),
            ["text/x-csrc", "text/plain", "application/octet-stream"]
        );
        assert_eq!(
            db.lineage("application/x-compressed-tar"),
            [
                "application/x-compressed-tar",
                "application/gzip",
                "application/octet-stream"
            ]
        );
        // Unlisted text types are plain text all the same.
        assert_eq!(
            db.lineage("text/x-unknown"),
            ["text/x-unknown", "text/plain", "application/octet-stream"]
        );
        assert_eq!(db.lineage("inode/directory"), ["inode/directory"]);
    }

    #[test]
    fn globs_match_as_in_a_shell() {
        assert!(glob_match("*.tar.gz", "a.tar.gz"));
        assert!(!glob_match("*.tar.gz", "a.tar.gzx"));
        assert!(glob_match("*.[ch]", "x.h"));
        assert!(!glob_match("*.[!ch]", "x.h"));
        assert!(glob_match("*.[a-c]", "x.b"));
        assert!(glob_match("?akefile", "Makefile"));
        assert!(glob_match("README*", "README"));
        assert!(glob_match("*", ""));
        assert!(glob_match("[x", "[x"));
        assert!(glob_match("*.日本", "ファイル.日本"));
    }

    #[test]
    fn types_have_icon_names_best_first() {
        let mut db = db();
        db.add_icons(
            "application/x-old:old-own\n",
            "# comment\napplication/x-compressed-tar:package-x-generic\n",
        );
        // A later folder's generic icon replaces an earlier one.
        db.add_icons("", "application/x-compressed-tar:archive-generic\n");
        assert_eq!(
            db.icon_names("application/x-compressed-tar"),
            ["application-x-compressed-tar", "archive-generic"]
        );
        assert_eq!(
            db.icon_names("application/x-old"),
            ["old-own", "application-x-old", "application-x-generic"]
        );
        assert_eq!(
            db.icon_names("image/jpeg"),
            ["image-jpeg", "image-x-generic"]
        );
        // Aliases go by the type they stand for.
        assert_eq!(
            db.icon_names("application/x-pdf"),
            ["application-pdf", "application-x-generic"]
        );
    }

    #[test]
    fn comments_come_in_the_language_asked_only() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<mime-type xmlns="http://www.freedesktop.org/standards/shared-mime-info" type="image/png">
  <!--Created automatically by update-mime-database. DO NOT EDIT!-->
  <comment>PNG image</comment>
  <comment xml:lang="zh_TW">PNG 影像</comment>
  <comment xml:lang="pt">imagem PNG</comment>
  <comment xml:lang="fr">image PNG &amp; co</comment>
  <comment xml:lang="de"></comment>
  <acronym>PNG</acronym>
</mime-type>"#;
        let langs = |list: &[&str]| list.iter().map(|l| (*l).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            comment_in(xml, &langs(&["zh_TW", "zh"])).as_deref(),
            Some("PNG 影像")
        );
        assert_eq!(
            comment_in(xml, &langs(&["pt_BR", "pt"])).as_deref(),
            Some("imagem PNG")
        );
        assert_eq!(
            comment_in(xml, &langs(&["fr"])).as_deref(),
            Some("image PNG & co")
        );
        // An empty translation counts as none, and English doesn't stand in for German: Arke's
        // own name stays.
        assert_eq!(comment_in(xml, &langs(&["de"])), None);
        assert_eq!(comment_in(xml, &langs(&["ko"])), None);
        assert_eq!(
            comment_in(xml, &langs(&["en_US", "en"])).as_deref(),
            Some("PNG image")
        );
        assert_eq!(comment_in(xml, &[]).as_deref(), Some("PNG image"));
        assert_eq!(comment_in("<mime-type/>", &[]), None);
    }

    #[test]
    fn thumbnailers_count_only_when_installed() {
        let text = "[Thumbnailer Entry]\n\
                    TryExec=evince-thumbnailer\n\
                    Exec=evince-thumbnailer -s %s %u %o\n\
                    MimeType=application/pdf;image/tiff;\n";
        assert_eq!(
            thumbnailer_types(text, |p| p == "evince-thumbnailer"),
            ["application/pdf", "image/tiff"]
        );
        assert!(thumbnailer_types(text, |_| false).is_empty());
        // Without TryExec, Exec's program.
        let exec = "[Thumbnailer Entry]\nExec=\"/opt/t/thumb\" %i %o\nMimeType=font/ttf\n";
        assert_eq!(
            thumbnailer_types(exec, |p| p == "/opt/t/thumb"),
            ["font/ttf"]
        );
        // Another group's keys don't count.
        let other = "[Other]\nExec=x\nMimeType=a/b\n";
        assert!(thumbnailer_types(other, |_| true).is_empty());
    }
}
