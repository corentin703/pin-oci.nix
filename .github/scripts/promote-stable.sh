#!/usr/bin/env bash
# Promotes a release tag to `stable` and creates its branch, `release-X.Y.Z` (BIBLE §8). Run from a full checkout of the tag:
#   promote-stable.sh vX.Y.Z
# Nothing moves unless the tag matches Cargo.toml, its commit is on main with a green CI run, and
# `stable` can be fast-forwarded to it. A version branch never moves.
set -euo pipefail

die() {
  echo "promote-stable: $*" >&2
  exit 1
}

tag=${1:?usage: promote-stable.sh vX.Y.Z}
[[ $tag =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "'$tag' is not a release tag (vX.Y.Z)"

commit=$(git rev-parse --verify "refs/tags/$tag^{commit}")
version=$(git show "$commit:Cargo.toml" | sed -n 's/^version = "\(.*\)"$/\1/p' | head -n 1)
[ "v$version" = "$tag" ] || die "$tag does not match the Cargo.toml version '$version'"

git fetch --quiet origin main
git merge-base --is-ancestor "$commit" origin/main || die "$tag is not on main"

if git ls-remote --exit-code origin refs/heads/stable > /dev/null; then
  git fetch --quiet origin refs/heads/stable
  git merge-base --is-ancestor FETCH_HEAD "$commit" \
    || die "stable cannot be fast-forwarded to $tag"
fi

branch="release-$version"
existing=$(git ls-remote origin "refs/heads/$branch" | cut -f1)
[ -z "$existing" ] || [ "$existing" = "$commit" ] || die "$branch already points elsewhere"

run=$(gh run list --workflow ci.yml --branch main --commit "$commit" --limit 1 \
  --json databaseId --jq '.[0].databaseId // empty')
[ -n "$run" ] || die "no CI run on main for $commit"
gh run watch "$run" --exit-status > /dev/null || die "CI failed on $commit (run $run)"

# Pinned before `stable` moves: a release is never offered with a CLI the cache may evict.
for system in x86_64-linux aarch64-linux; do
  path=$(nix eval --raw ".#packages.$system.pin-oci.outPath")
  cachix pin pin-oci "pin-oci-$tag-$system" "$path"
done

git push --quiet --atomic origin "$commit:refs/heads/stable" "$commit:refs/heads/$branch"
echo "promote-stable: stable and $branch now at $tag ($commit)"
