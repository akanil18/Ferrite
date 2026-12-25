//! The system's display language, as a short code ("en", "de", "pt-BR").

/// The display language: on Windows the user's locale name from the
/// registry, elsewhere `LC_ALL`, `LC_MESSAGES` or `LANG`. "en" when unknown.
pub fn system_language() -> String {
    let raw = imp::raw().or_else(from_env).unwrap_or_default();
    normalize(&raw).unwrap_or_else(|| "en".to_owned())
}

fn from_env() -> Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .find(|v| !v.is_empty() && v != "C" && v != "POSIX")
}

/// `de_DE.UTF-8`, `de-DE` and `de` all become `de`; regions are kept only
/// for `pt-BR`-style codes the caller may look up first (see
/// [`candidates`]).
pub fn normalize(raw: &str) -> Option<String> {
    let base = raw.split(['.', '@']).next()?.replace('_', "-");
    let mut parts = base.split('-');
    let lang = parts.next()?.to_ascii_lowercase();
    if lang.len() < 2 || !lang.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    Some(match parts.next() {
        Some(region) if region.len() == 2 => format!("{lang}-{}", region.to_ascii_uppercase()),
        _ => lang,
    })
}

/// Codes to try for `code`, most specific first: `pt-BR`, then `pt`.
pub fn candidates(code: &str) -> Vec<String> {
    let mut out = vec![code.to_owned()];
    if let Some((lang, _)) = code.split_once('-') {
        out.push(lang.to_owned());
    }
    out
}

#[cfg(windows)]
mod imp {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};

    pub fn raw() -> Option<String> {
        let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
        let (key, value) = (wide(r"Control Panel\International"), wide("LocaleName"));
        let mut buf = [0u16; 86];
        let mut size = (buf.len() * 2) as u32;
        // SAFETY: NUL-terminated names; `buf` and `size` match.
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                key.as_ptr(),
                value.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                buf.as_mut_ptr().cast(),
                &mut size,
            )
        };
        if status != 0 {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

#[cfg(not(windows))]
mod imp {
    pub fn raw() -> Option<String> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_names_become_codes() {
        assert_eq!(normalize("de_DE.UTF-8").as_deref(), Some("de-DE"));
        assert_eq!(normalize("es-419").as_deref(), Some("es"));
        assert_eq!(normalize("pt-br").as_deref(), Some("pt-BR"));
        assert_eq!(normalize("fr").as_deref(), Some("fr"));
        assert_eq!(normalize("C"), None);
        assert_eq!(normalize(""), None);
        assert_eq!(candidates("pt-BR"), ["pt-BR", "pt"]);
        assert_eq!(candidates("de"), ["de"]);
        assert!(!system_language().is_empty());
    }
}
