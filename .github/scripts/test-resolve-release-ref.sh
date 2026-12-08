#!/usr/bin/env bash
set -euo pipefail

resolver="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)/resolve-release-ref.sh"
repo=$(mktemp -d)
trap 'cd / && rm -rf -- "$repo"' EXIT
cd -- "$repo"
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR
# Keep the fixture independent of developer signing, hooks and ignore settings.
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null XDG_CONFIG_HOME="$repo/config"
git init -q -b main
git config user.name "Release test"
git config user.email "release-test@example.invalid"
git commit -qm 'First stable version' --allow-empty
git tag v0.1.0
git commit -qm 'Stable patch' --allow-empty
git tag -a v0.1.1 -m 'Stable patch'
tag_sha=$(git rev-parse HEAD)
git switch -qc release/v0.2
git commit -qm 'Freeze candidate' --allow-empty
release_sha=$(git rev-parse HEAD)
git tag v0.2.0-rc.1
git switch -q main
git commit -qm 'Continue integration' --allow-empty
main_sha=$(git rev-parse HEAD)

resolve() {
  INPUT_REF="$1" INPUT_VERSION="$2" INPUT_PRERELEASE="$3" bash "$resolver"
}

expect_success() {
  local ref="$1" version="$2" prerelease="$3" sha="$4" expected_version="$5" output entry
  output=$(resolve "$ref" "$version" "$prerelease")
  for entry in "ref=${ref:-main}" "version=$expected_version" "tag=v$expected_version" \
    "prerelease=${prerelease:-false}" "sha=$sha"; do
    if ! grep -Fxq -- "$entry" <<< "$output"; then
      printf 'Expected %s for ref=%s version=%s. Got:\n%s\n' "$entry" "$ref" "$version" "$output" >&2
      exit 1
    fi
  done
}

expect_error() {
  local output
  if output=$(resolve "$1" "$2" "$3" 2>&1); then
    printf 'Unexpected success for ref=%s version=%s prerelease=%s\n' "$1" "$2" "$3" >&2
    exit 1
  fi
  if [[ "$output" != *"::error::"*"$4"* ]]; then
    printf 'Expected error containing "%s". Got:\n%s\n' "$4" "$output" >&2
    exit 1
  fi
}

expect_success '' '' '' "$main_sha" 0.1.2
expect_error release/v0.2 '' false 'explicit version'
expect_error release/v0.2 0.3.0 false '0.2 release line'
expect_error release/v0.2 0.2.0-rc.2 false 'prerelease=true'
expect_success release/v0.2 0.2.0-rc.2 true "$release_sha" 0.2.0-rc.2
expect_success release/v0.2 0.2.0 false "$release_sha" 0.2.0
expect_error main 0.1.1 false 'already exists'
expect_success v0.1.1 0.1.1 false "$tag_sha" 0.1.1
expect_error feature/x '' false 'ref must be'
expect_success v0.1.1 '' false "$tag_sha" 0.1.2
expect_error main 0.1.2-rc.1 false 'prerelease=true'
expect_error v9.9.9 '' false 'existing v* tag'
expect_error release/v0.2 0.2.0-beta.1 true 'Expected version'

# Match actions/checkout's layout for a branch that only exists as a remote ref.
git update-ref refs/remotes/origin/release/v0.2 "$release_sha"
git branch -D release/v0.2 >/dev/null
expect_success release/v0.2 0.2.0 false "$release_sha" 0.2.0
printf 'All release ref tests passed.\n'
