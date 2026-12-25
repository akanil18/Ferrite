//! What the path bar accepts besides plain paths: `~`, environment
//! variables (`%APPDATA%`, `$HOME`, `${XDG_CONFIG_HOME}`), `shell:` known
//! folders on Windows, and programs to start in the current folder
//! (`cmd`, `wt`, `code .`).

use std::path::{Path, PathBuf};

/// Expands `~`, environment variables and `shell:` names in `text`.
/// Unknown variables are left as typed.
pub fn expand(text: &str, home: Option<&Path>) -> PathBuf {
    expand_with(text, home, &|name| std::env::var(name).ok())
}

fn expand_with(text: &str, home: Option<&Path>, var: &dyn Fn(&str) -> Option<String>) -> PathBuf {
    // `%` and `$` are part of names on a server.
    if crate::remote::is_remote(Path::new(text)) {
        return PathBuf::from(text);
    }
    if let Some(folder) = shell_folder(text, var) {
        return folder;
    }
    let text = expand_vars(text, var);
    match (text.strip_prefix('~'), home) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
            home.join(rest.trim_start_matches(['/', '\\']))
        }
        _ => PathBuf::from(text),
    }
}

/// `%NAME%` (Windows) and `$NAME` / `${NAME}` (everywhere) replaced.
fn expand_vars(text: &str, var: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(['%', '$']) {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let (name, used) = if rest[i..].starts_with('%') {
            match after.find('%') {
                Some(end) if cfg!(windows) => (&after[..end], end + 1),
                _ => ("", 0),
            }
        } else if let Some(braced) = after.strip_prefix('{') {
            match braced.find('}') {
                Some(end) => (&braced[..end], end + 2),
                None => ("", 0),
            }
        } else {
            let end = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            (&after[..end], end)
        };
        match (!name.is_empty()).then(|| var(name)).flatten() {
            Some(value) => {
                out.push_str(&value);
                rest = &after[used..];
            }
            None => {
                out.push_str(&rest[i..=i]);
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `shell:Downloads` and friends (Windows), plus anything after them.
fn shell_folder(text: &str, var: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    if !cfg!(windows) {
        return None;
    }
    let rest = text
        .get(..6)
        .filter(|p| p.eq_ignore_ascii_case("shell:"))
        .map(|_| &text[6..])?;
    let (name, tail) = match rest.find(['/', '\\']) {
        Some(i) => (&rest[..i], rest[i + 1..].to_owned()),
        None => (rest, String::new()),
    };
    let profile = || var("USERPROFILE").map(PathBuf::from);
    let appdata = || var("APPDATA").map(PathBuf::from);
    let start_menu = || appdata().map(|a| a.join(r"Microsoft\Windows\Start Menu"));
    let base = match name.to_ascii_lowercase().as_str() {
        "downloads" => profile().map(|p| p.join("Downloads")),
        "desktop" => profile().map(|p| p.join("Desktop")),
        "personal" | "documents" | "mydocuments" => profile().map(|p| p.join("Documents")),
        "my pictures" | "pictures" => profile().map(|p| p.join("Pictures")),
        "my music" | "music" => profile().map(|p| p.join("Music")),
        "my video" | "videos" => profile().map(|p| p.join("Videos")),
        "profile" => profile(),
        "appdata" => appdata(),
        "local appdata" | "localappdata" => var("LOCALAPPDATA").map(PathBuf::from),
        "start menu" => start_menu(),
        "programs" => start_menu().map(|s| s.join("Programs")),
        "startup" => start_menu().map(|s| s.join(r"Programs\Startup")),
        "sendto" => appdata().map(|a| a.join(r"Microsoft\Windows\SendTo")),
        "recent" => appdata().map(|a| a.join(r"Microsoft\Windows\Recent")),
        "templates" => appdata().map(|a| a.join(r"Microsoft\Windows\Templates")),
        "windows" => var("SystemRoot").map(PathBuf::from),
        "system" => var("SystemRoot").map(|r| PathBuf::from(r).join("System32")),
        "programfiles" => var("ProgramFiles").map(PathBuf::from),
        "common startup" => var("ProgramData")
            .map(|d| PathBuf::from(d).join(r"Microsoft\Windows\Start Menu\Programs\Startup")),
        _ => None,
    }?;
    Some(if tail.is_empty() {
        base
    } else {
        base.join(tail)
    })
}

/// The usual folders under `home` for the sidebar: Desktop, Downloads,
/// Documents, Pictures, Music and Videos (Movies on macOS). Paths only; they
/// are not checked on disk.
pub fn special_folders(home: &Path) -> Vec<(&'static str, PathBuf)> {
    let videos = if cfg!(target_os = "macos") {
        "Movies"
    } else {
        "Videos"
    };
    [
        ("Desktop", "Desktop"),
        ("Downloads", "Downloads"),
        ("Documents", "Documents"),
        ("Pictures", "Pictures"),
        ("Music", "Music"),
        ("Videos", videos),
    ]
    .into_iter()
    .map(|(title, dir)| (title, home.join(dir)))
    .collect()
}

/// Whether `text` names a place rather than a program: it has a separator,
/// a drive, `~`, a variable or `shell:`.
pub fn looks_like_place(text: &str) -> bool {
    let first = text.split_whitespace().next().unwrap_or("");
    first.contains(['/', '\\', '%', '$'])
        || first.starts_with('~')
        || first.starts_with('.')
        || first.len() >= 2 && first.as_bytes()[1] == b':'
        || text
            .get(..6)
            .is_some_and(|p| p.eq_ignore_ascii_case("shell:"))
}

/// Splits a command line into words; double quotes group words.
pub fn split_command(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut quoted = false;
    let mut any = false;
    for c in text.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                any = true;
            }
            c if c.is_whitespace() && !quoted => {
                if any {
                    words.push(std::mem::take(&mut word));
                    any = false;
                }
            }
            c => {
                word.push(c);
                any = true;
            }
        }
    }
    if any {
        words.push(word);
    }
    words
}

/// Finds `program` on `PATH` (trying `PATHEXT` extensions on Windows).
/// Reads the disk: call off the UI thread.
pub fn find_program(program: &str) -> Option<PathBuf> {
    if program.contains(['/', '\\']) {
        return None;
    }
    let path = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        let has_ext = Path::new(program).extension().is_some();
        let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        let mut exts: Vec<String> = pathext.split(';').map(str::to_lowercase).collect();
        if has_ext {
            exts.insert(0, String::new());
        }
        exts
    } else {
        vec![String::new()]
    };
    std::env::split_paths(&path).find_map(|dir| {
        exts.iter().find_map(|ext| {
            let candidate = dir.join(format!("{program}{ext}"));
            is_program(&candidate).then_some(candidate)
        })
    })
}

#[cfg(unix)]
fn is_program(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_program(path: &Path) -> bool {
    // App execution aliases (wt.exe) are reparse points with no size.
    std::fs::symlink_metadata(path).is_ok_and(|m| !m.is_dir())
}

/// Starts `command` (a program on `PATH` and its arguments) in `dir`,
/// without waiting for it. Console programs get their own window.
pub fn run(command: &str, dir: &Path) -> Result<(), String> {
    let words = split_command(command);
    let Some((program, args)) = words.split_first() else {
        return Err("nothing to run".into());
    };
    let found =
        find_program(program).ok_or_else(|| format!("No folder or program named \"{program}\""))?;
    let mut cmd = std::process::Command::new(&found);
    cmd.args(args).current_dir(dir);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        cmd.creation_flags(CREATE_NEW_CONSOLE);
    }
    cmd.spawn()
        .map(drop)
        .map_err(|e| format!("Could not start {program}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn special_folders_sit_under_home() {
        let home = Path::new("/home/me");
        let folders = special_folders(home);
        assert_eq!(folders.len(), 6);
        assert_eq!(folders[1], ("Downloads", home.join("Downloads")));
        assert!(folders.iter().all(|(_, p)| p.starts_with(home)));
    }

    fn vars(name: &str) -> Option<String> {
        match name {
            "APPDATA" => Some(r"C:\Users\me\AppData\Roaming".into()),
            "USERPROFILE" => Some(r"C:\Users\me".into()),
            "HOME" => Some("/home/me".into()),
            _ => None,
        }
    }

    #[test]
    fn expands_variables_home_and_shell_folders() {
        let home = Path::new("/home/me");
        let x = |t: &str| expand_with(t, Some(home), &vars);
        assert_eq!(x("~/src"), home.join("src"));
        assert_eq!(x("$HOME/x"), PathBuf::from("/home/me/x"));
        assert_eq!(x("${HOME}/x"), PathBuf::from("/home/me/x"));
        assert_eq!(x("$NOPE/x"), PathBuf::from("$NOPE/x"));
        assert_eq!(x("100$"), PathBuf::from("100$"));
        if cfg!(windows) {
            assert_eq!(
                x(r"%APPDATA%\Code"),
                PathBuf::from(r"C:\Users\me\AppData\Roaming\Code")
            );
            assert_eq!(x("%NOPE%"), PathBuf::from("%NOPE%"));
            assert_eq!(x("50%"), PathBuf::from("50%"));
            assert_eq!(
                x("shell:Downloads"),
                PathBuf::from(r"C:\Users\me\Downloads")
            );
            assert_eq!(
                x(r"shell:startup\x"),
                PathBuf::from(
                    r"C:\Users\me\AppData\Roaming\Microsoft\Windows\Start Menu\Programs\Startup\x"
                )
            );
            assert_eq!(x("shell:unknown"), PathBuf::from("shell:unknown"));
        } else {
            assert_eq!(x("%APPDATA%"), PathBuf::from("%APPDATA%"));
        }
    }

    #[test]
    fn tells_places_from_commands() {
        for place in [
            "~",
            "./x",
            "src/x",
            r"C:\",
            "D:",
            "%APPDATA%",
            "$HOME",
            "shell:Downloads",
        ] {
            assert!(looks_like_place(place), "{place}");
        }
        for command in ["cmd", "code .", "wt", "powershell -NoExit", "notes"] {
            assert!(!looks_like_place(command), "{command}");
        }
    }

    #[test]
    fn splits_command_lines() {
        assert_eq!(split_command("code ."), ["code", "."]);
        assert_eq!(
            split_command(r#"git log  "--format=%h %s""#),
            ["git", "log", "--format=%h %s"]
        );
        assert_eq!(split_command(r#"echo """#), ["echo", ""]);
        assert!(split_command("   ").is_empty());
    }

    #[test]
    fn finds_programs_on_path() {
        let shell = if cfg!(windows) { "cmd" } else { "sh" };
        assert!(find_program(shell).is_some());
        assert!(find_program("ferrite-no-such-program").is_none());
        assert!(run("ferrite-no-such-program", Path::new(".")).is_err());
    }
}
