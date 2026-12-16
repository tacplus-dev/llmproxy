// Copyright (c) 2026 Jody Scott
// SPDX-License-Identifier: Apache-2.0

use llmproxy_model::types::services::llmproxy::{redact_config, Config};

#[test]
fn redacted_config_hides_provider_credentials_and_preserves_endpoints() {
    let cfg = Config {
        llm_credential: "provider-sentinel".into(),
        oauth_token_path: "/token".into(),
        openai_token_url: "https://example.invalid/token".into(),
        ..Default::default()
    };

    let view = redact_config(&cfg);
    assert_eq!(view.llm_credential, "REDACTED");
    assert!(view.llm_credential_redacted);
    assert_eq!(view.oauth_token_path, "/token");
    assert_eq!(view.openai_token_url, "https://example.invalid/token");
    assert_eq!(cfg.llm_credential, "provider-sentinel");
    assert!(!cfg.llm_credential_redacted);

    let empty = redact_config(&Config::default());
    assert!(empty.llm_credential.is_empty());
    assert!(!empty.llm_credential_redacted);
}
