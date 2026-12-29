#!/usr/bin/env bash
# Records the demo of the README and renders it to docs/demo.gif:
#   docs/demo.sh
# Needs the network (registry, binary cache). To check the scenario without recording it:
#   DELAY=0 PAUSE=0 docs/demo.sh play
set -euo pipefail

if [ "${1:-}" != play ]; then
  self=$(realpath "$0")
  cast=$(mktemp --suffix=.cast)
  trap 'rm -f "$cast"' EXIT
  nix run nixpkgs#asciinema -- rec --headless --return --window-size 95x26 --overwrite "$cast" \
    -c "bash $(printf '%q' "$self") play"
  # The first event is delayed by the whole setup: start on the demo, not on an empty screen.
  sed -i '2s/^\[[0-9.]*,/[0,/' "$cast"
  nix run nixpkgs#asciinema-agg -- "$cast" "$(dirname "$self")/demo.gif"
  exit
fi

DELAY=${DELAY:-0.04}
PAUSE=${PAUSE:-2}
export NIX_CONFIG="warn-dirty = false"
export GIT_PAGER=cat
flake=github:corentin703/pin-oci.nix/stable
host=nixosConfigurations.myhost.config

say() { printf '\n\033[1;32m# %s\033[0m\n' "$*"; sleep "$PAUSE"; }
run() {
  printf '\033[1;34m$\033[0m '
  local i
  for ((i = 0; i < ${#1}; i++)); do
    printf '%s' "${1:i:1}"
    sleep "$DELAY"
  done
  printf '\n'
  eval "$1" || true
  sleep "$PAUSE"
}

# --- setup, not shown: its output goes to a log, printed only if it fails ---
log=$(mktemp)
exec 3>&1 4>&2 > "$log" 2>&1
trap 'cat "$log" >&4; rm -rf "$log" "${work:-}"' EXIT
work=$(mktemp -d)
cd "$work"
cli=$(nix build --accept-flake-config --no-link --print-out-paths "$flake")
export PATH="$cli/bin:$PATH"
nix flake init -t "$flake"
git init -q
git add .
nix flake lock
git add flake.lock
# A real, older digest: what a lockfile written some time ago would hold.
old=$(nix shell nixpkgs#skopeo -c skopeo inspect --raw docker://docker.io/library/caddy:2.8-alpine \
  | nix run nixpkgs#jq -- -r '.manifests[] | select(.platform.architecture == "amd64") | .digest')
exec >&3 2>&4
trap 'rm -rf "$log" "$work"' EXIT
clear

# --- demo ---
say "A container with a floating tag"
run "grep -B1 'image =' containers.nix"

say "Not locked yet: evaluation stops and says what to run"
run "nix eval --raw .#$host.system.build.toplevel.drvPath 2>&1 | tail -n 8"

say "Lock it, outside of the Nix sandbox"
run "pin-oci lock"
run "git add pin-oci.lock"

say "NixOS now runs an immutable digest"
run "nix eval --raw .#$host.virtualisation.oci-containers.containers.caddy.image; echo"

# Not shown: age the lockfile, so that there is something to update.
# shellcheck disable=SC2016 # $d is a jq variable
nix run nixpkgs#jq -- --arg d "$old" \
  '.images[].arch["x86_64-linux"].digest = $d' pin-oci.lock > lock.tmp
mv lock.tmp pin-oci.lock
git add pin-oci.lock

say "Weeks later: move the tags to their current digests"
run "pin-oci lock update"
run "git diff --stat"

say "github.com/corentin703/pin-oci.nix"
