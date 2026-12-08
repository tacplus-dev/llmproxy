//! The release image's health probe (Dockerfile): the launcher, PID 1, probes `grpc.health.v1` on HEALTH_PORT
//! and kills llmproxy after HEALTH_TIMEOUT unreachable. From launcher v0.1.0 on the probe is plaintext unless
//! HEALTH_CA is set (tacplus-dev/launcher#7), so it must name the chassis's plaintext health_probe_port, never the
//! TLS port 8443, which answers a plaintext preface with EOF and got llmproxy killed every ~5m (#113).
//! And the image's binary: its platform's, as the gates cross-built it, copied by `${TARGETARCH}` (#85).

use std::path::{Path, PathBuf};

fn read(path: impl AsRef<Path>) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join(path);
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

/// The Dockerfile's instructions, one per entry: comments and blank lines dropped, continuations joined.
fn instructions() -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for line in read("Dockerfile").lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        match t.strip_suffix('\\') {
            Some(part) => {
                cur.push_str(part.trim_end());
                cur.push(' ');
            }
            None => {
                cur.push_str(t);
                out.push(std::mem::take(&mut cur));
            }
        }
    }
    out
}

/// The generated grpcserver's default health_probe_port, which llmproxy's config does not override.
fn chassis_health_probe_port() -> String {
    let lib: PathBuf = [
        "target",
        "generated-sources",
        "model",
        "chassis",
        "grpcserver",
        "src",
        "lib.rs",
    ]
    .iter()
    .collect();
    let src = read(lib);
    let body = src
        .split_once("fn default_health_probe_port()")
        .expect("the chassis has a default_health_probe_port")
        .1;
    body[body.find('{').unwrap() + 1..body.find('}').unwrap()]
        .trim()
        .to_string()
}

#[test]
fn the_launcher_probes_the_chassis_plaintext_health_port() {
    let all = instructions();
    assert!(
        all.iter().any(|i| i == r#"ENTRYPOINT ["launcher"]"#),
        "llmproxy no longer runs under the launcher: {all:#?}"
    );
    let port = chassis_health_probe_port();
    assert_ne!(port, "8443", "the chassis's plaintext health port is the TLS port");
    let want = format!(r#"ENV LAUNCH_CMD="llmproxy" HEALTH_PORT={port}"#);
    assert!(
        all.iter().any(|i| *i == want),
        "the launcher must probe the chassis's plaintext health_probe_port: no {want:?} in {all:#?}"
    );
    // HEALTH_CA would make the probe speak TLS to a port that answers plaintext.
    assert!(
        !all.iter().any(|i| i.contains("HEALTH_CA")),
        "HEALTH_CA makes the probe speak TLS to {port}: {all:#?}"
    );
}

/// The release builds the Dockerfile for linux/amd64 and linux/arm64 in one `docker buildx build`, from the commit
/// and what its gates built (tacplus-dev/looper's publish, looper#287): a binary built for one machine, copied by a
/// path that is not per platform, would ship in the other platform's image too and not run there. The image copies
/// its platform's binary, as the gates cross-built it, by `${TARGETARCH}`, and no stage builds it (#85).
#[test]
fn copies_its_platforms_binary_by_targetarch() {
    let all = instructions();
    // Everything the image takes from its build context: its platform's binary and the scripted stand-in's scripts.
    let context: Vec<&String> = all
        .iter()
        .filter(|i| i.starts_with("COPY ") || i.starts_with("ADD "))
        .filter(|i| !i.contains("--from=") && !i.contains("://"))
        .collect();
    assert_eq!(
        context,
        [
            "COPY bin/llmproxy-linux-${TARGETARCH} /usr/local/bin/llmproxy",
            "COPY scripts /usr/share/llmproxy/scripts",
        ],
        "the image copies from its context only its platform's binary and the scripts: {all:#?}"
    );
    let arg = all.iter().position(|i| i == "ARG TARGETARCH");
    let copy = all.iter().position(|i| i.starts_with("COPY bin/llmproxy-linux-"));
    let last_from = all.iter().rposition(|i| i.starts_with("FROM "));
    assert!(arg > last_from && arg < copy, "ARG TARGETARCH in the last stage before the binary's COPY: {all:#?}");
    let llmproxy: Vec<&String> = all.iter().filter(|i| i.contains("/usr/local/bin/llmproxy")).collect();
    assert_eq!(llmproxy, [context[0]], "the image's llmproxy is not the gates' binary: {all:#?}");
    assert!(!all.iter().any(|i| i.starts_with("RUN ") && i.contains("cargo")), "a stage builds llmproxy: {all:#?}");
}

/// The gates build what the image copies: both platforms' static binaries, each put at the path the Dockerfile
/// reads for its TARGETARCH.
#[test]
fn the_gates_build_the_binary_for_both_platforms() {
    let justfile = read("justfile");
    let gates = justfile
        .lines()
        .find(|l| l.starts_with("gates:"))
        .unwrap_or_else(|| panic!("no gates recipe in {justfile}"));
    assert!(gates.split_whitespace().any(|d| d == "release-binaries"), "the gates do not build the binaries: {gates}");
    let recipe = justfile
        .split_once("\nrelease-binaries:")
        .map(|(_, r)| r.split("\n\n").next().unwrap())
        .unwrap_or_else(|| panic!("no release-binaries recipe in {justfile}"));
    assert!(recipe.contains("set -euo pipefail"), "a failed build must fail the gates: {recipe}");
    assert!(recipe.contains("cargo zigbuild --release --locked --target \"$triple\""), "{recipe}");
    for (arch, triple) in [("amd64", "x86_64-unknown-linux-musl"), ("arm64", "aarch64-unknown-linux-musl")] {
        assert!(recipe.contains(&format!("{arch}={triple}")), "no {arch} build for {triple}: {recipe}");
    }
    assert!(recipe.contains(r#"cp "target/$triple/release/llmproxy" "bin/llmproxy-linux-$arch""#), "{recipe}");
    // The binaries are the gates' outputs, never committed, and reach the image's build context.
    assert!(read(".gitignore").lines().any(|l| matches!(l.trim(), "bin/" | "/bin/")), "bin/ is not ignored");
    for l in read(".dockerignore").lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let pattern = l.trim_start_matches('/');
        assert!(
            !(pattern.starts_with("bin") || pattern.starts_with("scripts") || pattern.starts_with('*') || pattern == "."),
            "{l} keeps the image's inputs out of the build context"
        );
    }
    // The GitHub release (release.yml) stages its own context: it carries both binaries.
    let stage = read("ci/release-image.sh");
    assert!(stage.contains(r#"bin/llmproxy-linux-$arch"#), "ci/release-image.sh does not stage the binaries: {stage}");
}
