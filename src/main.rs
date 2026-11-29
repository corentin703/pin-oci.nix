mod check;
mod complete;
mod convert;
mod list;
mod lock;
mod lockfile;
mod nix;
mod progress;
mod registry;
mod render;
mod select;
#[cfg(test)]
mod testutil;

use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Args, CommandFactory, Parser, Subcommand};
use clap_complete::Shell;

#[derive(Debug, Parser)]
#[command(name = "pin-oci", version, about)]
struct Cli {
    #[command(flatten)]
    output: OutputArgs,
    #[command(subcommand)]
    command: Command,
}

/// How much `pin-oci` says on stderr while it works. The report on stdout never changes.
#[derive(Debug, Args)]
struct OutputArgs {
    /// Show no progress
    #[arg(short, long, global = true, conflicts_with = "verbose")]
    quiet: bool,
    /// Also print every `nix` and `skopeo` command as it runs
    #[arg(short, long, global = true)]
    verbose: bool,
    /// When to color the progress
    #[arg(long, global = true, value_enum, default_value_t = progress::ColorChoice::Auto)]
    color: progress::ColorChoice,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Resolve declared images to per-platform digests and write pin-oci.lock
    Lock {
        /// Flake reference: <flake>#<host>, or <flake> for every host that enables pin-oci
        #[arg(long, default_value = ".", global = true)]
        flake: String,
        /// Lockfile to read or write (default: <flake root>/pin-oci.lock)
        #[arg(long, global = true)]
        file: Option<PathBuf>,
        #[command(subcommand)]
        action: Option<LockAction>,
    },
    /// Convert a docker-compose file (a useful subset) into a pin-oci project module
    Convert {
        /// The compose file to read
        file: PathBuf,
        /// Project name (default: the file's `name:`, else its directory name)
        #[arg(long)]
        name: Option<String>,
        /// Write the module to this file instead of stdout
        #[arg(long)]
        output: Option<PathBuf>,
        /// Fail (exit 1, write nothing) if anything in the file could not be converted
        #[arg(long)]
        strict: bool,
    },
    /// Print a shell completion script to stdout
    Completions {
        /// Shell to generate the script for
        shell: Shell,
    },
}

#[derive(Debug, Subcommand)]
enum LockAction {
    /// Re-resolve locked images to the latest digest of their tag (default: all)
    Update {
        /// Canonical keys of the images to refresh, as in pin-oci.lock
        #[arg(
            value_name = "IMAGE",
            add = clap_complete::engine::ArgValueCompleter::new(complete::images)
        )]
        images: Vec<String>,
        /// Show what would change without writing the lockfile; images pulled into the store
        /// are not hashed
        #[arg(long = "dry-run", alias = "dry")]
        dry: bool,
    },
    /// List declared and locked images with their status for the host platform
    List {
        /// Print JSON instead of the table
        #[arg(long)]
        json: bool,
    },
    /// Only check that every declared image is in the lockfile; change nothing
    Check {
        /// Print JSON on stdout, in sync or not (the exit code is the same)
        #[arg(long)]
        json: bool,
    },
}

/// Exit codes: 0 = success (`lock check`: in sync), 1 = `lock check` out of sync or `convert --strict`
/// with warnings, 2 = error.
fn main() -> ExitCode {
    // `COMPLETE=<shell> pin-oci` answers a Tab from the shell and exits; otherwise it is a no-op.
    clap_complete::CompleteEnv::with_factory(Cli::command).complete();
    let cli = Cli::parse();
    match cli.command {
        Command::Lock {
            flake,
            file,
            action,
        } => match action {
            None => run_lock(
                &flake,
                file.as_deref(),
                &lock::Refresh::Missing,
                false,
                &cli.output,
            ),
            Some(LockAction::Update { images, dry }) => {
                let refresh = if images.is_empty() {
                    lock::Refresh::All
                } else {
                    lock::Refresh::Only(images)
                };
                run_lock(&flake, file.as_deref(), &refresh, dry, &cli.output)
            }
            Some(LockAction::List { json }) => run_list(&flake, file.as_deref(), json),
            Some(LockAction::Check { json }) => run_check(&flake, file.as_deref(), json),
        },
        Command::Convert {
            file,
            name,
            output,
            strict,
        } => run_convert(&file, name.as_deref(), output.as_deref(), strict),
        Command::Completions { shell } => {
            completions(shell, &mut std::io::stdout());
            ExitCode::SUCCESS
        }
    }
}

/// Exit codes: 0 = converted, 1 = `--strict` and something was not converted, 2 = error.
fn run_convert(file: &Path, name: Option<&str>, output: Option<&Path>, strict: bool) -> ExitCode {
    let fail = |message: String| {
        print_error(&message, None);
        ExitCode::from(2)
    };
    let yaml = match std::fs::read_to_string(file) {
        Ok(yaml) => yaml,
        Err(e) => return fail(format!("cannot read {}: {e}", file.display())),
    };
    let directory = std::fs::canonicalize(file).ok().and_then(|path| {
        path.parent()?
            .file_name()
            .map(|d| d.to_string_lossy().into_owned())
    });
    // Only the file name goes in the header: the output must not depend on where it was run.
    let source = file.file_name().map_or_else(
        || file.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );
    let converted = match convert::convert(&yaml, name, directory.as_deref(), &source) {
        Ok(converted) => converted,
        Err(e) => return fail(format!("{}: {e}", file.display())),
    };
    for warning in &converted.warnings {
        eprintln!("pin-oci: warning: {warning}");
    }
    if strict && !converted.warnings.is_empty() {
        eprintln!(
            "pin-oci: --strict: {} warning(s), nothing written",
            converted.warnings.len()
        );
        return ExitCode::from(1);
    }
    match output {
        None => print!("{}", converted.nix),
        Some(path) => {
            if let Err(e) = std::fs::write(path, &converted.nix) {
                return fail(format!("cannot write {}: {e}", path.display()));
            }
            println!(
                "pin-oci: wrote {} ({} warning(s))",
                path.display(),
                converted.warnings.len()
            );
        }
    }
    ExitCode::SUCCESS
}

/// The script is derived from the real command definition, so it cannot drift from the CLI.
fn completions(shell: Shell, out: &mut dyn Write) {
    clap_complete::generate(shell, &mut Cli::command(), "pin-oci", out);
}

/// `pin-oci: error: <message>`, then `pin-oci: hint: <hint>` when there is a next step. The
/// prefix is never dropped, so nothing can be taken for an error of `nix` itself.
fn print_error(message: &dyn std::fmt::Display, hint: Option<&str>) {
    let word = console::style("error").red().bold().for_stderr();
    eprintln!("pin-oci: {word}: {message}");
    if let Some(hint) = hint {
        eprintln!("pin-oci: hint: {hint}");
    }
}

/// `4.2s`: one decimal, so a run is comparable at a glance.
fn elapsed(duration: std::time::Duration) -> String {
    format!("{:.1}s", duration.as_secs_f64())
}

/// The display for this run: bars on a terminal, lines in a pipe, nothing with `--quiet`.
fn reporter(output: &OutputArgs) -> Box<dyn progress::Reporter> {
    let stderr = std::io::stderr();
    let interactive = stderr.is_terminal() && std::env::var_os("TERM").is_none_or(|t| t != "dumb");
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    console::set_colors_enabled_stderr(progress::colors(output.color, interactive, no_color));
    match progress::mode(output.quiet, interactive) {
        progress::Mode::Quiet => Box::new(progress::Null),
        progress::Mode::Plain => Box::new(progress::Plain::new(stderr, output.verbose)),
        progress::Mode::Bars => Box::new(progress::Bars::stderr(output.verbose)),
    }
}

fn run_lock(
    flake: &str,
    file: Option<&Path>,
    refresh: &lock::Refresh,
    dry: bool,
    output: &OutputArgs,
) -> ExitCode {
    let run = if dry { lock::dry_run } else { lock::lock };
    let started = std::time::Instant::now();
    let reporter = reporter(output);
    let evaluator = progress::Traced::new(nix::NixCli, &*reporter);
    let runtime = progress::Traced::new(registry::SkopeoCli, &*reporter);
    match run(&evaluator, &runtime, flake, file, refresh, &*reporter) {
        Ok(outcome) => {
            println!("{}", outcome.message());
            if !output.quiet {
                eprintln!("pin-oci: done in {}", elapsed(started.elapsed()));
            }
            ExitCode::SUCCESS
        }
        Err(e) => {
            print_error(&e, e.hint());
            ExitCode::from(2)
        }
    }
}

fn run_list(flake: &str, file: Option<&Path>, json: bool) -> ExitCode {
    match list::list(&nix::NixCli, flake, file) {
        Ok(listing) => {
            println!(
                "{}",
                if json {
                    listing.json()
                } else {
                    listing.message()
                }
            );
            ExitCode::SUCCESS
        }
        Err(e) => {
            print_error(&e, None);
            ExitCode::from(2)
        }
    }
}

fn run_check(flake: &str, file: Option<&Path>, json: bool) -> ExitCode {
    match check::check(&nix::NixCli, flake, file) {
        Ok(report) if json => {
            println!("{}", report.json());
            if report.is_in_sync() {
                ExitCode::SUCCESS
            } else {
                ExitCode::from(1)
            }
        }
        Ok(report) if report.is_in_sync() => {
            println!("{}", report.message());
            ExitCode::SUCCESS
        }
        Ok(report) => {
            eprintln!("{}", report.message());
            ExitCode::from(1)
        }
        Err(e) => {
            print_error(&e, None);
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        Cli::try_parse_from(std::iter::once("pin-oci").chain(args.iter().copied()))
    }

    /// `(flake, file, action)` of a successfully parsed `lock` invocation.
    fn lock_args(args: &[&str]) -> (String, Option<PathBuf>, Option<LockAction>) {
        match parse(args).unwrap().command {
            Command::Lock {
                flake,
                file,
                action,
            } => (flake, file, action),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn lock_defaults() {
        let (flake, file, action) = lock_args(&["lock"]);
        assert_eq!(flake, ".");
        assert_eq!(file, None);
        assert!(action.is_none());
    }

    #[test]
    fn lock_with_flake_and_file() {
        let (flake, file, action) =
            lock_args(&["lock", "--flake", "/etc/nixos#host", "--file", "x.lock"]);
        assert_eq!(flake, "/etc/nixos#host");
        assert_eq!(file, Some(PathBuf::from("x.lock")));
        assert!(action.is_none());
    }

    #[test]
    fn flake_and_file_are_accepted_before_and_after_the_subcommand() {
        for sub in ["update", "list", "check"] {
            let before = lock_args(&["lock", "--flake", ".#box", "--file", "x.lock", sub]);
            let after = lock_args(&["lock", sub, "--flake", ".#box", "--file", "x.lock"]);
            for (flake, file, action) in [before, after] {
                assert_eq!(flake, ".#box", "{sub}");
                assert_eq!(file, Some(PathBuf::from("x.lock")), "{sub}");
                assert!(action.is_some(), "{sub}");
            }
        }
    }

    #[test]
    fn update_takes_optional_canonical_keys() {
        let (_, _, action) = lock_args(&["lock", "update"]);
        assert!(matches!(action, Some(LockAction::Update { images, .. }) if images.is_empty()));

        let (_, _, action) =
            lock_args(&["lock", "update", "docker.io/library/caddy:2-alpine", "b"]);
        match action {
            Some(LockAction::Update { images, .. }) => {
                assert_eq!(images, ["docker.io/library/caddy:2-alpine", "b"]);
            }
            other => panic!("unexpected action: {other:?}"),
        }
    }

    #[test]
    fn list_and_check_are_subcommands_that_take_no_image() {
        let (_, _, action) = lock_args(&["lock", "list"]);
        assert!(matches!(action, Some(LockAction::List { .. })));
        let (_, _, action) = lock_args(&["lock", "check"]);
        assert!(matches!(action, Some(LockAction::Check { .. })));

        assert!(parse(&["lock", "list", "docker.io/library/caddy:2-alpine"]).is_err());
        assert!(parse(&["lock", "check", "docker.io/library/caddy:2-alpine"]).is_err());
    }

    #[test]
    fn the_modes_are_no_longer_flags() {
        for flag in ["--update", "--list", "--check"] {
            assert!(parse(&["lock", flag]).is_err(), "{flag}");
        }
        assert!(parse(&["lock", "--update", "docker.io/library/caddy:2-alpine"]).is_err());
    }

    #[test]
    fn images_need_the_update_subcommand() {
        assert!(parse(&["lock", "docker.io/library/caddy:2-alpine"]).is_err());
    }

    #[test]
    fn modes_cannot_be_chained() {
        assert!(parse(&["lock", "list", "check"]).is_err());
    }

    #[test]
    fn check_is_no_longer_a_top_level_subcommand() {
        assert!(parse(&["check"]).is_err());
        assert!(parse(&["check", "--flake", ".#box"]).is_err());
    }

    fn script(shell: Shell) -> String {
        let mut out = Vec::new();
        completions(shell, &mut out);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn completions_cover_every_mode_for_each_shell() {
        for shell in [Shell::Bash, Shell::Zsh, Shell::Fish] {
            let script = script(shell);
            for word in ["pin-oci", "lock", "completions"] {
                assert!(script.contains(word), "{shell}: missing '{word}'");
            }
            for word in ["check", "update", "list"] {
                assert!(
                    script.contains(word),
                    "{shell}: missing subcommand '{word}'"
                );
            }
            for flag in ["flake", "file"] {
                // fish declares long flags as `-l <name>`, bash and zsh spell them out.
                let spelled = if shell == Shell::Fish {
                    format!("-l {flag}")
                } else {
                    format!("--{flag}")
                };
                assert!(script.contains(&spelled), "{shell}: missing '{spelled}'");
            }
        }
    }

    #[test]
    fn completions_take_a_known_shell() {
        match parse(&["completions", "zsh"]).unwrap().command {
            Command::Completions { shell } => assert_eq!(shell, Shell::Zsh),
            other => panic!("unexpected command: {other:?}"),
        }
        assert!(parse(&["completions"]).is_err(), "the shell is required");
        assert!(parse(&["completions", "tcsh"]).is_err(), "unknown shell");
    }

    #[test]
    fn unknown_subcommand_is_rejected() {
        assert!(parse(&["bogus"]).is_err());
    }

    #[test]
    fn missing_subcommand_is_rejected() {
        assert!(parse(&[]).is_err());
    }

    #[test]
    fn dry_run_is_the_flag_and_dry_an_alias() {
        for flag in ["--dry-run", "--dry"] {
            let (_, _, action) = lock_args(&["lock", "update", flag]);
            assert!(
                matches!(action, Some(LockAction::Update { dry: true, .. })),
                "{flag}"
            );
        }
        assert!(parse(&["lock", "list", "--dry-run"]).is_err());
    }

    #[test]
    fn durations_have_one_decimal() {
        use std::time::Duration;
        assert_eq!(elapsed(Duration::from_millis(4210)), "4.2s");
        assert_eq!(elapsed(Duration::from_millis(40)), "0.0s");
        assert_eq!(elapsed(Duration::from_secs(75)), "75.0s");
    }

    #[test]
    fn json_belongs_to_list_and_check_alone() {
        for sub in ["list", "check"] {
            assert!(parse(&["lock", sub, "--json"]).is_ok(), "{sub}");
            assert!(parse(&["lock", sub]).is_ok(), "{sub}");
        }
        for args in [
            &["lock", "--json"][..],
            &["lock", "update", "--json"],
            &["convert", "x.yml", "--json"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn dry_belongs_to_update_alone() {
        let (_, _, action) = lock_args(&["lock", "update", "--dry"]);
        assert!(matches!(action, Some(LockAction::Update { dry: true, .. })));
        let (_, _, action) = lock_args(&["lock", "update"]);
        assert!(matches!(
            action,
            Some(LockAction::Update { dry: false, .. })
        ));

        for args in [
            &["lock", "--dry"][..],
            &["lock", "list", "--dry"],
            &["lock", "check", "--dry"],
        ] {
            assert!(parse(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn display_flags_default_to_a_normal_run_and_are_global() {
        let cli = parse(&["lock"]).unwrap();
        assert!(!cli.output.quiet && !cli.output.verbose);
        assert_eq!(cli.output.color, progress::ColorChoice::Auto);

        for args in [
            &["lock", "-q"][..],
            &["lock", "update", "--quiet"],
            &["lock", "list", "-q"],
            &["-q", "lock", "check"],
        ] {
            assert!(parse(args).unwrap().output.quiet, "{args:?}");
        }
        assert!(parse(&["lock", "update", "-v"]).unwrap().output.verbose);
        for (name, choice) in [
            ("always", progress::ColorChoice::Always),
            ("never", progress::ColorChoice::Never),
            ("auto", progress::ColorChoice::Auto),
        ] {
            let cli = parse(&["lock", "--color", name]).unwrap();
            assert_eq!(cli.output.color, choice);
        }
    }

    #[test]
    fn quiet_and_verbose_conflict_and_color_takes_a_known_value() {
        assert!(parse(&["lock", "-q", "-v"]).is_err());
        assert!(parse(&["lock", "--color", "rainbow"]).is_err());
        assert!(parse(&["lock", "--color"]).is_err());
    }
}
