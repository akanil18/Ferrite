//! What to open, from the command line. Ferrite accepts the same arguments
//! as `explorer.exe`, so tools that start Explorer work with it too:
//! `ferrite <folder>`, `ferrite <file>` (opens its folder and selects it),
//! `ferrite /select,<file>`, `ferrite /root,<folder>`, and the `/e`, `/n`
//! and `/separate` switches (ignored).

use std::path::{Path, PathBuf};

/// A folder to open and an item in it to select.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Request {
    pub dir: Option<PathBuf>,
    pub select: Option<PathBuf>,
}

/// Parses the arguments after the program name.
pub fn parse(args: &[String]) -> Request {
    let text = args.join(" ");
    let text = text.trim();
    if text.is_empty() {
        return Request::default();
    }
    // A plain path (no Explorer switches) may itself contain commas.
    if !text.starts_with('/') && !text.starts_with(',') {
        return Request {
            dir: Some(clean(text)),
            select: None,
        };
    }
    let mut request = Request::default();
    let mut tokens = split_commas(text).into_iter();
    while let Some(token) = tokens.next() {
        match token.to_ascii_lowercase().as_str() {
            "/select" => request.select = tokens.next().map(|t| clean(&t)),
            "/root" => request.dir = tokens.next().map(|t| clean(&t)),
            "" | "/e" | "/n" | "/separate" => {}
            t if t.starts_with('/') || t.starts_with("::{") => {}
            _ => request.dir = Some(clean(&token)),
        }
    }
    if request.dir.is_none() {
        request.dir = request
            .select
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
    }
    request
}

/// Splits on commas outside double quotes, trimming each part. Windows has
/// already removed the quotes of `/select,"C:\a,b"`, so after `/select` and
/// `/root` a comma only ends the path when another switch follows it.
fn split_commas(text: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for (i, c) in text.char_indices() {
        let in_path = parts
            .last()
            .is_some_and(|p| ["/select", "/root"].contains(&p.to_ascii_lowercase().as_str()));
        let ends = !in_path || text[i + c.len_utf8()..].trim_start().starts_with('/');
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted && ends => {
                parts.push(std::mem::take(&mut current).trim().to_owned());
            }
            _ => current.push(c),
        }
    }
    parts.push(current.trim().to_owned());
    parts
}

/// A path as typed: quotes removed, and `C:"` (what `"%V"` becomes for a
/// drive root) read as `C:\`.
fn clean(text: &str) -> PathBuf {
    let t = text.trim().trim_matches('"');
    let bytes = t.as_bytes();
    if bytes.len() == 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
        return PathBuf::from(format!("{t}\\"));
    }
    PathBuf::from(t)
}

impl Request {
    /// Makes relative paths absolute against `cwd`, and turns a file given
    /// as the folder into "its folder, with it selected". `is_file` is asked
    /// about the folder (a disk check, done once at startup).
    pub fn resolve(mut self, cwd: &Path, is_file: impl Fn(&Path) -> bool) -> Request {
        self.dir = self.dir.map(|d| cwd.join(d));
        self.select = self.select.map(|s| cwd.join(s));
        if let Some(dir) = self.dir.clone()
            && self.select.is_none()
            && is_file(&dir)
        {
            self.dir = dir.parent().map(Path::to_path_buf);
            self.select = Some(dir);
        }
        self
    }

    /// One line for the single-instance channel: `dir<TAB>select`.
    pub fn to_line(&self) -> String {
        let text = |p: &Option<PathBuf>| {
            p.as_ref()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        format!("{}\t{}", text(&self.dir), text(&self.select))
    }

    pub fn from_line(line: &str) -> Request {
        let mut parts = line.trim_end_matches(['\r', '\n']).splitn(2, '\t');
        let mut next = || parts.next().filter(|p| !p.is_empty()).map(PathBuf::from);
        Request {
            dir: next(),
            select: next(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn plain_paths_and_explorer_switches() {
        assert_eq!(parse(&[]), Request::default());
        assert_eq!(
            parse(&args(&[r"C:\a,b\c"])).dir,
            Some(PathBuf::from(r"C:\a,b\c"))
        );
        let r = parse(&args(&[r#"/select,"C:\My Files\x.txt""#]));
        assert_eq!(r.select, Some(PathBuf::from(r"C:\My Files\x.txt")));
        // Only Windows reads `\` as a separator.
        #[cfg(windows)]
        assert_eq!(r.dir, Some(PathBuf::from(r"C:\My Files")));
        // Windows splits unquoted spaces into several arguments.
        let r = parse(&args(&["/select,C:\\My", "Files\\x.txt"]));
        assert_eq!(r.select, Some(PathBuf::from(r"C:\My Files\x.txt")));
        // Commas inside the path, whose quotes Windows already removed.
        let r = parse(&args(&[r"/select,C:\a, b\x,y.txt"]));
        assert_eq!(r.select, Some(PathBuf::from(r"C:\a, b\x,y.txt")));
        let r = parse(&args(&[r"/root,C:\a,b,/select,C:\a,b\c"]));
        assert_eq!(r.dir, Some(PathBuf::from(r"C:\a,b")));
        assert_eq!(r.select, Some(PathBuf::from(r"C:\a,b\c")));
        let r = parse(&args(&["/e,/root,D:\\work"]));
        assert_eq!(r.dir, Some(PathBuf::from(r"D:\work")));
        assert_eq!(
            parse(&args(&["/n,", r"E:\"])).dir,
            Some(PathBuf::from(r"E:\"))
        );
        // "%V" for a drive root arrives as `C:"`.
        assert_eq!(parse(&args(&["C:\""])).dir, Some(PathBuf::from("C:\\")));
        // Shell namespaces (This PC) are ignored.
        assert_eq!(parse(&args(&["/e,::{20D04FE0}"])).dir, None);
    }

    #[test]
    fn files_open_their_folder_and_relative_paths_resolve() {
        let cwd = Path::new("/work");
        let r = parse(&args(&["notes.md"])).resolve(cwd, |p| p.ends_with("notes.md"));
        assert_eq!(r.dir, Some(PathBuf::from("/work")));
        assert_eq!(r.select, Some(PathBuf::from("/work/notes.md")));
        let r = parse(&args(&["src"])).resolve(cwd, |_| false);
        assert_eq!(r.dir, Some(PathBuf::from("/work/src")));
    }

    #[test]
    fn requests_round_trip_through_a_line() {
        let r = Request {
            dir: Some(PathBuf::from("/a b")),
            select: Some(PathBuf::from("/a b/c")),
        };
        assert_eq!(Request::from_line(&(r.to_line() + "\n")), r);
        let only_dir = Request {
            dir: Some(PathBuf::from("/x")),
            select: None,
        };
        assert_eq!(Request::from_line(&only_dir.to_line()), only_dir);
    }
}
