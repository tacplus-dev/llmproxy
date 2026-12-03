# llmproxy

The one place a fleet holds a model-vendor identity. Every service that needs a
model calls this one over S2S; no other service ever holds a model credential.
Authentication to every vendor is workload identity federation, never a static key (Jody, 2026-10-31,
[#13](https://github.com/tacplus-dev/llmproxy/issues/13): no exception, not even for one vendor). The one key the
code still reads, Anthropic's `Config.llm_credential`, is the transition path from before federation (D22), used
only when no federation ids are set.

## Vendors

llmproxy calls each vendor's **own** API, never a reseller or aggregator (such as GitHub Copilot), so a model id
and a vendor's data terms mean what they say.

| Vendor | API | Credential | Live |
|---|---|---|---|
| Anthropic | Messages API | jwt-bearer exchange of a kernel JWT (`Config.anthropic_federation_rule_id` and friends, or the pod's `ANTHROPIC_*` ids) | yes |
| OpenAI | Chat Completions | RFC 8693 token exchange of a kernel JWT at `auth.openai.com` for a short-lived token of a dedicated OpenAI project service account with a spending cap (`Config.openai_identity_provider_id`, `openai_service_account_id`, `openai_subject_audience`) | no: terms recorded, waits on its identity provider (#14) |
| Google (Gemini) | Vertex AI `generateContent` | GKE Workload Identity: the pod's Google service account token from the metadata server (`Config.vertex_project_id`, `vertex_location`) | no: terms recorded, waits on Vertex AI on the project (#14) |
| xAI (Grok) | none | **waiting on keyless auth**: xAI documents no workload identity federation, and llmproxy holds no static key. If xAI adds federation (or another keyless method), it can be added then | no |

**Data terms before live traffic.** A vendor takes live traffic only once Jody has recorded here, in writing, that its
API does not train on inputs and how long it keeps them. Until then the vendor is off in code, not only in config:
`LIVE_VENDORS` in [src/providers.rs](src/providers.rs) lists the vendors whose terms are recorded and whose deployment
is set up, and a route to any other is refused (FAILED_PRECONDITION) before anything, model listings included, is sent
to it. Turning a vendor on is one reviewed change: its terms in this table, and the vendor in `LIVE_VENDORS`.

| Vendor | No training on API inputs | Retention | Recorded |
|---|---|---|---|
| Anthropic | not recorded here | not recorded here | live before this rule (#13) |
| OpenAI | yes, by default (we do not opt in) | abuse-monitoring logs per [OpenAI's policy](https://developers.openai.com/docs/guides/your-data); the panel's prompts (engineering principles and the design question only) stay in OpenAI's prompt cache for up to 24 hours, each model's default; zero data retention not applied for | Jody, 2026-10-31 (#13), cache 2026-11-01 (#14) |
| Google | yes, not without permission | abuse-monitoring logs per [Google's policy](https://docs.cloud.google.com/vertex-ai/generative-ai/docs/data-governance); durable caching and session resumption off on the GCP project (the hub applies it); zero data retention not applied for | Jody, 2026-10-31 (#13) |

Zero data retention needs each vendor's approval and is not needed while the panel sees only principles and the design
question; apply for it if that changes. llmproxy sends OpenAI no prompt-caching parameter: the latest models accept
only the 24-hour cache, and a setting that asks for less fails on them (src/openai.rs).

**Deploying OpenAI and Google.** Both vendors' terms are recorded; each joins `LIVE_VENDORS` once its setup exists (#14):

- **OpenAI**: a Workload Identity Provider in Jody's OpenAI org that trusts the fleet kernel's JWT issuer (the `iss` of
  the tokens `token_for_external` mints for llmproxy), whose OIDC discovery and JWKS OpenAI must be able to fetch
  publicly; with audience the value of `Config.openai_subject_audience` (llmproxy asks the kernel for exactly that
  `aud`), and a mapping from llmproxy's subject to the dedicated, spending-capped project service account
  (`Config.openai_service_account_id`). The fleet's kernel (seatrials.tacplus.dev) is offline until
  tacplus-dev/fleet-seatrials#4.
- **Google**: Vertex AI enabled on the GCP project `Config.vertex_project_id` names (jody1-328023), with durable caching
  and session resumption off, and llmproxy's pod bound to a Google service account by GKE Workload Identity.

**Routes.** `Config.models` maps each alias callers use to a vendor and a model. A route pins `provider_model`, or
names `latest_pattern`: the alias then resolves at call time to the vendor's newest model in its own model listing
whose whole id matches (newest by the pattern's numeric capture groups; generally available only, unless
`allow_preview`). Listings are cached for `Config.latest_cache_ttl_ms` (5 minutes). For example:

```yaml
models:
  - {alias: openai-latest, vendor: VENDOR_OPENAI, latest_pattern: 'gpt-(\d+)(?:\.(\d+))?'}
  - {alias: gemini-latest, vendor: VENDOR_GOOGLE, latest_pattern: 'gemini-(\d+)(?:\.(\d+))?-pro'}
  - {alias: claude-opus-latest, vendor: VENDOR_ANTHROPIC, latest_pattern: 'claude-opus-(\d+)(?:-(\d))?-\d{8}'}
```

Every completion and session turn returns the `provider_model` and `vendor` that answered, and `ListModels` returns
what each alias resolves to now, so a caller can record the model and tell when "latest" moved. A `latest` route's
price covers whatever it resolves to. OpenAI and Google routes are text in, text out (no tools); `GenerateSessionTurn`
runs on Anthropic routes only.

**Structured output (#2).** A `GenerateCompletionRequest` with `output_schema_json` (a JSON Schema object) gets an
answer that is the JSON document matching it, on every vendor: the schema rides each vendor's own structured-outputs
feature (Anthropic `output_config.format`, OpenAI `response_format` `json_schema` with `strict`, Vertex AI
`responseJsonSchema`), which constrains the model to it; a schema the vendor does not accept is its API error. A schema
that is not a JSON object is INVALID_ARGUMENT, before anything is sent. An answer that is not valid JSON, or that the
vendor cut short or refused (Anthropic's `max_tokens` or `refusal`, OpenAI's `length` or a refusal, Gemini's anything
but `STOP`), is UNAVAILABLE: retryable, as the model may well answer on the next try. llmproxy checks the answer is
JSON and trusts the vendor for the schema itself.

A tacplus service: Rust, generated model in `target/generated-sources`.

## Building

The gates, `just gates` ([justfile](justfile); [ci.yml](.github/workflows/ci.yml) runs the same steps, and the build
pipeline, tacplus-dev/build, runs `just gates` in the build image tacplus.lock pins): generate with tacplus
(`tacplus build`, or `ci/tacplus.sh build` where there is no `tacplus` on the path), leaving every tracked file as it
was, then `cargo build --locked` and `cargo test --locked` (with `protoc` on the path: a dependency's build script
runs it).

`tacplus.yaml` declares the floor, the tacplus line (`tacplus: "2.8"`); [tacplus.lock](tacplus.lock) pins the exact
release and the build image, by digest, that every build runs (`ci/tacplus.sh` runs that image). A newer tacplus
patch arrives only as a commit that moves the lock: in the line's build image,
`docker run --rm -u "$(id -u):$(id -g)" -e HOME=/tmp -v "$PWD:$PWD" -w "$PWD" ghcr.io/tacplus-dev/tacplus/build:2.8 tacplus pin`.

The release image's base is pinned the same way: the Dockerfile's `FROM` names `debian:trixie-slim` by the digest
of its multi-arch index, and `just gates` fails on a `FROM` without one (#63, #64). The base's fixes arrive only as a
commit that moves the digest to the tag's current index (`docker buildx imagetools inspect debian:trixie-slim`).
A fix is pinned in the image only until a digest carries it: zlib1g `1:1.3.dfsg+really1.3.1-1+deb13u1`
(CVE-2026-85091, #67) was installed by version until the digest moved to a base that ships it (#81).

## Releasing

llmproxy is released by version, and fleets pin a release line, `MAJOR.MINOR`, which is always that line's
highest patch ([tacplus#180](https://github.com/tacplus-dev/tacplus/issues/180)). Versions are `0.x` until
the first production launch (2026-12-01), when `1.0.0` is cut; on `0.x` a minor may break, a patch never does.

A change merged to main is released by the same run that merged it: a fix as the next patch, a feature as the
next minor. To cut one, from the commit to release:

```sh
git tag v0.1.1          # vMAJOR.MINOR.PATCH; a patch to an older line is tagged on release/MAJOR.MINOR
git push origin v0.1.1
```

The tag runs [release.yml](.github/workflows/release.yml): the gates on the tag, then
`ghcr.io/tacplus-dev/llmproxy:<version>` for linux/amd64 and linux/arm64 ([ci/release-image.sh](ci/release-image.sh)),
labelled with the version and commit (`org.opencontainers.image.version`, `.revision`), and `:<MAJOR.MINOR>`
moved to it only when it is the line's highest patch, so the line tag never goes backwards and no other line
moves ([ci/release-tags.sh](ci/release-tags.sh)). The GitHub release's notes are the commits since the previous
release ([ci/release-notes.sh](ci/release-notes.sh)). A pre-release (`v0.2.0-rc.1`) publishes only its own tag.
Running the workflow by hand (`gh workflow run release.yml -f version=v0.1.1`) is a dry run: it builds both
architectures and prints the tags and notes that version would get, and publishes nothing.

The Dockerfile builds itself what the image ships (#85), so the build pipeline (tacplus-dev/build) and release.yml
publish the same image from the same commit: `llmproxy` is built for each platform in a stage on the build image
tacplus.lock pins (`just gates` checks it is that one), from the sources and the crates `tacplus build` generated.
The image runs under the [launcher](https://github.com/tacplus-dev/launcher) release the Dockerfile pins
(`LAUNCHER_VERSION`, v0.1.0), each binary by the sha256 of that release's checksums.txt; `just gates` fails unless
each was built with the Go the release's go.mod's `toolchain` line names and `govulncheck -mode=binary` finds
nothing in it (#68), since the build's security checks do not read the launcher.

## Provenance

llmproxy was copied from a private upstream on 2026-10-23 and is built here on its own: no source, module,
image or registry it uses is fetched from the upstream. Where it came from, the upstream records its comments
cite, and the divergences from the private copy are in [PROVENANCE.md](PROVENANCE.md).
