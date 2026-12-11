# The launcher every service runs under (github.com/tacplus-dev/launcher): PID 1
# that forwards signals, propagates the exit code, and kills a deadlocked child
# on gRPC health. It comes from a pinned launcher release, each binary's sha256
# from that release's checksums.txt: the build fails on any other binary. To move
# it, change the version and both checksums together; `just launcher` checks the
# Go each was built with and runs govulncheck on both (#68, #85).
ARG LAUNCHER_VERSION=v0.1.1
ARG LAUNCHER_SHA256_amd64=f1c6685461b798eb5fc438e87db1012afccef77256d40bd8879078881a6c1a88
ARG LAUNCHER_SHA256_arm64=34a6a263673fd53f7c55a0520068b0f218a6b8c35bcb6d18fa949808e01c3119

# Both binaries are fetched and checked in one stage, and the final stage copies
# its platform's.
FROM scratch AS launcher
ARG LAUNCHER_VERSION
ARG LAUNCHER_SHA256_amd64
ARG LAUNCHER_SHA256_arm64
ADD --chmod=0755 --checksum=sha256:${LAUNCHER_SHA256_amd64} \
    https://github.com/tacplus-dev/launcher/releases/download/${LAUNCHER_VERSION}/launcher-linux-amd64 /launcher-amd64
ADD --chmod=0755 --checksum=sha256:${LAUNCHER_SHA256_arm64} \
    https://github.com/tacplus-dev/launcher/releases/download/${LAUNCHER_VERSION}/launcher-linux-arm64 /launcher-arm64

# Public base, deliberately and visibly: tacplus-dev builds with nothing from a
# private registry (PROVENANCE.md names the hardened base this replaces).
# Pinned by digest, the tag's multi-arch index (#63): the base's unfixed HIGH
# findings (util-linux, ncurses, sqlite, systemd, acl, perl-base) fail nothing
# until Debian fixes them; then the nightly turns them blocking, and the fix is
# a commit moving this digest (Jody, 2026-11-17 on #63).
FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

# The generated ServiceManager talks TLS to kernel, and this service also
# makes an outbound TLS call of its own to api.anthropic.com — the ONE
# outbound credential-bearing call in the whole fleet (see src/anthropic.rs).
# libssl is already present in trixie-slim; ca-certificates (and the openssl it
# brings) is not.
# The base tag lags Debian's fixes by weeks (13.8's, built 2026-11-24, ships
# libzstd1 1.5.7+dfsg-1, CVE-2026-124851, and OpenSSL 3.5.9-1~deb13u1,
# CVE-2026-107494 and CVE-2026-124709): upgrade it from trixie, trixie-updates
# and trixie-security as snapshot.debian.org dated them, so every build installs
# the same packages (13.8's, and trixie-security's libzstd1 deb13u1 and OpenSSL
# 3.5.10-1~deb13u1), fail the build below the fixed versions (#62, #120, as
# gateway#75 and gateway#107 do), and drop what apt and dpkg write that would
# date the image (lists, caches, logs). Move the date to take later fixes, the
# digest once the tag carries them; `just image-upgrade` checks the floors.
RUN printf 'deb [check-valid-until=no] http://snapshot.debian.org/archive/%s/20261210T000000Z/ %s main\n' \
      debian trixie debian trixie-updates debian-security trixie-security > /tmp/snapshot.list \
 && apt="apt-get -qq -o Dir::Etc::SourceList=/tmp/snapshot.list -o Dir::Etc::SourceParts=/nonexistent -o Acquire::Retries=3" \
 && $apt update \
 && DEBIAN_FRONTEND=noninteractive $apt upgrade -y --no-install-recommends \
 && DEBIAN_FRONTEND=noninteractive $apt install -y --no-install-recommends ca-certificates \
 && for floor in zlib1g=1:1.3.dfsg+really1.3.1-1+deb13u1 libc6=2.41-12+deb13u6 libzstd1=1.5.7+dfsg-1+deb13u1 libssl3t64=3.5.10-1~deb13u1 openssl-provider-legacy=3.5.10-1~deb13u1 openssl=3.5.10-1~deb13u1; do \
      have="$(dpkg-query -W -f='${Version}' "${floor%%=*}")"; \
      dpkg --compare-versions "$have" ge "${floor#*=}" \
        || { echo "${floor%%=*} $have is older than ${floor#*=} (#62, #120)" >&2; exit 1; }; \
    done \
 && $apt clean \
 && rm -rf /tmp/snapshot.list /var/lib/apt/lists/* /var/cache/apt/*.bin /var/log/apt/* /var/log/dpkg.log \
      /var/log/alternatives.log /var/cache/ldconfig/aux-cache /var/cache/debconf/*-old /var/lib/dpkg/*-old

# llmproxy needs no root: it runs as a fixed UID/GID, not a useradd default, so
# the operator's securityContext (runAsUser/runAsGroup 65532) can name it (#25).
# It writes nothing to disk (its caches are in memory; the scripts below and the
# binaries are read-only to it), so it owns no directory and has no home.
RUN groupadd --system --gid 65532 llmproxy \
 && useradd --system --uid 65532 --gid 65532 --no-create-home \
      --home-dir /nonexistent --shell /usr/sbin/nologin llmproxy

# No grpc_health_probe: the operator renders tcpSocket probes on 8443
# (grpcProbe8443 in the chart), so the binary would be dead weight.
# This platform's binary (static musl): the gates cross-build one for each platform the release builds
# (linux/amd64 and linux/arm64, one buildx build) to bin/llmproxy-linux-<arch> (justfile: release-binaries; #85,
# looper#287); `just image-build` checks the image copies no binary built for one machine.
ARG TARGETARCH
COPY bin/llmproxy-linux-${TARGETARCH} /usr/local/bin/llmproxy
# The harness-scripted stand-in's scripts (src/scripted.rs SCRIPTS_DIR).
COPY scripts /usr/share/llmproxy/scripts

COPY --from=launcher /launcher-${TARGETARCH} /usr/local/bin/launcher
# The launcher's probe is plaintext without HEALTH_CA (launcher v0.1.0, tacplus-dev/launcher#7), so it probes the
# chassis's plaintext health_probe_port, 8444, never the TLS port 8443: there it fails every probe and kills
# llmproxy after HEALTH_TIMEOUT (#113). tests/image.rs holds it to the generated chassis's default.
ENV LAUNCH_CMD="llmproxy" HEALTH_PORT=8444
USER 65532:65532
ENTRYPOINT ["launcher"]

# Set by the release (ci/release-image.sh): the version without its v, and the commit.
ARG VERSION=dev
ARG REVISION=unknown
LABEL org.opencontainers.image.source="https://github.com/tacplus-dev/llmproxy" \
      org.opencontainers.image.version="$VERSION" \
      org.opencontainers.image.revision="$REVISION"
