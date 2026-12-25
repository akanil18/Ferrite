//! Changes single values in a TOML config file while keeping the rest of
//! the text as the user wrote it: comments, order and spacing.
//!
//! The Settings view uses this to write `config.toml`, `theme.toml` and
//! `keys.toml`, so files and UI stay in step and hot reload keeps working.

use toml_edit::{DocumentMut, Item, Table, TableLike};

/// A value to store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Str(String),
    List(Vec<String>),
}

impl Value {
    fn into_toml(self) -> toml_edit::Value {
        match self {
            Value::Bool(b) => b.into(),
            Value::Int(n) => n.into(),
            Value::Str(s) => s.into(),
            Value::List(items) => items
                .iter()
                .map(String::as_str)
                .collect::<toml_edit::Array>()
                .into(),
        }
    }
}

fn parse(text: &str) -> Result<DocumentMut, String> {
    text.parse::<DocumentMut>().map_err(|e| e.to_string())
}

/// The table at `path`, made (as `[a.b]`) where missing.
fn table_at<'a>(doc: &'a mut DocumentMut, path: &[&str]) -> Result<&'a mut dyn TableLike, String> {
    let mut table: &mut dyn TableLike = doc.as_table_mut();
    for key in path {
        if table.get(key).is_none() {
            table.insert(key, Item::Table(Table::new()));
        }
        table = table
            .get_mut(key)
            .and_then(Item::as_table_like_mut)
            .ok_or_else(|| format!("`{key}` is not a table"))?;
    }
    Ok(table)
}

/// `text` with `path` (`["ui", "language"]`) set to `value`. A value that
/// is already there keeps its comments; a missing one is added at the end
/// of its table.
pub fn set(text: &str, path: &[&str], value: Value) -> Result<String, String> {
    let (leaf, parents) = path.split_last().ok_or("empty path")?;
    let mut doc = parse(text)?;
    let table = table_at(&mut doc, parents)?;
    let mut new = value.into_toml();
    match table.get_mut(leaf) {
        Some(Item::Value(old)) => {
            *new.decor_mut() = old.decor().clone();
            *old = new;
        }
        _ => {
            table.insert(leaf, Item::Value(new));
        }
    }
    Ok(doc.to_string())
}

/// `text` without the key at `path` (unchanged if it isn't there).
pub fn remove(text: &str, path: &[&str]) -> Result<String, String> {
    let (leaf, parents) = path.split_last().ok_or("empty path")?;
    let mut doc = parse(text)?;
    let mut table: &mut dyn TableLike = doc.as_table_mut();
    for key in parents {
        match table.get_mut(key).and_then(Item::as_table_like_mut) {
            Some(t) => table = t,
            None => return Ok(text.to_owned()),
        }
    }
    table.remove(leaf);
    Ok(doc.to_string())
}

/// `text` without the string values in table `name` for which
/// `drop(key, value)` holds.
pub fn remove_where(
    text: &str,
    name: &str,
    drop: impl Fn(&str, &str) -> bool,
) -> Result<String, String> {
    let mut doc = parse(text)?;
    let Some(table) = doc.get_mut(name).and_then(Item::as_table_like_mut) else {
        return Ok(text.to_owned());
    };
    let doomed: Vec<String> = table
        .iter()
        .filter(|(k, v)| v.as_str().is_some_and(|s| drop(k, s)))
        .map(|(k, _)| k.to_owned())
        .collect();
    for key in doomed {
        table.remove(&key);
    }
    Ok(doc.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = "# Ferrite settings.\n\n[index]\n# Folders to index.\nroots = [] # none yet\n\n[path_bar]\nrun_commands = true\n";

    #[test]
    fn values_change_and_comments_stay() {
        let out = set(FILE, &["path_bar", "run_commands"], Value::Bool(false)).unwrap();
        assert_eq!(
            out,
            FILE.replace("run_commands = true", "run_commands = false")
        );
        let out = set(
            FILE,
            &["index", "roots"],
            Value::List(vec!["D:/work".into()]),
        )
        .unwrap();
        assert!(
            out.contains("# Folders to index.\nroots = [\"D:/work\"] # none yet\n"),
            "{out}"
        );
        assert!(out.starts_with("# Ferrite settings.\n"));
    }

    #[test]
    fn missing_tables_and_keys_are_added() {
        let out = set(FILE, &["ui", "language"], Value::Str("de".into())).unwrap();
        assert!(out.starts_with(FILE), "{out}");
        assert!(out.ends_with("[ui]\nlanguage = \"de\"\n"), "{out}");
        let out = set("", &["preset"], Value::Str("light".into())).unwrap();
        assert_eq!(out, "preset = \"light\"\n");
        let out = set(FILE, &["index", "skip"], Value::Bool(true)).unwrap();
        assert!(
            out.contains("roots = [] # none yet\nskip = true\n"),
            "{out}"
        );
    }

    #[test]
    fn keys_are_removed_and_errors_reported() {
        let out = remove(FILE, &["path_bar", "run_commands"]).unwrap();
        assert!(!out.contains("run_commands"));
        assert_eq!(remove(FILE, &["nope", "x"]).unwrap(), FILE);
        let colors = "[colors]\ntext = \"#EFE8DC\"\nember = \"#123456\"\n";
        let out = remove_where(colors, "colors", |k, _| k == "text").unwrap();
        assert_eq!(out, "[colors]\nember = \"#123456\"\n");
        assert!(set("[index", &["a"], Value::Bool(true)).is_err());
        assert!(set("index = 3", &["index", "roots"], Value::Bool(true)).is_err());
    }
}
