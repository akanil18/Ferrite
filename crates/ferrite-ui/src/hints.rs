//! Hint-mode labels: short, prefix-free strings from home-row keys.

/// Home-row keys used for labels, most comfortable first.
pub const HINT_KEYS: &[char] = &['a', 's', 'd', 'f', 'j', 'k', 'l'];

/// Generates `n` labels from `keys` such that no label is a prefix of
/// another, using the shortest labels possible (one letter while they last,
/// then two, ...). With the 7 home-row keys: up to 7 single letters, up to 49
/// two-letter labels.
pub fn labels(n: usize, keys: &[char]) -> Vec<String> {
    if n == 0 || keys.is_empty() {
        return Vec::new();
    }
    if keys.len() == 1 {
        return (1..=n).map(|len| keys[0].to_string().repeat(len)).collect();
    }
    // Breadth-first expansion: replace the shortest label with its children
    // until there are enough leaves.
    let mut queue: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    queue.push_back(String::new());
    while queue.len() < n || queue.front().is_some_and(String::is_empty) {
        let Some(prefix) = queue.pop_front() else {
            break;
        };
        for &k in keys {
            let mut label = prefix.clone();
            label.push(k);
            queue.push_back(label);
        }
    }
    let mut out: Vec<String> = queue.into_iter().take(n).collect();
    // Shorter labels go to the first (top-most) rows.
    out.sort_by_key(String::len);
    out
}

/// Result of typing into hint mode.
#[derive(Debug, PartialEq, Eq)]
pub enum HintInput {
    /// `typed` exactly matches the label at this index.
    Jump(usize),
    /// `typed` is a prefix of at least one label; keep waiting.
    Pending,
    /// No label starts with `typed`.
    NoMatch,
}

pub fn resolve(labels: &[String], typed: &str) -> HintInput {
    if let Some(i) = labels.iter().position(|l| l == typed) {
        HintInput::Jump(i)
    } else if labels.iter().any(|l| l.starts_with(typed)) {
        HintInput::Pending
    } else {
        HintInput::NoMatch
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        /// Labels are unique and prefix-free, as short as they can be, and
        /// typing a label always jumps to its own row.
        #[test]
        fn labels_are_unique_prefix_free_and_reachable(n in 0usize..600, k in 2usize..8) {
            let keys = &HINT_KEYS[..k.min(HINT_KEYS.len())];
            let labels = labels(n, keys);
            prop_assert_eq!(labels.len(), n);
            prop_assert!(prefix_free(&labels));
            if n > 0 {
                let longest = labels.iter().map(String::len).max().unwrap();
                // Fewer letters than that could not label n rows.
                prop_assert!(keys.len().pow(longest as u32 - 1) < n || longest == 1);
            }
            for (i, label) in labels.iter().enumerate() {
                prop_assert!(label.chars().all(|c| keys.contains(&c)));
                prop_assert_eq!(resolve(&labels, label), HintInput::Jump(i));
            }
        }
    }

    fn prefix_free(labels: &[String]) -> bool {
        labels.iter().enumerate().all(|(i, a)| {
            labels
                .iter()
                .enumerate()
                .all(|(j, b)| i == j || !b.starts_with(a.as_str()))
        })
    }

    #[test]
    fn few_rows_get_single_letters() {
        assert_eq!(labels(3, HINT_KEYS), ["a", "s", "d"]);
        assert_eq!(labels(7, HINT_KEYS), ["a", "s", "d", "f", "j", "k", "l"]);
    }

    #[test]
    fn more_rows_mix_one_and_two_letters_without_prefixes() {
        let l = labels(10, HINT_KEYS);
        assert_eq!(l.len(), 10);
        assert!(prefix_free(&l));
        assert!(l.iter().all(|s| s.len() <= 2));
        assert_eq!(l.iter().filter(|s| s.len() == 1).count(), 6);
    }

    #[test]
    fn up_to_49_rows_fit_in_two_letters() {
        let l = labels(49, HINT_KEYS);
        assert!(prefix_free(&l));
        assert!(l.iter().all(|s| s.len() == 2));
        let unique: std::collections::HashSet<_> = l.iter().collect();
        assert_eq!(unique.len(), 49);
    }

    #[test]
    fn beyond_49_rows_uses_three_letters_and_stays_prefix_free() {
        let l = labels(60, HINT_KEYS);
        assert_eq!(l.len(), 60);
        assert!(prefix_free(&l));
        assert!(l.iter().all(|s| s.chars().all(|c| HINT_KEYS.contains(&c))));
    }

    #[test]
    fn edge_cases() {
        assert!(labels(0, HINT_KEYS).is_empty());
        assert!(labels(5, &[]).is_empty());
        assert_eq!(labels(3, &['x']), ["x", "xx", "xxx"]);
        assert_eq!(labels(1, HINT_KEYS), ["a"]);
    }

    #[test]
    fn typing_resolves_labels() {
        let l = labels(10, HINT_KEYS);
        assert_eq!(resolve(&l, "s"), HintInput::Jump(0));
        assert_eq!(resolve(&l, "a"), HintInput::Pending);
        assert_eq!(
            resolve(&l, "aa"),
            HintInput::Jump(l.iter().position(|x| x == "aa").unwrap())
        );
        assert_eq!(resolve(&l, "q"), HintInput::NoMatch);
    }
}
