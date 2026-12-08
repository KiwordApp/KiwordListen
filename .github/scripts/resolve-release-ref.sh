#!/usr/bin/env bash
set -euo pipefail

fail() {
  printf '::error::%s\n' "$1" >&2
  exit 1
}

ref=${INPUT_REF:-main}
version=${INPUT_VERSION:-}
prerelease=${INPUT_PRERELEASE:-false}
case "$prerelease" in
  true|false) ;;
  *) fail "prerelease must be true or false." ;;
esac

number='(0|[1-9][0-9]*)'
line_pattern="^${number}\\.${number}$"
stable_pattern="^${number}\\.${number}\\.${number}$"
version_pattern="^${number}\\.${number}\\.${number}(-rc\\.${number})?$"

case "$ref" in
  main|release/v*)
    if [[ "$ref" != main ]]; then
      line=${ref#release/v}
      [[ "$line" =~ $line_pattern ]] || fail "Expected a release branch named release/vX.Y."
      [[ -n "$version" ]] || fail "An explicit version is required for $ref."
      [[ "$version" == "$line."* ]] || fail "The version must belong to the $line release line."
    fi
    # Full-history checkout fetches remote branches. A standalone clone may only have local ones.
    source_ref="refs/remotes/origin/$ref"
    if ! git show-ref --verify --quiet "$source_ref"; then
      source_ref="refs/heads/$ref"
    fi
    ;;
  v*)
    source_ref="refs/tags/$ref"
    git check-ref-format "$source_ref" && git show-ref --verify --quiet "$source_ref" ||
      fail "The source tag must be an existing v* tag."
    ;;
  *) fail "ref must be main, a release/vX.Y branch, or an existing v* tag." ;;
esac
sha=$(git rev-parse --verify --quiet "$source_ref^{commit}") || fail "The selected ref must point to a commit."

if [[ -z "$version" ]]; then
  # Read the complete sorted list so a long tag history cannot cause SIGPIPE.
  latest=$(git tag --list 'v*' --sort=-v:refname | awk '/^v[0-9]+\.[0-9]+\.[0-9]+$/ && !found {print; found=1}')
  if [[ -n "$latest" ]]; then
    base=${latest#v}
  else
    base=$(git show "$sha:handy_core/src-tauri/tauri.conf.json" |
      python3 -c 'import json, sys; print(json.load(sys.stdin)["version"])') ||
      fail "Could not read the fallback version from tauri.conf.json."
  fi
  [[ "$base" =~ $stable_pattern ]] || fail "The patch-bump base must be a stable X.Y.Z version."
  version="${base%.*}.$((${base##*.} + 1))"
fi

[[ "$version" =~ $version_pattern ]] || fail "Expected version X.Y.Z or X.Y.Z-rc.N, without a leading v."
if [[ "$version" == *-rc.* && "$prerelease" != true ]]; then
  fail "A release candidate version requires prerelease=true."
fi
tag="v$version"
if git show-ref --verify --quiet "refs/tags/$tag"; then
  # A retry after a failed build may reuse its own tag, but only for the same commit.
  [[ "$(git rev-parse --verify --quiet "refs/tags/$tag^{commit}")" == "$sha" ]] ||
    fail "Tag $tag already exists at a different commit. Choose an unused version, or set ref=$tag to retry it."
fi

printf 'sha=%s\nversion=%s\ntag=%s\nprerelease=%s\nref=%s\n' "$sha" "$version" "$tag" "$prerelease" "$ref"
