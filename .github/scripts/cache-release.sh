#!/usr/bin/env bash
# Builds the CLI of a release, pushes it to the binary cache and pins it there (BIBLE §8). Run from
# a checkout that has the tag, on a runner of the system to build:
#   cache-release.sh vX.Y.Z <system>
# Also used to provision again an older release.
set -euo pipefail

die() {
  echo "cache-release: $*" >&2
  exit 1
}

tag=${1:?usage: cache-release.sh vX.Y.Z system}
system=${2:?usage: cache-release.sh vX.Y.Z system}
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "'$tag' is not a release tag (vX.Y.Z)"
git rev-parse --verify --quiet "refs/tags/$tag" > /dev/null || die "no tag $tag"

path=$(nix build --no-link --print-out-paths \
  "git+file://$PWD?ref=refs/tags/$tag#packages.$system.pin-oci")
# Pushed here, not by the post step of cachix-action: a pin needs the path to be in the cache.
cachix push pin-oci "$path"
cachix pin pin-oci "pin-oci-$tag-$system" "$path"
