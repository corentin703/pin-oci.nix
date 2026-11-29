use std::cell::RefCell;
use std::path::PathBuf;

use std::collections::HashMap;

use crate::lockfile::PullSpec;
use crate::nix::{Evaluator, NixError};
use crate::progress::Reporter;
use crate::registry::{RegistryError, Runtime};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex};

pub(crate) fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pin-oci-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

pub(crate) struct StubEvaluator {
    response: Result<String, String>,
    /// `(installable, apply)` of every call.
    pub(crate) calls: RefCell<Vec<(String, String)>>,
    /// When not empty, the response is looked up by exact installable instead.
    routes: Vec<(String, Result<String, String>)>,
}

impl StubEvaluator {
    pub(crate) fn ok(json: &str) -> Self {
        Self {
            response: Ok(json.to_owned()),
            calls: RefCell::default(),
            routes: Vec::new(),
        }
    }

    /// An evaluator answering per installable; an unlisted one is a test bug.
    pub(crate) fn routed() -> Self {
        Self {
            response: Err("no route".to_owned()),
            calls: RefCell::default(),
            routes: Vec::new(),
        }
    }

    pub(crate) fn route(mut self, installable: &str, json: &str) -> Self {
        self.routes
            .push((installable.to_owned(), Ok(json.to_owned())));
        self
    }

    pub(crate) fn route_failing(mut self, installable: &str, stderr: &str) -> Self {
        self.routes
            .push((installable.to_owned(), Err(stderr.to_owned())));
        self
    }

    pub(crate) fn failing(stderr: &str) -> Self {
        Self {
            response: Err(stderr.to_owned()),
            calls: RefCell::default(),
            routes: Vec::new(),
        }
    }
}

impl Evaluator for StubEvaluator {
    fn eval_json(&self, installable: &str, apply: &str) -> Result<String, NixError> {
        self.calls
            .borrow_mut()
            .push((installable.to_owned(), apply.to_owned()));
        let response = if self.routes.is_empty() {
            &self.response
        } else {
            match self.routes.iter().find(|(i, _)| i == installable) {
                Some((_, response)) => response,
                None => panic!("unexpected nix eval: {installable}"),
            }
        };
        match response {
            Ok(json) => Ok(json.clone()),
            Err(stderr) => Err(NixError::Failed {
                code: Some(1),
                stderr: stderr.clone(),
            }),
        }
    }
}

/// Skopeo stub keyed by the exact argument list.
#[derive(Default)]
pub(crate) struct StubRuntime {
    responses: HashMap<String, Result<String, String>>,
    /// Joined arguments of every call.
    pub(crate) calls: Mutex<Vec<String>>,
    /// `<name>@<digest>` -> archive hash.
    hashes: HashMap<String, Result<String, String>>,
    /// `<name>@<digest>` of every `archive_hash` call.
    pub(crate) hash_calls: Mutex<Vec<String>>,
    /// Calls must overlap before any is answered: proves they run concurrently.
    gate: Option<Gate>,
    /// Pause inside each call, to let other calls overlap.
    pause: Option<std::time::Duration>,
    in_flight: AtomicUsize,
    /// Highest number of calls that were running at the same time.
    pub(crate) peak: AtomicUsize,
}

/// Blocks each caller until `need` of them are waiting, or fails after a timeout.
struct Gate {
    arrived: Mutex<usize>,
    open: Condvar,
    need: usize,
}

impl Gate {
    fn pass(&self) {
        let mut arrived = self.arrived.lock().unwrap();
        *arrived += 1;
        self.open.notify_all();
        let (arrived, timeout) = self
            .open
            .wait_timeout_while(arrived, std::time::Duration::from_secs(5), |n| {
                *n < self.need
            })
            .unwrap();
        assert!(
            !timeout.timed_out(),
            "only {} call(s) overlapped, {} expected: the calls are sequential",
            *arrived,
            self.need
        );
    }
}

impl StubRuntime {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn on(mut self, args: &[&str], stdout: &str) -> Self {
        self.responses.insert(args.join(" "), Ok(stdout.to_owned()));
        self
    }

    pub(crate) fn failing(mut self, args: &[&str], stderr: &str) -> Self {
        self.responses
            .insert(args.join(" "), Err(stderr.to_owned()));
        self
    }
}

impl StubRuntime {
    /// The calls only complete once `need` of them are in flight together.
    pub(crate) fn overlapping(mut self, need: usize) -> Self {
        self.gate = Some(Gate {
            arrived: Mutex::new(0),
            open: Condvar::new(),
            need,
        });
        self
    }

    pub(crate) fn pausing(mut self, pause: std::time::Duration) -> Self {
        self.pause = Some(pause);
        self
    }

    pub(crate) fn hashing(mut self, name_digest: &str, hash: &str) -> Self {
        self.hashes
            .insert(name_digest.to_owned(), Ok(hash.to_owned()));
        self
    }

    pub(crate) fn hash_failing(mut self, name_digest: &str, stderr: &str) -> Self {
        self.hashes
            .insert(name_digest.to_owned(), Err(stderr.to_owned()));
        self
    }
}

impl Runtime for StubRuntime {
    fn archive_hash(&self, spec: &PullSpec) -> Result<String, RegistryError> {
        let key = format!("{}@{}", spec.name, spec.digest);
        self.hash_calls.lock().unwrap().push(key.clone());
        match self.hashes.get(&key) {
            Some(Ok(hash)) => Ok(hash.clone()),
            Some(Err(stderr)) => Err(RegistryError::NixHash(stderr.clone())),
            None => panic!("unexpected archive hash: {key}"),
        }
    }

    fn skopeo(&self, args: &[&str]) -> Result<String, RegistryError> {
        let key = args.join(" ");
        self.calls.lock().unwrap().push(key.clone());
        let running = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.peak.fetch_max(running, Ordering::SeqCst);
        if let Some(gate) = &self.gate {
            gate.pass();
        }
        if let Some(pause) = self.pause {
            std::thread::sleep(pause);
        }
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        match self.responses.get(&key) {
            Some(Ok(stdout)) => Ok(stdout.clone()),
            Some(Err(stderr)) => Err(RegistryError::Failed {
                code: Some(2),
                stderr: stderr.clone(),
            }),
            None => panic!("unexpected skopeo call: {key}"),
        }
    }
}

/// Records every event, in order, as a line of text.
#[derive(Default)]
pub(crate) struct Recorder {
    events: Mutex<Vec<String>>,
}

impl Recorder {
    pub(crate) fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }

    fn push(&self, event: String) {
        self.events.lock().unwrap().push(event);
    }
}

impl Reporter for Recorder {
    fn phase(&self, text: &str) {
        self.push(format!("phase {text}"));
    }
    fn detected(&self, keys: &[String], systems: &str) {
        self.push(format!("detected {systems} {}", keys.join(",")));
    }
    fn plan(&self, key: &str, steps: u64) {
        self.push(format!("plan {key} {steps}"));
    }
    fn message(&self, key: &str, text: &str) {
        self.push(format!("message {key} {text}"));
    }
    fn advance(&self, key: &str) {
        self.push(format!("advance {key}"));
    }
    fn finish(&self, key: &str, summary: &str) {
        self.push(format!("finish {key} {summary}"));
    }
    fn fail(&self, key: &str, error: &str) {
        self.push(format!("fail {key} {error}"));
    }
    fn command(&self, line: &str) {
        self.push(format!("command {line}"));
    }
}
