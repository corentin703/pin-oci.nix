//! Tab completion of image names for `lock update`, from the lockfile.
//!
//! Evaluating the flake on every Tab would take seconds, so the candidates come from what is
//! locked. Only names that designate exactly one image are offered: Tab never leads to an
//! ambiguity error.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use clap_complete::engine::CompletionCandidate;

use crate::lockfile::Lockfile;
use crate::nix;
use crate::select;

const LOCKFILE_NAME: &str = "pin-oci.lock";

/// Every way of writing a key that `select` resolves to that key alone: the key, and its
/// parts from each `/` on, with and without the tag.
pub(crate) fn names_for(keys: &[String]) -> Vec<String> {
    let mut names = BTreeSet::new();
    for key in keys {
        let tagless = match key.rfind(':') {
            Some(colon) if !key[colon..].contains('/') => &key[..colon],
            _ => key.as_str(),
        };
        let starts = std::iter::once(0).chain(key.match_indices('/').map(|(i, _)| i + 1));
        for start in starts {
            for name in [&key[start..], tagless.get(start..).unwrap_or("")] {
                if name.is_empty() {
                    continue;
                }
                let picked = select::select(&[name.to_owned()], keys);
                if picked.is_ok_and(|keys| keys.len() == 1 && keys.contains(key)) {
                    names.insert(name.to_owned());
                }
            }
        }
    }
    names.into_iter().collect()
}

/// The lockfile the command being completed would use: `--file`, else the root of `--flake`
/// (default `.`). `None` for a flake that is not local and no `--file`.
pub(crate) fn lockfile_path(args: &[OsString]) -> Option<PathBuf> {
    let value = |flag: &str| -> Option<String> {
        let mut args = args.iter().map(|a| a.to_string_lossy().into_owned());
        let mut found = None;
        while let Some(arg) = args.next() {
            if arg == flag {
                found = args.next();
            } else if let Some(v) = arg.strip_prefix(&format!("{flag}=")) {
                found = Some(v.to_owned());
            }
        }
        found
    };
    if let Some(file) = value("--file") {
        return Some(PathBuf::from(file));
    }
    let flake = value("--flake").unwrap_or_else(|| ".".to_owned());
    nix::flake_root(&flake).map(|root| root.join(LOCKFILE_NAME))
}

/// The completer plugged into `lock update <IMAGE>...`. It never fails: no lockfile, an
/// unreadable one or a remote flake just means no candidate.
pub(crate) fn images(current: &OsStr) -> Vec<CompletionCandidate> {
    let Some(prefix) = current.to_str() else {
        return Vec::new();
    };
    let args: Vec<OsString> = std::env::args_os().collect();
    let Some(path) = lockfile_path(&args) else {
        return Vec::new();
    };
    let Ok(lock) = Lockfile::read(&path) else {
        return Vec::new();
    };
    let keys: Vec<String> = lock.keys().map(str::to_owned).collect();
    names_for(&keys)
        .into_iter()
        .filter(|name| name.starts_with(prefix))
        .map(CompletionCandidate::new)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CADDY: &str = "docker.io/library/caddy:2-alpine";
    const GH_CADDY: &str = "ghcr.io/x/caddy:1";
    const PORT: &str = "localhost:5000/app:1";

    fn keys(list: &[&str]) -> Vec<String> {
        list.iter().map(|k| (*k).to_owned()).collect()
    }

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(OsString::from).collect()
    }

    #[test]
    fn a_lone_image_is_offered_under_every_unambiguous_name() {
        let names = names_for(&keys(&[CADDY]));
        for name in [
            CADDY,
            "library/caddy:2-alpine",
            "caddy:2-alpine",
            "docker.io/library/caddy",
            "library/caddy",
            "caddy",
        ] {
            assert!(names.contains(&name.to_owned()), "{name}: {names:?}");
        }
    }

    #[test]
    fn an_ambiguous_name_is_never_offered() {
        let all = keys(&[CADDY, GH_CADDY]);
        let names = names_for(&all);
        assert!(!names.contains(&"caddy".to_owned()), "{names:?}");
        assert!(names.contains(&"library/caddy".to_owned()));
        assert!(names.contains(&"x/caddy".to_owned()));
        // The falsifying property: whatever is offered picks exactly one image.
        for name in &names {
            let picked = select::select(std::slice::from_ref(name), &all).unwrap();
            assert_eq!(picked.len(), 1, "{name}");
        }
    }

    #[test]
    fn the_same_image_under_two_tags_needs_its_tag() {
        let all = keys(&[CADDY, "docker.io/library/caddy:2"]);
        let names = names_for(&all);
        assert!(!names.contains(&"caddy".to_owned()));
        assert!(names.contains(&"caddy:2".to_owned()));
        assert!(names.contains(&"caddy:2-alpine".to_owned()));
    }

    #[test]
    fn a_registry_port_is_not_taken_for_a_tag() {
        let names = names_for(&keys(&[PORT]));
        assert!(names.contains(&"app".to_owned()), "{names:?}");
        assert!(names.contains(&PORT.to_owned()));
        assert!(!names.contains(&"localhost".to_owned()));
    }

    #[test]
    fn nothing_locked_offers_nothing() {
        assert!(names_for(&[]).is_empty());
    }

    #[test]
    fn the_lockfile_is_the_one_the_command_would_use() {
        assert_eq!(
            lockfile_path(&args(&["pin-oci", "lock", "update", "ca"])),
            Some(PathBuf::from("./pin-oci.lock"))
        );
        assert_eq!(
            lockfile_path(&args(&[
                "pin-oci",
                "lock",
                "--flake",
                "/etc/nixos#box",
                "update"
            ])),
            Some(PathBuf::from("/etc/nixos/pin-oci.lock"))
        );
        assert_eq!(
            lockfile_path(&args(&["pin-oci", "lock", "update", "--flake=/srv#box"])),
            Some(PathBuf::from("/srv/pin-oci.lock"))
        );
        assert_eq!(
            lockfile_path(&args(&[
                "pin-oci",
                "lock",
                "--file",
                "x.lock",
                "--flake",
                "github:a/b"
            ])),
            Some(PathBuf::from("x.lock")),
            "--file wins"
        );
        assert_eq!(
            lockfile_path(&args(&[
                "pin-oci",
                "lock",
                "--flake",
                "github:a/b#box",
                "update"
            ])),
            None,
            "a remote flake has no lockfile to read"
        );
    }
}
