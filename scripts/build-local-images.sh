#!/usr/bin/env bash
# Build from sibling checkouts or pass their parent folder as SOURCES_DIR.
# Set TAG to override the CLI package version, or ONLY to select engine, runner and docker.
set -euo pipefail

cli_dir=$(cd "$(dirname "$0")/.." && pwd)
sources=$(cd "${1:-$cli_dir/..}" && pwd)
tag=${TAG:-$(awk -F '"' '
  /^\[package\]/ { in_package = 1; next }
  /^\[/ { in_package = 0 }
  in_package && /^[[:space:]]*version[[:space:]]*=/ { print $2; exit }
' "$cli_dir/Cargo.toml")}
: "${tag:?Could not read the CLI package version from Cargo.toml}"
only=${ONLY:-engine runner docker}

wants() { [[ " $only " == *" $1 "* ]]; }
build() {
  local image=$1 checkout=$2
  shift 2
  local ref="ghcr.io/arig-si/$image:$tag"
  echo "building $ref from $sources/$checkout"
  docker build --tag "$ref" "$@" "$sources/$checkout"
}

wants engine && build matara matara
wants runner && build matarunner matarunner --no-cache-filter build --target "${RUNNER_TARGET:-image}"
wants docker && build matara-docker matara-docker --no-cache-filter build
echo done
