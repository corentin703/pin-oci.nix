{ pkgs }:

# The release policy of BIBLE §8: the release scripts run against a real git remote with fake
# `gh`, `nix` and `cachix`, the workflow that calls it, and the URLs users are told to copy.
let
  fake =
    name: body:
    pkgs.writeShellScriptBin name ''
      ${body}
    '';
in
pkgs.runCommand "pin-oci-release"
  {
    nativeBuildInputs = [
      pkgs.git
      pkgs.yq-go
      (fake "gh" ''
        case "$1 $2" in
          "run list") echo "$FAKE_RUN" ;;
          "run watch") exit "$FAKE_CI" ;;
          *) exit 64 ;;
        esac
      '')
      (fake "nix" ''
        [ "$1" = build ] || { echo "/nix/store/fake-''${*: -1}"; exit 0; }
        [ "$FAKE_BUILD" = 0 ] || { echo "nix: build failed" >&2; exit 1; }
        echo "/nix/store/fake-''${*: -1}" | tee -a "$STORE"
      '')
      (fake "cachix" ''
        echo "$*" >> "$CACHIX_LOG"
        [ "$1" != "$FAKE_CACHIX_FAILS" ] || { echo "cachix: $1 failed" >&2; exit 1; }
        [ "$1" != pin ] || grep -qxF "''${*: -1}" "$STORE" \
          || { echo "''${*: -1} is not valid" >&2; exit 1; }
      '')
    ];
    src = pkgs.lib.fileset.toSource {
      root = ../..;
      fileset = pkgs.lib.fileset.unions [
        ../../.github
        ../../README.md
        ../../BIBLE.md
        ../../flake.nix
        ../../examples
      ];
    };
  }
  ''
    script=$src/.github/scripts/promote-stable.sh
    export HOME=$PWD CACHIX_LOG=$PWD/cachix.log STORE=$PWD/store
    export FAKE_RUN=42 FAKE_CI=0 FAKE_BUILD=0 FAKE_CACHIX_FAILS=
    git config --global user.name test
    git config --global user.email test@example.invalid
    git config --global init.defaultBranch main

    git init -q --bare origin.git
    git clone -q origin.git work 2> /dev/null
    cd work

    release() {
      printf '[package]\nversion = "%s"\n' "$1" > Cargo.toml
      git add Cargo.toml
      git commit -qm "$1"
      git tag "v$1"
    }
    head() { git ls-remote origin "refs/heads/$1" | cut -f1; }
    stable() { head stable; }
    at() { git rev-parse "$1^{commit}"; }
    refused() {
      local why=$1 before
      shift
      before=$(stable)
      if bash $script "$@" > ../out 2>&1; then
        echo "promoted although: $why" >&2
        exit 1
      fi
      grep -qF -- "$why" ../out || { cat ../out >&2; exit 1; }
      [ "$(stable)" = "$before" ] || { echo "stable moved although: $why" >&2; exit 1; }
    }

    release 1.0.0
    git push -q origin main

    # First release: `stable` and the version branch are created.
    bash $script v1.0.0
    [ "$(stable)" = "$(at v1.0.0)" ]
    [ "$(head release-1.0.0)" = "$(at v1.0.0)" ]

    # The cache: built from the tag, pushed, then pinned, in that order.
    cache=$src/.github/scripts/cache-release.sh
    bash $cache v1.0.0 aarch64-linux
    path="/nix/store/fake-git+file://$PWD?ref=refs/tags/v1.0.0#packages.aarch64-linux.pin-oci"
    printf 'push pin-oci %s\npin pin-oci pin-oci-v1.0.0-aarch64-linux %s\n' "$path" "$path" \
      | diff - $CACHIX_LOG
    uncached() {
      : > $CACHIX_LOG
      if bash $cache "$@" > ../out 2>&1; then
        echo "cached although it should not: $*" >&2
        exit 1
      fi
      ! grep -q '^pin ' $CACHIX_LOG || [ "$FAKE_CACHIX_FAILS" = pin ]
    }
    FAKE_BUILD=1 uncached v1.0.0 x86_64-linux
    [ ! -s $CACHIX_LOG ]
    FAKE_CACHIX_FAILS=push uncached v1.0.0 x86_64-linux
    FAKE_CACHIX_FAILS=pin uncached v1.0.0 x86_64-linux
    uncached v9.9.8 x86_64-linux
    uncached main x86_64-linux

    release 1.1.0
    git push -q origin main
    FAKE_CI=1 refused "CI failed" v1.1.0
    FAKE_RUN= refused "no CI run" v1.1.0
    bash $script v1.1.0
    [ "$(stable)" = "$(at v1.1.0)" ]
    [ "$(head release-1.1.0)" = "$(at v1.1.0)" ]
    [ "$(head release-1.0.0)" = "$(at v1.0.0)" ]

    # A patch release gets its own branch; the earlier ones do not move.
    release 1.1.1
    git push -q origin main
    bash $script v1.1.1
    [ "$(stable)" = "$(at v1.1.1)" ]
    [ "$(head release-1.1.1)" = "$(at v1.1.1)" ]
    [ "$(head release-1.1.0)" = "$(at v1.1.0)" ]

    # Running a release again changes nothing.
    bash $script v1.1.1
    [ "$(stable)" = "$(at v1.1.1)" ]

    # A version branch that points elsewhere blocks the release: `stable` does not move alone.
    release 1.3.0
    git push -q origin main
    git push -q origin "$(at v1.1.1):refs/heads/release-1.3.0"
    refused "release-1.3.0 already points elsewhere" v1.3.0

    refused "cannot be fast-forwarded" v1.0.0

    git tag v9.9.9
    refused "does not match" v9.9.9
    git tag v1.1
    refused "is not a release tag" v1.1

    git switch -qc side
    release 1.2.0
    refused "is not on main" v1.2.0

    cd $src
    [ "$(yq '.on.push.tags[0]' .github/workflows/release.yml)" = 'v*' ]
    yq '.jobs.stable.steps[].run' .github/workflows/release.yml \
      | grep -qF '.github/scripts/promote-stable.sh "$TAG"'
    yq '.jobs.cache.steps[].run' .github/workflows/release.yml \
      | grep -qF '.github/scripts/cache-release.sh "$TAG"'
    # `stable` moves only once both systems are cached, and on a manual run only when asked.
    [ "$(yq '.jobs.stable.needs' .github/workflows/release.yml)" = cache ]
    [ "$(yq '.jobs.stable.if' .github/workflows/release.yml)" = "github.event_name == 'push' || inputs.promote" ]
    [ "$(yq '.on.workflow_dispatch.inputs.promote.default' .github/workflows/release.yml)" = false ]
    [ "$(yq '[.jobs.cache.strategy.matrix.include[].system] | join(" ")' .github/workflows/release.yml)" \
      = "x86_64-linux aarch64-linux" ]

    # Users are sent to `stable` or to a version branch: never to `main`, never to a tag.
    if grep -rnE 'github:corentin703/pin-oci\.nix([^/]|$|/v)' README.md BIBLE.md flake.nix examples; then
      echo "these URLs follow main or a tag: use /stable or /release-X.Y.Z" >&2
      exit 1
    fi
    touch $out
  ''
