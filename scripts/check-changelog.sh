#!/usr/bin/env bash
# Checks that CHANGELOG.md leaves released versions as they were released.
#
# A branch made before a release and merged after it puts its "Unreleased" lines under the
# new release's heading, since the release renamed that heading; git merges it silently.
# So every section from the latest tag's version down must match that tag's CHANGELOG.md,
# and the newest version heading must be the version in Cargo.toml.
# Needs the tags fetched (actions/checkout: fetch-depth 0).
set -euo pipefail

tag=$(git tag --list 'v[0-9]*' --sort=-v:refname | head -n 1)
if [ -z "$tag" ]; then
  echo "check-changelog: no v* tag found; fetch the tags (git fetch --tags)" >&2
  exit 2
fi

# The file from the heading of version $1 to its end: that release and every older one.
released_from() {
  awk -v heading="## [$1]" 'index($0, heading) == 1 { found = 1 } found'
}

version=${tag#v}
want=$(git show "$tag:CHANGELOG.md" | released_from "$version")
have=$(released_from "$version" < CHANGELOG.md)
if [ "$want" != "$have" ]; then
  echo "check-changelog: CHANGELOG.md changes the sections released up to $tag." >&2
  echo "Move new lines under '## [Unreleased]'. The difference from $tag:" >&2
  diff <(printf '%s\n' "$want") <(printf '%s\n' "$have") >&2 || true
  exit 1
fi

newest=$(grep -m 1 -oE '^## \[[0-9]+\.[0-9]+\.[0-9]+\]' CHANGELOG.md | tr -d '#[] ')
crate=$(grep -m 1 -E '^version = ' Cargo.toml | cut -d '"' -f 2)
if [ "$newest" != "$crate" ]; then
  echo "check-changelog: Cargo.toml is version $crate, but the newest CHANGELOG.md section is $newest." >&2
  exit 1
fi
