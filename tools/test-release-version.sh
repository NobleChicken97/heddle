#!/usr/bin/env bash
# Regression checks for tools/release-version.sh. Run from any directory.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
script="$root/tools/release-version.sh"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
output="$tmp/github-output"
manifest_file="$tmp/Cargo.toml"

manifest() {
  printf '[package]\nname = "fixture"\nversion = "9.9.9"\n\n[workspace.package]\nversion = "%s"\nedition = "2024"\n' "$1" > "$manifest_file"
}

expect_outputs() {
  local tag="$1" want_version="$2" want_prerelease="$3" want_latest="$4"
  : > "$output"
  GITHUB_OUTPUT="$output" bash "$script" "$tag" "$manifest_file" >/dev/null
  local got want
  got="$(<"$output")"
  want="$(printf 'version=%s\nprerelease=%s\nmake_latest=%s' "$want_version" "$want_prerelease" "$want_latest")"
  if [[ "$got" != "$want" ]]; then
    echo "FAIL: outputs for $tag" >&2
    echo "want: $want" >&2
    echo "got:  $got" >&2
    exit 1
  fi
  echo "ok: $tag -> version=$want_version prerelease=$want_prerelease make_latest=$want_latest"
}

expect_reject() {
  local tag="$1" why="$2"
  if bash "$script" "$tag" "$manifest_file" >/dev/null 2>&1; then
    echo "FAIL: accepted $tag ($why)" >&2
    exit 1
  fi
  echo "ok: rejected $tag ($why)"
}

manifest "0.1.0"
expect_outputs v0.1.0 0.1.0 false true
expect_reject v0.2.0 "tag does not match workspace.package version"
expect_reject 0.1.0 "missing leading v"
expect_reject v1.2 "not three-part SemVer"
expect_reject v1.02.3 "leading zero in numeric identifier"
expect_reject v0.1.0+build_1 "invalid build metadata"

manifest "0.2.0-rc.1"
expect_outputs v0.2.0-rc.1 0.2.0-rc.1 true false
expect_reject v0.2.0 "manifest has pre-release suffix"
expect_reject v0.2.0-rc.01 "leading zero in pre-release identifier"

manifest "1.0.0-alpha.1+build.5"
expect_outputs v1.0.0-alpha.1+build.5 1.0.0-alpha.1+build.5 true false

printf '[package]\nname = "fixture"\nversion = "0.1.0"\n' > "$manifest_file"
expect_reject v0.1.0 "missing workspace.package section"

echo "release-version tests: all passed"
