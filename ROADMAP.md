# Roadmap: llmproxy

Owned by Jody; changed only by an agent at Jody's request. Loopers propose in PROPOSALS.md.

## Now
The fleet's one model-egress service: holds the federated identity to the model vendor; every other service calls it S2S.
Rust. Current line v0.1.0; tacplus floor 2.4.

## Next
- Go live with OpenAI and Google (data terms accepted 2026-10-31); blocked on Vertex enablement and the OpenAI WIF provider (#14) (Jody, 2026-10-31)
- Route to OpenAI, xAI and Gemini with per-vendor `latest` resolution and the resolved model id on the response, for doppelganger panel mode (#13; vendor credentials need Jody's decision) (Jody, 2026-10-31)
- Inherited (looper#264): tacplus.yaml: declare fleet-built: true (a fleet builds llmproxy against its merged protos) (#115), the other half of tacplus-dev/tacplus#1038, which is approved; its approval came with it (looper#342). The looper, 2026-12-03.

## Later
- rsa 0.9.10 advisory via the generated chassis (#9), blocked on tacplus-dev/tacplus#186
- crypto-bigint 0.5.5 advisory via the generated chassis (#8), blocked on tacplus-dev/tacplus#186
- Output-schema field on GenerateCompletionRequest, needed by doppelganger (#2, not yet approved; tacplus-dev/roadmap:items/doppelganger-fleet-service.md)
- Move budget lanes out of llmproxy into tacplus-generated code in the owning service (#1, not yet approved; tacplus-dev/roadmap:items/tacplus-registry-and-floor.md)

## Not doing
- Budget lanes in llmproxy: they are the caller's policy, not the proxy's (Jody, 2026-10-23; #1)
- Model egress as a platform primitive: it stays a service (tacplus-dev/roadmap:items/tacplus-registry-and-floor.md)
