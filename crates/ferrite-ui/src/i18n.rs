//! Interface translations: one TOML file per language in `assets/locales`
//! (`en.toml` is the template), bundled into the program. Keys are
//! `section.name` (`actions.copy`, `status.ready`); plurals live under
//! `[plural.<word>]` with `one` / `other` and `{n}`. Missing keys fall back
//! to the English text in the code, so a partial translation still works.
//!
//! The language is picked once at startup and when `[ui] language` in
//! `config.toml` changes ("auto" follows the system).

use std::collections::HashMap;
use std::sync::Mutex;
#[cfg(not(test))]
use std::sync::RwLock;

/// Bundled languages: code, name in that language, file.
pub const LANGUAGES: &[(&str, &str, &str)] = &[
    (
        "en",
        "English",
        include_str!("../../../assets/locales/en.toml"),
    ),
    (
        "de",
        "Deutsch",
        include_str!("../../../assets/locales/de.toml"),
    ),
    (
        "es",
        "Español",
        include_str!("../../../assets/locales/es.toml"),
    ),
];

type Strings = HashMap<String, &'static str>;

type Active = Option<(&'static str, &'static Strings)>;

/// The active language's strings (`None` = English from the code).
#[cfg(not(test))]
static ACTIVE: RwLock<Active> = RwLock::new(None);

// Tests run in parallel: each test thread has its own language.
#[cfg(test)]
thread_local! {
    static ACTIVE: std::cell::Cell<Active> = const { std::cell::Cell::new(None) };
}

#[cfg(not(test))]
fn active() -> Active {
    ACTIVE.read().map(|a| *a).unwrap_or(None)
}

#[cfg(not(test))]
fn set_active(value: Active) {
    if let Ok(mut a) = ACTIVE.write() {
        *a = value;
    }
}

#[cfg(test)]
fn active() -> Active {
    ACTIVE.with(std::cell::Cell::get)
}

#[cfg(test)]
fn set_active(value: Active) {
    ACTIVE.with(|a| a.set(value));
}
/// Parsed languages, kept for the life of the program (a handful at most).
static PARSED: Mutex<Vec<(&'static str, &'static Strings)>> = Mutex::new(Vec::new());

/// Flattens a locale file into `section.key` -> text. Bad files give an
/// error naming the problem.
pub fn parse(text: &str) -> Result<HashMap<String, String>, String> {
    let table: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    let mut out = HashMap::new();
    flatten("", &toml::Value::Table(table), &mut out);
    Ok(out)
}

fn flatten(prefix: &str, value: &toml::Value, out: &mut HashMap<String, String>) {
    match value {
        toml::Value::Table(t) => {
            for (k, v) in t {
                let key = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                flatten(&key, v, out);
            }
        }
        toml::Value::String(s) => {
            out.insert(prefix.to_owned(), s.clone());
        }
        _ => {}
    }
}

fn strings_for(code: &'static str, file: &'static str) -> &'static Strings {
    let mut parsed = PARSED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, s)) = parsed.iter().find(|(c, _)| *c == code) {
        return s;
    }
    let map = parse(file).unwrap_or_else(|err| {
        log::warn!("locale {code}: {err}");
        HashMap::new()
    });
    let leaked: &'static Strings = Box::leak(Box::new(
        map.into_iter()
            .map(|(k, v)| (k, &*Box::leak(v.into_boxed_str())))
            .collect(),
    ));
    parsed.push((code, leaked));
    leaked
}

/// The bundled language for `wanted` ("auto", "de", "pt-BR"…), if any.
pub fn resolve(wanted: &str) -> &'static str {
    let wanted = if wanted.trim().is_empty() || wanted.eq_ignore_ascii_case("auto") {
        // Tests check English text whatever the machine's language is.
        if cfg!(test) {
            "en".to_owned()
        } else {
            ferrite_core::locale::system_language()
        }
    } else {
        ferrite_core::locale::normalize(wanted).unwrap_or_else(|| "en".to_owned())
    };
    ferrite_core::locale::candidates(&wanted)
        .iter()
        .find_map(|c| {
            LANGUAGES
                .iter()
                .find(|(code, _, _)| code.eq_ignore_ascii_case(c))
        })
        .map_or("en", |(code, _, _)| code)
}

/// Switches the interface to `wanted` ("auto" for the system's). Returns
/// the language now in use.
pub fn set_language(wanted: &str) -> &'static str {
    let code = resolve(wanted);
    let strings = match LANGUAGES.iter().find(|(c, _, _)| *c == code) {
        // English comes from the code itself.
        Some((c, _, file)) if *c != "en" => Some((*c, strings_for(c, file))),
        _ => None,
    };
    set_active(strings);
    code
}

/// The language in use ("en" by default).
pub fn language() -> &'static str {
    active().map_or("en", |(c, _)| c)
}

fn lookup(key: &str) -> Option<&'static str> {
    let (_, strings) = active()?;
    strings.get(key).copied()
}

/// `key` in the active language, else `english`.
pub fn tr(key: &str, english: &'static str) -> &'static str {
    lookup(key).unwrap_or(english)
}

/// The title of the action with this id, when translated.
pub fn action(id: &str) -> Option<&'static str> {
    lookup(&format!("actions.{id}"))
}

/// "3 items" for `word` = "item" (`[plural.item]`), falling back to the
/// English `one` / `other`.
pub fn count(n: usize, word: &str, one: &str, other: &str) -> String {
    let form = if n == 1 { "one" } else { "other" };
    let number = ferrite_core::format::group_thousands(n);
    match lookup(&format!("plural.{word}.{form}")) {
        Some(text) => text.replace("{n}", &number),
        None => format!("{number} {}", if n == 1 { one } else { other }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::actions::Action;

    fn locale(code: &str) -> HashMap<String, String> {
        let (_, _, file) = LANGUAGES.iter().find(|(c, _, _)| *c == code).unwrap();
        parse(file).unwrap()
    }

    /// The English file is the template: it names every action with the
    /// code's own title, so translators see everything there is.
    #[test]
    fn english_lists_every_action_with_the_code_s_title() {
        let en = locale("en");
        for a in Action::ALL {
            let key = format!("actions.{}", a.id());
            assert_eq!(
                en.get(&key).map(String::as_str),
                Some(a.english_title()),
                "en.toml: {key}"
            );
        }
    }

    /// Translations only use keys English has, and keep `{n}`.
    #[test]
    fn translations_use_known_keys_and_placeholders() {
        let en = locale("en");
        for (code, _, _) in LANGUAGES {
            for (key, text) in locale(code) {
                let english = en
                    .get(&key)
                    .unwrap_or_else(|| panic!("{code}.toml: unknown key {key}"));
                assert_eq!(
                    english.contains("{n}"),
                    text.contains("{n}"),
                    "{code}.toml: {key} must keep {{n}}"
                );
            }
        }
    }

    #[test]
    fn languages_switch_and_fall_back() {
        assert_eq!(resolve("de-AT"), "de");
        assert_eq!(resolve("xx"), "en");
        assert_eq!(resolve("ES"), "es");
        // The language is per thread in tests.
        assert_eq!(set_language("de"), "de");
        assert_eq!(Action::Copy.title(), "Kopieren");
        assert_eq!(tr("status.ready", "Ready"), "Bereit");
        assert_eq!(tr("no.such.key", "Fallback"), "Fallback");
        assert_eq!(count(1, "item", "item", "items"), "1 Element");
        assert_eq!(count(1200, "item", "item", "items"), "1,200 Elemente");
        assert_eq!(set_language("en"), "en");
        assert_eq!(Action::Copy.title(), "Copy");
        assert_eq!(count(2, "item", "item", "items"), "2 items");
    }
}
