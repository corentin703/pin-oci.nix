{ pkgs }:

# The release policy of BIBLE §8: the promotion script run against a real git remote with fake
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
      (fake "nix" ''echo "/nix/store/fake-''${*: -1}"'')
      (fake "cachix" ''
        echo "$*" >> "$PINS"
        [ "$FAKE_PIN" = 0 ] || { echo "cachix: pin failed" >&2; exit 1; }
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
    export HOME=$PWD PINS=$PWD/pins
    export FAKE_RUN=42 FAKE_CI=0 FAKE_PIN=0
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

    # First release: the branch is created, both CLIs are pinned.
    bash $script v1.0.0
    [ "$(stable)" = "$(at v1.0.0)" ]
    [ "$(head release-1.0.0)" = "$(at v1.0.0)" ]
    grep -qx 'pin pin-oci pin-oci-v1.0.0-x86_64-linux /nix/store/fake-.#packages.x86_64-linux.pin-oci.outPath' $PINS
    grep -qx 'pin pin-oci pin-oci-v1.0.0-aarch64-linux /nix/store/fake-.#packages.aarch64-linux.pin-oci.outPath' $PINS

    release 1.1.0
    git push -q origin main
    : > $PINS
    FAKE_CI=1 refused "CI failed" v1.1.0
    FAKE_RUN= refused "no CI run" v1.1.0
    [ ! -s $PINS ]
    FAKE_PIN=1 refused "cachix: pin failed" v1.1.0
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
      | grep -qF '.github/scripts/promote-stable.sh "$GITHUB_REF_NAME"'

    # Users are sent to `stable` or to a tag, never to the development branch.
    if grep -rnE 'github:corentin703/pin-oci\.nix([^/]|$)' README.md BIBLE.md flake.nix examples; then
      echo "these URLs follow main: add /stable or a tag" >&2
      exit 1
    fi
    touch $out
  ''
