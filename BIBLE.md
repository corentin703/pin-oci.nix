# Technical Specification & Architecture Bible — `pin-oci.nix`

NixOS module and Rust CLI tooling for deterministic pinning of container images and declarative composition on top of `virtualisation.oci-containers`.

---

## 1. Guiding Principles

1. **No reinvention of execution:** `virtualisation.oci-containers` (Docker/Podman) remains the sole downstream execution engine. The `virtualisation.oci-containers.backend` option remains the single source of truth for the runtime.
2. **Strict purity at Nix evaluation time:** No network requests during `nix build` or `nixos-rebuild`. Resolving remote tags to immutable digests (`sha256:...`) is delegated to a dedicated Rust CLI running outside the sandbox. The same goes for the hash of an image fetched into the store (`pullImage`).
3. **Committed lockfile (`pin-oci.lock`):** A standard JSON file documenting multi-architecture resolutions, natively readable via `builtins.fromJSON` with no plugin and no IFD (*Import From Derivation*).
4. **Strict fail-fast:** Any image declared without a valid digest for the host platform triggers an immediate blocking assertion at evaluation time, providing the exact command to run.
5. **Composability through lowering:** Higher-level abstractions (projects, volumes, networks) compile down to standard NixOS primitives (systemd units and flat containers).

---

## 2. Lockfile Format (`pin-oci.lock`)

Location: root of the flake, next to `flake.lock` (`<flake root>/pin-oci.lock`). The module's `lockFile` option has no default and must point to it (see §4.1).

### Canonical key

The key of an entry is the **canonical reference** `<registry>/<repository>:<tag>`. It is generated **only on the Nix side** (`modules/containers.nix`); the Rust CLI never parses or normalizes image references, it consumes the `lockTargets` evaluated from Nix (see §4.3).

Normalization rules:

* no registry in the reference → `docker.io`;
* `docker.io` with a single-segment repository → `library/` prefix;
* no tag → `latest`;
* a reference already carrying `@sha256:...` is considered pinned: it is passed through unchanged and has no entry in the lockfile.

```json
{
  "version": 1,
  "images": {
    "docker.io/library/caddy:2-alpine": {
      "registry": "docker.io",
      "repository": "library/caddy",
      "tag": "2-alpine",
      "arch": {
        "x86_64-linux": {
          "digest": "sha256:d8a26e8499...",
          "os": "linux",
          "architecture": "amd64",
          "nixHash": "sha256-4Y35qO8R..."
        },
        "aarch64-linux": {
          "digest": "sha256:f1c34a9912...",
          "os": "linux",
          "architecture": "arm64"
        }
      }
    }
  }
}

```

### `nixHash` (images pulled into the store)

`nixHash` is optional and per platform. It is the SRI `sha256` that `dockerTools.pullImage` checks: the hash of the archive `skopeo copy` produces for that platform, which cannot be derived from the registry digest and requires fetching the image. It is present only for images some container pulls into the store (`pullImage`, see §4.1); the CLI computes it, never the module. It is tied to its `digest`: a digest that moves invalidates it.

### Architecture mapping table

| OCI `platform.os` / `architecture` | Nix `pkgs.stdenv.hostPlatform.system` |
| --- | --- |
| `linux` / `amd64` | `x86_64-linux` |
| `linux` / `arm64` | `aarch64-linux` |
| `linux` / `arm` (v7) | `armv7l-linux` |
| `linux` / `riscv64` | `riscv64-linux` |

Index entries whose platform is `unknown/unknown` (attestation manifests) are ignored.

### Stability and versioning

The lockfile is a public interface: it is committed, read by the module and written by the CLI, and a flake can ship its own (see `followLockFile`, §6).

* **Field reference.** `version` (integer), `images` (map from canonical key to entry). An entry holds `registry`, `repository`, `tag` and `arch`, a map from Nix system to `{ digest, os, architecture }` plus the optional `nixHash`. Output is deterministic: keys are sorted and the same inputs give the same bytes.
* **`version` changes only on a breaking change of the format**, i.e. when a lockfile written by a newer pin-oci can no longer be read with the old meaning. Version 1 is the only one that exists.
* **Optional fields may be added in version 1.** A field that is added is optional and its absence keeps the old meaning (as `nixHash` did).
* **The CLI is strict.** It refuses a lockfile whose `version` it does not support (`unsupported lockfile version N`) and a lockfile with a field it does not know (`deny_unknown_fields`). Upgrade the CLI before using a lockfile written by a newer one. Adding an optional field therefore does not break the module, but an older CLI refuses the file.
* **The module reads, never validates the schema.** It looks up `images.<key>.arch.<system>.digest` (and `nixHash` when pulling into the store) and fails evaluation with the command to run when they are missing. It does not check `version`. The strict validation lives in the CLI (`lock check` and `lock list` parse the file), so run it in CI.
* **A change of canonical key rules is a breaking change** (§2 "Canonical key"): it would orphan every entry, so it requires a `version` bump.

---

## 3. Technical Breakdown by Milestone

```
┌─────────────────────────────────────────────────────────────┐
│ Milestone 3: virtualisation.pin-oci.projects.<name>         │
│ - Compose abstraction (linked services, project namespace)  │
│ - Automatic local network & systemd ordering (dependsOn)    │
└──────────────────────────────┬──────────────────────────────┘
                               │
                               ▼
┌─────────────────────────────────────────────────────────────┐
│ Milestone 2: Shared infrastructure                          │
│ - virtualisation.pin-oci.networks.<name>                    │
│ - virtualisation.pin-oci.volumes.<name>                     │
│ - Idempotent systemd init units (exists || create)          │
└──────────────────────────────┬──────────────────────────────┘
                               │
                               ▼
┌─────────────────────────────────────────────────────────────┐
│ Milestone 1: Pinning engine (Core)                          │
│ - virtualisation.pin-oci.containers.<name>                  │
│ - Override of the image option (tag -> @sha256)             │
│ - Pure evaluation assertion & Rust CLI (pin-oci lock)       │
│ - Direct lowering to virtualisation.oci-containers          │
└─────────────────────────────────────────────────────────────┘

```

---

## 4. Milestone 1 — Version Pinning (Core)

### 4.1 NixOS Interface

The submodule replicates the exact options of `virtualisation.oci-containers.containers.<name>`. They are derived from the host configuration (`options.virtualisation.oci-containers.containers`), never imported through `<nixpkgs>` / `NIX_PATH`. The `image` field receives an unresolved string (`"image:tag"`).

Consumption as a flake input:

```nix
inputs = {
  nixpkgs.url = "github:nixos/nixpkgs/nixos-26.05";

  pin-oci.url = "github:corentin703/pin-oci.nix/stable";
};
```

There is deliberately no `inputs.nixpkgs.follows`. The module takes its options and `pkgs` from the host configuration, never from the flake's own nixpkgs, so `follows` aligns nothing there. It would only make Nix build the CLI against the host's nixpkgs, which differs from what CI built and defeats the binary cache.

The CLI is also exposed as an overlay, **opt-in**: `overlays.default` adds a single attribute, `pin-oci`, which is `packages.<system>.pin-oci` unchanged (same derivation, so the binary cache applies). Neither the module nor the flake applies it implicitly; the host does:

```nix
nixpkgs.overlays = [ inputs.pin-oci.overlays.default ];
environment.systemPackages = [ pkgs.pin-oci ];
```

**Binary cache.** A flake input's `nixConfig` is ignored by Nix, so declaring the input does not declare the cache. `virtualisation.pin-oci.binaryCache.enable` (`modules/binary-cache.nix`, `false` by default: it trusts a third-party key, so the host asks for it) adds the substituter and key of the flake's `nixConfig` to `nix.settings.extra-substituters` / `extra-trusted-public-keys`, never replacing the defaults. The values are read from `flake.nix`, not copied. It is independent of `enable`, and applies once the configuration has been switched to.

`lockFile` has **no default** (a module cannot know the root of the user's flake) and is mandatory when `enable = true`. Use `./pin-oci.lock` when the configuration file sits at the flake root, otherwise `self + "/pin-oci.lock"` (`self` must be passed through `specialArgs`). In a flake, `builtins.pathExists` does not see files untracked by git: after `pin-oci lock`, run `git add pin-oci.lock`.

```nix
virtualisation.pin-oci = {
  enable = true;
  lockFile = ./pin-oci.lock; # mandatory, no default

  containers.traefik = {
    image = "traefik:v3.0";
    ports = [ "80:80" "443:443" ];
    volumes = [ "/var/run/docker.sock:/var/run/docker.sock:ro" ];
  };
};

```

**`dependsOnUnits`.** Besides the options of `oci-containers`, a container accepts `dependsOnUnits`, a list of systemd units (`listOf` NixOS' `unitNameType`: full names, suffix included; `"mysql"` is rejected at evaluation like in `systemd.services.<name>.after`). Each one is added to the `After` and `Requires` of the container's unit (its `serviceName`), as `dependsOn` does for another container. No implicit behavior: pin-oci never rewrites or completes a name. Only strictly equal entries are merged: a unit already generated by `dependsOn` (`<serviceName of the dependency>.service`, the rule of `oci-containers`) is not repeated, nor is a unit listed twice. A unit that does not exist is not checked at evaluation (it may come from a package, a socket, a mount): the container then fails to start. The option is consumed by pin-oci and never forwarded to `oci-containers`; nothing is generated while an image is unlocked.

### 4.2 Nix Modules (`modules/containers.nix`, `modules/refs.nix`)

**`modules/refs.nix`** holds the pure reference normalization: the only place where image references are parsed, unit-tested on its own. It applies the rules of §2 and flags a reference that already carries a digest as `pinned`, to be passed through untouched.

**`modules/containers.nix`** is the engine.

* **Options.** `virtualisation.pin-oci.containers` takes exactly the options of `oci-containers`, derived from the host's own module (`getSubModules`) so that none is lost or added by hand. `lockFile` is required (no default). `system` and `lockTargets` are read-only and are the CLI's whole view of the configuration.
* **Targets.** `lockTargets` maps each canonical key of an unpinned image to `{ registry, repository, tag, pullImage }`. It never depends on the lockfile.
* **Lowering.** Each container is lowered to `virtualisation.oci-containers.containers.<name>` (the only runtime layer, never reimplemented), with `image` replaced by `<registry>/<repository>@<digest of the host platform>`; a pinned reference is left as is.
* **Fail-fast.** An image with no entry for the host platform fails evaluation with an assertion that lists the images and gives the exact command (`pin-oci lock`, then `git add pin-oci.lock`). Nothing is lowered while an assertion fails.

**Laziness guarantee.** Assertions are only forced by `system.build.toplevel`. `lockTargets` does not depend on `lockData`, so `nix eval ...lockTargets` succeeds with a missing lockfile, while `nixos-rebuild` fails with the message above.

**`pullImage`** (optional; `virtualisation.pin-oci.pullImage`, `false` by default, overridable per container). Instead of letting the runtime pull a digest, the module generates a `dockerTools.pullImage` from the lock entry (digest and `nixHash`), sets `imageFile` to it and runs the image under its `<registry>/<repository>:<tag>` name, which `oci-containers` finds once the archive is loaded. The option is consumed by the module, never forwarded. In `lockTargets`, `pullImage` is true when any container sharing the image pulls it; the CLI reads it to know which hashes to compute. A pulled image with no `nixHash` for the host platform fails evaluation with the command to run, as does `pullImage` on a reference that already carries a digest. Evaluation stays pure: the hash comes from the lockfile and the fetch happens in the build.

### 4.3 Rust CLI Specification (`pin-oci`)

The CLI never parses image references and holds no registry client or credentials: it asks Nix for the canonical targets and delegates registry access and authentication to `skopeo`, using the host's own credentials and credential helpers.

#### Commands:

* `pin-oci lock [--flake <ref>] [--file <path>]`, and its subcommands `lock update [<image>...]`, `lock check` and `lock list` below. `--flake` and `--file` are accepted before or after the subcommand, as in `nix flake`:
1. Evaluates the configuration without building, retrieving the host system and the targets in a single evaluation (per host; see the end of this section for `--flake` without `<host>`):
```bash
nix eval --json <flake>#nixosConfigurations."<host>".config \
  --apply 'c: { system = c.virtualisation.pin-oci.system; targets = c.virtualisation.pin-oci.lockTargets; }'

```


2. Resolves only the targets missing from the lockfile (absent key, or no entry for the host system); existing entries are never re-resolved, unless `lock update` selects them (see below).
3. For each, runs `skopeo inspect --raw docker://<registry>/<repository>:<tag>`:
   * **index** (`manifests[]`): takes each entry's `digest` and `platform.{os,architecture,variant}`, maps platforms through the table of §2 and ignores unmappable entries (`unknown/unknown` attestations, `s390x`, `arm` v6...);
   * **single manifest** (no `manifests`): runs `skopeo inspect --no-tags` and reads `Digest`, `Os`, `Architecture`, `Variant`; an unmappable platform is an error.
4. Fails if an image has no manifest for the host system, or if two manifests map to the same system.
5. For every target whose `lockTargets` entry has `pullImage = true` (any declaring container pulls it, whatever the host), computes the `nixHash` of each platform of the declaring hosts that has none, by replaying the fetch `pullImage` performs for that platform and hashing the resulting archive. A digest that did not move keeps its hash, so a plain `lock` fetches only what has none; `lock update` recomputes the hash of every platform whose digest moved. Any failure fails the command and leaves the lockfile untouched.
6. Prunes lockfile entries absent from `lockTargets`.
7. Writes deterministic JSON (`BTreeMap` order, fixed field order, 2-space indent, final newline), atomically (temporary file then rename), and leaves the file untouched when the content is unchanged.

**Resolution is concurrent.** The registry lookups of step 2 run on up to 4 threads at once (`MAX_PARALLEL`, `src/lock.rs`): a few, not one per image, so a burst does not trip a registry's rate limit. Results are sorted by key before anything is merged, so the lockfile and the list of errors are the same whatever order the lookups finish in (same inputs, same bytes). Fetching an image to compute its `nixHash` (step 5) stays sequential: each archive is a full download. `Runtime` is therefore `Sync`.

**`lock update [<image>...]`** is the only way a locked digest changes. It re-resolves locked images, moving each tag to its current digests, and replaces the whole entry (every platform of the index, not only the host's). With no argument it covers every declared image; otherwise only the given images. An image is named by its **canonical key**, or by any part of it that picks exactly one declared image (`src/select.rs`): the part starts at the beginning of the key or after a `/`, and ends at the end of the key or where the tag begins, so `caddy`, `library/caddy` and `caddy:2-alpine` all designate `docker.io/library/caddy:2-alpine`, but `addy` or `caddy:2` (a partial tag) designate nothing, and a `:` followed by a `/` is a registry port, not a tag. This is a comparison against the declared keys, **not a normalization**: the CLI never adds a registry, `library/` or a tag (that stays in `modules/refs.nix`, §2). A key written in full always wins. A name that matches no declared image is an error that lists the declared keys; a name that matches several is an error that lists the candidates (`'caddy' matches 2 images:`); both are raised before any registry call, with the lockfile untouched, and an unknown name is reported before an ambiguous one. Missing images are still resolved and undeclared entries still pruned (steps 2 and 6). The report follows the vocabulary of `nix flake update`: `• Added image '<key>'`, `• Removed image '<key>'`, `• Hashed image '<key>' (<system>): <hash>`, and for each refreshed image whose digests moved `• Updated image '<key>':` then, indented, `<system>: <old> → <new>`; it counts the images already current. On stderr, `pin-oci: done in <n.n>s` closes a successful run (never on stdout, which stays deterministic; `--quiet` drops it). The image arguments belong to `update` alone. **`lock update --dry-run`** (`--dry` is kept as an alias) runs the same resolution and prints the same report (headed `dry run, nothing written; would write`, or `would stay up to date`), but never writes the lockfile and never fetches an image: step 5 is skipped, so `nixHash` values are neither computed nor reported. Errors are those of the real run; the exit code is 0 whenever it succeeds. `--dry-run` belongs to `update` alone.

**All or nothing:** if any image fails to resolve, every failure is reported, nothing is written and the exit code is 2.

`--file` defaults to `<flake root>/pin-oci.lock` for a local flake reference; it is mandatory for a remote reference.

**Registry access and authentication** are delegated to `skopeo` (runtime dependency, wrapped into the `pin-oci` package and provided by the dev shells), which reads the host's own credentials (`REGISTRY_AUTH_FILE`, `${XDG_RUNTIME_DIR}/containers/auth.json`, `~/.docker/config.json`) and credential helpers. The CLI embeds no HTTP client and no credential handling, and does not depend on `virtualisation.oci-containers.backend`.


* `pin-oci lock check [--flake <ref>] [--file <path>]` (there is no top-level `check` subcommand):
Checks that every key of `lockTargets` has an entry for the platform of every host declaring it in the lockfile (and a `nixHash` for it when the target has `pullImage = true`), without modifying any file. It evaluates the same `{ system; targets }` as `lock` (only the target keys are used), never the lockfile. Lockfile entries absent from `lockTargets` are ignored (only `lock` prunes them); a missing lockfile counts as empty.
Exit codes: 0 = in sync, 1 = out of sync, 2 = error (nix failure, unreadable or invalid lockfile, remote flake without `--file`). Suited for CI steps. **`--json`** prints on stdout, in sync or not (the exit code is unchanged), one object with sorted keys: `{ "declared", "file", "ignoredHosts", "inSync", "missing": [<key>], "systems": [<system>], "unhashed": [{ "image", "system" }] }`. An error (exit 2) stays on stderr and prints nothing on stdout.

* `pin-oci lock list [--flake <ref>] [--file <path>]`:
Lists every key that is declared (`lockTargets`) or locked, sorted, as a tree in the manner of `nix flake show`: one branch per image, `<key>: <status> (<hosts>)` (the hosts declaring it, comma-separated, none for a stale one), and under it one `<system>: <digest>` per platform. Status is relative to the platforms of those hosts: `locked` (declared, has a digest for each of them), `missing` (declared, no entry for at least one, even if other systems are locked), `no-hash` (locked, but pulled into the store and lacking the `nixHash` of one of those platforms) or `stale` (locked, no longer declared). The digests are shown in full, for each of those platforms the lockfile has (every locked platform for a stale image). It evaluates the same `{ system; targets }` as `check`, reads the lockfile (absent = empty) and writes nothing; it takes no `Runtime`, so it cannot contact a registry. **`--json`** prints one object with sorted keys instead of the tree: `{ "file", "ignoredHosts", "images": [{ "digests": { <system>: <digest> }, "hosts", "image", "status" }], "systems" }`, the images sorted by key. Errors stay on stderr with exit 2. Exit codes: 0 on success whatever the statuses (use `lock check` to gate CI), 2 on error. 

* `pin-oci completions <shell>`:
Prints the completion script for `bash`, `zsh`, `fish`, `elvish` or `powershell` on stdout (`clap_complete`, generated from the `clap` definition so it cannot drift from the CLI). It touches no file and needs neither `nix` nor `skopeo`; an unknown or missing shell is a usage error (exit 2). The Nix package installs the bash, zsh and fish scripts (`installShellCompletion`, produced by the built binary itself), so they are in place as soon as `pin-oci` is in `environment.systemPackages`.

**Dynamic completion (opt-in).** Besides the static scripts, the binary answers a Tab itself when `COMPLETE=<shell>` is set (`clap_complete`, feature `unstable-dynamic`): `source <(COMPLETE=bash pin-oci)` (bash, zsh, fish, elvish, powershell as in the `clap_complete` documentation). Subcommands and flags are completed as before, and `lock update <image>` offers image names read from the lockfile that the command would use (`--file`, else the root of `--flake`, default `.`): evaluating the flake on every Tab would take seconds, so declared-but-unlocked images are not offered. Only names that designate exactly one locked image are offered (§4 `lock update`), so a Tab never leads to an ambiguity error; with no lockfile, an unreadable one or a remote flake, nothing is offered and nothing is printed. It runs neither `nix` nor `skopeo` and writes nothing; without `COMPLETE` the binary is unchanged. It stays opt-in because the `clap_complete` API is unstable and its scripts must be regenerated on upgrade (`source` them at shell startup rather than saving them); the packaged static scripts are untouched.

**Progress (`lock`, `lock update`).** While it works, the CLI tells on **stderr** what it is doing; the report on stdout and the lockfile are never affected (the same inputs give the same bytes with or without display). Once the hosts are evaluated it announces `pin-oci: N images detected for '<systems>'` followed by every declared key, then shows one bar per image that has work to do (resolution, then one step per platform whose `nixHash` is computed): `✓` when done, `✗` with the first line of the error when it failed. On a failed resolution the images that succeeded are still closed (`resolved`), and the lockfile stays unchanged. The display depends on the stream: on a terminal (`TERM` not `dumb`) live bars (`indicatif`); in a pipe or CI one plain line per event (header, then `✓`/`✗` per image), without escape sequence. Global flags: `-q/--quiet` shows no progress (errors and the stdout report remain), `-v/--verbose` also prints each `nix` and `skopeo` command as `+ <command>`, and they exclude each other; `--color auto|always|never` (default `auto`: terminal and no `NO_COLOR`). `list`, `check`, `convert` and `completions` show no progress and ignore these flags. Every error is printed as `pin-oci: error: <message>`, followed by `pin-oci: hint: <next step>` when there is one (an ambiguous image name): the `pin-oci:` prefix is never dropped, so an error cannot be taken for one of `nix`. The display sits behind the `Reporter` trait (`src/progress.rs`), so the logic is tested by the order of its events, never by a terminal.

`--flake` defaults to `.`. With `<flake>#<host>` it targets `nixosConfigurations."<host>".config` alone. Without `#<host>` (including the default), the CLI aggregates every host of the flake:
1. lists them with `nix eval --json <flake>#nixosConfigurations --apply builtins.attrNames`;
2. evaluates each one with the same contract, which yields `null` for a host that does not use pin-oci (module absent or `enable = false`). Such hosts are ignored and named in the output (`ignored, pin-oci not enabled: <hosts>`), never an error;
3. merges the hosts into the **union** of their targets, written to a single lockfile. The lockfile records platforms, never hosts. An image is missing when it has no entry for the platform of any host declaring it, `lock` fails if its index lacks the platform of one of those hosts, and pruning only drops keys declared by no host.

All or nothing: if any host fails to evaluate, every failure is reported, nothing is resolved or written and the exit code is 2. When the flake has no `nixosConfigurations` or no host enables pin-oci, nothing is declared: `lock` writes an empty lockfile (`{"version": 1, "images": {}}`, pruning any existing entry, as `nix flake lock` does) and the output carries `warning: no host uses pin-oci, nothing is declared`. It is not an error.

---

## 5. Milestone 2 — Global Resources (`networks` & `volumes`)

Introduces shared infrastructure primitives, leveraging the native `virtualisation.oci-containers.backend` option (`docker` or `podman`).

### 5.1 Declarative Interface

```nix
virtualisation.pin-oci = {
  enable = true;

  networks.app-net = {
    subnet = "10.89.1.0/24"; # optional
    internal = false;         # optional, cuts the Internet gateway if true
  };

  volumes.postgres_data = {
    driver = "local";         # optional
  };

  containers.db = {
    image = "postgres:16-alpine";
    volumes = [ "postgres_data:/var/lib/postgresql/data" ];
    extraOptions = [ "--network=app-net" ];
  };
};

```

### 5.2 Systemd Lowering

Nothing is generated unless `virtualisation.pin-oci.enable = true`. For each defined resource, a `oneshot` systemd unit with `RemainAfterExit = true` and `wantedBy = [ "multi-user.target" ]` is generated (so declared resources exist even when no container references them). The unit body is idempotent: it creates the resource only when it is absent.

* **Network:** `${backend}-network-${name}.service`
```bash
${backend} network inspect ${name} >/dev/null 2>&1 || ${backend} network create [--subnet <subnet>] [--internal] ${name}

```


* **Volume:** `${backend}-volume-${name}.service`
```bash
${backend} volume inspect ${name} >/dev/null 2>&1 || ${backend} volume create --driver <driver> ${name}

```


`${backend}` is the store path of `pkgs.${backend}` (`.../bin/${backend}`). `inspect` is used instead of `exists` because Docker has no `exists` subcommand (verified with Docker 29.8): `inspect` exits non-zero when the resource is absent on both backends. With the `docker` backend the units are ordered `after` and `requires` `docker.service`.

Names must match `[a-zA-Z0-9][a-zA-Z0-9_.-]*` (the Docker/Podman rule, also safe in unit names); any other name fails an assertion at evaluation.

* **Container ordering:**
A `virtualisation.pin-oci.containers.<c>` receives, on its `serviceName` unit (`${backend}-${c}.service`), `after` and `requires` on the unit of every declared resource it references:
```nix
after = [ "${backend}-network-app-net.service" "${backend}-volume-postgres_data.service" ];
requires = [ "${backend}-network-app-net.service" "${backend}-volume-postgres_data.service" ];

```


A container references:
  * a network through the `networks` option, `extraOptions = [ "--network=<n>" ]`, `"--net=<n>"`, or the two-element form `[ "--network" "<n>" ]` (anything after a `:` in the value, such as `:alias=db`, is ignored);
  * a volume through the source of `volumes = [ "<name>:<path>[:opts]" ]`; bind mounts (`/…`, `./…`, `~/…`) never match since names cannot start with those characters.

Only names declared in `virtualisation.pin-oci.networks` / `volumes` produce a dependency; any other name (`host`, a pre-existing volume, a bind mount) is left alone. Nothing is added to a container that was not lowered (unlocked image).

### 5.3 Rootless resources (Podman)

A rootless Podman network or volume belongs to the storage of one user, so a rootless container only sees the resources of its own user. The integrator keeps control of the users (accounts, `uid`, `subuid`/`subgid`, `linger`, home, storage, workspace): pin-oci only lets them say which user manages which resource, exactly as `containers.<c>.podman.user` says which user runs which container.

```nix
virtualisation.pin-oci.networks.app-net.podman.user = "oci-app";
virtualisation.pin-oci.volumes.postgres_data.podman.user = "oci-app";
```

* **Option:** `networks.<n>.podman.user` and `volumes.<v>.podman.user`, type `str`, default `"root"` (same name, type and default as the `oci-containers` option). With `"root"` the unit is exactly the one of §5.2: nothing changes for an existing configuration.
* **Unit:** for another user, the init unit of §5.2 keeps its name, its idempotent body and its `wantedBy`, and takes the shape `oci-containers` gives a rootless container unit: `serviceConfig.User = <user>`, `environment.HOME = users.users.<user>.home`, `environment.XDG_RUNTIME_DIR = /run/user/<uid>`, `/run/wrappers` in `path` (for `newuidmap`), `after` and `requires` on `user@<uid>.service`, and `wants` and `after` on `linger-users.service` when the user has `linger`.
* **Read, never written:** `uid`, `home` and `linger` come from the integrator's `users.users.<user>`. pin-oci declares no user, `subuid`, `linger` or directory.
* **Assertions** (evaluation fails, every message names the resource and what to write):
  * the `docker` backend with a user other than `root` (Docker has no rootless mode here);
  * a user missing from `users.users`, or without a static `uid`;
  * a container whose `podman.user` differs from the owner of a declared network or volume it references (§5.2): it would not see the resource.
* **Warning:** a user without `linger`, like `oci-containers`.
* **Names stay global:** two users cannot own two resources of the same name declared in `virtualisation.pin-oci.{networks,volumes}`; projects (§6) avoid it through their prefix.

---

## 6. Milestone 3 — Compose Stacks (`projects`)

Syntactic sugar structuring sets of interdependent containers within a shared namespace.

### 6.1 Declarative Interface

```nix
virtualisation.pin-oci.projects.monitoring = {
  enable = true;
  networks.default.enable = true; # Creates 'monitoring-default', attached to every service

  services = {
    prometheus = {
      image = "prom/prometheus:v2.50.0";
      volumes = [ "prom_data:/prometheus" ];
      ports = [ "9090:9090" ];
    };

    grafana = {
      image = "grafana/grafana:10.4.0";
      dependsOn = [ "prometheus" ];
      ports = [ "3000:3000" ];
      volumes = [ "grafana_data:/var/lib/grafana" ];
    };
  };

  volumes.prom_data = { };
  volumes.grafana_data = { };
  # volumes.shared_data.external = true;  # global resource, no prefix
};

```

### 6.2 Compilation Rules to Milestones 1 & 2

A project compiles into plain `virtualisation.pin-oci.containers`, `networks` and `volumes` entries (nothing is generated unless both `virtualisation.pin-oci.enable` and `projects.<p>.enable` are set). Milestones 1 and 2 then do the rest: locking, fail-fast, units, ordering.

Project, service, network and volume names must match `[a-zA-Z0-9][a-zA-Z0-9_.-]*`. Names generated by different projects must be unique (e.g. project `a-b` with service `c` and project `a` with service `b-c` both give `a-b-c`); a collision is an assertion failure. A collision with a hand-written `containers` / `networks` / `volumes` entry is reported by the module system as conflicting definitions.

1. **Name prefixing and `external`:**
* Container: `<project>-<service>` (e.g. `monitoring-grafana`). A service accepts exactly the options of a container (§4.1).
* Project `volumes.<v>` and `networks.<n>` carry an `external` flag (default `false`); volumes also take `driver`, networks `subnet` and `internal`.
* `external = false`: the resource is prefixed with the project (volume `<project>_<volume>`, e.g. `monitoring_grafana_data`; network `<project>-<network>`) and declared in the global `virtualisation.pin-oci.{networks,volumes}`, which generates its init unit (§5).
* `external = true`: no prefix, nothing generated; an assertion requires the resource to exist in the global `virtualisation.pin-oci.{networks,volumes}`.
* References inside the services are rewritten to the prefixed name when they designate a non-external project resource: the `volumes` sources (`grafana_data:/var/lib/grafana`), the `networks` entries and the network forms of `extraOptions` (`--network=`, `--net=`, two-element form), keeping any suffix (`:alias=db`). Anything else (external resources, bind mounts, undeclared names) is passed through unchanged.


2. **Local DNS resolution:**
`networks.default.enable = true` creates the `<project>-default` network (never external, `enable` is `false` by default for `default` only) and attaches every service to it. Containers are named `<project>-<service>`, and Docker/Podman only resolve a container name or a network alias: each service therefore joins the default network with the alias `<service>`, so `prometheus` resolves inside the project. The alias syntax depends on the backend: Podman `--network=<net>:alias=<service>`, Docker `--network=name=<net>,alias=<service>`. Other project networks give no automatic alias (write one in the `networks` entry if needed).
3. **`dependsOn` translation:**
`dependsOn = [ "prometheus" ]` is rewritten to the flat name `<project>-prometheus` and handed to the native `oci-containers` option, which adds the target unit to both `After` and `Requires`:
```nix
after = [ "${backend}-${project}-${depService}.service" ];
requires = [ "${backend}-${project}-${depService}.service" ];

```
A `dependsOn` naming a service absent from the project is an assertion failure.

`dependsOnUnits` exists at two levels, with the semantics of §4.1: `projects.<p>.dependsOnUnits` (every service of the project) and `projects.<p>.services.<s>.dependsOnUnits` (that service). Each service receives the union of both, without repetition, then lowered like any container; a unit already implied by its `dependsOn` is not repeated. A disabled project generates nothing.


4. **Project target:**
Each enabled project generates `<backend>-<project>.target` (e.g. `podman-monitoring.target`), `wantedBy` `multi-user.target` and `wants` every service unit of the project. Each service unit is `partOf` the target, so `start`, `stop` and `restart` on the target apply to all services. The target runs nothing itself. The service unit is the container's `serviceName` (an explicit one is kept). Network and volume init units are not part of the target: services already `require` them. No target is generated for a disabled project.

5. **Rootless owner:**
`projects.<p>.podman.user` (type `nullOr str`, default `null`) is the user that manages the project: it is applied with `lib.mkDefault` to `podman.user` of every service and of every non-external network and volume of the project (§5.3). A service or a resource sets its own `podman.user` to override it, and an owner that disagrees with a container that references the resource is the assertion of §5.3. `null` leaves every `podman.user` at its default. The project does not create the user.
6. **Feeding the CLI:**
Project services are lowered into `virtualisation.pin-oci.containers`, so `virtualisation.pin-oci.lockTargets` covers them with no extra code; `pin-oci lock` consumes that single option.

6. **`followLockFile`:**
`projects.<p>.followLockFile` (default `null`: the host's `lockFile`, as before) names the lockfile the images of the project follow. A flake that ships a project sets it, with `lib.mkDefault`, to its own `pin-oci.lock`; the module then reads that file as is for those images, at evaluation, in place of the host's: the project keeps the digests its author locked. The host overrides it like any option: `null` or its own file takes the images over, and they are then locked by the host's `pin-oci lock`.
* Fail-fast is per lockfile: an unlocked image is reported with the file it is missing from when that is not the host's.
* `lockTargets` only holds the images locked in the host's lockfile. The images of another lockfile are neither resolved nor pruned by the host's CLI; their owner locks them with the CLI in the flake that ships the project (with `followLockFile = null` and its own `lockFile`, in an example configuration).
* Containers carry an internal `lockFile` option (set by the project, never forwarded to `oci-containers`). The CLI and the lockfile format are unchanged.

### 6.3 Conversion from compose (`pin-oci convert`)

`pin-oci convert <file> [--name <project>] [--output <path>] [--strict]` turns a docker-compose file into a module declaring a `virtualisation.pin-oci.projects.<name>`. It is a convenience of the CLI: Nix evaluation never reads a compose file, so evaluation purity (§1) is untouched. The flow is `convert`, review, then `pin-oci lock` (images stay floating tags until locked). It is a **useful subset of compose**, not compose.

* **Never silent.** Every key that is not converted is reported on stderr as `pin-oci: warning: <path>: not supported, ignored`, at every level (`services.web.healthcheck`, `services.web.networks.back.aliases`, top-level `secrets`...). `x-*` extensions and the obsolete `version` are not noise. `--strict` turns any warning into exit 1 and writes nothing.
* **Faithful or refused.** A value that cannot be written into a static module as it is makes the conversion fail (exit 2), listing every offending path: variable interpolation (`${VAR}`, `$VAR`; `$$` is a literal `$`), and unquoted numbers YAML would not hand back unchanged (`1.10` is read as `1.1`, `007` as `7`). A service without `image` fails too (`build` is named: pin-oci only runs images).
* **YAML semantics are compose's.** Only `true` and `false` are booleans (`no`, `yes`, `on`, `n` stay text, so `DEBUG: no` is the string `no`), anchors and merge keys (`<<: *x`) are resolved.
* **Mapping.** `image`; `command` and `entrypoint` (a list, or a string split like a shell: `entrypoint` becomes the first word, the others lead `cmd`, as `oci-containers` takes a single entrypoint word); `environment` and `labels` (map or `KEY=value` list; an entry with no value is reported); `ports` and `volumes` (short and long syntax; `tmpfs` and relative bind mounts are reported); `depends_on` (list or map, only the start order is kept: any `condition` but `service_started` is reported); `networks`; `user`; `working_dir` (`workdir`). Top-level `volumes` (`external`, `driver`) and `networks` (`external`, `internal`, `bridge` driver, first `ipam` subnet), and `name`.
* **The default network.** `networks.default.enable = true` is emitted when any service joins compose's default network (no `networks:` key, or `default` listed). pin-oci then attaches every service to it, so a service that compose keeps off it is reported.
* **Project name:** `--name`, else the file's `name:`, else the directory of the file; it must obey the name rule of §5.2, as every service, volume and network name.
* **Output.** Stdout, or `--output <path>`. Deterministic: sorted names, fixed field order, the file name (not its path) in the header. Every string is a Nix string literal with `\`, `"` and `${` escaped: no compose value can run Nix code.
* **Exit codes:** 0 converted, 1 `--strict` and something was not converted, 2 error (unreadable or invalid YAML, an unfaithful value, a missing image, a bad name).

---

## 7. Git Repository Layout

```text
pin-oci.nix/
├── Cargo.toml, Cargo.lock
├── src/                # the Rust CLI
│   ├── main.rs         # entry point, clap subcommands (lock, lock update/list/check, convert, completions)
│   ├── lock.rs         # `lock` and `lock update`: resolve, refresh, hash images to pull, prune, write
│   ├── check.rs        # `lock check`: targets vs lockfile
│   ├── list.rs         # `lock list`: declared and locked images with their status
│   ├── lockfile.rs     # lockfile model, platform mapping, deterministic serialization
│   ├── nix.rs          # boundary around `nix eval`: system and lockTargets, multi-host union
│   ├── registry.rs     # boundary around skopeo: manifest resolution, archive hash
│   ├── convert.rs      # `convert`: compose subset to a project (pure)
│   ├── render.rs       # `convert`: project to Nix text (pure)
│   └── apply*.nix      # the expressions the CLI evaluates on a configuration
├── modules/            # the NixOS modules
│   ├── default.nix     # entry point aggregating the modules
│   ├── refs.nix        # pure image reference normalization
│   ├── binary-cache.nix      # opt-in binary cache of the CLI, in nix.settings
│   ├── containers.nix  # milestone 1: engine, assertions, lowering to oci-containers
│   ├── container-module.nix  # oci-containers options shared by containers and services, plus pullImage
│   ├── resources.nix   # pure helpers: names, network / volume references
│   ├── infra.nix       # milestone 2: systemd networks and volumes
│   └── projects.nix    # milestone 3: compose-style projects lowered to the above
├── tests/              # Rust end to end (fake nix / skopeo on PATH), fixtures; nix/ holds the module, script and VM tests
├── flake.nix           # nixosModules.default, overlays.default, packages.pin-oci, devShell, checks
└── README.md
```

---

## 8. Branches and releases

| Ref | Content | Moved by |
| --- | --- | --- |
| `main` | development, target of every pull request | merged pull requests |
| `stable` | the latest release, what users point to (`github:…/pin-oci.nix/stable`) | `.github/workflows/release.yml` only |
| `release-X.Y.Z` | one release, never moves | `.github/workflows/release.yml` only |
| `vX.Y.Z` | one release, never moved or deleted | the maintainer |

* **A release is a tag on `main`** whose name matches the `version` of `Cargo.toml`.
* **`stable` only moves forward,** and `release-X.Y.Z` is created with it, on a tagged commit whose CI run on `main` succeeded. A fix for a release therefore goes through `main`.
* **The release workflow builds, pushes and pins the CLI of each release** (`pin-oci-<tag>-<system>`) before `stable` moves. Run by hand with a tag, it provisions that release again, and moves `stable` only when asked to.
* **Documentation and examples never point users to `main`:** flake inputs use `/stable`, and one version is named by its branch, `release-X.Y.Z` (the CI examples do), not by its tag.
