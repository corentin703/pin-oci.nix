# pin-oci.nix

**`virtualisation.oci-containers` without a pin is not reproducible.** `image = "caddy:2-alpine"`
is a moving target: the same configuration, built a week apart, runs different bits.

pin-oci.nix pins every image to an immutable per-platform digest, with no lock-in and no
runtime of its own. A small CLI, run outside the Nix sandbox, resolves your floating tags
(`caddy:2-alpine`) and writes the digests to a committed `pin-oci.lock`. The NixOS module reads
that file and makes `virtualisation.oci-containers` run `caddy@sha256:…`. Nix evaluation never
touches the network, and an image without a valid digest for the host platform fails evaluation
with the command to run.

- **Zero lock-in.** Containers are lowered to plain `virtualisation.oci-containers.containers`.
  Remove pin-oci and what is left is a standard NixOS configuration.
- **No runtime.** pin-oci never starts a container: Podman or Docker, through
  `oci-containers`, still does.

![A floating tag, evaluation refusing to run it unlocked, pin-oci lock writing its digest, then lock update moving it](docs/demo.gif)

> **Status.** All three milestones of [`BIBLE.md`](BIBLE.md) are implemented: the pinning
> engine (`pin-oci lock` / `pin-oci lock check`), shared networks and volumes, and compose-style
> projects. The design, the lockfile format and its versioning policy are in
> [`BIBLE.md`](BIBLE.md); [Why the agent files](#why-agentsmd-claudemd-and-biblemd) explains
> the other files at the root.

**Two-minute start.** In an empty directory:

```console
$ nix flake init -t github:corentin703/pin-oci.nix/stable   # a flake with one container
$ git init && git add .                              # a flake only sees files git tracks
$ nix run --accept-flake-config github:corentin703/pin-oci.nix/stable -- lock
$ git add pin-oci.lock
$ nix eval --raw .#nixosConfigurations.myhost.config.virtualisation.oci-containers.containers.caddy.image
docker.io/library/caddy@sha256:…
```

`--accept-flake-config` lets Nix fetch the CLI from the [binary cache](#binary-cache-optional)
instead of building it; the Nix daemon only honours it for a
[trusted user](https://nix.dev/manual/nix/stable/command-ref/conf-file.html#conf-trusted-users).
More in [`examples/`](examples): a project with a database, and one lockfile for an x86_64 server
and an aarch64 NAS.

- [User manual](#user-manual)
- [How it compares](#how-it-compares)
- [In production](#in-production)
- [Limitations](#limitations)
- [Roadmap](#roadmap)
- [Development environment](#development-environment)
- [Repository layout](#repository-layout)

---

## User manual

### 1. Install

Add the flake as an input:

```nix
{
  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";

    pin-oci.url = "github:corentin703/pin-oci.nix/stable";
  };

  outputs = { nixpkgs, pin-oci, ... }: {
    nixosConfigurations.myhost = nixpkgs.lib.nixosSystem {
      modules = [
        pin-oci.nixosModules.default
        ./configuration.nix
      ];
    };
  };
}
```

`/stable` is the latest release, and `nix flake update` moves you from one release to the next.
Use `/release-0.7.0` (the branch of a release) to stay on one version. Without a suffix you get `main`, the development
branch.

There is no `inputs.nixpkgs.follows`, on purpose. The module takes its options and `pkgs`
from your host configuration, never from the flake's own nixpkgs, so `follows` would not
align anything there. It would only make Nix build the CLI against your nixpkgs, which
differs from what CI built and defeats the [binary cache](#binary-cache-optional).

**Declaring the input does not declare the cache**: Nix ignores the `nixConfig` of a flake input,
so the CLI is built from source. Either opt in with the module (it trusts the cache's key):

```nix
virtualisation.pin-oci.binaryCache.enable = true; # false by default
```

or pass `--accept-flake-config` to a one-off `nix run`, as below. See
[Binary cache](#binary-cache-optional) for the details and the first rebuild.

The CLI is `pin-oci.packages.<system>.default`. Run it with
`nix run --accept-flake-config github:corentin703/pin-oci.nix/stable -- <args>`
or add it to `environment.systemPackages` / your dev shell.

To write `pkgs.pin-oci` instead, opt in to the overlay. Nothing is added to your `pkgs`
unless you do:

```nix
{ pkgs, pin-oci, ... }:
{
  nixpkgs.overlays = [ pin-oci.overlays.default ];
  environment.systemPackages = [ pkgs.pin-oci ];
}
```

`pin-oci` must reach the module, for instance with `specialArgs = { inherit pin-oci; };` in
`nixosSystem`. The overlay only adds the `pin-oci` attribute, and it is the very derivation of
`packages.<system>.default`, so the binary cache below still applies.

It needs `nix` and `skopeo` at run time. The packaged binary already carries `skopeo` in
its `PATH`.

#### Shell completion

The package installs completion scripts for bash, zsh and fish, so they are available as
soon as `pin-oci` is in `environment.systemPackages` (enable `programs.bash.completion`,
or `programs.zsh.enable` / `programs.fish.enable`, as usual on NixOS). With `nix run`, or for
another shell, print the script yourself:

```console
$ pin-oci completions bash   # also zsh, fish, elvish, powershell
$ source <(pin-oci completions bash)
```

To also complete image names for `lock update` (read from `pin-oci.lock`), load the dynamic
completion instead, at shell startup (bash shown; also zsh, fish, elvish, powershell):

```console
$ source <(COMPLETE=bash pin-oci)
$ pin-oci lock update ca<TAB>        # caddy, caddy:2-alpine, ...
```

Only names that designate exactly one locked image are offered, so a Tab never ends in an
ambiguity error. It needs `pin-oci` on the `PATH` and relies on an unstable `clap_complete` API:
source it at startup rather than saving the script.

#### Binary cache (optional)

CI builds `pin-oci` and pushes it to a public [Cachix](https://pin-oci.cachix.org) cache.
Without the cache, Nix builds the CLI from source (Rust toolchain included).

With the module imported, one option declares it:

```nix
virtualisation.pin-oci.binaryCache.enable = true;
```

It is `false` by default, since it trusts a third-party key, and it works with
`virtualisation.pin-oci.enable` off. Nix only uses it **once that configuration has been switched
to**: switch with the option on before adding the package, or the first rebuild builds the CLI.

Without the module, declare it yourself:

```nix
{
  nix.settings = {
    extra-substituters = [ "https://pin-oci.cachix.org" ];
    extra-trusted-public-keys = [
      "pin-oci.cachix.org-1:rnJNoJhMLyEkTckqap7U3sTpic1xvACQlpSNqFHTPys="
    ];
  };
}
```

Use the `extra-` forms: they add to `cache.nixos.org` instead of replacing it.

- **Not on NixOS** (Nix on another distribution or macOS): put the same two lines in
  `/etc/nix/nix.conf`, without the `nix.settings` wrapper, then restart the daemon.
  ```text
  extra-substituters = https://pin-oci.cachix.org
  extra-trusted-public-keys = pin-oci.cachix.org-1:rnJNoJhMLyEkTckqap7U3sTpic1xvACQlpSNqFHTPys=
  ```
- **One-off, without touching your configuration:**
  `nix run --accept-flake-config github:corentin703/pin-oci.nix/stable -- <args>`. The flake carries the
  cache in its `nixConfig`, and `--accept-flake-config` trusts it for that command only.
  A flake input's `nixConfig` is ignored when you evaluate your own system, hence the option
  and the `nix.settings` block above.
- **Check that it is used:** `nix build github:corentin703/pin-oci.nix/stable --dry-run` lists the paths
  it would fetch (`will be fetched from 'https://pin-oci.cachix.org'`) instead of built.
  If it says `will be built`, the cache is not configured or not trusted, or the revision
  was not pushed yet.

The cache holds what CI built on `x86_64-linux` and on `aarch64-linux` (a native ARM runner).

### 2. Declare containers

`virtualisation.pin-oci.containers.<name>` accepts exactly the options of
`virtualisation.oci-containers.containers.<name>` (ports, volumes, environment,
`dependsOn`, …). Only `image` is special: write it with a floating tag.

```nix
{
  virtualisation.oci-containers.backend = "podman"; # or "docker"

  virtualisation.pin-oci = {
    enable = true;
    lockFile = ./pin-oci.lock;

    containers.caddy = {
      image = "caddy:2-alpine";
      ports = [ "80:80" "443:443" ];
      volumes = [ "/srv/caddy/data:/data" ];
    };
  };
}
```

`lockFile` has **no default** and is required when `enable = true`. Put the lockfile at the
flake root, next to `flake.lock`:

- `lockFile = ./pin-oci.lock;` if the configuration file is at the flake root;
- otherwise `lockFile = self + "/pin-oci.lock";`, which needs `self` passed with
  `specialArgs = { inherit self; };` in `nixosSystem`.

Under the hood each container is lowered to
`virtualisation.oci-containers.containers.<name>` with `image` replaced by
`<registry>/<repository>@sha256:<digest of your platform>`. The backend is whatever
`virtualisation.oci-containers.backend` says; pin-oci never starts containers itself.

#### Depending on systemd units

`dependsOnUnits` makes a container's unit wait for, and require, other systemd units (a database
installed on the host, a mount, a target):

```nix
virtualisation.pin-oci.containers.app = {
  image = "ghcr.io/acme/app:1";
  dependsOnUnits = [ "mysql.service" "postgresql.service" ];
};
```

Names are full unit names, suffix included (`mysql` is rejected at evaluation, as in
`systemd.services.<name>.after`). A unit already implied by `dependsOn` is not repeated. pin-oci
does not check that the unit exists: if it does not, the container fails to start. In a project
the option exists on the project (all its services) and on each service (merged).

#### Fetching images into the Nix store (optional)

By default the runtime pulls the image by digest. With `pullImage`, the module instead generates a
`dockerTools.pullImage` from the lockfile, sets `imageFile` and runs the image under its
`<registry>/<repository>:<tag>` name: the image is fetched at build time and verified by Nix.

```nix
virtualisation.pin-oci = {
  pullImage = false;                       # default; true applies to every container
  containers.web = {
    image = "caddy:2-alpine";
    pullImage = true;                      # per container, overrides the global default
  };
};
```

`pin-oci lock` and `pin-oci lock update` then also record a `nixHash` for each platform of such
images. Unlike the digest, it cannot be read from the registry: the CLI **downloads the image**
once (and again only when its digest moves). A missing hash fails evaluation with the command to
run, and `lock check` / `lock list` report it (`no-hash`). `pullImage` needs an image without a
digest in its reference.

### 3. Lock

From the flake root, resolve every image and write `pin-oci.lock`:

```console
$ pin-oci lock --flake .#myhost
pin-oci: wrote ./pin-oci.lock (1 image(s))
• Added image 'docker.io/library/caddy:2-alpine'
$ git add pin-oci.lock
```

> **`git add` is mandatory.** In a flake, Nix does not see files that git does not track.
> An untracked lockfile looks missing and the assertion below fires.

`--flake` defaults to `.`. With `<flake>#<host>` (a name under `nixosConfigurations`) only that
host is evaluated. Without `#<host>`, every host of the flake that enables pin-oci is evaluated and
`pin-oci.lock` holds the union of their images (the lockfile knows platforms, not hosts). Hosts
without pin-oci are ignored and named in the output. If any host fails to evaluate, nothing is
written (exit 2). When no host enables pin-oci, `lock` writes an empty lockfile (existing entries are pruned) and warns.

Behaviour worth knowing:

- **A plain `lock` only resolves missing images.** An entry already in the lockfile for your
  platform is never re-resolved (unless you run `lock update`), so a moving tag (`latest`, `v3`) does not change under you.
  Running `pin-oci lock` on an up-to-date lockfile does nothing and does not touch the file.
- **To refresh images**, use `lock update`: it moves each tag to its current digests and
  rewrites the entry for every platform.

  ```console
  $ pin-oci lock update --flake .#myhost                                   # every image
  $ pin-oci lock update --flake .#myhost docker.io/library/caddy:2-alpine  # one image
  pin-oci: wrote ./pin-oci.lock (2 image(s))
• Updated image 'docker.io/library/caddy:2-alpine':
    x86_64-linux: sha256:173b26306d71… → sha256:eeeeeeeeeeee…
  1 image(s) already current
  ```

  Name an image by its **canonical key** (the key in `pin-oci.lock`, see
  [Image references](#image-references)) or by any part of it that picks exactly one declared
  image: `caddy`, `library/caddy` or `caddy:2-alpine`. A name that matches several images
  (`caddy` when you also use `ghcr.io/x/caddy:1`) is refused and the error lists them; so is a
  name that matches none. Nothing is written if any image fails.
  Add `--dry-run` to see what would move without writing the lockfile
  (`pin-oci lock update --dry-run --flake .#myhost`); images pulled into the store are not hashed in
  that mode, so nothing is downloaded.
- **Images pulled into the store are downloaded once.** For an image some container pulls
  (`pullImage`), `lock` and `lock update` also record its `nixHash`, which means fetching the image;
  a digest that did not move keeps its hash, so a second run downloads nothing.
- **Stale entries are removed:** images no longer declared disappear from the lockfile.
- **All or nothing.** If any image fails to resolve, every failure is listed, the lockfile
  is left untouched and the exit code is 2.
- **Multi-platform.** All supported platforms of an index are recorded, so one lockfile
  serves `x86_64-linux` and `aarch64-linux` hosts. An image with no manifest for the host
  platform makes `lock` fail.
- **Deterministic output.** Sorted keys, fixed field order, atomic write (temporary file
  then rename).
- `--file <path>` overrides the lockfile location. It defaults to
  `<flake root>/pin-oci.lock` and is **required** for a remote flake reference
  (`github:…`), which has no local root.

Supported platforms (Linux only):

| OCI `os` / `architecture` | Nix system |
| --- | --- |
| `linux` / `amd64` | `x86_64-linux` |
| `linux` / `arm64` (`v8` or none) | `aarch64-linux` |
| `linux` / `arm` `v7` | `armv7l-linux` |
| `linux` / `riscv64` | `riscv64-linux` |

Other entries of an index (`s390x`, `ppc64le`, `arm` v5/v6, `windows`, `unknown/unknown`
attestations) are ignored. An image that is not an index and whose single platform is
unsupported is an error.

### 4. Check (CI)

```console
$ pin-oci lock check --flake .#myhost
pin-oci: 1 image(s) pinned for 'x86_64-linux' in ./pin-oci.lock
```

`lock check` never modifies anything and never contacts a registry. It verifies that every
declared image has an entry for the host platform and, for images pulled into the store
(`pullImage`), a `nixHash` for it.

| Exit code | Meaning |
| --- | --- |
| 0 | in sync |
| 1 | out of sync: missing images are listed with the command to run |
| 2 | error: `nix` failed, unreadable or invalid lockfile, remote flake without `--file` |

Entries in the lockfile that are no longer declared do not make `lock check` fail; only
a plain `lock` prunes them.

### 5. List

```console
$ pin-oci lock list
pin-oci: images for 'aarch64-linux, x86_64-linux' in ./pin-oci.lock
├───docker.io/acme/solo:1: missing (pc)
├───docker.io/library/caddy:2-alpine: locked (arm, pc)
│   ├───aarch64-linux: sha256:7c1e…
│   └───x86_64-linux: sha256:173b26306d711395accaeba8b67afcaad2a085ccb1e6bf26010bfe8c095a5229
└───docker.io/old/thing:3: stale
    └───x86_64-linux: sha256:0000000000000000000000000000000000000000000000000000000000000000
```

Every image that is declared or locked, sorted, as a tree in the manner of `nix flake show`: the image, its status and the hosts declaring it, then its platforms and digests. The status is relative to the
**platforms of those hosts**:

| Status | Meaning |
| --- | --- |
| `locked` | declared, and the lockfile has a digest for each of those platforms (shown in full) |
| `missing` | declared, but nothing is locked for at least one of them: run `pin-oci lock` |
| `no-hash` | locked, but pulled into the store (`pullImage`) and without the `nixHash` of one of those platforms: run `pin-oci lock` |
| `stale` | in the lockfile but no longer declared: the next plain `lock` removes it |

`lock list` only reads: it never writes the lockfile and never contacts a registry. It exits 0
whatever the statuses; use `lock check` to fail a CI job.

### 6. Rebuild

`nixos-rebuild` and `nix build` on the configuration stay offline. When something is
not locked for your platform, evaluation stops with:

```text
[pin-oci] Missing or unpinned images for 'x86_64-linux' in /nix/store/…-source/pin-oci.lock:
  - docker.io/library/caddy:2-alpine

Synchronize the lock file with the command:
  pin-oci lock
then make it visible to the flake:
  git add pin-oci.lock
```

With `pullImage`, an image locked without its `nixHash` stops evaluation the same way, listing
the images and giving the same command. `pullImage` on a reference that already carries a digest is
refused with a message naming the containers.

`pin-oci lock` and `lock check` evaluate only the list of images and the host platform, never
the lockfile, so they work on a configuration that does not build yet.

### 7. Networks and volumes

Declare shared networks and volumes once; pin-oci creates them before the containers that
use them.

```nix
{
  virtualisation.pin-oci = {
    enable = true;
    lockFile = ./pin-oci.lock;

    networks.app-net = {
      subnet = "10.89.1.0/24"; # optional
      internal = false;        # optional, true = no Internet gateway
    };

    volumes.postgres_data = {
      driver = "local";        # optional, the default
    };

    containers.db = {
      image = "postgres:16-alpine";
      volumes = [ "postgres_data:/var/lib/postgresql/data" ];
      networks = [ "app-net" ];  # or extraOptions = [ "--network=app-net" ];
    };
  };
}
```

For each network and volume a `oneshot` unit `<backend>-network-<name>.service` /
`<backend>-volume-<name>.service` is generated. It runs `<backend> network|volume inspect`
and creates the resource only when it is absent, so running it again changes nothing, and a
resource removed by hand is recreated the next time the unit runs. The units are enabled at
boot, so declared resources exist even if no container uses them. With the `docker` backend
they are ordered after `docker.service`.

A container gets `after` and `requires` on every declared resource it references:

- a network, through `networks`, `extraOptions = [ "--network=<n>" ]`, `"--net=<n>"` or the
  two-element form `[ "--network" "<n>" ]` (a suffix such as `:alias=db` is ignored);
- a volume, through the source of a `volumes` entry (`"<name>:<path>[:opts]"`).

Names that are not declared in `virtualisation.pin-oci.networks` / `volumes` (`host`,
`bridge`, a bind mount like `/srv:/srv`, a volume you manage yourself) get no dependency and
are left to the backend. Network and volume names must match
`[a-zA-Z0-9][a-zA-Z0-9_.-]*`, otherwise evaluation fails.

#### Rootless Podman

A rootless Podman network or volume belongs to the storage of one user, so a rootless container
only sees the resources of its own user. Say which user manages a resource the way you say
which user runs a container, with the same option:

```nix
virtualisation.pin-oci = {
  networks.app-net.podman.user = "oci-app";
  volumes.app_data.podman.user = "oci-app";
  containers.db = {
    image = "postgres:17-alpine";
    podman.user = "oci-app";
    networks = [ "app-net" ];
    volumes = [ "app_data:/var/lib/postgresql/data" ];
  };
};
```

For a project, set it once: `projects.<name>.podman.user` is the default owner of its services,
networks and volumes, and each of them can override it.

You keep your users. pin-oci declares no account, `subuid`, `linger` or directory: it reads the
`uid`, `home` and `linger` of `users.users.<name>` and runs the init unit of the resource as that
user, after its `user@<uid>.service`. Evaluation fails, with what to write, when the user has no
static `uid` or is not declared, when the backend is Docker, or when a container does not run as the
owner of a network or volume it uses. `podman.user` defaults to `root`: nothing changes without it.
Network and volume names declared outside a project stay global, so two users cannot own the same
name. See [`examples/rootless`](examples/rootless) for a project with the users it needs.

### 8. Projects

A project groups interdependent services under one namespace, like a compose file. It is
sugar: it compiles into the containers, networks and volumes of the previous sections, so
locking, fail-fast and unit ordering apply unchanged.

```nix
{
  virtualisation.pin-oci = {
    enable = true;
    lockFile = ./pin-oci.lock;

    projects.monitoring = {
      enable = true;
      networks.default.enable = true;   # creates monitoring-default, every service joins it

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
    };
  };
}
```

A service accepts the options of a container. What the project does for you:

| You write | You get |
| --- | --- |
| service `grafana` in project `monitoring` | container `monitoring-grafana`, unit `<backend>-monitoring-grafana.service` |
| volume `grafana_data` | volume `monitoring_grafana_data`, created by its own unit |
| network `backend` | network `monitoring-backend`, created by its own unit |
| `volumes = [ "grafana_data:/x" ]` | rewritten to `monitoring_grafana_data:/x` |
| `networks = [ "backend" ]`, `extraOptions = [ "--network=backend" ]` | rewritten to `monitoring-backend` (a suffix like `:alias=db` is kept) |
| `dependsOn = [ "prometheus" ]` | `After` and `Requires` on `monitoring-prometheus` |
| `dependsOnUnits = [ "mysql.service" ]` (project or service) | `After` and `Requires` on that systemd unit, see [Depending on systemd units](#depending-on-systemd-units) |
| `networks.default.enable = true` | every service joins `monitoring-default` |
| project `monitoring` | target `<backend>-monitoring.target`, grouping all its services |

**Project target.** `<backend>-<project>.target` (e.g. `podman-monitoring.target`) is started at
boot and `wants` every service unit of the project, which are `partOf` it. It runs nothing
itself; it lets you act on the whole project:

```console
$ systemctl restart podman-monitoring.target   # restarts every service of the project
$ systemctl stop podman-monitoring.target
```

Network and volume init units are not part of the target (they are `oneshot` units with
`RemainAfterExit`, required by the services that use them). A disabled project has no target.

**Names inside the project.** Containers are named `<project>-<service>`, so on its own
`prometheus` would not resolve. Each service therefore joins the default network with the
alias `<service>` (`monitoring-default:alias=prometheus` with Podman,
`name=monitoring-default,alias=prometheus` with Docker): `grafana` reaches `prometheus` by
that name. Other project networks add no automatic alias; write one in the entry if you
need it (`networks = [ "backend:alias=db" ]`, in the syntax of your backend).

**`external`.** `volumes.<v>.external = true` and `networks.<n>.external = true` refer to a
resource declared in the global `virtualisation.pin-oci.volumes` / `networks`: no prefix,
no unit, references left as written. Evaluation fails if the global resource does not
exist. The `default` network cannot be external.

```nix
virtualisation.pin-oci.volumes.shared_data = { };
virtualisation.pin-oci.projects.monitoring.volumes.shared_data.external = true;
```

Project, service, network and volume names must match `[a-zA-Z0-9][a-zA-Z0-9_.-]*`. Two
projects that generate the same name (`a-b` + service `c`, and `a` + service `b-c`) fail
evaluation, as does a `dependsOn` naming a service that is not in the project.

`pin-oci lock` locks project images with the others; the CLI needs no flag for projects.

#### Project lockfiles

A flake that ships a project can ship its own `pin-oci.lock` and make the project use it:

```nix
# in the module of the flake that defines the project
virtualisation.pin-oci.projects.palabre.followLockFile = lib.mkDefault ./pin-oci.lock;
```

Your build then reads that file for the project's images: they keep the digests the flake's
author locked, and your `pin-oci lock` leaves them alone (it neither resolves nor prunes them).
To lock them yourself instead, override it:

```nix
virtualisation.pin-oci.projects.palabre.followLockFile = null; # your lockFile
```

An image missing from the project's lockfile fails evaluation, naming that file. The flake locks
its own images from an example configuration where `followLockFile = null`.

### 9. Convert a compose file

`pin-oci convert` turns a `docker-compose.yml` into a project module, so you do not retype it:

```console
$ pin-oci convert docker-compose.yml > shop.nix
pin-oci: warning: services.cache.healthcheck: not supported, ignored
pin-oci: warning: services.cache.networks.back.aliases: not supported, ignored
$ pin-oci convert docker-compose.yml --output shop.nix   # write the file instead
```

Add `shop.nix` to the `imports` of your configuration, then lock the images (they stay
floating tags until you do): `pin-oci lock --flake .#myhost`. This is a **useful subset of
compose, not compose**: review the output.

| Compose | Becomes |
| --- | --- |
| `image`, `user`, `working_dir` | `image`, `user`, `workdir` |
| `command`, `entrypoint` (list, or a string split like a shell) | `cmd`, `entrypoint` (first word; the rest lead `cmd`) |
| `environment`, `labels` (map or `KEY=value` list) | `environment`, `labels` |
| `ports`, `volumes` (short and long syntax) | `ports`, `volumes` (named volumes are prefixed by the project, binds are not) |
| `depends_on` (list or map) | `dependsOn` (start order only) |
| `networks`, top-level `networks` (`external`, `internal`, first `ipam` subnet) | `networks`, project networks |
| top-level `volumes` (`external`, `driver`) | project volumes |
| `name:` | the project name (else `--name`, else the directory name) |

- **Nothing is dropped silently.** Each key that is not converted is a warning on stderr:
  `build`, `healthcheck`, `restart`, `env_file`, `deploy`, `secrets`, `container_name`,
  `depends_on` conditions other than `service_started`, service network aliases, tmpfs
  mounts, relative bind mounts (`./data` is resolved by the backend at run time, not
  relative to the file)... `--strict` makes any warning an error (exit 1, nothing written).
- **A value that cannot be kept as written is an error** (exit 2), listing every path:
  `${VAR}` interpolation (write the value in the file; `$$` is a literal `$`) and unquoted
  numbers that YAML rewrites (`1.10` reads as `1.1`, `007` as `7`: quote them). A service
  with only `build:` is an error: pin-oci runs images.
- **YAML as compose reads it:** only `true` and `false` are booleans (`DEBUG: no` stays the
  text `no`), anchors and `<<:` merge keys are resolved. Integers written in another base
  (`0x10`, `1_000`) are read by the YAML parser before pin-oci sees them, so they are not
  detected: quote such values.
- **The default network.** A service with no `networks:` key joins compose's default network,
  so the module enables `networks.default`. pin-oci attaches *every* service to it, so a
  service that compose keeps off it is reported.

Exit codes: 0 converted, 1 `--strict` with warnings, 2 error. The command needs neither `nix`
nor `skopeo`, and Nix evaluation never reads a compose file.

### Image references

References are normalized to a canonical key (the key of `pin-oci.lock`):

| You write | Key |
| --- | --- |
| `redis:7` | `docker.io/library/redis:7` |
| `redis` | `docker.io/library/redis:latest` |
| `prom/prometheus:v2.50.0` | `docker.io/prom/prometheus:v2.50.0` |
| `ghcr.io/a/b:1` | `ghcr.io/a/b:1` |
| `localhost:5000/foo` | `localhost:5000/foo:latest` |

`redis:7` and `docker.io/library/redis:7` share one entry. A reference that already
contains a digest (`redis@sha256:…`) is considered pinned: it is passed through unchanged
and has no entry in the lockfile. A malformed reference (`redis:`) fails evaluation.

### Registry access and authentication

`pin-oci` embeds no registry client. It runs `skopeo`, which reads your own credentials,
the same ones Docker and Podman use (`REGISTRY_AUTH_FILE`,
`$XDG_RUNTIME_DIR/containers/auth.json`, `~/.docker/config.json`), credential helpers
included. Log in with `docker login` / `podman login` / `skopeo login` as usual.

`pin-oci` passes `--registries-conf /dev/null` to `skopeo`: image references are always
fully qualified, so your host's `registries.conf` (search registries, mirrors) is ignored.
This avoids locking a stale tag from a mirror and avoids failures on a `registries.conf` in
the old v1 format. The consequence is that registries declared `insecure` (plain HTTP) in
that file are not usable.

### Troubleshooting

| Symptom | Cause / fix |
| --- | --- |
| Assertion `[pin-oci] Missing or unpinned images` right after `pin-oci lock` | The lockfile is not tracked by git: `git add pin-oci.lock`. |
| `The option … 'virtualisation.pin-oci.lockFile' was accessed but has no value defined` | Set `lockFile` (see [Declare containers](#2-declare-containers)). |
| `'github:…' is not a local flake: pass --file <path>` | Remote flake references need an explicit `--file`. |
| `cannot run skopeo` / `cannot run nix` | The binary is not in `PATH` (not needed with the packaged `pin-oci`, which wraps `skopeo`). |
| `skopeo failed … manifest unknown` | The tag does not exist in the registry. |
| `no manifest for the host platform …` | The image is not published for your architecture. |
| `[pin-oci] dependsOn names a service that is not in the project` | Typo in a project `dependsOn`; names are the service names without the project prefix. |
| `[pin-oci] External resources missing …` | An `external = true` resource is not declared in `virtualisation.pin-oci.networks` / `volumes`. |

## How it compares

pin-oci does one thing: pin the images of `virtualisation.oci-containers`. Nearby tools
solve neighbouring problems.

| Tool | What it does | Compared with pin-oci |
| --- | --- | --- |
| [`dockerTools.pullImage`](https://nixos.org/manual/nixpkgs/stable/#ssec-pkgs-dockerTools-pullImage) + [`nix-prefetch-docker`](https://nixos.org/manual/nixpkgs/stable/#ex-dockerTools-pullImage-nixprefetchdocker) | Fetches an image into the Nix store, with a hash you compute and write by hand. | Pins too, but you maintain each `imageDigest` / `sha256` yourself, per platform. pin-oci writes them for you and can still [fetch into the store](#fetching-images-into-the-nix-store-optional) when you want it. |
| [Renovate](https://github.com/renovatebot/renovate) | Opens PRs that bump tags and digests, such as `tag@sha256:…` written in your files. | Enough if pinning is all you need. pin-oci keeps digests out of your code: one lockfile covers every host and platform, `nixHash` is computed for `pullImage`, and an image you forgot to lock fails evaluation with the command to run. `pin-oci lock update` fits the same PR workflow (see [`examples/ci/`](examples/ci)). |
| [npins](https://github.com/andir/npins) | Pins sources (git, tarballs) for Nix. | Not for OCI images. |
| [arion](https://github.com/hercules-ci/arion) | Runs docker-compose services described in Nix. | Overlapping use, different mechanism. arion does no pinning at all: `service.image` is used as written, so a tag resolves to whatever the registry serves when it is pulled. arion brings its own runtime: a binary that deploys the compose services. [`virtualisation.pin-oci.projects`](#8-projects) describes the same shape (services, networks, volumes, start order) but is only syntax: it lowers to `virtualisation.oci-containers` and systemd units, with no extra binary on the host: the `pin-oci` CLI only runs where you edit the configuration (it writes `pin-oci.lock`), and the machine that deploys needs only the module and the lockfile. If you used arion to run a few services together, projects may replace it; if you need compose semantics beyond what projects support, it does not. |

---

## In production

pin-oci runs the author's own infrastructure: four NixOS hosts in four configuration
repositories (VPS and LXC), 51 containers declared through `virtualisation.pin-oci`, all on
Podman and all rootless (`podman.user`), grouped in a few compose-style projects. The four
lockfiles hold 43 images between them.

In the six weeks after the first lockfile was committed (mid-October 2026), the lockfiles had
98 commits, most of them from a scheduled `pin-oci lock update` that opens a pull request, is
validated by CI (`nix flake check`, a build and a deploy dry run) and merged on success: the
workflow in [`examples/ci/`](examples/ci) is that one, without the author's secrets. Images come
from public registries and from a private Forgejo registry. One host pulls five images into the
Nix store (`pullImage`).

Their networks and volumes used to be wired by hand to each user's Podman; `podman.user` on
networks, volumes and projects now covers that (see [Rootless Podman](#rootless-podman)).

---

## Limitations

- **Rootless: Podman only.** `podman.user` also applies to networks, volumes and projects
  (see [Rootless Podman](#rootless-podman)); the `docker` backend always runs as root. The users
  themselves (uid, `subuid`, `linger`, home, storage) are yours to declare.
- **Insecure registries are unusable.** `pin-oci` ignores your `registries.conf`, so a registry
  declared `insecure` (plain HTTP) there does not work. See
  [Registry access](#registry-access-and-authentication).
- **No signature verification.** Digests are pinned, signatures are not checked.
- **`convert` is a subset of compose**, not compose: `build`, `healthcheck`, `restart`,
  `env_file`, `deploy`, `secrets`, `container_name`, interpolation (`${VAR}`), service network
  aliases, tmpfs mounts and relative bind mounts are warnings or errors. See
  [Convert a compose file](#9-convert-a-compose-file).
- **VM tests need KVM.** CI builds every check except the `vm-*` ones on `x86_64-linux` and
  `aarch64-linux`; the `vm-*` ones run on `x86_64-linux` only, on a runner with KVM enabled. Both
  run on pull requests, on `main` and on demand.

---

## Roadmap

Not done, listed on purpose:

- **HTTP / insecure registries.**
- **Optional signature verification** (cosign) at lock time.

---

## Why AGENTS.md, CLAUDE.md and BIBLE.md

pin-oci is developed with Claude Code, under a written specification ([`BIBLE.md`](BIBLE.md)) and
with tests for every feature. The author reviews what ships and runs it on their own
[infrastructure](#in-production).

- [`BIBLE.md`](BIBLE.md) is the specification: principles, lockfile format, milestones. It is
  the reference for how pin-oci behaves.
- [`AGENTS.md`](AGENTS.md) is the working protocol for AI coding agents on this repository
  (scope, testing and definition-of-done rules). `CLAUDE.md` is a symlink to it. You can ignore
  both to use or contribute to pin-oci by hand.

---

## Development environment

### Requirements

- [Nix](https://nixos.org/download) with flakes enabled
  (`experimental-features = nix-command flakes`).
- [devenv](https://devenv.sh) (recommended) and [direnv](https://direnv.net) (optional).

### Enter the environment

With `devenv` (Rust toolchain from nixpkgs, plus `skopeo`):

```console
$ devenv shell
```

With `direnv`, the provided `.envrc` loads it automatically:

```console
$ direnv allow
```

Without `devenv`, the flake provides an equivalent shell for contributors:

```console
$ nix develop
```

Both give `cargo`, `rustc`, `clippy` and `skopeo`.

### Everyday commands

```console
$ cargo fmt --check
$ cargo clippy --all-targets -- -D warnings
$ cargo test                 # Rust unit + end-to-end tests
$ nix flake check            # builds the package (runs cargo test) + Nix module tests
$ nix build                  # the pin-oci binary, wrapped with skopeo
$ nix run . -- lock check --flake path/to/flake#host
```

`devenv.yaml` and `flake.nix` pin nixpkgs independently; update them with `devenv update`
and `nix flake update`.

### Tests

Every feature ships with its tests; all of them run offline and deterministically (no live
registry).

| Layer | Where | What |
| --- | --- | --- |
| Rust unit | `src/*.rs` (`#[cfg(test)]`) | lockfile model, platform mapping, manifest resolution, `check` / `lock` logic, with `nix` and `skopeo` behind traits and stubbed. |
| Rust end-to-end | `tests/check_cli.rs`, `tests/lock_cli.rs` | The real binary against a fake `nix` and a fake `skopeo` placed in `PATH`. `tests/fixtures/` holds real `skopeo` outputs captured once. |
| Nix modules | `tests/nix/default.nix`, `infra.nix`, `projects.nix`, `resources.nix`, `pull-image.nix` (run by `nix flake check`) | Reference normalization, module evaluation against fixture lockfiles (present / missing / wrong architecture / corrupt), the generated systemd units, laziness of `lockTargets`, container ordering, and the exact expression the CLI evaluates (`src/apply.nix`, shared with Rust). |
| Overlay | `tests/nix/overlay.nix` | `overlays.default` provides `pkgs.pin-oci` (same derivation as the package), adds nothing else, and `environment.systemPackages = [ pkgs.pin-oci ]` resolves; without the overlay `pkgs` has no `pin-oci`. |
| Convert | `src/convert.rs`, `src/render.rs`, `tests/convert_cli.rs`, `tests/nix/convert.nix`, `tests/fixtures/compose/` | Every mapped key and every warning, the errors (interpolation, rewritten numbers, no image, bad names), YAML 1.2 booleans and merge keys, Nix escaping of hostile values; the binary against reference files (compose in, Nix out, byte for byte); and those same reference modules evaluated by the real module, offline. |
| Completions | `tests/completions_cli.rs`, `tests/nix/completions.nix` | `pin-oci completions <shell>` for every shell (no `nix`, no `skopeo`, usage errors), and the package ships the bash, zsh and fish scripts, equal to what the packaged binary prints. |
| Binary cache | `tests/nix/binary-cache.nix` | The flake's `nixConfig`: substituter, public key, key matching its substituter, `extra-*` only (defaults never replaced). |
| Binary cache option | `tests/nix/binary-cache-option.nix` | `binaryCache.enable`: nothing added by default, substituter and key added when on, host caches and defaults kept. |
| Generated scripts | `tests/nix/infra-scripts.nix` | The network and volume unit scripts executed against a stateful fake backend: idempotence, flags, recreation, failure propagation. |
| NixOS VM | `tests/nix/vm-infra.nix`, `vm-projects.nix`, `vm-rootless.nix`, `vm-pull-image.nix` | Real `podman` and `docker` in a VM: resources created at boot, flags applied, units idempotent, container units ordered after their resources; for projects, prefixed and external resources, `dependsOn` ordering, and services resolving each other by bare name on the default network; rootless Podman resources owned by their user; a `pullImage` container started offline from the store image. Needs KVM (`system-features = kvm nixos-test`). |

Run a single check, for instance:

```console
$ nix build .#checks.x86_64-linux.module-tests -L   # fast, evaluation only
$ nix build .#checks.x86_64-linux.infra-scripts -L
$ nix build .#checks.x86_64-linux.vm-infra -L        # boots two VMs, about a minute
$ nix build .#checks.x86_64-linux.vm-projects -L
$ nix build .#checks.x86_64-linux.vm-rootless -L
$ nix build .#checks.x86_64-linux.vm-pull-image -L
```

When a test fails it prints the failing cases. To confirm a guarantee is really tested,
break the code and check that a test fails.

### Conventions

- [`BIBLE.md`](BIBLE.md) is the specification and wins over code. Change it first when the
  design changes.
- [`AGENTS.md`](AGENTS.md) (also `CLAUDE.md`) is the working protocol: one task at a time,
  tests in the same change, nothing `pub` by default, no network at evaluation time.
- Keep logic separate from I/O: `nix` and `skopeo` calls sit behind the `Evaluator` and
  `Runtime` traits so they can be stubbed.

---

## Repository layout

```text
pin-oci.nix/
├── src/
│   ├── main.rs         # CLI entry point, clap subcommands
│   ├── check.rs        # `lock check`: declared images vs lockfile
│   ├── list.rs         # `lock list`: declared and locked images with their status
│   ├── convert.rs      # `convert`: compose subset to a project, warnings and errors
│   ├── render.rs       # `convert`: project to Nix text, string escaping
│   ├── lock.rs         # `lock`, `lock update`: resolve, refresh, hash images to pull, prune, write
│   ├── nix.rs          # nix eval boundary, <flake>#<host> handling
│   ├── registry.rs     # skopeo boundary, index / single-manifest resolution, archive hash
│   ├── lockfile.rs     # lockfile model, platform mapping, deterministic write
│   ├── apply.nix       # expression the CLI evaluates on the configuration
│   └── apply-optional.nix  # same, null for a host that does not use pin-oci
├── modules/
│   ├── default.nix     # module entry point
│   ├── containers.nix  # milestone 1: options, assertion, lowering
│   ├── infra.nix       # milestone 2: network / volume units, container ordering
│   ├── projects.nix    # milestone 3: projects compiled to containers, networks, volumes
│   ├── resources.nix   # pure helpers: name rule, network / volume reference parsing, rewriting
│   ├── container-module.nix  # oci-containers options shared by containers and services
│   └── refs.nix        # pure image reference normalization
├── examples/           # flakes to copy from; `simple/` is the `nix flake init` template
├── tests/              # Rust e2e + fixtures; nix/ holds the module, script and VM tests
├── flake.nix           # nixosModules.default, overlays.default, packages.pin-oci, devShell, checks
├── devenv.nix          # development environment
└── BIBLE.md            # specification
```
