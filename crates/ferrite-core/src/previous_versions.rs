//! Older versions of a file or folder, from Windows' shadow copies
//! (System Protection, backups) and from File History. Neither needs admin
//! rights to read. Everything here but the plans reads the disk, maybe a
//! slow backup drive: call it off the UI thread.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use crate::ops::{Op, REPLACED_PREFIX};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The number of the shadow copy; later ones have higher numbers.
    ShadowCopy(u32),
    FileHistory,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    /// Where the old version can be read and copied from.
    pub path: PathBuf,
    pub modified: SystemTime,
    pub size: u64,
    pub is_dir: bool,
    pub source: Source,
}

/// Where to look for older versions of one path.
#[derive(Clone, Debug, Default)]
pub struct Stores {
    /// The root of the volume the path is on.
    pub volume: PathBuf,
    /// Shadow copies of that volume: number and root folder.
    pub shadows: Vec<(u32, PathBuf)>,
    /// `Data` folders of File History backups.
    pub history: Vec<PathBuf>,
}

impl Stores {
    /// The stores of this computer that may know `path`.
    pub fn for_path(path: &Path) -> Self {
        imp::stores(path)
    }
}

/// Older versions of `path`, newest first. Versions equal to the current
/// file, or to each other (same date and size), are left out.
pub fn find(path: &Path, stores: &Stores) -> Vec<Version> {
    let mut found = in_shadows(path, stores);
    let current = path.metadata().ok();
    let is_dir = current.as_ref().is_some_and(std::fs::Metadata::is_dir);
    // File History keeps no versions of a folder as a whole.
    if !is_dir {
        for data in &stores.history {
            in_history(path, data, &mut found);
        }
    }
    found.retain(|v| v.is_dir == is_dir);
    if is_dir {
        // A folder's date says nothing about the files deeper down, so
        // every shadow copy may differ.
        found.sort_by_key(|v| match v.source {
            Source::ShadowCopy(n) => std::cmp::Reverse(n),
            Source::FileHistory => std::cmp::Reverse(0),
        });
        return found;
    }
    let mut seen: HashSet<(SystemTime, u64)> = current
        .and_then(|m| Some((m.modified().ok()?, m.len())))
        .into_iter()
        .collect();
    found.retain(|v| seen.insert((v.modified, v.size)));
    found.sort_by_key(|v| std::cmp::Reverse(v.modified));
    found
}

fn version(path: PathBuf, source: Source) -> Option<Version> {
    let meta = path.metadata().ok()?;
    Some(Version {
        modified: meta.modified().ok()?,
        size: meta.len(),
        is_dir: meta.is_dir(),
        path,
        source,
    })
}

fn in_shadows(path: &Path, stores: &Stores) -> Vec<Version> {
    let Ok(inside) = path.strip_prefix(&stores.volume) else {
        return Vec::new();
    };
    stores
        .shadows
        .iter()
        .filter_map(|(n, root)| version(root.join(inside), Source::ShadowCopy(*n)))
        .collect()
}

fn in_history(path: &Path, data: &Path, found: &mut Vec<Version>) {
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return;
    };
    let Some(dir) = history_dir(data, dir) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    found.extend(
        entries
            .flatten()
            .filter(|e| original_name(&e.file_name()).is_some_and(|n| same_name(&n, name)))
            .filter_map(|e| version(e.path(), Source::FileHistory)),
    );
}

/// `C:\Users\me` is backed up in `Data\C\Users\me`.
fn history_dir(data: &Path, dir: &Path) -> Option<PathBuf> {
    let mut out = data.to_path_buf();
    for part in dir.components() {
        match part {
            Component::Prefix(p) => match p.kind() {
                std::path::Prefix::Disk(d) | std::path::Prefix::VerbatimDisk(d) => {
                    out.push(char::from(d).to_ascii_uppercase().to_string());
                }
                _ => return None,
            },
            Component::RootDir => {}
            Component::Normal(name) => out.push(name),
            Component::CurDir | Component::ParentDir => return None,
        }
    }
    Some(out)
}

/// `report.txt` for `report (2026_12_01 10_30_00 UTC).txt`, the name File
/// History gives a backup.
fn original_name(backup: &OsStr) -> Option<OsString> {
    let backup = backup.to_str()?;
    let end = backup.rfind(" UTC)")?;
    let start = backup[..end].rfind(" (")?;
    let stamp = &backup[start + 2..end];
    let shape: String = stamp
        .chars()
        .map(|c| if c.is_ascii_digit() { '0' } else { c })
        .collect();
    let ext = &backup[end + " UTC)".len()..];
    (shape == "0000_00_00 00_00_00" && (ext.is_empty() || ext.starts_with('.')))
        .then(|| format!("{}{ext}", &backup[..start]).into())
}

fn same_name(a: &OsStr, b: &OsStr) -> bool {
    a == b
        || (cfg!(windows)
            && a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase())
}

/// Puts `version` in the place of `path`. What is there now goes to the
/// trash, under a name of its own so that undo finds exactly it.
pub fn plan_restore(path: &Path, version: &Version) -> Vec<Op> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let aside = path.with_file_name(format!("{REPLACED_PREFIX}{}-v-{name}", std::process::id()));
    vec![
        Op::Move {
            from: path.to_path_buf(),
            to: aside.clone(),
        },
        Op::Trash { path: aside },
        Op::Copy {
            from: version.path.clone(),
            to: path.to_path_buf(),
        },
    ]
}

/// Puts a copy of `version` next to `path`: `report (2026-12-01 10.30).txt`.
pub fn plan_copy(path: &Path, version: &Version) -> Op {
    let date = chrono::DateTime::<chrono::Local>::from(version.modified).format("%Y-%m-%d %H.%M");
    let part = |p: Option<&OsStr>| p.unwrap_or_default().to_string_lossy().into_owned();
    let mut name = match version.source {
        // Several copies of a folder can have the same date.
        Source::ShadowCopy(n) if version.is_dir => {
            format!("{} ({date}, shadow copy {n})", part(path.file_name()))
        }
        _ if version.is_dir => format!("{} ({date})", part(path.file_name())),
        _ => format!("{} ({date})", part(path.file_stem())),
    };
    if !version.is_dir && path.extension().is_some() {
        name = format!("{name}.{}", part(path.extension()));
    }
    Op::Copy {
        from: version.path.clone(),
        to: path.with_file_name(name),
    }
}

/// The `Data` folder named by a File History `Config1.xml`.
#[cfg_attr(not(windows), allow(dead_code))]
fn data_folder(config: &str) -> Option<PathBuf> {
    let value = |tag: &str| {
        let (_, rest) = config.split_once(&format!("<{tag}>"))?;
        let (value, _) = rest.split_once(&format!("</{tag}>"))?;
        let value = value
            .trim()
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&");
        (!value.is_empty()).then_some(value)
    };
    if let Some(store) = value("TargetBackupStorePath") {
        return Some(store.into());
    }
    let mut data = PathBuf::from(value("TargetUrl")?);
    data.extend([
        "FileHistory",
        &value("UserName")?,
        &value("PCName")?,
        "Data",
    ]);
    Some(data)
}

#[cfg(not(windows))]
mod imp {
    use super::{Path, Stores};

    pub fn stores(_path: &Path) -> Stores {
        Stores::default()
    }
}

#[cfg(windows)]
mod imp {
    use super::{Path, PathBuf, Stores, data_folder};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows_sys::Win32::Storage::FileSystem::{
        GetDriveTypeW, GetVolumeInformationW, GetVolumePathNameW,
    };
    use windows_sys::Win32::System::WindowsProgramming::DRIVE_REMOTE;

    /// Listing shadow copies needs admin rights, opening one does not, so
    /// their numbers are tried in turn. Windows keeps at most 512 per
    /// volume; a number that does not exist fails at once.
    const HIGHEST_SHADOW: u32 = 1024;

    pub fn stores(path: &Path) -> Stores {
        let (volume, shadows) = shadows(path).unwrap_or_default();
        Stores {
            volume,
            shadows,
            history: history(),
        }
    }

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain([0]).collect()
    }

    /// The volume `path` is on and the shadow copies of it.
    fn shadows(path: &Path) -> Option<(PathBuf, Vec<(u32, PathBuf)>)> {
        let path = wide(path);
        let mut root = vec![0u16; path.len().max(261)];
        // SAFETY: `path` is NUL-terminated; the buffer and its length match.
        let ok =
            unsafe { GetVolumePathNameW(path.as_ptr(), root.as_mut_ptr(), root.len() as u32) != 0 };
        // SAFETY: a successful call left a NUL-terminated string in `root`.
        if !ok || unsafe { GetDriveTypeW(root.as_ptr()) } == DRIVE_REMOTE {
            return None;
        }
        let end = root.iter().position(|&c| c == 0)?;
        let volume = PathBuf::from(std::ffi::OsString::from_wide(&root[..end]));
        // A shadow copy has the serial number of its volume.
        let serial = serial_of(&volume)?;
        let shadows = (1..=HIGHEST_SHADOW)
            .map(|n| {
                let root = format!(r"\\?\GLOBALROOT\Device\HarddiskVolumeShadowCopy{n}\");
                (n, PathBuf::from(root))
            })
            .filter(|(_, root)| serial_of(root) == Some(serial))
            .collect();
        Some((volume, shadows))
    }

    fn serial_of(root: &Path) -> Option<u32> {
        let root = wide(root);
        let mut serial = 0;
        // SAFETY: `root` is NUL-terminated, `serial` is valid, and the
        // other out values are optional.
        let ok = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                std::ptr::null_mut(),
                0,
                &mut serial,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
            )
        };
        (ok != 0).then_some(serial)
    }

    fn history() -> Vec<PathBuf> {
        let Some(local) = std::env::var_os("LOCALAPPDATA") else {
            return Vec::new();
        };
        let dir = Path::new(&local).join(r"Microsoft\Windows\FileHistory\Configuration");
        // Two copies of the same settings; one may be half written.
        let mut found: Vec<PathBuf> = ["Config1.xml", "Config2.xml"]
            .iter()
            .filter_map(|name| data_folder(&decode(&std::fs::read(dir.join(name)).ok()?)))
            .collect();
        found.dedup();
        found
    }

    fn decode(bytes: &[u8]) -> String {
        match bytes.strip_prefix(&[0xFF, 0xFE]) {
            Some(utf16) => {
                let (pairs, _) = utf16.as_chunks::<2>();
                let units: Vec<u16> = pairs.iter().map(|c| u16::from_le_bytes(*c)).collect();
                String::from_utf16_lossy(&units)
            }
            None => String::from_utf8_lossy(bytes).into_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{FolderTrash, execute};
    use std::fs;
    use std::time::Duration;

    fn write(path: &Path, text: &str, age_days: u64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
        let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 - age_days * 86_400);
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(time)
            .unwrap();
    }

    #[test]
    fn finds_versions_in_both_stores_newest_first_without_doubles() {
        let tmp = tempfile::tempdir().unwrap();
        let p = |s: &str| tmp.path().join(s);
        let file = p("live/docs/a.txt");
        write(&file, "now", 0);
        write(&p("s1/docs/a.txt"), "oldest", 9);
        write(&p("s2/docs/a.txt"), "older", 5);
        write(&p("s3/docs/a.txt"), "now", 0); // unchanged since
        let data = p("Data");
        let backup = history_dir(&data, file.parent().unwrap()).unwrap();
        write(&backup.join("a (2026_01_02 03_04_05 UTC).txt"), "middle", 7);
        write(&backup.join("a (2026_01_03 03_04_05 UTC).txt"), "older", 5); // as in s2
        write(&backup.join("ab (2026_01_02 03_04_05 UTC).txt"), "other", 3);
        let stores = Stores {
            volume: p("live"),
            shadows: vec![(1, p("s1")), (2, p("s2")), (3, p("s3")), (4, p("gone"))],
            history: vec![data],
        };
        let texts = |versions: &[Version]| -> Vec<String> {
            versions
                .iter()
                .map(|v| fs::read_to_string(&v.path).unwrap())
                .collect()
        };
        let found = find(&file, &stores);
        assert_eq!(texts(&found), ["older", "middle", "oldest"]);
        assert_eq!(found[1].source, Source::FileHistory);
        // Folders: every shadow copy that has it, the latest first.
        let folders = find(&p("live/docs"), &stores);
        let numbers: Vec<Source> = folders.iter().map(|v| v.source).collect();
        assert_eq!(numbers, [3, 2, 1].map(Source::ShadowCopy));
        assert!(find(&file, &Stores::default()).is_empty());
    }

    #[test]
    fn restoring_and_copying_can_be_undone() {
        let tmp = tempfile::tempdir().unwrap();
        let p = |s: &str| tmp.path().join(s);
        let trash = FolderTrash { dir: p("trash") };
        write(&p("d/a.b.txt"), "new", 0);
        write(&p("old.txt"), "old", 3);
        let old = version(p("old.txt"), Source::FileHistory).unwrap();
        let text = || fs::read_to_string(p("d/a.b.txt")).unwrap();
        let count = || fs::read_dir(p("d")).unwrap().count();

        let ops = plan_restore(&p("d/a.b.txt"), &old);
        execute(&ops, &trash).unwrap();
        assert_eq!((text().as_str(), count()), ("old", 1));
        let undo: Vec<Op> = ops.iter().rev().map(Op::inverse).collect();
        execute(&undo, &trash).unwrap();
        assert_eq!((text().as_str(), count()), ("new", 1));

        let copy = plan_copy(&p("d/a.b.txt"), &old);
        let Op::Copy { to, .. } = &copy else {
            panic!("{copy:?}")
        };
        let name = to.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with("a.b (2023-11-1") && name.ends_with(").txt"),
            "{name}"
        );
        execute(&[copy], &trash).unwrap();
        assert_eq!((text().as_str(), count()), ("new", 2));
    }

    #[test]
    fn reads_file_history_names() {
        let name = |s: &str| original_name(OsStr::new(s)).map(|n| n.into_string().unwrap());
        assert_eq!(
            name("a (2026_01_02 03_04_05 UTC).txt").as_deref(),
            Some("a.txt")
        );
        assert_eq!(
            name("Makefile (2026_01_02 03_04_05 UTC)").as_deref(),
            Some("Makefile")
        );
        assert_eq!(
            name("a (1) (2026_01_02 03_04_05 UTC).tar").as_deref(),
            Some("a (1).tar")
        );
        assert_eq!(name("a.txt"), None);
        assert_eq!(name("a (yesterday UTC).txt"), None);
    }

    #[test]
    #[cfg(windows)]
    fn maps_drives_into_the_backup() {
        let dir = |s: &str| history_dir(Path::new(r"E:\Data"), Path::new(s));
        assert_eq!(dir(r"c:\Users\me"), Some(r"E:\Data\C\Users\me".into()));
        assert_eq!(dir(r"\\nas\share\x"), None);
    }

    #[test]
    fn reads_the_file_history_settings() {
        let full = "<C><TargetUrl>E:\\</TargetUrl>\
                    <TargetBackupStorePath>E:\\FH\\a &amp; b\\Data</TargetBackupStorePath></C>";
        assert_eq!(data_folder(full), Some("E:\\FH\\a & b\\Data".into()));
        let short = "<UserName>me</UserName><PCName>PC</PCName><TargetUrl>E</TargetUrl>";
        let expected: PathBuf = ["E", "FileHistory", "me", "PC", "Data"].iter().collect();
        assert_eq!(data_folder(short), Some(expected));
        assert_eq!(data_folder("<TargetUrl></TargetUrl>"), None);
    }

    /// Makes a real shadow copy, so it needs admin rights; CI runs it.
    #[test]
    #[cfg(windows)]
    #[ignore = "creates a shadow copy of the drive: needs admin rights"]
    fn reads_a_real_shadow_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("report.txt");
        write(&file, "before", 2);
        let root = file.ancestors().last().unwrap().to_string_lossy();
        let powershell = |script: &str| {
            let out = std::process::Command::new("powershell")
                .args(["-NoProfile", "-Command", script])
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        let id = powershell(&format!(
            "$r = Invoke-CimMethod -ClassName Win32_ShadowCopy -MethodName Create \
             -Arguments @{{Volume='{root}'; Context='ClientAccessible'}} -ErrorAction Stop; \
             if ($r.ReturnValue -ne 0) {{ throw \"code $($r.ReturnValue)\" }}; $r.ShadowID"
        ));
        fs::write(&file, "after").unwrap();
        let start = std::time::Instant::now();
        let found = find(&file, &Stores::for_path(&file));
        println!("{} versions in {:?}", found.len(), start.elapsed());
        let old = found.first().map(|v| fs::read_to_string(&v.path));
        let trash = FolderTrash {
            dir: tmp.path().join("trash"),
        };
        let restored = found
            .first()
            .map(|v| execute(&plan_restore(&file, v), &trash));
        powershell(&format!(
            "Get-CimInstance Win32_ShadowCopy -Filter \"ID='{id}'\" | Remove-CimInstance"
        ));
        assert_eq!(old.expect("a version").unwrap(), "before");
        restored.unwrap().unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "before");
    }
}
