use std::fmt;
use std::path::{Path, PathBuf};

use crate::lockfile::{Lockfile, LockfileError};
use crate::nix::{self, Evaluator, NixError};
use crate::progress::Null;

const LOCKFILE_NAME: &str = "pin-oci.lock";

#[derive(Debug)]
pub(crate) struct Report {
    file: PathBuf,
    systems: String,
    system_names: Vec<String>,
    /// Hosts left out because pin-oci is not enabled on them.
    ignored: Vec<String>,
    skipped_note: String,
    declared: usize,
    missing: Vec<String>,
    /// `(image, system)` to pull into the store with no `nixHash` in the lockfile.
    unhashed: Vec<(String, String)>,
}

impl Report {
    pub(crate) fn is_in_sync(&self) -> bool {
        self.missing.is_empty() && self.unhashed.is_empty()
    }

    /// The same facts as `message`, for scripts. Keys are sorted, so the output is stable.
    pub(crate) fn json(&self) -> String {
        let unhashed: Vec<serde_json::Value> = self
            .unhashed
            .iter()
            .map(|(image, system)| serde_json::json!({ "image": image, "system": system }))
            .collect();
        serde_json::json!({
            "file": self.file,
            "systems": self.system_names,
            "ignoredHosts": self.ignored,
            "declared": self.declared,
            "inSync": self.is_in_sync(),
            "missing": self.missing,
            "unhashed": unhashed,
        })
        .to_string()
    }

    pub(crate) fn message(&self) -> String {
        if self.is_in_sync() {
            return format!(
                "pin-oci: {} image(s) pinned for '{}' in {}{}",
                self.declared,
                self.systems,
                self.file.display(),
                self.skipped_note
            );
        }
        let list: String = self
            .missing
            .iter()
            .map(|k| format!("\n  - {k}"))
            .chain(
                self.unhashed
                    .iter()
                    .map(|(k, system)| format!("\n  - {k}: no nixHash for {system}")),
            )
            .collect();
        format!(
            "pin-oci: lockfile out of sync for '{}' ({}):{list}\n\nRun: pin-oci lock{}",
            self.systems,
            self.file.display(),
            self.skipped_note
        )
    }
}

#[derive(Debug)]
pub(crate) enum CheckError {
    Nix(NixError),
    Lockfile(LockfileError),
    NoLockfilePath(String),
}

impl fmt::Display for CheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Nix(e) => e.fmt(f),
            Self::Lockfile(e) => e.fmt(f),
            Self::NoLockfilePath(flake) => {
                write!(f, "'{flake}' is not a local flake: pass --file <path>")
            }
        }
    }
}

impl std::error::Error for CheckError {}

pub(crate) fn check(
    evaluator: &dyn Evaluator,
    flake: &str,
    file: Option<&Path>,
) -> Result<Report, CheckError> {
    let file = match file {
        Some(file) => file.to_path_buf(),
        None => nix::flake_root(flake)
            .ok_or_else(|| CheckError::NoLockfilePath(flake.to_owned()))?
            .join(LOCKFILE_NAME),
    };
    let declared = nix::declared(evaluator, &Null, flake).map_err(CheckError::Nix)?;
    let lock = Lockfile::read(&file).map_err(CheckError::Lockfile)?;
    let missing = declared.unlocked(&lock);
    let unhashed = declared.unhashed(&lock);
    Ok(Report {
        file,
        systems: declared.systems_label(),
        system_names: declared.all_systems.iter().cloned().collect(),
        ignored: declared.skipped.clone(),
        skipped_note: declared.skipped_note(),
        declared: declared.targets.len(),
        missing,
        unhashed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{temp_dir, StubEvaluator};

    const HEX: &str = "d8a26e8499d8a26e8499d8a26e8499d8a26e8499d8a26e8499d8a26e8499abcd";
    const KEY: &str = "docker.io/library/caddy:2-alpine";

    fn lock_json(system: &str) -> String {
        format!(
            r#"{{"version":1,"images":{{"{KEY}":{{"registry":"docker.io","repository":"library/caddy",
"tag":"2-alpine","arch":{{"{system}":{{"digest":"sha256:{HEX}","os":"linux","architecture":"amd64"}}}}}}}}}}"#
        )
    }

    fn declared_json(targets: &[&str]) -> String {
        let list: Vec<String> = targets
            .iter()
            .map(|t| format!(r#""{t}":{{"registry":"r","repository":"p","tag":"t"}}"#))
            .collect();
        format!(
            r#"{{"system":"x86_64-linux","targets":{{{}}}}}"#,
            list.join(",")
        )
    }

    #[test]
    fn in_sync_when_every_target_is_pinned_for_the_system() {
        let dir = temp_dir("check-sync");
        std::fs::write(dir.join(LOCKFILE_NAME), lock_json("x86_64-linux")).unwrap();
        let stub = StubEvaluator::ok(&declared_json(&[KEY]));

        let report = check(&stub, &format!("{}#box", dir.display()), None).unwrap();
        assert!(report.is_in_sync());
        assert!(report.message().contains("1 image(s)"));
    }

    #[test]
    fn out_of_sync_lists_missing_targets_and_the_command() {
        let dir = temp_dir("check-out-of-sync");
        std::fs::write(dir.join(LOCKFILE_NAME), lock_json("x86_64-linux")).unwrap();
        let stub = StubEvaluator::ok(&declared_json(&[KEY, "docker.io/library/redis:7"]));

        let report = check(&stub, &format!("{}#box", dir.display()), None).unwrap();
        assert!(!report.is_in_sync());
        let msg = report.message();
        assert!(msg.contains("docker.io/library/redis:7") && !msg.contains("caddy"));
        assert!(msg.contains("pin-oci lock"));
    }

    #[test]
    fn out_of_sync_when_architecture_is_not_locked() {
        let dir = temp_dir("check-wrong-arch");
        std::fs::write(dir.join(LOCKFILE_NAME), lock_json("aarch64-linux")).unwrap();
        let stub = StubEvaluator::ok(&declared_json(&[KEY]));

        let report = check(&stub, &format!("{}#box", dir.display()), None).unwrap();
        assert_eq!(report.missing, vec![KEY]);
    }

    #[test]
    fn absent_lockfile_reports_everything_missing() {
        let dir = temp_dir("check-no-lock");
        let stub = StubEvaluator::ok(&declared_json(&[KEY]));

        let report = check(&stub, &format!("{}#box", dir.display()), None).unwrap();
        assert_eq!(report.missing, vec![KEY]);
    }

    #[test]
    fn explicit_file_overrides_flake_root() {
        let dir = temp_dir("check-explicit-file");
        let file = dir.join("custom.lock");
        std::fs::write(&file, lock_json("x86_64-linux")).unwrap();
        let stub = StubEvaluator::ok(&declared_json(&[KEY]));

        let report = check(&stub, "github:owner/repo#box", Some(&file)).unwrap();
        assert!(report.is_in_sync());
    }

    #[test]
    fn remote_flake_without_file_is_an_error() {
        let stub = StubEvaluator::ok(&declared_json(&[KEY]));
        let err = check(&stub, "github:owner/repo#box", None).unwrap_err();
        assert!(matches!(err, CheckError::NoLockfilePath(_)));
        assert!(stub.calls.borrow().is_empty());
    }

    #[test]
    fn nix_failure_and_corrupt_lockfile_are_errors() {
        let dir = temp_dir("check-errors");
        let flake = format!("{}#box", dir.display());

        let stub = StubEvaluator::failing("boom");
        assert!(matches!(
            check(&stub, &flake, None),
            Err(CheckError::Nix(_))
        ));

        std::fs::write(dir.join(LOCKFILE_NAME), "{").unwrap();
        let stub = StubEvaluator::ok(&declared_json(&[KEY]));
        assert!(matches!(
            check(&stub, &flake, None),
            Err(CheckError::Lockfile(_))
        ));
    }

    fn two_hosts() -> StubEvaluator {
        let t = r#"{"registry":"r","repository":"p","tag":"t"}"#;
        StubEvaluator::routed()
            .route(".#nixosConfigurations", r#"["arm","pc","off"]"#)
            .route(
                ".#nixosConfigurations.\"arm\".config",
                &format!(r#"{{"system":"aarch64-linux","targets":{{"{KEY}":{t}}}}}"#),
            )
            .route(
                ".#nixosConfigurations.\"pc\".config",
                &format!(r#"{{"system":"x86_64-linux","targets":{{"{KEY}":{t}}}}}"#),
            )
            .route(".#nixosConfigurations.\"off\".config", "null")
    }

    #[test]
    fn without_a_host_every_platform_of_the_union_must_be_locked() {
        let dir = temp_dir("check-union");
        let file = dir.join(LOCKFILE_NAME);

        std::fs::write(&file, lock_json("x86_64-linux")).unwrap();
        let report = check(&two_hosts(), ".", Some(&file)).unwrap();
        assert_eq!(report.missing, vec![KEY], "the aarch64 host is not covered");
        assert!(!report.is_in_sync());
        assert!(report.message().contains("'aarch64-linux, x86_64-linux'"));
        assert!(report
            .message()
            .ends_with("ignored, pin-oci not enabled: off"));

        std::fs::write(&file, lock_json("x86_64-linux").replace(r#""arch":{"#, &format!(
            r#""arch":{{"aarch64-linux":{{"digest":"sha256:{}","os":"linux","architecture":"arm64"}},"#,
            "b".repeat(64)
        ))).unwrap();
        assert!(check(&two_hosts(), ".", Some(&file)).unwrap().is_in_sync());
    }

    fn pull_declared() -> String {
        format!(
            r#"{{"system":"x86_64-linux","targets":{{"{KEY}":{{"registry":"docker.io","repository":"library/caddy","tag":"2-alpine","pullImage":true}}}}}}"#
        )
    }

    #[test]
    fn an_image_to_pull_without_nix_hash_is_out_of_sync() {
        let dir = temp_dir("check-unhashed");
        std::fs::write(dir.join(LOCKFILE_NAME), lock_json("x86_64-linux")).unwrap();
        let stub = StubEvaluator::ok(&pull_declared());

        let report = check(&stub, &format!("{}#box", dir.display()), None).unwrap();
        assert!(!report.is_in_sync());
        let msg = report.message();
        assert!(
            msg.contains(KEY) && msg.contains("no nixHash for x86_64-linux"),
            "{msg}"
        );
        assert!(msg.contains("pin-oci lock"));
    }

    #[test]
    fn an_image_to_pull_with_its_nix_hash_is_in_sync_and_one_not_pulled_needs_none() {
        let dir = temp_dir("check-hashed");
        let hashed = lock_json("x86_64-linux").replace(
            r#""architecture":"amd64""#,
            r#""architecture":"amd64","nixHash":"sha256-AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=""#,
        );
        std::fs::write(dir.join(LOCKFILE_NAME), hashed).unwrap();
        let flake = format!("{}#box", dir.display());
        assert!(check(&StubEvaluator::ok(&pull_declared()), &flake, None)
            .unwrap()
            .is_in_sync());

        std::fs::write(dir.join(LOCKFILE_NAME), lock_json("x86_64-linux")).unwrap();
        assert!(
            check(&StubEvaluator::ok(&declared_json(&[KEY])), &flake, None)
                .unwrap()
                .is_in_sync()
        );
    }

    #[test]
    fn json_carries_the_facts_of_the_message_with_sorted_keys() {
        let dir = temp_dir("check-json");
        let stub = StubEvaluator::ok(&declared_json(&[KEY]));
        let report = check(&stub, &format!("{}#box", dir.display()), None).unwrap();
        let json: serde_json::Value = serde_json::from_str(&report.json()).unwrap();
        assert_eq!(json["inSync"], false);
        assert_eq!(json["declared"], 1);
        assert_eq!(json["missing"], serde_json::json!([KEY]));
        assert_eq!(json["systems"], serde_json::json!(["x86_64-linux"]));
        assert_eq!(json["unhashed"], serde_json::json!([]));
        assert_eq!(json["ignoredHosts"], serde_json::json!([]));
        assert!(json["file"].as_str().unwrap().ends_with(LOCKFILE_NAME));
        // Deterministic: the same inputs give the same bytes, keys in order.
        assert_eq!(report.json(), report.json());
        assert!(report.json().starts_with(r#"{"declared":1,"file":"#));
    }

    #[test]
    fn json_of_a_report_in_sync_says_so() {
        let dir = temp_dir("check-json-sync");
        std::fs::write(dir.join(LOCKFILE_NAME), lock_json("x86_64-linux")).unwrap();
        let stub = StubEvaluator::ok(&declared_json(&[KEY]));
        let report = check(&stub, &format!("{}#box", dir.display()), None).unwrap();
        let json: serde_json::Value = serde_json::from_str(&report.json()).unwrap();
        assert_eq!(json["inSync"], true);
        assert_eq!(json["missing"], serde_json::json!([]));
    }
}
