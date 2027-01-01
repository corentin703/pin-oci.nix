# Changelog

Format: [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). Versions follow the
`version` of `Cargo.toml`.

## [Unreleased]

### Added
- `virtualisation.pin-oci.binaryCache.enable` (`false` by default) declares the binary cache of the
  CLI and its key in `nix.settings`.

### Changed
- The release workflow builds and pushes the CLI to the binary cache itself, and can be run by hand
  to provision an older release again or to finish a failed one.

### Fixed
- The release of 0.7.0 failed: it pinned a CLI it had not built, and `cachix pin` needs the path in
  the local store.

## [0.7.0] - 2026-12-29

### Added
- A `stable` branch follows the latest release: use `github:corentin703/pin-oci.nix/stable`. A
  release tag moves it (`.github/workflows/release.yml`) once CI has passed, and pins the CLI of
  that release in the binary cache. Without a suffix, the flake URL still follows `main`.
- One `release-X.Y.Z` branch per release, from `release-0.1.0`, created by the same workflow.

## [0.6.0] - 2026-11-30

### Added
- `dependsOnUnits` on containers, project services and projects: `After` and `Requires` on
  systemd units (`mysql.service`), without repeating what `dependsOn` already implies. Full unit
  names, suffix included (`mysql` is rejected at evaluation, as in `systemd.services.<name>.after`);
  nothing is completed or rewritten. A project-level list reaches every service, merged with the
  service's own. A unit that does not exist is not checked at evaluation: the container then fails
  to start. Stopping one of these units stops the container (NixOS VM test, podman and docker).
- Examples: `app-with-database` waits for its secrets unit, the NAS of `multi-platform` waits for
  its data mount.

## [0.5.0] - 2026-11-29

### Added
- Dynamic completion, opt-in: `source <(COMPLETE=bash pin-oci)`. `lock update <TAB>` offers the
  image names of `pin-oci.lock` that designate exactly one image. The static
  `pin-oci completions <shell>` scripts are unchanged.
- `pin-oci lock list --json` and `lock check --json` print a machine-readable report on stdout
  (sorted keys, same exit codes), for scripts and CI.
- `pin-oci lock update <image>` accepts any part of a declared key that picks exactly one image
  (`caddy`, `library/caddy`, `caddy:2-alpine`). A name that matches several images is an error
  that lists them. No normalization: the comparison is against the declared keys.
- `pin-oci lock` and `lock update` show their progress on stderr: the detected images, then one
  bar per image (a plain line per image off a terminal). New global flags `-q/--quiet`,
  `-v/--verbose` (prints each `nix` and `skopeo` command) and `--color auto|always|never`. The
  stdout report and the lockfile are unchanged.

### Changed
- `lock` looks images up in the registry up to 4 at a time instead of one after the other. The
  lockfile and the errors do not depend on the order the lookups finish in.
- `lock list` draws a tree in the manner of `nix flake show` (image, status and hosts, then one
  line per platform) instead of a table.
- The `lock` report uses the vocabulary of `nix flake update` (`• Added/Updated/Removed/Hashed
  image '<key>'`, `<system>: <old> → <new>`). `lock update --dry` is now `--dry-run`; `--dry`
  stays as an alias. A successful `lock` ends with `pin-oci: done in <n>s` on stderr. Errors
  gain an optional `pin-oci: hint:` line.
- Dependencies: `indicatif` and `console` (progress display), and the `unstable-dynamic` feature
  of `clap_complete` (opt-in dynamic completion).

## [0.4.0] - 2026-11-27

### Added
- Rootless Podman networks and volumes: `networks.<n>.podman.user` and `volumes.<v>.podman.user`
  (default `root`, nothing changes without it) run the init unit as that user, from the account
  in `users.users`; pin-oci declares no user. `projects.<p>.podman.user` is the default owner of a
  project's services, networks and volumes. Evaluation fails for a user without a static `uid`,
  for the `docker` backend, and for a container that does not run as the owner of a resource it
  uses. `examples/rootless` shows a project and the users it needs; the roadmap entry is done.
- CI: the checks run on `aarch64-linux` too, on a native ARM runner, and the CLI built there is
  pushed to the Cachix cache. An aarch64 host no longer compiles it; the roadmap entry is done.
  The NixOS VM tests stay on `x86_64-linux`.
- Dependabot: `.github/dependabot.yml` watches the Cargo dependencies, the GitHub Actions and
  `flake.lock`, weekly. A check fails if an ecosystem it names has lost its manifest.

## [0.3.0] - 2026-11-26

### Added
- `examples/`: a single container, an app with its database as one project, and one lockfile
  shared by an x86_64 server and an aarch64 NAS. `nix flake init -t github:corentin703/pin-oci.nix`
  writes the first one. `examples/ci/` has `lock check` and a scheduled `lock update` pull
  request for GitHub Actions and Forgejo Actions.
- `BIBLE.md` states the lockfile format, its stability and its versioning policy.
- README: comparison with `pullImage`, Renovate, npins and arion, a limitations section and a
  roadmap (aarch64 binary cache, simpler rootless Podman, insecure registries, cosign).
- `projects.<name>.followLockFile`: a project shipped by a flake can use the flake's own
  `pin-oci.lock` for its images; the host can override it. Without it nothing changes, and the
  CLI and the lockfile format are untouched.

## [0.2.0] - 2026-11-07

### Added
- `pin-oci lock` writes an empty lockfile (`{"version": 1, "images": {}}`) when nothing is
  declared, like `nix flake lock` rewrites the lockfile to match the flake: existing entries
  are pruned.
- `pin-oci lock update [image...]` moves locked tags to their current digests; `--dry` shows what
  would move without writing the lockfile.
- `pin-oci lock list` shows declared and locked images with their status.
- `pin-oci completions <shell>`; the Nix package installs the bash, zsh and fish scripts.
- `pin-oci convert` turns a docker-compose file into a project module.
- `lock` without a host aggregates every `nixosConfigurations` host that enables pin-oci.
- `pullImage`: locked images can be fetched into the Nix store, `nixHash` is computed by `lock`.
- Compose-style `projects`, `networks` and `volumes` compiled to `oci-containers`, with a
  `<backend>-<project>.target` per project.
- Opt-in overlay exposing `pkgs.pin-oci`; Cachix binary cache declared in the flake.

### Changed
- **Breaking:** `check`, `--update` and `--list` are now `lock check`, `lock update` and
  `lock list`. The old flags are usage errors.
- **Breaking:** a flake where no host enables pin-oci is no longer an error (exit 2). `lock`,
  `lock check` and `lock list` succeed on an empty declaration and print
  `warning: no host uses pin-oci, nothing is declared`. A failing `nix eval` is still an error.
- Dependencies: `annotate-snippets` 0.12.17, `encoding_rs` 0.8.44, `granit-parser` 2.1.0,
  `serde-saphyr` 2.1.1, `smallvec` 1.16.5, `unicode-width` 0.2.3; `nixpkgs` and `devenv` locks
  updated. `cargo audit` reports no advisory.

### Fixed
- A store-path volume source no longer breaks evaluation.

## [0.1.0]

Initial version: `lock` and `check` with skopeo-based resolution, the `virtualisation.pin-oci`
module with fail-fast assertion on unlocked images.
