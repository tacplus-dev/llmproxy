#!/usr/bin/env bash
# Assembles the release image (.github/workflows/release.yml) from the Dockerfile, once per architecture, and
# publishes the two as one multi-architecture image.
#
# Usage:  ci/release-image.sh VERSION REVISION [TAG...]
#
# The Dockerfile builds the binary for each architecture itself and fetches the launcher (#85): this stages a build
# context with what it COPYs (the sources and the generated crates of `tacplus build`), and builds it once per
# architecture, labelled with VERSION and REVISION. With TAGs, each architecture is pushed by digest and
# $IMAGE:<TAG> (each TAG) is pointed at both. Without, nothing is pushed: the dry run. ARCHS (default
# "amd64 arm64") narrows it for a local build.
set -euo pipefail

version="$1"
revision="$2"
shift 2
image="${IMAGE:-ghcr.io/tacplus-dev/llmproxy}"
root="$(cd "$(dirname "$0")/.." && pwd)"

ctx="$root/target/image/context"
rm -rf "$ctx"
mkdir -p "$ctx/target"
cp -R "$root/Dockerfile" "$root/Cargo.toml" "$root/Cargo.lock" "$root/src" "$root/proto" "$root/scripts" "$ctx/"
cp -R "$root/target/generated-sources" "$ctx/target/"

digests=()
for arch in ${ARCHS:-amd64 arm64}; do
  case "$arch" in
    amd64 | arm64) ;;
    *) echo "release-image.sh: unsupported architecture $arch" >&2; exit 1 ;;
  esac

  output="type=cacheonly"
  (($#)) && output="type=image,name=$image,push-by-digest=true,name-canonical=true,push=true"
  docker buildx build --platform "linux/$arch" \
    --build-arg "VERSION=$version" --build-arg "REVISION=$revision" \
    --output "$output" --metadata-file "$ctx-$arch.json" "$ctx"
  if (($#)); then
    digest="$(jq -r '."containerimage.digest"' "$ctx-$arch.json")"
    echo "linux/$arch: $image@$digest"
    digests+=("$image@$digest")
  fi
done

(($#)) || exit 0
refs=()
for tag in "$@"; do refs+=(-t "$image:$tag"); done
docker buildx imagetools create "${refs[@]}" "${digests[@]}"
