//! Live feedback on stderr: which image is being handled, and what is being done to it.
//!
//! The report on stdout is never touched by this module: the lockfile and the report are the
//! same whatever `Reporter` is used. Everything here is display.

use std::collections::HashMap;
use std::io::Write;
use std::sync::Mutex;
use std::time::Duration;

use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};

use crate::lockfile::PullSpec;
use crate::nix::{Evaluator, NixError};
use crate::registry::{RegistryError, Runtime};

/// What the CLI tells the user while it works. `Sync` so that resolving images concurrently
/// stays possible.
pub(crate) trait Reporter: Sync {
    /// A step that is not about one image (evaluating a host).
    fn phase(&self, text: &str);
    /// Every declared image, once evaluation is done.
    fn detected(&self, keys: &[String], systems: &str);
    /// `steps` more units of work are expected for `key`. Creates its bar on first use.
    fn plan(&self, key: &str, steps: u64);
    /// What is being done to `key` right now.
    fn message(&self, key: &str, text: &str);
    fn advance(&self, key: &str);
    fn finish(&self, key: &str, summary: &str);
    fn fail(&self, key: &str, error: &str);
    /// An external command about to run. Shown with `--verbose` only.
    fn command(&self, line: &str);
}

/// Shows nothing: `--quiet`, and the tests that do not look at the display.
pub(crate) struct Null;

impl Reporter for Null {
    fn phase(&self, _: &str) {}
    fn detected(&self, _: &[String], _: &str) {}
    fn plan(&self, _: &str, _: u64) {}
    fn message(&self, _: &str, _: &str) {}
    fn advance(&self, _: &str) {}
    fn finish(&self, _: &str, _: &str) {}
    fn fail(&self, _: &str, _: &str) {}
    fn command(&self, _: &str) {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Quiet,
    /// Not a terminal (pipe, CI): one line per finished image, no escape sequence.
    Plain,
    /// A terminal: one live bar per image.
    Bars,
}

pub(crate) fn mode(quiet: bool, interactive: bool) -> Mode {
    match (quiet, interactive) {
        (true, _) => Mode::Quiet,
        (false, false) => Mode::Plain,
        (false, true) => Mode::Bars,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum ColorChoice {
    Auto,
    Always,
    Never,
}

/// `auto` colors a terminal unless `NO_COLOR` is set; an explicit choice wins over both.
pub(crate) fn colors(choice: ColorChoice, interactive: bool, no_color: bool) -> bool {
    match choice {
        ColorChoice::Always => true,
        ColorChoice::Never => false,
        ColorChoice::Auto => interactive && !no_color,
    }
}

fn header(keys: &[String], systems: &str) -> String {
    let plural = if keys.len() == 1 { "" } else { "s" };
    let list: String = keys.iter().map(|k| format!("\n  - {k}")).collect();
    format!(
        "pin-oci: {} image{plural} detected for '{systems}'{list}",
        keys.len()
    )
}

/// First line only: a registry error can span many, and a bar is one line.
fn one_line(text: &str) -> &str {
    text.lines().next().unwrap_or("").trim_end()
}

/// Line-per-event output for a stream that is not a terminal.
pub(crate) struct Plain<W: Write + Send> {
    out: Mutex<W>,
    verbose: bool,
}

impl<W: Write + Send> Plain<W> {
    pub(crate) fn new(out: W, verbose: bool) -> Self {
        Self {
            out: Mutex::new(out),
            verbose,
        }
    }

    fn line(&self, text: &str) {
        if let Ok(mut out) = self.out.lock() {
            // Feedback must never fail the command: a closed stderr is not an error.
            let _ = writeln!(out, "{text}");
        }
    }
}

impl<W: Write + Send> Reporter for Plain<W> {
    fn phase(&self, text: &str) {
        self.line(&format!("pin-oci: {text}"));
    }
    fn detected(&self, keys: &[String], systems: &str) {
        self.line(&header(keys, systems));
    }
    fn plan(&self, _: &str, _: u64) {}
    fn message(&self, _: &str, _: &str) {}
    fn advance(&self, _: &str) {}
    fn finish(&self, key: &str, summary: &str) {
        self.line(&format!("✓ {key}  {summary}"));
    }
    fn fail(&self, key: &str, error: &str) {
        self.line(&format!("✗ {key}: {}", one_line(error)));
    }
    fn command(&self, line: &str) {
        if self.verbose {
            self.line(&format!("+ {line}"));
        }
    }
}

struct Entry {
    bar: ProgressBar,
    started: bool,
}

#[derive(Default)]
struct BarState {
    phase: Option<ProgressBar>,
    entries: HashMap<String, Entry>,
    /// Width of the longest key, so the bars line up.
    width: usize,
}

/// One live bar per image on a terminal, in the manner of `nix`.
pub(crate) struct Bars {
    multi: MultiProgress,
    state: Mutex<BarState>,
    verbose: bool,
}

const TICK: Duration = Duration::from_millis(100);

fn style(template: &str) -> ProgressStyle {
    ProgressStyle::with_template(template)
        .expect("static template")
        .progress_chars("█░ ")
        .tick_strings(&["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏", "⠿"])
}

impl Bars {
    pub(crate) fn stderr(verbose: bool) -> Self {
        Self::with_target(ProgressDrawTarget::stderr(), verbose)
    }

    pub(crate) fn with_target(target: ProgressDrawTarget, verbose: bool) -> Self {
        Self {
            multi: MultiProgress::with_draw_target(target),
            state: Mutex::new(BarState::default()),
            verbose,
        }
    }

    fn print(&self, text: &str) {
        let _ = self.multi.println(text);
    }
}

impl Reporter for Bars {
    fn phase(&self, text: &str) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let bar = state.phase.get_or_insert_with(|| {
            let bar = self.multi.add(ProgressBar::new_spinner());
            bar.set_style(style("{spinner:.cyan} {msg}"));
            bar.enable_steady_tick(TICK);
            bar
        });
        bar.set_message(text.to_owned());
    }

    fn detected(&self, keys: &[String], systems: &str) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if let Some(bar) = state.phase.take() {
            bar.finish_and_clear();
        }
        state.width = keys.iter().map(|k| k.chars().count()).max().unwrap_or(0);
        self.print(&header(keys, systems));
    }

    fn plan(&self, key: &str, steps: u64) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let width = state.width;
        if let Some(entry) = state.entries.get(key) {
            entry.bar.inc_length(steps);
            return;
        }
        // Created with its length: a bar of length 0 would be drawn full.
        let bar = self.multi.add(ProgressBar::new(steps));
        bar.set_style(style("· {prefix} [{bar:20.dim}] {pos}/{len} {msg:.dim}"));
        bar.set_prefix(format!("{key:<width$}"));
        bar.set_message("queued");
        state.entries.insert(
            key.to_owned(),
            Entry {
                bar,
                started: false,
            },
        );
    }

    fn message(&self, key: &str, text: &str) {
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let Some(entry) = state.entries.get_mut(key) else {
            return;
        };
        if !entry.started {
            entry.started = true;
            entry.bar.set_style(style(
                "{spinner:.cyan} {prefix} [{bar:20.cyan/blue}] {pos}/{len} {msg}",
            ));
            entry.bar.enable_steady_tick(TICK);
        }
        entry.bar.set_message(text.to_owned());
    }

    fn advance(&self, key: &str) {
        if let Ok(state) = self.state.lock() {
            if let Some(entry) = state.entries.get(key) {
                entry.bar.inc(1);
            }
        }
    }

    fn finish(&self, key: &str, summary: &str) {
        let Ok(state) = self.state.lock() else {
            return;
        };
        if let Some(entry) = state.entries.get(key) {
            entry
                .bar
                .set_style(style("✓ {prefix} [{bar:20.green}] {pos}/{len} {msg}"));
            entry.bar.set_position(entry.bar.length().unwrap_or(0));
            entry.bar.finish_with_message(summary.to_owned());
        }
    }

    fn fail(&self, key: &str, error: &str) {
        let Ok(state) = self.state.lock() else {
            return;
        };
        if let Some(entry) = state.entries.get(key) {
            entry.bar.set_style(style("✗ {prefix} {msg:.red}"));
            entry.bar.abandon_with_message(one_line(error).to_owned());
        }
    }

    fn command(&self, line: &str) {
        if self.verbose {
            self.print(&format!("+ {line}"));
        }
    }
}

/// Echoes every external command to the reporter, then delegates. Shown by `--verbose`.
pub(crate) struct Traced<'a, T> {
    inner: T,
    reporter: &'a dyn Reporter,
}

impl<'a, T> Traced<'a, T> {
    pub(crate) fn new(inner: T, reporter: &'a dyn Reporter) -> Self {
        Self { inner, reporter }
    }
}

impl<T: Evaluator> Evaluator for Traced<'_, T> {
    fn eval_json(&self, installable: &str, apply: &str) -> Result<String, NixError> {
        self.reporter
            .command(&format!("nix eval --json {installable}"));
        self.inner.eval_json(installable, apply)
    }
}

impl<T: Runtime> Runtime for Traced<'_, T> {
    fn skopeo(&self, args: &[&str]) -> Result<String, RegistryError> {
        self.reporter.command(&format!("skopeo {}", args.join(" ")));
        self.inner.skopeo(args)
    }

    fn archive_hash(&self, spec: &PullSpec) -> Result<String, RegistryError> {
        self.reporter.command(&format!(
            "skopeo copy docker://{}@{} ({}/{}), then nix hash file",
            spec.name, spec.digest, spec.os, spec.architecture
        ));
        self.inner.archive_hash(spec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{Recorder, StubEvaluator, StubRuntime};
    use indicatif::InMemoryTerm;

    fn keys(list: &[&str]) -> Vec<String> {
        list.iter().map(|k| (*k).to_owned()).collect()
    }

    fn bars(verbose: bool) -> (Bars, InMemoryTerm) {
        let term = InMemoryTerm::new(20, 100);
        let target = ProgressDrawTarget::term_like_with_hz(Box::new(term.clone()), 255);
        (Bars::with_target(target, verbose), term)
    }

    #[test]
    fn mode_is_quiet_when_asked_plain_off_a_terminal_and_bars_on_one() {
        assert_eq!(mode(true, true), Mode::Quiet);
        assert_eq!(mode(true, false), Mode::Quiet);
        assert_eq!(mode(false, false), Mode::Plain);
        assert_eq!(mode(false, true), Mode::Bars);
    }

    #[test]
    fn auto_color_needs_a_terminal_and_no_no_color_but_an_explicit_choice_wins() {
        use ColorChoice::*;
        assert!(colors(Auto, true, false));
        assert!(!colors(Auto, false, false));
        assert!(!colors(Auto, true, true));
        assert!(colors(Always, false, true));
        assert!(!colors(Never, true, false));
    }

    #[test]
    fn plain_prints_the_header_then_one_line_per_finished_image_without_escapes() {
        let plain = Plain::new(Vec::new(), false);
        plain.phase("evaluating host 'box'");
        plain.detected(
            &keys(&["docker.io/a/x:1", "docker.io/b/y:2"]),
            "x86_64-linux",
        );
        plain.plan("docker.io/a/x:1", 1);
        plain.message("docker.io/a/x:1", "resolving");
        plain.advance("docker.io/a/x:1");
        plain.finish("docker.io/a/x:1", "2 platform(s)");
        plain.fail("docker.io/b/y:2", "manifest unknown\nsecond line");
        plain.command("skopeo inspect");
        let out = String::from_utf8(plain.out.into_inner().unwrap()).unwrap();
        assert_eq!(
            out,
            "pin-oci: evaluating host 'box'\n\
             pin-oci: 2 images detected for 'x86_64-linux'\n  - docker.io/a/x:1\n  - docker.io/b/y:2\n\
             ✓ docker.io/a/x:1  2 platform(s)\n\
             ✗ docker.io/b/y:2: manifest unknown\n"
        );
        assert!(!out.contains('\x1b'));
    }

    #[test]
    fn plain_shows_commands_only_when_verbose() {
        let plain = Plain::new(Vec::new(), true);
        plain.command("skopeo inspect --raw docker://x");
        let out = String::from_utf8(plain.out.into_inner().unwrap()).unwrap();
        assert_eq!(out, "+ skopeo inspect --raw docker://x\n");
    }

    #[test]
    fn a_single_image_is_not_pluralised() {
        assert!(header(&keys(&["k"]), "s").starts_with("pin-oci: 1 image detected"));
        assert!(header(&[], "s").starts_with("pin-oci: 0 images detected"));
    }

    #[test]
    fn bars_list_the_images_then_show_one_complete_bar_per_finished_image() {
        let (bars, term) = bars(false);
        bars.detected(
            &keys(&["docker.io/a/x:1", "docker.io/b/y:2"]),
            "x86_64-linux",
        );
        bars.plan("docker.io/a/x:1", 1);
        bars.plan("docker.io/b/y:2", 1);
        bars.message("docker.io/a/x:1", "resolving");
        bars.advance("docker.io/a/x:1");
        bars.finish("docker.io/a/x:1", "2 platform(s)");
        bars.fail("docker.io/b/y:2", "manifest unknown");
        let screen = term.contents();
        assert!(screen.contains("2 images detected"), "{screen}");
        let ok = screen
            .lines()
            .find(|l| l.starts_with('✓'))
            .unwrap_or_default();
        assert!(
            ok.starts_with('✓') && ok.contains("1/1") && ok.contains("2 platform(s)"),
            "{screen}"
        );
        let ko = screen
            .lines()
            .find(|l| l.starts_with('✗'))
            .unwrap_or_default();
        assert!(
            ko.contains("b/y:2") && ko.contains("manifest unknown"),
            "{screen}"
        );
    }

    #[test]
    fn a_queued_image_is_shown_as_waiting_until_it_starts() {
        let (bars, term) = bars(false);
        bars.detected(&keys(&["docker.io/a/x:1"]), "x86_64-linux");
        bars.plan("docker.io/a/x:1", 2);
        let screen = term.contents();
        assert!(
            screen.contains("0/2") && screen.contains("queued"),
            "{screen}"
        );
    }

    #[test]
    fn bars_print_commands_only_when_verbose() {
        let (quiet, term) = bars(false);
        quiet.command("nix eval");
        assert!(!term.contents().contains("nix eval"));
        let (verbose, term) = bars(true);
        verbose.command("nix eval");
        assert!(term.contents().contains("+ nix eval"));
    }

    #[test]
    fn events_for_an_unknown_image_are_ignored() {
        let (bars, _) = bars(false);
        bars.message("nope", "x");
        bars.advance("nope");
        bars.finish("nope", "x");
        bars.fail("nope", "x");
    }

    #[test]
    fn traced_echoes_each_command_and_delegates() {
        let recorder = Recorder::default();
        let ev = StubEvaluator::ok("{}");
        let traced = Traced::new(ev, &recorder);
        traced
            .eval_json(".#nixosConfigurations.\"box\".config", "f")
            .unwrap();
        let rt = StubRuntime::new()
            .on(&["inspect", "--raw", "docker://x"], "{}")
            .failing(&["inspect", "other"], "boom");
        let traced = Traced::new(rt, &recorder);
        traced.skopeo(&["inspect", "--raw", "docker://x"]).unwrap();
        assert!(traced.skopeo(&["inspect", "other"]).is_err());
        assert_eq!(
            recorder.events(),
            [
                "command nix eval --json .#nixosConfigurations.\"box\".config",
                "command skopeo inspect --raw docker://x",
                "command skopeo inspect other",
            ]
        );
    }
}
