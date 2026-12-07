# `just gates`: the checks every change to main passes, as ci.yml runs them and as the build pipeline
# (tacplus-dev/build) runs them in the build image tacplus.lock pins.

# tacplus: the one on the path (the build image's, the release tacplus.lock pins), else ci/tacplus.sh, which runs
# that build image by digest; TACPLUS_BIN overrides both.
TACPLUS := env_var_or_default("TACPLUS_BIN", `command -v tacplus >/dev/null && echo tacplus || echo ci/tacplus.sh`)

default: gates

# Generate target/generated-sources (not committed). Generated code is never committed or edited by hand, so
# generation must leave every tracked file as it found it.
generate:
  #!/usr/bin/env bash
  set -euo pipefail
  before="$(git diff HEAD | sha256sum)"
  {{TACPLUS}} build
  if [[ "$(git diff HEAD | sha256sum)" != "$before" ]]; then
    echo "generate: tacplus build changed tracked files:" >&2; git status --short >&2; exit 1
  fi

# protoc on the path: a dependency's build script (prost-wkt-types) runs it.
build: generate
  cargo build --locked

test: build
  cargo test --locked

# The release image runs as the fixed non-root UID/GID the operator's securityContext names (#25).
image-user:
  #!/usr/bin/env bash
  set -euo pipefail
  user="$(grep -E '^USER ' Dockerfile | tail -n1 | awk '{print $2}' || true)"
  test "$user" = "65532:65532" || { echo "Dockerfile: the last USER must be 65532:65532, not '${user:-root}'" >&2; exit 1; }

# The release image takes Debian's security updates the base tag lags by weeks (#62: zlib1g 1+b1, CVE-2026-85091;
# #120: libzstd1 1.5.7+dfsg-1 and OpenSSL 3.5.9-1~deb13u1) from a dated snapshot, the same packages at every build,
# and fails the build below the fixed versions (as gateway#75, gateway#107): the release stage's apt step must hold
# the snapshot (dated on or after 20261206T000000Z, the first with OpenSSL 3.5.10-1~deb13u1), the upgrade and each
# floor, and parse as the image's /bin/sh runs it.
image-upgrade:
  #!/usr/bin/env bash
  set -euo pipefail
  stage="$(awk 'toupper($1) == "FROM" { s = "" } { s = s $0 "\n" } END { printf "%s", s }' Dockerfile)"
  for want in 'http://snapshot.debian.org/archive/' '$apt update' 'upgrade -y' 'dpkg --compare-versions' 'zlib1g=1:1.3.dfsg+really1.3.1-1+deb13u1' 'libc6=2.41-12+deb13u5' 'libzstd1=1.5.7+dfsg-1+deb13u1' 'libssl3t64=3.5.10-1~deb13u1' 'openssl-provider-legacy=3.5.10-1~deb13u1' 'openssl=3.5.10-1~deb13u1'; do
    grep -qF -e "$want" <<<"$stage" || { echo "Dockerfile: the release stage's apt step must hold '$want' (#62, #120)" >&2; exit 1; }
  done
  date="$(grep -oE 'snapshot\.debian\.org/archive/%s/[0-9]{8}T[0-9]{6}Z/' <<<"$stage" | head -n1 | cut -d/ -f4)"
  [[ -n "$date" && ! "$date" < "20261206T000000Z" ]] \
    || { echo "Dockerfile: the snapshot must be dated on or after 20261206T000000Z, not '${date:-none}' (#120)" >&2; exit 1; }
  run="$(awk '/^RUN /{ r = 1; s = "" } r { l = $0; c = sub(/\\$/, "", l); s = s l; if (!c) { r = 0; if (s ~ /for floor in/) print substr(s, 5) } }' <<<"$stage")"
  [[ -n "$run" ]] || { echo "Dockerfile: the release stage has no RUN checking the floors (#120)" >&2; exit 1; }
  sh -n <<<"$run" || { echo "Dockerfile: the release stage's apt step does not parse (#120)" >&2; exit 1; }

# The release image's base is pinned by digest (#63): a move of the tag cannot change the image, and a base fix
# arrives as a commit that moves the digest, which the build's security checks scan. Every FROM is (#64), but a
# stage's FROM scratch, which names no image.
image-base:
  #!/usr/bin/env bash
  set -euo pipefail
  unpinned="$(grep -E '^FROM ' Dockerfile | grep -vE '^FROM ([^ ]+@sha256:[0-9a-f]{64}|scratch)( |$)' || true)"
  test -z "$unpinned" || { echo "Dockerfile: every FROM must be pinned by digest (name:tag@sha256:...), not: $unpinned (#63, #64)" >&2; exit 1; }

# The release image's binary is built for each of its platforms in the Dockerfile, in the build image tacplus.lock
# pins, the one the gates build and test it in (#85): the gates build for their runner's machine alone, so the image
# copies no binary of theirs (looper#287).
image-build:
  #!/usr/bin/env bash
  set -euo pipefail
  want="$(awk '$1 == "build_image:" { print $2 }' tacplus.lock)"
  got="$(awk '$1 == "FROM" && $NF == "build" && $(NF - 1) == "AS" { print $2 }' Dockerfile)"
  test -n "$want" && test "$got" = "$want" \
    || { echo "Dockerfile: the build stage must be FROM tacplus.lock's build_image $want AS build, not '${got:-none}' (#85)" >&2; exit 1; }
  grep -qxF 'COPY --from=build /src/target/release/llmproxy /usr/local/bin/llmproxy' Dockerfile \
    || { echo "Dockerfile: the image must copy llmproxy from the build stage, not from the context (#85)" >&2; exit 1; }

# The release image's launcher (PID 1) is a tacplus-dev/launcher release the Dockerfile pins by version and by each
# binary's sha256 (#85), and the gates fail unless each binary is built with the Go the release's go.mod's
# toolchain line names and govulncheck finds no vulnerability in it (#68): the build's security checks never read it.
launcher:
  #!/usr/bin/env bash
  set -euo pipefail
  arg() { sed -nE "s/^ARG $1=(.*)$/\1/p" Dockerfile; }
  version="$(arg LAUNCHER_VERSION)"
  [[ "$version" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]] \
    || { echo "Dockerfile: LAUNCHER_VERSION must name a tacplus-dev/launcher release, not '$version' (#85)" >&2; exit 1; }
  url="https://github.com/tacplus-dev/launcher/releases/download/$version"
  want="$(curl -sSfL "https://raw.githubusercontent.com/tacplus-dev/launcher/$version/go.mod" | awk '$1 == "toolchain" { print $2 }')"
  [[ -n "$want" ]] || { echo "launcher $version: go.mod lacks a toolchain line (#68)" >&2; exit 1; }
  dir="$(mktemp -d)"; trap 'rm -rf "$dir"' EXIT
  for arch in amd64 arm64; do
    sum="$(arg "LAUNCHER_SHA256_$arch")"
    [[ "$sum" =~ ^[0-9a-f]{64}$ ]] || { echo "Dockerfile: LAUNCHER_SHA256_$arch must be a sha256, not '$sum' (#85)" >&2; exit 1; }
    grep -qF -- "--checksum=sha256:\${LAUNCHER_SHA256_$arch}" Dockerfile \
      || { echo "Dockerfile: the launcher-linux-$arch ADD must check LAUNCHER_SHA256_$arch (#85)" >&2; exit 1; }
    curl -sSfL -o "$dir/launcher-linux-$arch" "$url/launcher-linux-$arch"
    echo "$sum  $dir/launcher-linux-$arch" | sha256sum -c --quiet - \
      || { echo "launcher-linux-$arch $version: not the binary LAUNCHER_SHA256_$arch names (#85)" >&2; exit 1; }
    got="$(go version "$dir/launcher-linux-$arch" | awk '{ print $2 }')"
    [[ "$got" == "$want" ]] || { echo "launcher-linux-$arch $version: built with $got, not $want (#68)" >&2; exit 1; }
    go run golang.org/x/vuln/cmd/govulncheck@v1.9.0 -mode=binary "$dir/launcher-linux-$arch"
  done

# The gates every change passes before it is pushed.
gates: image-user image-upgrade image-base image-build launcher test
