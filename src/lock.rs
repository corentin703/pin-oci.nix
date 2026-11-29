use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::lockfile::{Image, Lockfile, LockfileError};
use crate::nix::{self, Evaluator, NixError};
use crate::progress::Reporter;
use crate::registry::{self, RegistryError, Runtime};
use crate::select::{self, Selection};

const LOCKFILE_NAME: &str = "pin-oci.lock";

/// Which already-locked images are re-resolved. Missing ones are always resolved.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refresh {
    Missing,
    All,
    /// Canonical keys, exactly as they appear in the lockfile.
    Only(Vec<String>),
}

/// How a platform digest moved when an image was refreshed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Change {
    system: String,
    old: Option<String>,
    new: Option<String>,
}

#[derive(Debug)]
pub(crate) struct Outcome {
    file: PathBuf,
    systems: String,
    /// Hosts left out because pin-oci is not enabled on them.
    skipped_note: String,
    total: usize,
    resolved: Vec<String>,
    /// Refreshed images whose digests moved, with the platforms concerned.
    updated: Vec<(String, Vec<Change>)>,
    /// Refreshed images that already pointed at the latest digests.
    current: usize,
    pruned: Vec<String>,
    /// `(image, system, hash)` computed for images pulled into the store.
    hashed: Vec<(String, String, String)>,
    written: bool,
    /// Dry run: nothing was written, whatever `changed` says.
    dry: bool,
    /// Whether the lockfile content differs from what is on disk.
    changed: bool,
}

fn short(digest: Option<&str>) -> String {
    match digest {
        Some(d) => format!("{}…", &d[..d.len().min("sha256:".len() + 12)]),
        None => "(none)".to_owned(),
    }
}

/// Platforms whose digest differs between the locked entry and the freshly resolved one.
fn changes(old: &Image, new: &Image) -> Vec<Change> {
    let old: BTreeMap<&str, &str> = old.digests().collect();
    let new: BTreeMap<&str, &str> = new.digests().collect();
    let systems: BTreeSet<&str> = old.keys().chain(new.keys()).copied().collect();
    systems
        .into_iter()
        .filter(|system| old.get(system) != new.get(system))
        .map(|system| Change {
            system: system.to_owned(),
            old: old.get(system).map(|d| (*d).to_owned()),
            new: new.get(system).map(|d| (*d).to_owned()),
        })
        .collect()
}

impl Outcome {
    pub(crate) fn message(&self) -> String {
        if self.dry && !self.changed {
            return format!(
                "pin-oci: dry run: {} would stay up to date for '{}' ({} image(s)){}",
                self.file.display(),
                self.systems,
                self.total,
                self.skipped_note
            );
        }
        if !self.dry && !self.written {
            return format!(
                "pin-oci: {} already up to date for '{}' ({} image(s)){}",
                self.file.display(),
                self.systems,
                self.total,
                self.skipped_note
            );
        }
        let list = |label: &str, keys: &[String]| -> String {
            keys.iter()
                .map(|k| format!("\n• {label} image '{k}'"))
                .collect()
        };
        let updated: String = self
            .updated
            .iter()
            .map(|(key, changes)| {
                let lines: String = changes
                    .iter()
                    .map(|c| {
                        format!(
                            "\n    {}: {} → {}",
                            c.system,
                            short(c.old.as_deref()),
                            short(c.new.as_deref())
                        )
                    })
                    .collect();
                format!("\n• Updated image '{key}':{lines}")
            })
            .collect();
        let hashed: String = self
            .hashed
            .iter()
            .map(|(key, system, hash)| format!("\n• Hashed image '{key}' ({system}): {hash}"))
            .collect();
        let current = match self.current {
            0 => String::new(),
            n => format!("\n  {n} image(s) already current"),
        };
        format!(
            "pin-oci: {} {} ({} image(s)){}{}{}{}{}{}",
            if self.dry {
                "dry run, nothing written; would write"
            } else {
                "wrote"
            },
            self.file.display(),
            self.total,
            list("Added", &self.resolved),
            updated,
            list("Removed", &self.pruned),
            hashed,
            current,
            self.skipped_note
        )
    }
}

#[derive(Debug)]
pub(crate) enum LockError {
    Nix(NixError),
    Lockfile(LockfileError),
    NoLockfilePath(String),
    /// Names given to `lock update` that match no declared image. Nothing was resolved.
    UnknownImages {
        unknown: Vec<String>,
        declared: Vec<String>,
    },
    /// Names given to `lock update` that match several declared images, with the candidates.
    /// Nothing was resolved.
    AmbiguousImages(Vec<(String, Vec<String>)>),
    /// Every image that failed to resolve, in key order. Nothing was written.
    Resolution(Vec<(String, RegistryError)>),
    /// Every `(image, system)` whose archive hash could not be computed. Nothing was written.
    NixHash(Vec<(String, String, RegistryError)>),
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nix(e) => e.fmt(f),
            Self::Lockfile(e) => e.fmt(f),
            Self::NoLockfilePath(flake) => {
                write!(f, "'{flake}' is not a local flake: pass --file <path>")
            }
            Self::UnknownImages { unknown, declared } => {
                write!(f, "not a declared image: {}", unknown.join(", "))?;
                if declared.is_empty() {
                    write!(f, "\nno image is declared")?;
                } else {
                    write!(f, "\ndeclared images:")?;
                    for key in declared {
                        write!(f, "\n  - {key}")?;
                    }
                }
                Ok(())
            }
            Self::AmbiguousImages(names) => {
                for (i, (name, candidates)) in names.iter().enumerate() {
                    if i > 0 {
                        writeln!(f)?;
                    }
                    write!(f, "'{name}' matches {} images:", candidates.len())?;
                    for key in candidates {
                        write!(f, "\n  - {key}")?;
                    }
                }
                Ok(())
            }
            Self::Resolution(errors) => {
                write!(
                    f,
                    "cannot resolve {} image(s), lockfile unchanged:",
                    errors.len()
                )?;
                for (key, e) in errors {
                    write!(f, "\n  - {key}: {e}")?;
                }
                Ok(())
            }
            Self::NixHash(errors) => {
                write!(
                    f,
                    "cannot hash {} image(s) to pull, lockfile unchanged:",
                    errors.len()
                )?;
                for (key, system, e) in errors {
                    write!(f, "\n  - {key} ({system}): {e}")?;
                }
                Ok(())
            }
        }
    }
}

impl LockError {
    /// What to do next, when the message alone does not say.
    pub(crate) fn hint(&self) -> Option<&'static str> {
        match self {
            Self::AmbiguousImages(_) => Some("name one with more of its path, or its tag"),
            _ => None,
        }
    }
}

impl std::error::Error for LockError {}

/// Resolves the images missing from the lockfile and prunes the ones no longer declared.
/// Locked entries are only re-resolved when `refresh` selects them. All or nothing: any
/// failure leaves the file untouched.
pub(crate) fn lock(
    evaluator: &dyn Evaluator,
    runtime: &dyn Runtime,
    flake: &str,
    file: Option<&Path>,
    refresh: &Refresh,
    reporter: &dyn Reporter,
) -> Result<Outcome, LockError> {
    run(evaluator, runtime, flake, file, refresh, false, reporter)
}

/// Same resolution as `lock`, but the lockfile is never written and no image is fetched to
/// compute a `nixHash`: images pulled into the store are not looked at.
pub(crate) fn dry_run(
    evaluator: &dyn Evaluator,
    runtime: &dyn Runtime,
    flake: &str,
    file: Option<&Path>,
    refresh: &Refresh,
    reporter: &dyn Reporter,
) -> Result<Outcome, LockError> {
    run(evaluator, runtime, flake, file, refresh, true, reporter)
}

fn run(
    evaluator: &dyn Evaluator,
    runtime: &dyn Runtime,
    flake: &str,
    file: Option<&Path>,
    refresh: &Refresh,
    dry: bool,
    reporter: &dyn Reporter,
) -> Result<Outcome, LockError> {
    let file = match file {
        Some(file) => file.to_path_buf(),
        None => nix::flake_root(flake)
            .ok_or_else(|| LockError::NoLockfilePath(flake.to_owned()))?
            .join(LOCKFILE_NAME),
    };
    let declared = nix::declared(evaluator, reporter, flake).map_err(LockError::Nix)?;
    let declared_keys: Vec<String> = declared.targets.keys().cloned().collect();
    reporter.detected(&declared_keys, &declared.systems_label());
    let mut lockfile = Lockfile::read(&file).map_err(LockError::Lockfile)?;

    let missing = declared.unlocked(&lockfile);
    let selected: BTreeSet<String> = match refresh {
        Refresh::Missing => BTreeSet::new(),
        Refresh::All => declared.targets.keys().cloned().collect(),
        Refresh::Only(names) => {
            let declared_keys: Vec<String> = declared.targets.keys().cloned().collect();
            select::select(names, &declared_keys).map_err(|e| match e {
                Selection::Unknown(unknown) => LockError::UnknownImages {
                    unknown,
                    declared: declared_keys.clone(),
                },
                Selection::Ambiguous(names) => LockError::AmbiguousImages(names),
            })?
        }
    };
    let to_resolve: BTreeSet<String> = missing.iter().cloned().chain(selected).collect();
    for key in &to_resolve {
        reporter.plan(key, 1);
    }
    let mut resolved = Vec::new();
    let mut errors = Vec::new();
    for (key, result) in resolve_all(runtime, &declared, to_resolve, reporter) {
        match result {
            Ok(image) => resolved.push((key, image)),
            Err(e) => errors.push((key, e)),
        }
    }
    if !errors.is_empty() {
        for (key, _) in &resolved {
            reporter.finish(key, "resolved");
        }
        return Err(LockError::Resolution(errors));
    }
    let resolved_now: BTreeSet<String> = resolved.iter().map(|(key, _)| key.clone()).collect();

    let mut resolved_keys = Vec::new();
    let mut updated = Vec::new();
    let mut current = 0;
    for (key, image) in resolved {
        if missing.contains(&key) {
            resolved_keys.push(key.clone());
        } else {
            // Selected for a refresh and already locked for every platform it needs.
            let moved = lockfile
                .get(&key)
                .map(|old| changes(old, &image))
                .unwrap_or_default();
            if moved.is_empty() {
                current += 1;
            } else {
                updated.push((key.clone(), moved));
            }
        }
        let mut image = image;
        if let Some(old) = lockfile.get(&key) {
            image.inherit_nix_hashes(old);
        }
        lockfile.insert(key, image);
    }

    // Images pulled into the store need the hash of their archive. A digest that did not move
    // keeps its hash, so a plain `lock` only fetches what has none.
    let mut hashed = Vec::new();
    let mut hash_errors = Vec::new();
    for (key, systems) in &declared.systems {
        let Some(image) = lockfile.get_mut(key) else {
            continue;
        };
        let pending: Vec<&String> = if dry || !declared.targets[key].pull_image {
            Vec::new()
        } else {
            systems
                .iter()
                .filter(|s| image.nix_hash(s).is_none() && image.pull_spec(s).is_some())
                .collect()
        };
        if !pending.is_empty() {
            reporter.plan(key, pending.len() as u64);
        }
        let mut failed = false;
        for system in pending {
            let Some(spec) = image.pull_spec(system) else {
                continue;
            };
            reporter.message(key, &format!("hashing {system}"));
            match runtime.archive_hash(&spec) {
                Ok(hash) => {
                    reporter.advance(key);
                    image.set_nix_hash(system, hash.clone());
                    hashed.push((key.clone(), system.clone(), hash));
                }
                Err(e) => {
                    reporter.fail(key, &e.to_string());
                    failed = true;
                    hash_errors.push((key.clone(), system.clone(), e));
                }
            }
        }
        if !failed && (resolved_now.contains(key) || hashed.iter().any(|(k, ..)| k == key)) {
            let platforms = image.digests().count();
            let hashes = hashed.iter().filter(|(k, ..)| k == key).count();
            let summary = if hashes == 0 {
                format!("{platforms} platform(s)")
            } else {
                format!("{platforms} platform(s), {hashes} hashed")
            };
            reporter.finish(key, &summary);
        }
    }
    if !hash_errors.is_empty() {
        return Err(LockError::NixHash(hash_errors));
    }
    let pruned = lockfile.prune(|key| declared.targets.contains_key(key));
    let changed =
        std::fs::read_to_string(&file).map_or(true, |current| current != lockfile.to_json());
    let written = !dry && lockfile.write(&file).map_err(LockError::Lockfile)?;

    Ok(Outcome {
        file,
        systems: declared.systems_label(),
        skipped_note: declared.skipped_note(),
        total: declared.targets.len(),
        resolved: resolved_keys,
        updated,
        current,
        pruned,
        hashed,
        written,
        dry,
        changed,
    })
}

/// Registry lookups that run at once. A few, not one per image: a registry answers a burst
/// with rate limits, and the gain is the waiting, not the count.
const MAX_PARALLEL: usize = 4;

/// Resolves every key, up to `MAX_PARALLEL` at a time. The result is sorted by key, whatever
/// the order the lookups finished in, so the lockfile and the errors stay deterministic.
fn resolve_all(
    runtime: &dyn Runtime,
    declared: &nix::Declared,
    keys: BTreeSet<String>,
    reporter: &dyn Reporter,
) -> Vec<(String, Result<Image, RegistryError>)> {
    let workers = keys.len().min(MAX_PARALLEL);
    let queue = Mutex::new(keys.into_iter().collect::<VecDeque<String>>());
    let done = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let Some(key) = queue.lock().unwrap().pop_front() else {
                    break;
                };
                reporter.message(&key, "resolving");
                let result =
                    registry::resolve(runtime, &declared.targets[&key]).and_then(|image| {
                        // Every platform a declaring host runs on must be in the index.
                        match declared.systems[&key].iter().find(|s| !image.has_system(s)) {
                            None => Ok(image),
                            Some(system) => Err(RegistryError::MissingHostPlatform(system.clone())),
                        }
                    });
                match &result {
                    Ok(_) => {
                        reporter.advance(&key);
                        reporter.message(&key, "resolved");
                    }
                    Err(e) => reporter.fail(&key, &e.to_string()),
                }
                done.lock().unwrap().push((key, result));
            });
        }
    });
    let mut done = done.into_inner().unwrap();
    done.sort_by(|a, b| a.0.cmp(&b.0));
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::progress::Null;
    use crate::testutil::{temp_dir, StubEvaluator, StubRuntime};

    const INDEX: &str = include_str!("../tests/fixtures/skopeo-index.json");
    const SINGLE_RAW: &str = include_str!("../tests/fixtures/skopeo-single-raw.json");
    const SINGLE_INSPECT: &str = include_str!("../tests/fixtures/skopeo-single-inspect.json");
    const CADDY: &str = "docker.io/library/caddy:2-alpine";
    const SOLO: &str = "docker.io/acme/solo:1";
    const CADDY_REF: &str = "docker://docker.io/library/caddy:2-alpine";
    const SOLO_REF: &str = "docker://docker.io/acme/solo:1";

    fn declared(system: &str, keys: &[&str]) -> String {
        let targets: Vec<String> = keys
            .iter()
            .map(|k| {
                let (registry, rest) = k.split_once('/').unwrap();
                let (repository, tag) = rest.rsplit_once(':').unwrap();
                format!(
                    r#""{k}":{{"registry":"{registry}","repository":"{repository}","tag":"{tag}"}}"#
                )
            })
            .collect();
        format!(
            r#"{{"system":"{system}","targets":{{{}}}}}"#,
            targets.join(",")
        )
    }

    fn runtime() -> StubRuntime {
        StubRuntime::new()
            .on(&["inspect", "--raw", CADDY_REF], INDEX)
            .on(&["inspect", "--raw", SOLO_REF], SINGLE_RAW)
            .on(&["inspect", "--no-tags", SOLO_REF], SINGLE_INSPECT)
            .failing(
                &["inspect", "--raw", "docker://docker.io/library/nope:1"],
                "manifest unknown",
            )
    }

    fn flake(dir: &Path) -> String {
        format!("{}#box", dir.display())
    }

    #[test]
    fn creates_the_lockfile_then_is_idempotent_without_calling_skopeo() {
        let dir = temp_dir("lock-create");
        let ev = StubEvaluator::ok(&declared("x86_64-linux", &[CADDY, SOLO]));
        let rt = runtime();

        let first = lock(&ev, &rt, &flake(&dir), None, &Refresh::Missing, &Null).unwrap();
        assert!(first.written && first.resolved == vec![SOLO, CADDY]);
        let content = std::fs::read_to_string(dir.join(LOCKFILE_NAME)).unwrap();
        let calls = rt.calls.lock().unwrap().len();
        assert_eq!(calls, 3);

        let second = lock(&ev, &rt, &flake(&dir), None, &Refresh::Missing, &Null).unwrap();
        assert!(!second.written && second.resolved.is_empty());
        assert_eq!(
            rt.calls.lock().unwrap().len(),
            calls,
            "no re-resolution of locked images"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join(LOCKFILE_NAME)).unwrap(),
            content
        );
    }

    #[test]
    fn output_does_not_depend_on_target_order() {
        let (a, b) = (temp_dir("lock-order-a"), temp_dir("lock-order-b"));
        lock(
            &StubEvaluator::ok(&declared("x86_64-linux", &[CADDY, SOLO])),
            &runtime(),
            &flake(&a),
            None,
            &Refresh::Missing,
            &Null,
        )
        .unwrap();
        lock(
            &StubEvaluator::ok(&declared("x86_64-linux", &[SOLO, CADDY])),
            &runtime(),
            &flake(&b),
            None,
            &Refresh::Missing,
            &Null,
        )
        .unwrap();
        assert_eq!(
            std::fs::read(a.join(LOCKFILE_NAME)).unwrap(),
            std::fs::read(b.join(LOCKFILE_NAME)).unwrap()
        );
    }

    #[test]
    fn existing_entries_are_kept_new_ones_added_and_stale_ones_pruned() {
        let dir = temp_dir("lock-merge");
        lock(
            &StubEvaluator::ok(&declared("x86_64-linux", &[CADDY, SOLO])),
            &runtime(),
            &flake(&dir),
            None,
            &Refresh::Missing,
            &Null,
        )
        .unwrap();

        // caddy stays, solo is dropped from the configuration.
        let rt = runtime();
        let out = lock(
            &StubEvaluator::ok(&declared("x86_64-linux", &[CADDY])),
            &rt,
            &flake(&dir),
            None,
            &Refresh::Missing,
            &Null,
        )
        .unwrap();
        assert!(out.written && out.resolved.is_empty() && out.pruned == vec![SOLO]);
        assert!(rt.calls.lock().unwrap().is_empty());
        let content = std::fs::read_to_string(dir.join(LOCKFILE_NAME)).unwrap();
        assert!(content.contains(CADDY) && !content.contains(SOLO));
    }

    #[test]
    fn host_platform_missing_from_a_locked_entry_triggers_resolution() {
        let dir = temp_dir("lock-new-arch");
        lock(
            &StubEvaluator::ok(&declared("aarch64-linux", &[SOLO])),
            &runtime(),
            &flake(&dir),
            None,
            &Refresh::Missing,
            &Null,
        )
        .expect_err("solo has no arm64 manifest");
        // Locked for x86_64 only; evaluating on riscv64 must not be considered in sync.
        lock(
            &StubEvaluator::ok(&declared("x86_64-linux", &[SOLO])),
            &runtime(),
            &flake(&dir),
            None,
            &Refresh::Missing,
            &Null,
        )
        .unwrap();
        let rt = runtime();
        let err = lock(
            &StubEvaluator::ok(&declared("riscv64-linux", &[SOLO])),
            &rt,
            &flake(&dir),
            None,
            &Refresh::Missing,
            &Null,
        )
        .unwrap_err();
        assert!(matches!(err, LockError::Resolution(_)));
        assert!(!rt.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn all_or_nothing_on_resolution_failure() {
        let dir = temp_dir("lock-atomic");
        let path = dir.join(LOCKFILE_NAME);
        let nope = "docker.io/library/nope:1";

        // Nothing is created when the first run fails...
        let ev = StubEvaluator::ok(&declared("x86_64-linux", &[CADDY, nope]));
        let err = lock(
            &ev,
            &runtime(),
            &flake(&dir),
            None,
            &Refresh::Missing,
            &Null,
        )
        .unwrap_err();
        assert!(!path.exists());
        let msg = err.to_string();
        assert!(
            msg.contains(nope)
                && msg.contains("manifest unknown")
                && !msg.contains(&format!("- {CADDY}"))
        );

        // ...and an existing lockfile stays byte-identical.
        lock(
            &StubEvaluator::ok(&declared("x86_64-linux", &[SOLO])),
            &runtime(),
            &flake(&dir),
            None,
            &Refresh::Missing,
            &Null,
        )
        .unwrap();
        let before = std::fs::read(&path).unwrap();
        lock(
            &ev,
            &runtime(),
            &flake(&dir),
            None,
            &Refresh::Missing,
            &Null,
        )
        .unwrap_err();
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn every_failure_is_reported() {
        let dir = temp_dir("lock-all-errors");
        let ev = StubEvaluator::ok(&declared(
            "x86_64-linux",
            &["docker.io/library/nope:1", "docker.io/library/nope:2"],
        ));
        let rt = runtime().failing(
            &["inspect", "--raw", "docker://docker.io/library/nope:2"],
            "denied",
        );
        let LockError::Resolution(errors) =
            lock(&ev, &rt, &flake(&dir), None, &Refresh::Missing, &Null).unwrap_err()
        else {
            panic!("expected a resolution error");
        };
        assert_eq!(errors.len(), 2);
    }

    const AMD64: &str = "sha256:173b26306d711395accaeba8b67afcaad2a085ccb1e6bf26010bfe8c095a5229";
    const ARM64: &str = "sha256:84058f1a0e5beb97664a9b79dcfd267b594c033d5bb88d8463cdfb59c0779197";
    const NEW_AMD64: &str =
        "sha256:eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    const NEW_ARM64: &str =
        "sha256:ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";

    /// The registry after the tag moved: caddy's amd64 and arm64 manifests have new digests.
    fn moved_runtime() -> StubRuntime {
        let moved = INDEX.replace(AMD64, NEW_AMD64).replace(ARM64, NEW_ARM64);
        StubRuntime::new()
            .on(&["inspect", "--raw", CADDY_REF], &moved)
            .on(&["inspect", "--raw", SOLO_REF], SINGLE_RAW)
            .on(&["inspect", "--no-tags", SOLO_REF], SINGLE_INSPECT)
    }

    fn locked(dir: &Path) -> Lockfile {
        Lockfile::read(&dir.join(LOCKFILE_NAME)).unwrap()
    }

    fn digest(lockfile: &Lockfile, key: &str, system: &str) -> String {
        lockfile
            .get(key)
            .and_then(|image| image.platform(system))
            .map(|(digest, _, _)| digest.to_owned())
            .unwrap_or_else(|| panic!("no {system} digest for {key}"))
    }

    fn locked_dir(name: &str) -> PathBuf {
        let dir = temp_dir(name);
        lock(
            &StubEvaluator::ok(&declared("x86_64-linux", &[CADDY, SOLO])),
            &runtime(),
            &flake(&dir),
            None,
            &Refresh::Missing,
            &Null,
        )
        .unwrap();
        dir
    }

    #[test]
    fn update_all_moves_every_platform_of_a_changed_image_and_reports_it() {
        let dir = locked_dir("update-all");
        let ev = StubEvaluator::ok(&declared("x86_64-linux", &[CADDY, SOLO]));

        let out = lock(
            &ev,
            &moved_runtime(),
            &flake(&dir),
            None,
            &Refresh::All,
            &Null,
        )
        .unwrap();
        assert!(out.written && out.resolved.is_empty() && out.pruned.is_empty());
        assert_eq!(out.current, 1, "solo did not move");
        assert_eq!(out.updated.len(), 1);
        let (key, changes) = &out.updated[0];
        assert_eq!(key, CADDY);
        let systems: Vec<&str> = changes.iter().map(|c| c.system.as_str()).collect();
        assert_eq!(
            systems,
            ["aarch64-linux", "x86_64-linux"],
            "only what moved"
        );
        assert_eq!(changes[1].old.as_deref(), Some(AMD64));
        assert_eq!(changes[1].new.as_deref(), Some(NEW_AMD64));

        let after = locked(&dir);
        assert_eq!(digest(&after, CADDY, "x86_64-linux"), NEW_AMD64);
        assert_eq!(digest(&after, CADDY, "aarch64-linux"), NEW_ARM64);
        let message = out.message();
        assert!(
            message.contains(&format!("• Updated image '{CADDY}':")),
            "{message}"
        );
        assert!(message.contains("x86_64-linux: sha256:173b26306d71… → sha256:eeeeeeeeeeee…"));
        assert!(message.contains("1 image(s) already current"), "{message}");
    }

    #[test]
    fn update_only_touches_the_selected_images() {
        let dir = locked_dir("update-only");
        let rt = moved_runtime();
        let ev = StubEvaluator::ok(&declared("x86_64-linux", &[CADDY, SOLO]));

        let out = lock(
            &ev,
            &rt,
            &flake(&dir),
            None,
            &Refresh::Only(vec![CADDY.to_owned()]),
            &Null,
        )
        .unwrap();
        assert_eq!(out.updated.len(), 1);
        assert_eq!(
            *rt.calls.lock().unwrap(),
            [format!("inspect --raw {CADDY_REF}")],
            "solo is not even looked up"
        );
        assert_eq!(digest(&locked(&dir), CADDY, "x86_64-linux"), NEW_AMD64);
    }

    #[test]
    fn update_when_nothing_moved_changes_nothing() {
        let dir = locked_dir("update-same");
        let path = dir.join(LOCKFILE_NAME);
        let before = std::fs::read(&path).unwrap();
        let ev = StubEvaluator::ok(&declared("x86_64-linux", &[CADDY, SOLO]));

        let out = lock(&ev, &runtime(), &flake(&dir), None, &Refresh::All, &Null).unwrap();
        assert!(!out.written && out.updated.is_empty());
        assert!(out.message().contains("already up to date"));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn plain_lock_never_moves_a_locked_digest() {
        let dir = locked_dir("update-not-requested");
        let rt = moved_runtime();
        let ev = StubEvaluator::ok(&declared("x86_64-linux", &[CADDY, SOLO]));

        let out = lock(&ev, &rt, &flake(&dir), None, &Refresh::Missing, &Null).unwrap();
        assert!(!out.written);
        assert!(rt.calls.lock().unwrap().is_empty());
        assert_eq!(digest(&locked(&dir), CADDY, "x86_64-linux"), AMD64);
    }

    #[test]
    fn update_with_an_unknown_key_fails_before_resolving_anything() {
        let dir = locked_dir("update-unknown");
        let path = dir.join(LOCKFILE_NAME);
        let before = std::fs::read(&path).unwrap();
        let rt = moved_runtime();
        let ev = StubEvaluator::ok(&declared("x86_64-linux", &[CADDY, SOLO]));

        // `nope:1` names no declared image.
        let err = lock(
            &ev,
            &rt,
            &flake(&dir),
            None,
            &Refresh::Only(vec![CADDY.to_owned(), "nope:1".to_owned()]),
            &Null,
        )
        .unwrap_err();
        let LockError::UnknownImages { unknown, declared } = &err else {
            panic!("expected UnknownImages, got {err}");
        };
        assert_eq!(unknown, &["nope:1"]);
        assert_eq!(declared, &[SOLO, CADDY]);
        assert!(err.to_string().contains(&format!("  - {CADDY}")));
        assert!(
            rt.calls.lock().unwrap().is_empty(),
            "validated before any skopeo call"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn a_failed_update_leaves_the_lockfile_untouched() {
        let dir = locked_dir("update-failure");
        let path = dir.join(LOCKFILE_NAME);
        let before = std::fs::read(&path).unwrap();
        // solo resolves to new content, caddy fails: nothing may be written.
        let rt = StubRuntime::new()
            .failing(&["inspect", "--raw", CADDY_REF], "denied")
            .on(&["inspect", "--raw", SOLO_REF], SINGLE_RAW)
            .on(&["inspect", "--no-tags", SOLO_REF], SINGLE_INSPECT);
        let ev = StubEvaluator::ok(&declared("x86_64-linux", &[CADDY, SOLO]));

        let err = lock(&ev, &rt, &flake(&dir), None, &Refresh::All, &Null).unwrap_err();
        assert!(matches!(err, LockError::Resolution(ref e) if e.len() == 1));
        assert_eq!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn update_still_resolves_missing_and_prunes_stale_entries() {
        let dir = locked_dir("update-merge");
        let rt = moved_runtime();
        // solo is no longer declared; caddy stays.
        let ev = StubEvaluator::ok(&declared("x86_64-linux", &[CADDY]));

        let out = lock(&ev, &rt, &flake(&dir), None, &Refresh::All, &Null).unwrap();
        assert_eq!(out.pruned, vec![SOLO]);
        assert_eq!(out.updated.len(), 1);
        assert!(!std::fs::read_to_string(dir.join(LOCKFILE_NAME))
            .unwrap()
            .contains(SOLO));
    }

    #[test]
    fn nix_failure_corrupt_lockfile_and_remote_flake_are_errors() {
        let dir = temp_dir("lock-errors");
        let rt = StubRuntime::new();

        let ev = StubEvaluator::failing("boom");
        assert!(matches!(
            lock(&ev, &rt, &flake(&dir), None, &Refresh::Missing, &Null),
            Err(LockError::Nix(_))
        ));

        std::fs::write(dir.join(LOCKFILE_NAME), "{").unwrap();
        let ev = StubEvaluator::ok(&declared("x86_64-linux", &[CADDY]));
        assert!(matches!(
            lock(&ev, &rt, &flake(&dir), None, &Refresh::Missing, &Null),
            Err(LockError::Lockfile(_))
        ));

        assert!(matches!(
            lock(
                &ev,
                &rt,
                "github:owner/repo#box",
                None,
                &Refresh::Missing,
                &Null
            ),
            Err(LockError::NoLockfilePath(_))
        ));
        assert!(rt.calls.lock().unwrap().is_empty());
    }

    fn host_route(ev: StubEvaluator, host: &str, json: &str) -> StubEvaluator {
        ev.route(&format!(".#nixosConfigurations.\"{host}\".config"), json)
    }

    fn hosts(a: (&str, &[&str]), b: (&str, &[&str])) -> StubEvaluator {
        let ev = StubEvaluator::routed().route(".#nixosConfigurations", r#"["a","b","off"]"#);
        let ev = host_route(ev, "a", &declared(a.0, a.1));
        let ev = host_route(ev, "b", &declared(b.0, b.1));
        host_route(ev, "off", "null")
    }

    #[test]
    fn without_a_host_one_lockfile_holds_the_union_of_every_host() {
        let dir = temp_dir("lock-union");
        let file = dir.join(LOCKFILE_NAME);
        let ev = hosts(
            ("x86_64-linux", &[SOLO, CADDY]),
            ("aarch64-linux", &[CADDY]),
        );

        let out = lock(&ev, &runtime(), ".", Some(&file), &Refresh::Missing, &Null).unwrap();
        assert!(out.written && out.total == 2);
        let content = std::fs::read_to_string(&file).unwrap();
        assert!(content.contains(SOLO) && content.contains(CADDY));
        assert!(content.contains("aarch64-linux") && content.contains("x86_64-linux"));
        assert!(
            !content.contains("\"a\"") && !content.contains("\"b\""),
            "no host in the lockfile"
        );
        assert!(out
            .message()
            .ends_with("\npin-oci: ignored, pin-oci not enabled: off"));

        let rt = runtime();
        let again = lock(&ev, &rt, ".", Some(&file), &Refresh::Missing, &Null).unwrap();
        assert!(!again.written && rt.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn an_image_only_declared_by_one_host_is_not_pruned() {
        let dir = temp_dir("lock-union-prune");
        let file = dir.join(LOCKFILE_NAME);
        lock(
            &hosts(("x86_64-linux", &[SOLO]), ("aarch64-linux", &[CADDY])),
            &runtime(),
            ".",
            Some(&file),
            &Refresh::Missing,
            &Null,
        )
        .unwrap();

        let out = lock(
            &hosts(("x86_64-linux", &[]), ("aarch64-linux", &[CADDY])),
            &runtime(),
            ".",
            Some(&file),
            &Refresh::Missing,
            &Null,
        )
        .unwrap();
        assert_eq!(out.pruned, vec![SOLO]);
        assert!(std::fs::read_to_string(&file).unwrap().contains(CADDY));
    }

    #[test]
    fn a_platform_one_host_needs_but_the_image_lacks_fails_everything() {
        let dir = temp_dir("lock-union-arch");
        let file = dir.join(LOCKFILE_NAME);
        // solo has no arm64 manifest: the aarch64 host cannot be served, nothing is written.
        let ev = hosts(("x86_64-linux", &[CADDY, SOLO]), ("aarch64-linux", &[SOLO]));
        let err = lock(&ev, &runtime(), ".", Some(&file), &Refresh::Missing, &Null).unwrap_err();
        assert!(matches!(err, LockError::Resolution(_)));
        assert!(!file.exists());
    }

    #[test]
    fn an_image_locked_for_one_platform_is_resolved_for_the_other_host() {
        let dir = temp_dir("lock-union-new-host");
        let file = dir.join(LOCKFILE_NAME);
        // A hand-written entry that only covers x86_64.
        std::fs::write(
            &file,
            format!(
                r#"{{"version":1,"images":{{"{CADDY}":{{"registry":"docker.io","repository":"library/caddy","tag":"2-alpine","arch":{{"x86_64-linux":{{"digest":"sha256:{}","os":"linux","architecture":"amd64"}}}}}}}}}}"#,
                "a".repeat(64)
            ),
        )
        .unwrap();

        let rt = runtime();
        let out = lock(
            &hosts(("x86_64-linux", &[CADDY]), ("aarch64-linux", &[CADDY])),
            &rt,
            ".",
            Some(&file),
            &Refresh::Missing,
            &Null,
        )
        .unwrap();
        assert_eq!(out.resolved, vec![CADDY]);
        assert!(std::fs::read_to_string(&file)
            .unwrap()
            .contains("aarch64-linux"));
    }

    const SRI_A: &str = "sha256-AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";
    const SRI_B: &str = "sha256-AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI=";
    const CADDY_AMD64: &str = "docker.io/library/caddy@sha256:173b26306d711395accaeba8b67afcaad2a085ccb1e6bf26010bfe8c095a5229";

    /// `declared`, with `pullImage` set on the given keys.
    fn declared_pull(system: &str, keys: &[&str], pull: &[&str]) -> String {
        let mut json: serde_json::Value = serde_json::from_str(&declared(system, keys)).unwrap();
        for key in pull {
            json["targets"][key]["pullImage"] = true.into();
        }
        json.to_string()
    }

    #[test]
    fn only_images_to_pull_are_hashed_and_the_hash_is_written() {
        let dir = temp_dir("lock-pull");
        let ev = StubEvaluator::ok(&declared_pull("x86_64-linux", &[CADDY, SOLO], &[CADDY]));
        let rt = runtime().hashing(CADDY_AMD64, SRI_A);

        let out = lock(&ev, &rt, &flake(&dir), None, &Refresh::Missing, &Null).unwrap();
        assert_eq!(
            *rt.hash_calls.lock().unwrap(),
            vec![CADDY_AMD64],
            "solo is not pulled"
        );
        assert_eq!(
            out.hashed,
            vec![(
                CADDY.to_owned(),
                "x86_64-linux".to_owned(),
                SRI_A.to_owned()
            )]
        );
        let after = locked(&dir);
        assert_eq!(
            after.get(CADDY).unwrap().nix_hash("x86_64-linux"),
            Some(SRI_A)
        );
        assert_eq!(after.get(SOLO).unwrap().nix_hash("x86_64-linux"), None);
        assert!(out
            .message()
            .contains(&format!("• Hashed image '{CADDY}' (x86_64-linux): {SRI_A}")));
    }

    #[test]
    fn a_hashed_lockfile_is_not_hashed_again() {
        let dir = temp_dir("lock-pull-idempotent");
        let ev = StubEvaluator::ok(&declared_pull("x86_64-linux", &[CADDY], &[CADDY]));
        lock(
            &ev,
            &runtime().hashing(CADDY_AMD64, SRI_A),
            &flake(&dir),
            None,
            &Refresh::Missing,
            &Null,
        )
        .unwrap();
        let before = std::fs::read(dir.join(LOCKFILE_NAME)).unwrap();

        let rt = runtime();
        let out = lock(&ev, &rt, &flake(&dir), None, &Refresh::Missing, &Null).unwrap();
        assert!(!out.written);
        assert!(rt.hash_calls.lock().unwrap().is_empty() && rt.calls.lock().unwrap().is_empty());
        assert_eq!(std::fs::read(dir.join(LOCKFILE_NAME)).unwrap(), before);
    }

    #[test]
    fn enabling_pull_on_a_locked_image_hashes_it_without_resolving_again() {
        let dir = locked_dir("lock-pull-later");
        let ev = StubEvaluator::ok(&declared_pull("x86_64-linux", &[CADDY, SOLO], &[CADDY]));
        let rt = StubRuntime::new().hashing(CADDY_AMD64, SRI_A);

        let out = lock(&ev, &rt, &flake(&dir), None, &Refresh::Missing, &Null).unwrap();
        assert!(out.written && out.resolved.is_empty());
        assert!(
            rt.calls.lock().unwrap().is_empty(),
            "no registry resolution"
        );
        assert_eq!(
            locked(&dir).get(CADDY).unwrap().nix_hash("x86_64-linux"),
            Some(SRI_A)
        );
    }

    #[test]
    fn update_keeps_the_hash_of_a_digest_that_did_not_move_and_recomputes_the_others() {
        let dir = temp_dir("lock-pull-update");
        let ev = StubEvaluator::ok(&declared_pull("x86_64-linux", &[CADDY], &[CADDY]));
        lock(
            &ev,
            &runtime().hashing(CADDY_AMD64, SRI_A),
            &flake(&dir),
            None,
            &Refresh::Missing,
            &Null,
        )
        .unwrap();

        // Nothing moved: the stored hash survives and nothing is fetched.
        let rt = runtime();
        let out = lock(&ev, &rt, &flake(&dir), None, &Refresh::All, &Null).unwrap();
        assert!(!out.written && rt.hash_calls.lock().unwrap().is_empty());

        // The tag moved: the old hash is wrong for the new digest.
        let moved = format!("docker.io/library/caddy@{NEW_AMD64}");
        let rt = moved_runtime().hashing(&moved, SRI_B);
        let out = lock(&ev, &rt, &flake(&dir), None, &Refresh::All, &Null).unwrap();
        assert!(out.written);
        assert_eq!(*rt.hash_calls.lock().unwrap(), vec![moved]);
        assert_eq!(
            locked(&dir).get(CADDY).unwrap().nix_hash("x86_64-linux"),
            Some(SRI_B),
            "never the stale hash"
        );
    }

    #[test]
    fn a_hash_failure_leaves_the_lockfile_untouched_and_names_the_image() {
        let dir = temp_dir("lock-pull-fail");
        let path = dir.join(LOCKFILE_NAME);
        let ev = StubEvaluator::ok(&declared_pull("x86_64-linux", &[CADDY], &[CADDY]));

        let rt = runtime().hash_failing(CADDY_AMD64, "skopeo exploded");
        let err = lock(&ev, &rt, &flake(&dir), None, &Refresh::Missing, &Null).unwrap_err();
        assert!(!path.exists(), "nothing written, not even the digests");
        let msg = err.to_string();
        assert!(
            msg.contains(CADDY) && msg.contains("x86_64-linux") && msg.contains("skopeo exploded")
        );

        let dir = locked_dir("lock-pull-fail-existing");
        let before = std::fs::read(dir.join(LOCKFILE_NAME)).unwrap();
        lock(&ev, &rt, &flake(&dir), None, &Refresh::Missing, &Null).unwrap_err();
        assert_eq!(std::fs::read(dir.join(LOCKFILE_NAME)).unwrap(), before);
    }

    #[test]
    fn every_platform_of_every_declaring_host_is_hashed() {
        let dir = temp_dir("lock-pull-hosts");
        let file = dir.join(LOCKFILE_NAME);
        let ev = StubEvaluator::routed().route(".#nixosConfigurations", r#"["a","b"]"#);
        let ev = host_route(ev, "a", &declared_pull("x86_64-linux", &[CADDY], &[CADDY]));
        let ev = host_route(ev, "b", &declared_pull("aarch64-linux", &[CADDY], &[]));
        let arm = format!("docker.io/library/caddy@{ARM64}");
        let rt = runtime().hashing(CADDY_AMD64, SRI_A).hashing(&arm, SRI_B);

        lock(&ev, &rt, ".", Some(&file), &Refresh::Missing, &Null).unwrap();
        // Host `b` does not pull, but the image is pulled by `a`: the union decides per image,
        // and each platform of a declaring host needs its own hash.
        let after = Lockfile::read(&file).unwrap();
        assert_eq!(
            after.get(CADDY).unwrap().nix_hash("x86_64-linux"),
            Some(SRI_A)
        );
        assert_eq!(
            after.get(CADDY).unwrap().nix_hash("aarch64-linux"),
            Some(SRI_B)
        );
    }

    #[test]
    fn dry_update_reports_the_moves_of_the_real_update_and_writes_nothing() {
        let dir = locked_dir("dry-update");
        let path = dir.join(LOCKFILE_NAME);
        let before = std::fs::read(&path).unwrap();
        let ev = StubEvaluator::ok(&declared("x86_64-linux", &[CADDY, SOLO]));

        let dry = dry_run(
            &ev,
            &moved_runtime(),
            &flake(&dir),
            None,
            &Refresh::All,
            &Null,
        )
        .unwrap();
        assert!(!dry.written && dry.dry && dry.changed);
        assert_eq!(std::fs::read(&path).unwrap(), before, "byte for byte");
        let message = dry.message();
        assert!(message.contains("dry run, nothing written"), "{message}");
        assert!(
            message.contains(&format!("• Updated image '{CADDY}':")),
            "{message}"
        );
        assert!(message.contains("x86_64-linux: sha256:173b26306d71… → sha256:eeeeeeeeeeee…"));

        let real = lock(
            &ev,
            &moved_runtime(),
            &flake(&dir),
            None,
            &Refresh::All,
            &Null,
        )
        .unwrap();
        assert_eq!(dry.updated, real.updated, "the same changes, then applied");
        assert_ne!(std::fs::read(&path).unwrap(), before);
    }

    #[test]
    fn dry_update_with_nothing_moving_says_so_and_still_writes_nothing() {
        let dir = locked_dir("dry-current");
        let before = std::fs::read(dir.join(LOCKFILE_NAME)).unwrap();
        let ev = StubEvaluator::ok(&declared("x86_64-linux", &[CADDY, SOLO]));

        let dry = dry_run(&ev, &runtime(), &flake(&dir), None, &Refresh::All, &Null).unwrap();
        assert!(!dry.changed && !dry.written);
        assert!(dry.message().contains("would stay up to date"));
        assert_eq!(std::fs::read(dir.join(LOCKFILE_NAME)).unwrap(), before);
    }

    #[test]
    fn dry_run_never_creates_the_lockfile_and_still_reports_additions_and_prunes() {
        let dir = temp_dir("dry-create");
        let ev = StubEvaluator::ok(&declared("x86_64-linux", &[CADDY]));
        let dry = dry_run(
            &ev,
            &runtime(),
            &flake(&dir),
            None,
            &Refresh::Missing,
            &Null,
        )
        .unwrap();
        assert!(dry.changed && dry.resolved == vec![CADDY]);
        assert!(!dir.join(LOCKFILE_NAME).exists());

        let dir = locked_dir("dry-prune");
        let before = std::fs::read(dir.join(LOCKFILE_NAME)).unwrap();
        let ev = StubEvaluator::ok(&declared("x86_64-linux", &[CADDY]));
        let dry = dry_run(&ev, &runtime(), &flake(&dir), None, &Refresh::All, &Null).unwrap();
        assert_eq!(dry.pruned, vec![SOLO]);
        assert_eq!(std::fs::read(dir.join(LOCKFILE_NAME)).unwrap(), before);
    }

    #[test]
    fn dry_run_does_not_fetch_images_to_pull() {
        let dir = temp_dir("dry-pull");
        let ev = StubEvaluator::ok(&declared_pull("x86_64-linux", &[CADDY], &[CADDY]));
        // The stub panics on an unexpected `archive_hash`: none must be asked.
        let rt = runtime();
        let dry = dry_run(&ev, &rt, &flake(&dir), None, &Refresh::Missing, &Null).unwrap();
        assert!(rt.hash_calls.lock().unwrap().is_empty() && dry.hashed.is_empty());
        assert!(!dir.join(LOCKFILE_NAME).exists());
    }

    #[test]
    fn dry_run_keeps_the_errors_of_the_real_run() {
        let dir = locked_dir("dry-errors");
        let before = std::fs::read(dir.join(LOCKFILE_NAME)).unwrap();
        let ev = StubEvaluator::ok(&declared("x86_64-linux", &[CADDY]));
        let err = dry_run(
            &ev,
            &runtime(),
            &flake(&dir),
            None,
            &Refresh::Only(vec!["nope:1".to_owned()]),
            &Null,
        )
        .unwrap_err();
        assert!(matches!(err, LockError::UnknownImages { .. }));

        let ev = StubEvaluator::ok(&declared("x86_64-linux", &["docker.io/library/nope:1"]));
        let err = dry_run(
            &ev,
            &runtime(),
            &flake(&dir),
            None,
            &Refresh::Missing,
            &Null,
        )
        .unwrap_err();
        assert!(matches!(err, LockError::Resolution(_)));
        assert_eq!(std::fs::read(dir.join(LOCKFILE_NAME)).unwrap(), before);
    }

    fn recorded(
        ev: &StubEvaluator,
        rt: &StubRuntime,
        dir: &Path,
        refresh: &Refresh,
    ) -> (Result<Outcome, LockError>, Vec<String>) {
        let recorder = crate::testutil::Recorder::default();
        let result = lock(ev, rt, &flake(dir), None, refresh, &recorder);
        (result, recorder.events())
    }

    fn position(events: &[String], event: &str) -> usize {
        events
            .iter()
            .position(|e| e == event)
            .unwrap_or_else(|| panic!("missing event '{event}' in {events:#?}"))
    }

    #[test]
    fn progress_announces_every_declared_image_then_walks_each_one_through_its_bar() {
        let dir = temp_dir("lock-progress");
        let ev = StubEvaluator::ok(&declared("x86_64-linux", &[CADDY, SOLO]));
        let (result, events) = recorded(&ev, &runtime(), &dir, &Refresh::Missing);
        result.unwrap();

        let detected = position(&events, &format!("detected x86_64-linux {SOLO},{CADDY}"));
        for key in [CADDY, SOLO] {
            let plan = position(&events, &format!("plan {key} 1"));
            let message = position(&events, &format!("message {key} resolving"));
            let advance = position(&events, &format!("advance {key}"));
            let finish = events
                .iter()
                .position(|e| e.starts_with(&format!("finish {key} ")))
                .expect("finished");
            assert!(
                detected < plan && plan < message && message < advance && advance < finish,
                "{key}: {events:#?}"
            );
        }
        assert!(
            events
                .iter()
                .take(detected)
                .all(|e| e.starts_with("phase ")),
            "only evaluation comes before the list of images: {events:#?}"
        );
    }

    #[test]
    fn an_image_already_locked_gets_no_bar() {
        let dir = locked_dir("lock-progress-idle");
        let ev = StubEvaluator::ok(&declared("x86_64-linux", &[CADDY]));
        let (result, events) = recorded(&ev, &StubRuntime::new(), &dir, &Refresh::Missing);
        result.unwrap();
        assert!(
            events
                .iter()
                .all(|e| e.starts_with("phase ") || e.starts_with("detected ")),
            "{events:#?}"
        );
    }

    #[test]
    fn a_failing_resolution_fails_its_bar_and_still_closes_the_ones_that_succeeded() {
        let dir = temp_dir("lock-progress-fail");
        let nope = "docker.io/library/nope:1";
        let ev = StubEvaluator::ok(&declared("x86_64-linux", &[CADDY, nope]));
        let (result, events) = recorded(&ev, &runtime(), &dir, &Refresh::Missing);
        assert!(matches!(result, Err(LockError::Resolution(_))));
        assert!(events
            .iter()
            .any(|e| e.starts_with(&format!("fail {nope} "))));
        assert!(
            events
                .iter()
                .any(|e| e == &format!("finish {CADDY} resolved")),
            "no bar is left spinning: {events:#?}"
        );
        assert!(!dir.join(LOCKFILE_NAME).exists());
    }

    #[test]
    fn hashing_an_image_to_pull_adds_a_step_per_platform_and_names_it() {
        let dir = temp_dir("lock-progress-hash");
        let ev = StubEvaluator::ok(&declared_pull("x86_64-linux", &[CADDY], &[CADDY]));
        let rt = runtime().hashing(CADDY_AMD64, SRI_A);
        let (result, events) = recorded(&ev, &rt, &dir, &Refresh::Missing);
        result.unwrap();

        let resolved = position(&events, &format!("advance {CADDY}"));
        let replan = events
            .iter()
            .rposition(|e| e == &format!("plan {CADDY} 1"))
            .unwrap();
        let hashing = position(&events, &format!("message {CADDY} hashing x86_64-linux"));
        let hashed = events
            .iter()
            .rposition(|e| e == &format!("advance {CADDY}"))
            .unwrap();
        let finish = events
            .iter()
            .position(|e| e.starts_with(&format!("finish {CADDY} ")) && e.ends_with("1 hashed"))
            .expect("the summary counts the hash");
        assert!(resolved < replan && replan < hashing && hashing < hashed && hashed < finish);
    }

    #[test]
    fn a_failing_hash_fails_the_bar_and_never_finishes_it() {
        let dir = temp_dir("lock-progress-hash-fail");
        let ev = StubEvaluator::ok(&declared_pull("x86_64-linux", &[CADDY], &[CADDY]));
        let rt = runtime().hash_failing(CADDY_AMD64, "no space left");
        let (result, events) = recorded(&ev, &rt, &dir, &Refresh::Missing);
        assert!(matches!(result, Err(LockError::NixHash(_))));
        assert!(events
            .iter()
            .any(|e| e.starts_with(&format!("fail {CADDY} "))));
        assert!(!events
            .iter()
            .any(|e| e.starts_with(&format!("finish {CADDY} "))));
    }

    /// The display must never change what is computed, reported or written.
    #[test]
    fn the_reporter_changes_neither_the_report_nor_the_lockfile() {
        let (quiet, shown) = (temp_dir("lock-same-null"), temp_dir("lock-same-rec"));
        let make = || StubEvaluator::ok(&declared_pull("x86_64-linux", &[CADDY, SOLO], &[CADDY]));
        let rt = || runtime().hashing(CADDY_AMD64, SRI_A);
        let a = lock(
            &make(),
            &rt(),
            &flake(&quiet),
            None,
            &Refresh::Missing,
            &Null,
        )
        .unwrap();
        let (b, _) = recorded(&make(), &rt(), &shown, &Refresh::Missing);
        let b = b.unwrap();
        let normalise = |text: String, dir: &Path| text.replace(&dir.display().to_string(), "DIR");
        assert_eq!(
            normalise(a.message(), &quiet),
            normalise(b.message(), &shown)
        );
        assert_eq!(
            std::fs::read(quiet.join(LOCKFILE_NAME)).unwrap(),
            std::fs::read(shown.join(LOCKFILE_NAME)).unwrap()
        );
    }

    /// `n` single-platform images, and a runtime that serves them all.
    fn many(n: usize) -> (Vec<String>, StubRuntime) {
        let keys: Vec<String> = (0..n).map(|i| format!("docker.io/acme/img{i}:1")).collect();
        let mut rt = StubRuntime::new();
        for key in &keys {
            let reference = format!("docker://{key}");
            rt = rt
                .on(&["inspect", "--raw", &reference], SINGLE_RAW)
                .on(&["inspect", "--no-tags", &reference], SINGLE_INSPECT);
        }
        (keys, rt)
    }

    fn declared_all(keys: &[String]) -> String {
        declared(
            "x86_64-linux",
            &keys.iter().map(String::as_str).collect::<Vec<_>>(),
        )
    }

    #[test]
    fn images_are_looked_up_at_the_same_time() {
        let dir = temp_dir("lock-parallel");
        let ev = StubEvaluator::ok(&declared("x86_64-linux", &[CADDY, SOLO]));
        // Each lookup waits for the other: only concurrent calls can ever answer.
        let rt = runtime().overlapping(2);
        lock(&ev, &rt, &flake(&dir), None, &Refresh::Missing, &Null).unwrap();
        assert!(rt.peak.load(std::sync::atomic::Ordering::SeqCst) >= 2);
    }

    #[test]
    fn no_more_than_the_cap_runs_at_once() {
        let dir = temp_dir("lock-parallel-cap");
        let (keys, rt) = many(MAX_PARALLEL * 3);
        let rt = rt.pausing(std::time::Duration::from_millis(15));
        let ev = StubEvaluator::ok(&declared_all(&keys));
        lock(&ev, &rt, &flake(&dir), None, &Refresh::Missing, &Null).unwrap();
        let peak = rt.peak.load(std::sync::atomic::Ordering::SeqCst);
        assert!((2..=MAX_PARALLEL).contains(&peak), "peak {peak}");
        assert_eq!(rt.calls.lock().unwrap().len(), keys.len() * 2);
    }

    #[test]
    fn the_lockfile_does_not_depend_on_which_lookup_finishes_first() {
        let (keys, _) = many(9);
        let mut reference: Option<Vec<u8>> = None;
        for round in 0..5 {
            let dir = temp_dir(&format!("lock-parallel-bytes-{round}"));
            let (_, rt) = many(9);
            let rt = rt.pausing(std::time::Duration::from_millis(2 + round));
            let ev = StubEvaluator::ok(&declared_all(&keys));
            lock(&ev, &rt, &flake(&dir), None, &Refresh::Missing, &Null).unwrap();
            let bytes = std::fs::read(dir.join(LOCKFILE_NAME)).unwrap();
            assert_eq!(
                reference.get_or_insert(bytes.clone()),
                &bytes,
                "round {round}"
            );
        }
    }

    #[test]
    fn every_failure_is_reported_in_key_order_and_nothing_is_written() {
        let dir = temp_dir("lock-parallel-errors");
        let (mut keys, mut rt) = many(5);
        for i in ["b", "a", "c"] {
            let key = format!("docker.io/library/bad-{i}:1");
            rt = rt.failing(&["inspect", "--raw", &format!("docker://{key}")], "denied");
            keys.push(key);
        }
        let rt = rt.pausing(std::time::Duration::from_millis(3));
        let ev = StubEvaluator::ok(&declared_all(&keys));
        let err = lock(&ev, &rt, &flake(&dir), None, &Refresh::Missing, &Null).unwrap_err();
        let LockError::Resolution(errors) = err else {
            panic!("expected a resolution error");
        };
        let failed: Vec<&str> = errors.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(
            failed,
            [
                "docker.io/library/bad-a:1",
                "docker.io/library/bad-b:1",
                "docker.io/library/bad-c:1"
            ]
        );
        assert!(!dir.join(LOCKFILE_NAME).exists());
    }

    #[test]
    fn events_of_one_image_stay_ordered_when_images_overlap() {
        let dir = temp_dir("lock-parallel-events");
        let (keys, rt) = many(6);
        let rt = rt.pausing(std::time::Duration::from_millis(3));
        let ev = StubEvaluator::ok(&declared_all(&keys));
        let (result, events) = recorded(&ev, &rt, &dir, &Refresh::Missing);
        result.unwrap();
        for key in &keys {
            let at = |event: String| position(&events, &event);
            let (plan, start) = (
                at(format!("plan {key} 1")),
                at(format!("message {key} resolving")),
            );
            let (advance, finish) = (
                at(format!("advance {key}")),
                events
                    .iter()
                    .position(|e| e.starts_with(&format!("finish {key} ")))
                    .unwrap(),
            );
            assert!(plan < start && start < advance && advance < finish, "{key}");
        }
    }
}
