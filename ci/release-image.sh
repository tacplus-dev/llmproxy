#!/usr/bin/env bash
# Assembles the release image (.github/workflows/release.yml) from the Dockerfile, once per architecture, and
# publishes the two as one multi-architecture image.
#
# Usage:  ci/release-image.sh VERSION REVISION [TAG...]
#
# The Dockerfile copies each architecture's binary as `just release-binaries` cross-built it
# (bin/llmproxy-linux-<arch>, which the gates leave) and fetches the launcher (#85): this runs release-binaries in the
# build image tacplus.lock pins (as ci/tacplus.sh runs tacplus) unless bin/ holds them, stages a build context with
# what the Dockerfile COPYs (those binaries and the scripts), and builds it once per architecture, labelled with VERSION and REVISION. With TAGs,
# each architecture is pushed by digest and $IMAGE:<TAG> (each TAG) is pointed at both. Without, nothing is pushed:
# the dry run. ARCHS (default "amd64 arm64") narrows it for a local build.
set -euo pipefail

version="$1"
revision="$2"
shift 2
image="${IMAGE:-ghcr.io/tacplus-dev/llmproxy}"
root="$(cd "$(dirname "$0")/.." && pwd)"

if [[ ! -f "$root/bin/llmproxy-linux-amd64" || ! -f "$root/bin/llmproxy-linux-arm64" ]]; then
  build="$(sed -n -E 's/^build_image:[[:space:]]*"?([^"[:space:]]+)"?.*$/\1/p' "$root/tacplus.lock" | head -1)"
  [[ "$build" == *@sha256:* ]] || { echo "release-image.sh: tacplus.lock names no build_image by digest" >&2; exit 1; }
  docker run --rm -u "$(id -u):$(id -g)" -e HOME=/tmp -e CARGO_HOME=/tmp/cargo -v "$root:$root" -w "$root" \
    "$build" just release-binaries
fi

ctx="$root/target/image/context"
rm -rf "$ctx"
mkdir -p "$ctx/bin"
cp -R "$root/Dockerfile" "$root/scripts" "$ctx/"
for arch in ${ARCHS:-amd64 arm64}; do
  cp "$root/bin/llmproxy-linux-$arch" "$ctx/bin/"
done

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
