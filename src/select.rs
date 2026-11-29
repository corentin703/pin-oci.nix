//! Naming images on the command line: any name that picks exactly one declared image.
//!
//! This is a comparison against the keys Nix already declared, not a normalization: no default
//! registry, `library/` or tag is ever added (that stays in `modules/refs.nix`).

use std::collections::BTreeSet;

/// Why a name could not be turned into one declared key.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Selection {
    /// Names that match no declared key.
    Unknown(Vec<String>),
    /// Names that match several, with the keys they match.
    Ambiguous(Vec<(String, Vec<String>)>),
}

/// Whether `name` designates `key`: the key itself, or a part of it that starts at the
/// beginning or after a `/` and ends at the end or where the tag begins (so the tag is
/// optional, but never partial). A `:` followed by a `/` is a registry port, not a tag.
fn matches(name: &str, key: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    key.match_indices(name).any(|(start, found)| {
        let end = start + found.len();
        let before = start == 0 || key[..start].ends_with('/');
        let after = end == key.len() || (key[end..].starts_with(':') && !key[end..].contains('/'));
        before && after
    })
}

/// The declared keys the given names designate. A key written in full always wins, even when
/// it is also the end of another one.
pub(crate) fn select(names: &[String], declared: &[String]) -> Result<BTreeSet<String>, Selection> {
    let mut picked = BTreeSet::new();
    let mut unknown = Vec::new();
    let mut ambiguous = Vec::new();
    for name in names {
        if declared.contains(name) {
            picked.insert(name.clone());
            continue;
        }
        let candidates: Vec<String> = declared
            .iter()
            .filter(|key| matches(name, key))
            .cloned()
            .collect();
        match candidates.as_slice() {
            [] => unknown.push(name.clone()),
            [one] => {
                picked.insert(one.clone());
            }
            _ => ambiguous.push((name.clone(), candidates)),
        }
    }
    if !unknown.is_empty() {
        return Err(Selection::Unknown(unknown));
    }
    if !ambiguous.is_empty() {
        return Err(Selection::Ambiguous(ambiguous));
    }
    Ok(picked)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CADDY: &str = "docker.io/library/caddy:2-alpine";
    const GH_CADDY: &str = "ghcr.io/x/caddy:1";
    const PORT: &str = "localhost:5000/app:1";

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|n| (*n).to_owned()).collect()
    }

    fn pick(name: &str, declared: &[&str]) -> Result<Vec<String>, Selection> {
        select(&names(&[name]), &names(declared)).map(|s| s.into_iter().collect())
    }

    #[test]
    fn a_name_that_picks_one_key_is_enough() {
        for name in [
            "caddy",
            "library/caddy",
            "docker.io/library/caddy",
            "caddy:2-alpine",
            "library/caddy:2-alpine",
            CADDY,
        ] {
            assert_eq!(pick(name, &[CADDY, PORT]).unwrap(), [CADDY], "{name}");
        }
    }

    #[test]
    fn a_name_that_picks_several_keys_is_ambiguous_and_lists_them() {
        assert_eq!(
            pick("caddy", &[CADDY, GH_CADDY]),
            Err(Selection::Ambiguous(vec![(
                "caddy".to_owned(),
                names(&[CADDY, GH_CADDY])
            )]))
        );
        // The same image under two tags is just as ambiguous.
        let other = "docker.io/library/caddy:2";
        assert!(matches!(
            pick("caddy", &[CADDY, other]),
            Err(Selection::Ambiguous(_))
        ));
        assert_eq!(pick("caddy:2", &[CADDY, other]).unwrap(), [other]);
    }

    #[test]
    fn a_partial_name_or_tag_picks_nothing() {
        for name in [
            "addy",
            "ibrary/caddy",
            "caddy:2",
            "2-alpine",
            "docker.io",
            "",
        ] {
            assert_eq!(
                pick(name, &[CADDY]),
                Err(Selection::Unknown(names(&[name]))),
                "{name:?}"
            );
        }
    }

    #[test]
    fn a_registry_port_is_not_a_tag() {
        assert!(pick("localhost", &[PORT]).is_err());
        assert_eq!(pick("app", &[PORT]).unwrap(), [PORT]);
        assert_eq!(pick(PORT, &[PORT]).unwrap(), [PORT]);
    }

    #[test]
    fn a_key_written_in_full_wins_over_a_longer_key_ending_with_it() {
        let long = "mirror.example/docker.io/library/caddy:2-alpine";
        assert_eq!(pick(CADDY, &[CADDY, long]).unwrap(), [CADDY]);
    }

    #[test]
    fn several_names_are_deduplicated_and_unknown_wins_over_ambiguous() {
        let declared = names(&[CADDY, GH_CADDY]);
        let picked = select(&names(&["library/caddy", CADDY, "x/caddy"]), &declared).unwrap();
        assert_eq!(picked.len(), 2);
        let picked = select(&names(&["library/caddy", CADDY]), &declared).unwrap();
        assert_eq!(picked.len(), 1);
        assert_eq!(
            select(&names(&["caddy", "nope"]), &declared),
            Err(Selection::Unknown(names(&["nope"])))
        );
    }

    #[test]
    fn nothing_declared_picks_nothing() {
        assert!(matches!(pick("caddy", &[]), Err(Selection::Unknown(_))));
    }
}
