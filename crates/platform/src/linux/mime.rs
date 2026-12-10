//! A file's type as a MIME type (`image/png`), as the freedesktop shared-mime-info database
//! names it: from its name (`globs2`), else a quick look at its first bytes (text or not).
//! Types also have aliases and parents (`aliases`, `subclasses`), which the apps registered for
//! a type are looked up through.

use std::collections::HashMap;
use std::path::Path;
use std::sync::OnceLock;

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
            }
            db
        })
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
    use super::{MimeDb, glob_match};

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
}
