//! Ferrite as the default file manager (Windows). Everything lives in the
//! user's own registry hive (`HKCU\Software\Classes`), so no admin rights
//! are needed and other users are untouched:
//!
//! - an "Open in Ferrite" verb on folders, folder backgrounds and drives;
//! - that verb made the default for folders and drives, so double-clicking
//!   a folder on the desktop or "Open folder" in other apps starts Ferrite;
//! - Win+E (the "open new window" command of the This PC/Home folder).
//!
//! The previous defaults are saved under `HKCU\Software\Ferrite` and put
//! back by [`Registry::restore`].

use std::path::Path;

/// The shell folder Win+E opens.
pub const WIN_E_CLSID: &str = "{52205fd8-5dfb-447d-801a-d0b52f2e83e1}";

/// Where the verbs go (`Directory\shell`, ...) and where Ferrite keeps what
/// it replaced, both under `HKEY_CURRENT_USER`.
pub struct Registry {
    pub classes: String,
    pub state: String,
    /// Tell the shell that associations changed (off in tests).
    pub notify: bool,
}

/// Folder kinds whose default verb Ferrite takes over, with the name of the
/// state value that keeps the old default.
const DEFAULTS: [(&str, &str); 2] = [("Directory\\shell", "Directory"), ("Drive\\shell", "Drive")];

/// Folder kinds that get the "Open in Ferrite" verb.
const VERB_PARENTS: [&str; 3] = ["Directory", "Directory\\Background", "Drive"];

/// One registry value: key (relative to the classes key), value name ("" is
/// the default value), data, and whether it holds `%VARIABLES%`.
#[derive(Debug, PartialEq, Eq)]
pub struct Value {
    pub key: String,
    pub name: &'static str,
    pub data: String,
    pub expand: bool,
}

impl Value {
    fn new(key: String, name: &'static str, data: String) -> Value {
        Value {
            key,
            name,
            data,
            expand: false,
        }
    }
}

/// The "Open in Ferrite" verbs for `exe`.
pub fn verbs(exe: &Path) -> Vec<Value> {
    let exe = exe.display();
    let mut values = Vec::new();
    for parent in VERB_PARENTS {
        let key = format!("{parent}\\shell\\ferrite");
        values.push(Value::new(key.clone(), "", "Open in Ferrite".into()));
        values.push(Value::new(key.clone(), "Icon", exe.to_string()));
        values.push(Value::new(
            format!("{key}\\command"),
            "",
            format!("\"{exe}\" \"%V\""),
        ));
    }
    values
}

/// The Win+E command: Ferrite in the home folder.
pub fn win_e(exe: &Path) -> Vec<Value> {
    let key = format!("CLSID\\{WIN_E_CLSID}\\shell\\opennewwindow\\command");
    vec![
        Value {
            key: key.clone(),
            name: "",
            data: format!("\"{}\" \"%USERPROFILE%\"", exe.display()),
            expand: true,
        },
        // An empty DelegateExecute makes the shell run the command.
        Value::new(key, "DelegateExecute", String::new()),
    ]
}

impl Registry {
    /// The real settings of the signed-in user.
    pub fn user() -> Registry {
        Registry {
            classes: "Software\\Classes".into(),
            state: "Software\\Ferrite\\DefaultFileManager".into(),
            notify: true,
        }
    }

    fn class(&self, key: &str) -> String {
        format!("{}\\{key}", self.classes)
    }

    /// True when folders open in Ferrite.
    #[cfg(windows)]
    pub fn is_default(&self) -> bool {
        reg::get(&self.class(DEFAULTS[0].0), "").as_deref() == Some("ferrite")
    }

    /// Makes `exe` the default file manager.
    #[cfg(windows)]
    pub fn make_default(&self, exe: &Path) -> Result<(), String> {
        if reg::get(&self.state, "Installed").is_none() {
            for (key, slot) in DEFAULTS {
                // Never save our own verb: restoring it would leave folders
                // with a default that no longer exists.
                if let Some(old) = reg::get(&self.class(key), "").filter(|v| v != "ferrite") {
                    reg::set(&self.state, slot, &old, false)?;
                }
            }
            // Someone else's Win+E setting is left alone.
            let taken = reg::exists(&self.class(&format!("CLSID\\{WIN_E_CLSID}")));
            reg::set(
                &self.state,
                "WinE",
                if taken { "kept" } else { "ours" },
                false,
            )?;
            reg::set(&self.state, "Installed", "1", false)?;
        }
        let mut values = verbs(exe);
        if reg::get(&self.state, "WinE").as_deref() == Some("ours") {
            values.extend(win_e(exe));
        }
        for v in &values {
            reg::set(&self.class(&v.key), v.name, &v.data, v.expand)?;
        }
        for (key, _) in DEFAULTS {
            reg::set(&self.class(key), "", "ferrite", false)?;
        }
        self.changed();
        Ok(())
    }

    /// Puts File Explorer back: removes Ferrite's verbs and restores the
    /// saved defaults.
    #[cfg(windows)]
    pub fn restore(&self) -> Result<(), String> {
        for (key, slot) in DEFAULTS {
            let key = self.class(key);
            // A default chosen after ours is the user's; leave it.
            if reg::get(&key, "").as_deref() != Some("ferrite") {
                continue;
            }
            match reg::get(&self.state, slot) {
                Some(old) => reg::set(&key, "", &old, false)?,
                None => reg::delete_value(&key, "")?,
            }
        }
        // After the defaults, so a failure never leaves them pointing at a
        // verb that is gone.
        for parent in VERB_PARENTS {
            reg::delete_tree(&self.class(&format!("{parent}\\shell\\ferrite")))?;
        }
        if reg::get(&self.state, "WinE").as_deref() == Some("ours") {
            reg::delete_tree(&self.class(&format!("CLSID\\{WIN_E_CLSID}")))?;
        }
        reg::delete_tree(&self.state)?;
        self.changed();
        Ok(())
    }

    #[cfg(windows)]
    fn changed(&self) {
        use windows_sys::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};
        if self.notify {
            // SAFETY: no item pointers are passed for this event.
            unsafe {
                SHChangeNotify(
                    SHCNE_ASSOCCHANGED as i32,
                    SHCNF_IDLIST,
                    std::ptr::null(),
                    std::ptr::null(),
                )
            };
        }
    }
}

/// Small `HKEY_CURRENT_USER` helpers.
#[cfg(windows)]
mod reg {
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE,
        REG_SZ, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ, RegCloseKey, RegCreateKeyExW,
        RegDeleteKeyValueW, RegDeleteTreeW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
    };

    const NOT_FOUND: u32 = 2;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn check(err: u32, what: &str) -> Result<(), String> {
        match err {
            0 => Ok(()),
            _ => Err(format!(
                "{what}: {}",
                std::io::Error::from_raw_os_error(err as i32)
            )),
        }
    }

    struct Key(HKEY);

    impl Drop for Key {
        fn drop(&mut self) {
            // SAFETY: an open key, closed once.
            unsafe { RegCloseKey(self.0) };
        }
    }

    pub fn exists(path: &str) -> bool {
        let mut out: HKEY = std::ptr::null_mut();
        let path = wide(path);
        // SAFETY: valid string and out pointer.
        let err = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, path.as_ptr(), 0, KEY_READ, &mut out) };
        (err == 0).then(|| Key(out)).is_some()
    }

    pub fn set(path: &str, name: &str, data: &str, expand: bool) -> Result<(), String> {
        let mut out: HKEY = std::ptr::null_mut();
        let wide_path = wide(path);
        // SAFETY: valid string and out pointer; no class or security.
        let err = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                wide_path.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_READ | KEY_WRITE,
                std::ptr::null(),
                &mut out,
                std::ptr::null_mut(),
            )
        };
        check(err, path)?;
        let key = Key(out);
        let name = wide(name);
        let data = wide(data);
        let kind = if expand { REG_EXPAND_SZ } else { REG_SZ };
        // SAFETY: `data` is `len * 2` bytes, NUL included.
        let err = unsafe {
            RegSetValueExW(
                key.0,
                name.as_ptr(),
                0,
                kind,
                data.as_ptr().cast(),
                (data.len() * 2) as u32,
            )
        };
        check(err, path)
    }

    /// A string value, unexpanded. None when missing.
    pub fn get(path: &str, name: &str) -> Option<String> {
        let path = wide(path);
        let name = wide(name);
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
        let mut size = 0u32;
        // SAFETY: a size query with no buffer.
        let err = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                path.as_ptr(),
                name.as_ptr(),
                flags,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut size,
            )
        };
        if err != 0 {
            return None;
        }
        let mut buf = vec![0u16; size as usize / 2 + 1];
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: `buf` holds `size` bytes.
        let err = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                path.as_ptr(),
                name.as_ptr(),
                flags,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if err != 0 {
            return None;
        }
        let end = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }

    pub fn delete_value(path: &str, name: &str) -> Result<(), String> {
        let wide_path = wide(path);
        let name = wide(name);
        // SAFETY: valid strings.
        let err =
            unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, wide_path.as_ptr(), name.as_ptr()) };
        check(if err == NOT_FOUND { 0 } else { err }, path)
    }

    pub fn delete_tree(path: &str) -> Result<(), String> {
        let wide_path = wide(path);
        // SAFETY: a valid string; deletes the key with its values and subkeys.
        let err = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide_path.as_ptr()) };
        check(if err == NOT_FOUND { 0 } else { err }, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn verbs_open_the_folder_given() {
        let exe = PathBuf::from(r"C:\Apps\ferrite.exe");
        let values = verbs(&exe);
        assert_eq!(values.len(), 9);
        assert!(values.contains(&Value::new(
            "Drive\\shell\\ferrite\\command".into(),
            "",
            r#""C:\Apps\ferrite.exe" "%V""#.into()
        )));
        let e = win_e(&exe);
        assert!(e[0].expand && e[0].data.contains("%USERPROFILE%"));
        assert_eq!(e[1].name, "DelegateExecute");
    }

    /// Uses a scratch key, never the real `Software\Classes`.
    #[cfg(windows)]
    #[test]
    fn make_default_and_restore_in_a_scratch_key() {
        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = reg::delete_tree(&self.0);
            }
        }
        let root = format!("Software\\FerriteTest-{}", std::process::id());
        let _cleanup = Cleanup(root.clone());
        let registry = Registry {
            classes: format!("{root}\\Classes"),
            state: format!("{root}\\State"),
            notify: false,
        };
        let dir_shell = format!("{root}\\Classes\\Directory\\shell");
        reg::set(&dir_shell, "", "openold", false).unwrap();
        let exe = PathBuf::from(r"C:\Apps\ferrite.exe");

        registry.make_default(&exe).unwrap();
        assert!(registry.is_default());
        let command = format!("{root}\\Classes\\Directory\\shell\\ferrite\\command");
        assert_eq!(
            reg::get(&command, "").as_deref(),
            Some(r#""C:\Apps\ferrite.exe" "%V""#)
        );
        let win_e_key =
            format!("{root}\\Classes\\CLSID\\{WIN_E_CLSID}\\shell\\opennewwindow\\command");
        assert!(reg::get(&win_e_key, "").unwrap().contains("%USERPROFILE%"));
        // Again: the saved old default is not overwritten with "ferrite".
        registry.make_default(&exe).unwrap();

        registry.restore().unwrap();
        assert!(!registry.is_default());
        assert_eq!(reg::get(&dir_shell, "").as_deref(), Some("openold"));
        let drive_shell = format!("{root}\\Classes\\Drive\\shell");
        assert_eq!(reg::get(&drive_shell, ""), None);
        assert!(!reg::exists(&format!(
            "{root}\\Classes\\Directory\\shell\\ferrite"
        )));
        assert!(!reg::exists(&format!(
            "{root}\\Classes\\CLSID\\{WIN_E_CLSID}"
        )));
        assert!(!reg::exists(&registry.state));

        // A default picked after Ferrite's survives a restore.
        registry.make_default(&exe).unwrap();
        reg::set(&dir_shell, "", "other", false).unwrap();
        registry.restore().unwrap();
        assert_eq!(reg::get(&dir_shell, "").as_deref(), Some("other"));

        // With the saved state lost, restore still leaves no dead default.
        reg::set(&dir_shell, "", "ferrite", false).unwrap();
        registry.make_default(&exe).unwrap();
        registry.restore().unwrap();
        assert_eq!(reg::get(&dir_shell, ""), None);
    }
}
