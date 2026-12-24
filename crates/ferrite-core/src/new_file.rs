//! Kinds of new file for the New menu: plain text and Markdown everywhere,
//! plus on Windows the types apps register under `ShellNew` (empty files,
//! templates and fixed bytes, as Explorer's New menu offers them).

use std::path::PathBuf;

/// One entry of the New menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewKind {
    /// "Text Document", "Microsoft Word Document".
    pub name: String,
    /// Extension with its dot: ".txt".
    pub ext: String,
    /// A file to copy, if the type has one.
    pub template: Option<PathBuf>,
    /// Bytes to write when there is no template (often empty).
    pub data: Vec<u8>,
}

impl NewKind {
    fn empty(name: &str, ext: &str) -> Self {
        Self {
            name: name.to_owned(),
            ext: ext.to_owned(),
            template: None,
            data: Vec::new(),
        }
    }

    /// The name a new file of this kind gets: "New Text Document.txt".
    pub fn file_name(&self) -> String {
        format!("New {}{}", self.name, self.ext)
    }
}

/// Text and Markdown, available on every system.
pub fn builtin() -> Vec<NewKind> {
    vec![
        NewKind::empty("Text Document", ".txt"),
        NewKind::empty("Markdown Document", ".md"),
    ]
}

/// The built-in kinds followed by the registered ones (sorted by name),
/// without repeating an extension. Reads the registry: call off the UI
/// thread.
pub fn all() -> Vec<NewKind> {
    let mut kinds = builtin();
    let mut more = registered();
    more.sort_by_key(|k| k.name.to_lowercase());
    for kind in more {
        if !kinds.iter().any(|k| k.ext.eq_ignore_ascii_case(&kind.ext)) {
            kinds.push(kind);
        }
    }
    kinds
}

#[cfg(not(windows))]
fn registered() -> Vec<NewKind> {
    Vec::new()
}

#[cfg(windows)]
fn registered() -> Vec<NewKind> {
    reg::shell_new()
}

/// Expands `%NAME%` environment variables, leaving unknown ones as they are.
pub fn expand_env(text: &str, var: impl Fn(&str) -> Option<String>) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('%') {
            Some(end) if end > 0 => {
                let name = &after[..end];
                match var(name) {
                    Some(value) => out.push_str(&value),
                    None => out.push_str(&rest[start..start + end + 2]),
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push('%');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(windows)]
mod reg {
    use super::{NewKind, expand_env};
    use std::path::{Path, PathBuf};
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CLASSES_ROOT, KEY_READ, REG_BINARY, REG_EXPAND_SZ, REG_SZ, RegCloseKey,
        RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW,
    };

    /// An open registry key, closed on drop.
    struct Key(HKEY);

    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: the handle came from RegOpenKeyExW and is closed once.
            unsafe { RegCloseKey(self.0) };
        }
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn open(parent: HKEY, path: &str) -> Option<Key> {
        let mut out: HKEY = std::ptr::null_mut();
        let path = wide(path);
        // SAFETY: valid null-terminated path and out pointer.
        let err = unsafe { RegOpenKeyExW(parent, path.as_ptr(), 0, KEY_READ, &mut out) };
        (err == 0).then_some(Key(out))
    }

    /// Subkey names of `key`.
    fn subkeys(key: &Key) -> Vec<String> {
        let mut names = Vec::new();
        let mut buf = vec![0u16; 512];
        for index in 0.. {
            let mut len = buf.len() as u32;
            // SAFETY: `buf` holds `len` u16s; other out pointers are unused.
            let err = unsafe {
                RegEnumKeyExW(
                    key.0,
                    index,
                    buf.as_mut_ptr(),
                    &mut len,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            match err {
                0 => names.push(String::from_utf16_lossy(&buf[..len as usize])),
                234 => continue, // ERROR_MORE_DATA: a name too long to matter
                _ => break,      // ERROR_NO_MORE_ITEMS
            }
        }
        names
    }

    /// A value's type and bytes; `name` "" is the default value.
    fn value(key: &Key, name: &str) -> Option<(u32, Vec<u8>)> {
        let name = wide(name);
        let (mut ty, mut size) = (0u32, 0u32);
        // SAFETY: a size query with no buffer.
        let err = unsafe {
            RegQueryValueExW(
                key.0,
                name.as_ptr(),
                std::ptr::null(),
                &mut ty,
                std::ptr::null_mut(),
                &mut size,
            )
        };
        if err != 0 {
            return None;
        }
        let mut data = vec![0u8; size as usize];
        // SAFETY: `data` holds `size` bytes.
        let err = unsafe {
            RegQueryValueExW(
                key.0,
                name.as_ptr(),
                std::ptr::null(),
                &mut ty,
                data.as_mut_ptr(),
                &mut size,
            )
        };
        data.truncate(size as usize);
        (err == 0).then_some((ty, data))
    }

    fn text(ty: u32, data: &[u8]) -> Option<String> {
        if ty != REG_SZ && ty != REG_EXPAND_SZ {
            return None;
        }
        let units: Vec<u16> = data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .take_while(|&u| u != 0)
            .collect();
        let s = String::from_utf16_lossy(&units);
        Some(if ty == REG_EXPAND_SZ {
            expand_env(&s, |n| std::env::var(n).ok())
        } else {
            s
        })
    }

    fn string(key: &Key, name: &str) -> Option<String> {
        let (ty, data) = value(key, name)?;
        text(ty, &data).filter(|s| !s.is_empty())
    }

    /// `@dll,-123` resource strings, resolved through the shell.
    fn indirect(s: String) -> Option<String> {
        if !s.starts_with('@') {
            return Some(s);
        }
        let src = wide(&s);
        let mut buf = vec![0u16; 512];
        // SAFETY: `src` is null-terminated and `buf` holds 512 u16s.
        let hr = unsafe {
            windows_sys::Win32::UI::Shell::SHLoadIndirectString(
                src.as_ptr(),
                buf.as_mut_ptr(),
                buf.len() as u32,
                std::ptr::null(),
            )
        };
        let len = buf.iter().position(|&u| u == 0).unwrap_or(0);
        (hr == 0 && len > 0).then(|| String::from_utf16_lossy(&buf[..len]))
    }

    /// Folders Explorer looks in for a `ShellNew` template given by name.
    fn template_dirs() -> Vec<PathBuf> {
        let env = |n: &str| std::env::var_os(n).map(PathBuf::from);
        [
            env("APPDATA").map(|p| p.join(r"Microsoft\Windows\Templates")),
            env("ProgramData").map(|p| p.join(r"Microsoft\Windows\Templates")),
            env("SystemRoot").map(|p| p.join("ShellNew")),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    fn find_template(name: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
        let path = Path::new(name);
        if path.is_absolute() {
            return path.is_file().then(|| path.to_path_buf());
        }
        dirs.iter().map(|d| d.join(name)).find(|p| p.is_file())
    }

    /// One extension's `ShellNew` entry, if it has one Ferrite can make.
    fn kind(ext: &str, dirs: &[PathBuf]) -> Option<NewKind> {
        let key = open(HKEY_CLASSES_ROOT, ext)?;
        let prog_id = string(&key, "");
        let shell_new = open(key.0, "ShellNew").or_else(|| {
            let id = prog_id.as_deref()?;
            open(key.0, &format!(r"{id}\ShellNew"))
        })?;
        let (template, data) = if let Some(file) = string(&shell_new, "FileName") {
            (Some(find_template(&file, dirs)?), Vec::new())
        } else if let Some((ty, bytes)) = value(&shell_new, "Data") {
            let data = match ty {
                REG_BINARY => bytes,
                _ => text(ty, &bytes)?.into_bytes(),
            };
            (None, data)
        } else if value(&shell_new, "NullFile").is_some() {
            (None, Vec::new())
        } else {
            return None; // `Command` and friends run programs: not offered
        };
        let class = prog_id.and_then(|id| open(HKEY_CLASSES_ROOT, &id));
        let name = class
            .as_ref()
            .and_then(|c| string(c, "FriendlyTypeName").or_else(|| string(c, "")))
            .and_then(indirect)?;
        Some(NewKind {
            name,
            ext: ext.to_owned(),
            template,
            data,
        })
    }

    pub fn shell_new() -> Vec<NewKind> {
        let Some(root) = open(HKEY_CLASSES_ROOT, "") else {
            return Vec::new();
        };
        let dirs = template_dirs();
        subkeys(&root)
            .into_iter()
            .filter(|n| n.starts_with('.'))
            .filter(|n| {
                ![".lnk", ".library-ms"]
                    .iter()
                    .any(|x| n.eq_ignore_ascii_case(x))
            })
            .filter_map(|ext| kind(&ext, &dirs))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_builtins() {
        let kinds = builtin();
        assert_eq!(kinds[0].file_name(), "New Text Document.txt");
        assert_eq!(kinds[1].file_name(), "New Markdown Document.md");
        let all = all();
        assert_eq!(all[..2], kinds[..]);
        let mut exts: Vec<_> = all.iter().map(|k| k.ext.to_lowercase()).collect();
        exts.sort();
        exts.dedup();
        assert_eq!(exts.len(), all.len(), "no extension twice");
    }

    #[test]
    fn expands_environment_variables() {
        let var = |n: &str| (n == "HOME").then(|| "/home/me".to_owned());
        assert_eq!(expand_env("%HOME%/t.docx", var), "/home/me/t.docx");
        assert_eq!(expand_env("%NOPE%/x", var), "%NOPE%/x");
        assert_eq!(expand_env("100% sure", var), "100% sure");
        assert_eq!(expand_env("a %% b", var), "a %% b");
    }
}
