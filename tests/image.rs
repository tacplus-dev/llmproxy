//! The release image's health probe (Dockerfile): the launcher, PID 1, probes `grpc.health.v1` on HEALTH_PORT
//! and kills llmproxy after HEALTH_TIMEOUT unreachable. From launcher v0.1.0 on the probe is plaintext unless
//! HEALTH_CA is set (tacplus-dev/launcher#7), so it must name the chassis's plaintext health_probe_port, never the
//! TLS port 8443, which answers a plaintext preface with EOF and got llmproxy killed every ~5m (#113).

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
