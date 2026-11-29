#!/usr/bin/env bash
# Developer script, not part of `matara`: builds the images `matara docker up` expects, from checkouts of the
# component repositories, because nothing is published yet. The images get the names and the `local` tag that
# `matara docker up` uses by default.
#
#   scripts/build-local-images.sh [SOURCES_DIR]
#
# SOURCES_DIR (default: the folder above this repository) holds the checkouts: matara, matara-floor-services,
# matarunner, matara-docker and, optionally, walgit. Each is built as it is checked out. Without a walgit checkout
# it is built from github at WALGIT_COMMIT (which needs the network), unless matara/walgit:$TAG exists already:
# then it is kept and said so (`docker rmi matara/walgit:local` to build it again). Set ONLY to build some of them,
# for example ONLY="engine runner"; the names are engine, floor-services, runner, docker and walgit.
set -euo pipefail

sources=$(cd "${1:-$(dirname "$0")/../..}" && pwd)
tag=${TAG:-local}
only=${ONLY:-engine floor-services runner walgit docker}
WALGIT_COMMIT=${WALGIT_COMMIT:-80e9a20b29e29aefd16a4dae6f8e274cce85cca5}

wants() { [[ " $only " == *" $1 "* ]]; }
build() { # name checkout [docker build args...]
  local name=$1 dir=$2
  shift 2
  [ -f "$dir/Dockerfile" ] || { echo "skipped matara/$name:$tag: $dir has no Dockerfile" >&2; return 0; }
  echo "building matara/$name:$tag from $dir"
  docker build --quiet --tag "matara/$name:$tag" "$@" "$dir" >/dev/null
}

wants engine && build engine "$sources/matara"
wants floor-services && build floor-services "$sources/matara-floor-services"
# The runner: one image holding every harness (the final stage of its Dockerfile).
wants runner && build matarunner "$sources/matarunner" --target "${RUNNER_TARGET:-image}"
wants docker && build matara-docker "$sources/matara-docker"
if wants walgit; then
  if docker image inspect "matara/walgit:$tag" >/dev/null 2>&1; then
    echo "skipping matara/walgit:$tag: it exists already (docker rmi it to build it again)"
  elif [ -d "$sources/walgit" ]; then
    build walgit "$sources/walgit" --file Containerfile --build-arg "WALGIT_BUILD_SHA=$(git -C "$sources/walgit" rev-parse HEAD)"
  else
    echo "building matara/walgit:$tag from github at $WALGIT_COMMIT"
    docker build --quiet --tag "matara/walgit:$tag" --file Containerfile \
      --build-arg "WALGIT_BUILD_SHA=$WALGIT_COMMIT" "https://github.com/tobi/walgit.git#$WALGIT_COMMIT" >/dev/null
  fi
fi
echo done
