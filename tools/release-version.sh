#!/usr/bin/env bash
# Validate a release tag against the workspace version and derive release flags.
#
# Usage: bash tools/release-version.sh <tag> [Cargo.toml]
#
# The tag must be vMAJOR.MINOR.PATCH with optional SemVer 2.0.0 pre-release and
# build metadata. The version after the leading "v" must match the
# [workspace.package] version in the manifest. When GITHUB_OUTPUT is set,
# append version, prerelease and make_latest outputs; pre-release tags are
# never marked as the latest release.
set -euo pipefail

if [[ $# -lt 1 || $# -gt 2 ]]; then
  echo "usage: release-version.sh <tag> [Cargo.toml]" >&2
  exit 2
fi

tag="$1"
manifest="${2:-Cargo.toml}"

if [[ "$tag" != v* ]]; then
  echo "release-version: release tag must start with v: $tag" >&2
  exit 1
fi

version="${tag#v}"
semver='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(-((0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*)(\.(0|[1-9][0-9]*|[0-9]*[A-Za-z-][0-9A-Za-z-]*))*))?(\+([0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*))?$'
if [[ ! "$version" =~ $semver ]]; then
  echo "release-version: tag is not vMAJOR.MINOR.PATCH SemVer 2.0.0: $tag" >&2
  exit 1
fi

manifest_version="$(awk '
  /^\[workspace\.package\]/ { in_package = 1; next }
  /^\[/ { in_package = 0 }
  in_package && /^version[[:space:]]*=/ {
    value = $0
    sub(/^version[[:space:]]*=[[:space:]]*"/, "", value)
    sub(/".*$/, "", value)
    print value
    exit
  }
' "$manifest")"

if [[ -z "$manifest_version" ]]; then
  echo "release-version: no [workspace.package] version in $manifest" >&2
  exit 1
fi
if [[ "$manifest_version" != "$version" ]]; then
  echo "release-version: tag $tag does not match [workspace.package] version $manifest_version in $manifest" >&2
  exit 1
fi

prerelease=false
if [[ "${version%%+*}" == *-* ]]; then
  prerelease=true
fi
make_latest=true
if [[ "$prerelease" == true ]]; then
  make_latest=false
fi

if [[ -n "${GITHUB_OUTPUT:-}" ]]; then
  {
    echo "version=$version"
    echo "prerelease=$prerelease"
    echo "make_latest=$make_latest"
  } >> "$GITHUB_OUTPUT"
fi
echo "release-version: $tag matches $manifest (prerelease=$prerelease make_latest=$make_latest)"
