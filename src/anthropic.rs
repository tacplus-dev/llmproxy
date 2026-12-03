//! The Anthropic side of `llmproxy`: the URLs, the HTTP call, and translation
//! between Anthropic's own wire shape and this service's generated proto types.
//!
//! Moved here from the first calling service's `src/llm.rs` 2026-09-15 (the
//! design proposal and the session-auth design, PROVENANCE.md) — that service
//! no longer holds the credential or talks to Anthropic directly; this is the one place
//! that does, for every calling service. The request/response SHAPE and
//! (de)serialization logic below is carried over near-verbatim from llm.rs;
//! what's new is the translation to/from `llmproxy_model`'s generated types
//! (`build_request`/`to_generate_completion_response`), since callers now speak
//! this service's own proto, not Anthropic's JSON, directly.
//!
//! Which model an alias means is decided before a call gets here
//! (providers.rs): every call takes the vendor's own model id.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use llmproxy_model::types::services::llmproxy::llmproxy::{
    content_block::Block, generate_completion_response::Result as GenResult, ContentBlock,
    GenerateCompletionRequest, GenerateCompletionResponse, Message as ProtoMessage,
    Role as ProtoRole, ToolSpec as ProtoToolSpec, ToolUse as ProtoToolUse, Usage as ProtoUsage, Vendor,
};

use crate::federation::Federation;
use crate::providers::{looks_preview, output_schema, structured_stop, ListedModel, ProviderError};

pub const ANTHROPIC_API_BASE: &str = "https://api.anthropic.com";
const ANTHROPIC_VERSION: &str = "2023-06-01";

#[derive(Debug, Clone, Serialize)]
pub struct WireMessage {
    role: WireRole,
    content: WireContent,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum WireRole {
    User,
    Assistant,
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
enum WireContent {
    Text(String),
    Blocks(Vec<WireContentBlock>),
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum WireContentBlock {
    Text {
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        is_error: bool,
    },
}

#[derive(Debug, Clone, Serialize)]
struct WireToolSpec {
    name: String,
    description: String,
    input_schema: serde_json::Value,
}

/// Where the provider credential comes from (D22 §4.2 step 6, mode select).
pub enum Credential {
    /// The static `llm_credential`, sent as `x-api-key`. Transition only.
    ApiKey(String),
    /// A jwt-bearer-exchanged `sk-ant-oat01-…` token, sent as
    /// `Authorization: Bearer`.
    Federation(Arc<Federation>),
}

/// One provider reply inside a session turn.
pub enum ReplyBlock {
    Text(String),
    ToolUse {
        id: String,
        name: String,
        input: serde_json::Value,
    },
}

pub struct TurnReply {
    pub blocks: Vec<ReplyBlock>,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_input_tokens: i64,
    pub cost_micro_usd: i64,
}

/// One tool_result the turn loop feeds back to the model.
pub struct WireToolResult {
    pub tool_use_id: String,
    pub content: String,
    pub is_error: bool,
}

impl WireMessage {
    pub fn assistant(blocks: &[ReplyBlock]) -> Self {
        WireMessage {
            role: WireRole::Assistant,
            content: WireContent::Blocks(
                blocks
                    .iter()
                    .map(|b| match b {
                        ReplyBlock::Text(text) => WireContentBlock::Text { text: text.clone() },
                        ReplyBlock::ToolUse { id, name, input } => WireContentBlock::ToolUse {
                            id: id.clone(),
                            name: name.clone(),
                            input: input.clone(),
                        },
                    })
                    .collect(),
            ),
        }
    }

    pub fn tool_results(results: &[WireToolResult]) -> Self {
        WireMessage {
            role: WireRole::User,
            content: WireContent::Blocks(
                results
                    .iter()
                    .map(|r| WireContentBlock::ToolResult {
                        tool_use_id: r.tool_use_id.clone(),
                        content: r.content.clone(),
                        is_error: r.is_error,
                    })
                    .collect(),
            ),
        }
    }
}

pub fn to_wire_messages(messages: &[ProtoMessage]) -> Vec<WireMessage> {
    messages
        .iter()
        .map(|m| WireMessage {
            role: to_wire_role(m.role),
            content: to_wire_content(&m.content),
        })
        .collect()
}

/// Anthropic's `metadata.user_id` for a session: a hash of the session id, so
/// prompt caching and abuse signals are per session without sending the
/// caller's SPIFFE ID off-cluster (backlog §1.4).
pub fn session_user_id(session_id: &str) -> String {
    Sha256::digest(session_id.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

pub struct AnthropicClient {
    http: reqwest::Client,
    credential: Credential,
    base_url: String,
}

impl AnthropicClient {
    pub fn new(credential: Credential, base_url: Option<String>) -> Self {
        Self {
            http: reqwest::Client::new(),
            credential,
            base_url: base_url
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| ANTHROPIC_API_BASE.to_string()),
        }
    }

    /// Sends one request with this client's credential and returns the parsed
    /// JSON reply.
    async fn send(&self, request: reqwest::RequestBuilder) -> Result<serde_json::Value, ProviderError> {
        let request = request.header("anthropic-version", ANTHROPIC_VERSION);
        let request = match &self.credential {
            Credential::ApiKey(key) => request.header("x-api-key", key),
            Credential::Federation(federation) => request.bearer_auth(
                federation
                    .token()
                    .await
                    .map_err(|e| ProviderError::Credential(e.to_string()))?,
            ),
        };
        crate::providers::send_json(Vendor::Anthropic, request).await
    }

    /// POSTs one `/v1/messages` body.
    async fn post_messages(
        &self,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, ProviderError> {
        // trace: unrelated: leaves the fleet; vendor APIs carry no trace_id (README, Vendors)
        self.send(self.http.post(format!("{}/v1/messages", self.base_url)).json(body)).await
    }

    /// Every model `/v1/models` lists, for `latest` routes. Anthropic has no
    /// previews in its listing; an id that says so still counts as one.
    pub async fn list_models(&self) -> Result<Vec<ListedModel>, ProviderError> {
        #[derive(Deserialize)]
        struct Model {
            id: String,
        }
        #[derive(Deserialize)]
        struct Page {
            data: Vec<Model>,
            #[serde(default)]
            has_more: bool,
            #[serde(default)]
            last_id: Option<String>,
        }

        let mut models = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let mut query = vec![("limit", "1000".to_string())];
            if let Some(after) = &after {
                query.push(("after_id", after.clone()));
            }
            // trace: unrelated: the listing is cached and shared across requests
            let body = self
                .send(self.http.get(format!("{}/v1/models", self.base_url)).query(&query))
                .await?;
            let page: Page = serde_json::from_value(body).map_err(|e| {
                ProviderError::UnexpectedResponseShape(Vendor::Anthropic, format!("model listing: {e}"))
            })?;
            models.extend(page.data.into_iter().map(|m| ListedModel {
                preview: looks_preview(&m.id),
                id: m.id,
            }));
            match page.last_id {
                Some(last) if page.has_more => after = Some(last),
                _ => return Ok(models),
            }
        }
    }

    /// One provider call of a session turn (A29). `messages` is the turn's
    /// running wire history, so tool_results keep their `is_error` flag.
    /// `cost_micro_usd` is left 0: the caller knows the route's price.
    pub async fn create_turn_message(
        &self,
        model: &str,
        system: &str,
        max_tokens: i32,
        messages: &[WireMessage],
        tools: &[ProtoToolSpec],
        user_id: &str,
    ) -> Result<TurnReply, ProviderError> {
        #[derive(Serialize)]
        struct Metadata<'a> {
            user_id: &'a str,
        }
        #[derive(Serialize)]
        struct Request<'a> {
            model: &'a str,
            max_tokens: i32,
            system: &'a str,
            messages: &'a [WireMessage],
            #[serde(skip_serializing_if = "Vec::is_empty")]
            tools: Vec<WireToolSpec>,
            metadata: Metadata<'a>,
        }

        let body = serde_json::to_value(Request {
            model,
            max_tokens,
            system,
            messages,
            tools: to_wire_tools(tools)?,
            metadata: Metadata { user_id },
        })
        .expect("Request serializes: every field type has a Serialize impl");

        parse_turn_reply(&self.post_messages(&body).await?)
    }

    /// One non-streaming Anthropic `/v1/messages` call, taking and returning this
    /// service's own generated proto types.
    pub async fn generate_completion(
        &self,
        model: &str,
        req: &GenerateCompletionRequest,
    ) -> Result<GenerateCompletionResponse, ProviderError> {
        let body = build_request_body(model, req)?;
        let reply = self.post_messages(&body).await?;
        if body.get("output_config").is_some() {
            let stop_reason = reply.get("stop_reason").and_then(|v| v.as_str());
            structured_stop(Vendor::Anthropic, stop_reason, &["end_turn", "tool_use"])?;
        }
        parse_response(&reply)
    }
}

fn to_wire_role(role: i32) -> WireRole {
    match ProtoRole::try_from(role).unwrap_or(ProtoRole::Unspecified) {
        ProtoRole::Assistant => WireRole::Assistant,
        _ => WireRole::User,
    }
}

fn to_wire_content(blocks: &[ContentBlock]) -> WireContent {
    if let [ContentBlock {
        block: Some(Block::Text(text)),
        ..
    }] = blocks
    {
        return WireContent::Text(text.clone());
    }
    WireContent::Blocks(
        blocks
            .iter()
            .filter_map(|b| match &b.block {
                Some(Block::Text(text)) => Some(WireContentBlock::Text { text: text.clone() }),
                Some(Block::ToolUse(tu)) => Some(WireContentBlock::ToolUse {
                    id: tu.id.clone(),
                    name: tu.name.clone(),
                    input: serde_json::from_str(&tu.input_json)
                        .unwrap_or(serde_json::Value::Object(Default::default())),
                }),
                Some(Block::ToolResult(tr)) => Some(WireContentBlock::ToolResult {
                    tool_use_id: tr.tool_use_id.clone(),
                    content: tr.content.clone(),
                    is_error: false,
                }),
                None => None,
            })
            .collect(),
    )
}

/// Builds the `/v1/messages` request body. Pure and unit-tested separately from
/// the network call so the request shape can be checked without a credential or
/// The output budget sent to the provider. The proto declares max_tokens'
/// default (4096) but a unary request carries 0 when the caller sets nothing,
/// and 0 on the wire is a reply with no room for a single token: Anthropic
/// returned `stop_reason max_tokens` and an empty content array.
const DEFAULT_MAX_TOKENS: i32 = 4096;

pub(crate) fn output_budget(requested: i32) -> i32 {
    if requested > 0 {
        requested
    } else {
        DEFAULT_MAX_TOKENS
    }
}

/// a live server.
fn build_request_body(
    model: &str,
    req: &GenerateCompletionRequest,
) -> Result<serde_json::Value, ProviderError> {
    #[derive(Serialize)]
    struct Request<'a> {
        model: &'a str,
        max_tokens: i32,
        system: &'a str,
        messages: Vec<WireMessage>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        tools: Vec<WireToolSpec>,
        #[serde(skip_serializing_if = "Option::is_none")]
        output_config: Option<serde_json::Value>,
    }

    let messages = req
        .messages
        .iter()
        .map(|m: &ProtoMessage| WireMessage {
            role: to_wire_role(m.role),
            content: to_wire_content(&m.content),
        })
        .collect();

    Ok(serde_json::to_value(Request {
        model,
        max_tokens: output_budget(req.max_tokens),
        system: &req.system,
        messages,
        tools: to_wire_tools(&req.tools)?,
        // Structured outputs (#2): Anthropic constrains the text answer to the schema.
        output_config: output_schema(req)?
            .map(|schema| serde_json::json!({"format": {"type": "json_schema", "schema": schema}})),
    })
    .expect("Request serializes: every field type has a Serialize impl"))
}

fn to_wire_tools(tools: &[ProtoToolSpec]) -> Result<Vec<WireToolSpec>, ProviderError> {
    tools
        .iter()
        .map(|t| {
            Ok(WireToolSpec {
                name: t.name.clone(),
                description: t.description.clone(),
                input_schema: serde_json::from_str(&t.input_schema_json).map_err(|e| {
                    ProviderError::UnexpectedResponseShape(Vendor::Anthropic, format!(
                        "tool {} has invalid input_schema_json: {e}",
                        t.name
                    ))
                })?,
            })
        })
        .collect()
}

/// Parses a `/v1/messages` reply for the turn loop: every text and tool_use
/// block in order (a reply can carry several tool_use blocks), plus usage.
/// `cost_micro_usd` is filled in by the caller, which knows the model.
fn parse_turn_reply(body: &serde_json::Value) -> Result<TurnReply, ProviderError> {
    #[derive(Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum WireResponseBlock {
        Text {
            text: String,
        },
        ToolUse {
            id: String,
            name: String,
            input: serde_json::Value,
        },
        #[serde(other)]
        Other,
    }

    #[derive(Deserialize, Default)]
    struct WireUsage {
        input_tokens: i64,
        output_tokens: i64,
        #[serde(default)]
        cache_read_input_tokens: i64,
    }

    #[derive(Deserialize)]
    struct Response {
        content: Vec<WireResponseBlock>,
        #[serde(default)]
        usage: WireUsage,
    }

    let parsed: Response = serde_json::from_value(body.clone())
        .map_err(|e| ProviderError::UnexpectedResponseShape(Vendor::Anthropic, format!("{e}: {body}")))?;
    Ok(TurnReply {
        blocks: parsed
            .content
            .into_iter()
            .filter_map(|b| match b {
                WireResponseBlock::Text { text } => Some(ReplyBlock::Text(text)),
                WireResponseBlock::ToolUse { id, name, input } => {
                    Some(ReplyBlock::ToolUse { id, name, input })
                }
                WireResponseBlock::Other => None,
            })
            .collect(),
        input_tokens: parsed.usage.input_tokens,
        output_tokens: parsed.usage.output_tokens,
        cache_read_input_tokens: parsed.usage.cache_read_input_tokens,
        cost_micro_usd: 0,
    })
}

/// Parses an Anthropic `/v1/messages` response body into this service's own
/// [`GenerateCompletionResponse`]. Pure and unit-tested against canned response
/// JSON — no network needed.
fn parse_response(body: &serde_json::Value) -> Result<GenerateCompletionResponse, ProviderError> {
    #[derive(Deserialize)]
    #[serde(tag = "type", rename_all = "snake_case")]
    enum WireResponseBlock {
        Text {
            text: String,
        },
        ToolUse {
            id: String,
            name: String,
            input: serde_json::Value,
        },
        #[serde(other)]
        Other,
    }

    #[derive(Deserialize)]
    struct WireUsage {
        input_tokens: i64,
        output_tokens: i64,
    }

    #[derive(Deserialize)]
    struct Response {
        content: Vec<WireResponseBlock>,
        #[serde(default)]
        usage: Option<WireUsage>,
    }

    let parsed: Response = serde_json::from_value(body.clone())
        .map_err(|e| ProviderError::UnexpectedResponseShape(Vendor::Anthropic, format!("{e}: {body}")))?;

    let usage = parsed.usage.map(|u| ProtoUsage {
        input_tokens: u.input_tokens,
        output_tokens: u.output_tokens,
        ..Default::default()
    });

    for block in parsed.content {
        match block {
            WireResponseBlock::ToolUse { id, name, input } => {
                return Ok(GenerateCompletionResponse {
                    result: Some(GenResult::ToolUse(ProtoToolUse {
                        id,
                        name,
                        input_json: input.to_string(),
                        ..Default::default()
                    })),
                    usage,
                    ..Default::default()
                })
            }
            WireResponseBlock::Text { text } => {
                return Ok(GenerateCompletionResponse {
                    result: Some(GenResult::Text(text)),
                    usage,
                    ..Default::default()
                })
            }
            WireResponseBlock::Other => continue,
        }
    }

    // Name what did come back: the stop reason and each block's type. A bare
    // "no block" said nothing about a reply that cost tokens.
    let stop_reason = body
        .get("stop_reason")
        .and_then(|v| v.as_str())
        .unwrap_or("<none>");
    let block_types: Vec<&str> = body
        .get("content")
        .and_then(|v| v.as_array())
        .map(|blocks| {
            blocks
                .iter()
                .map(|b| b.get("type").and_then(|t| t.as_str()).unwrap_or("<untyped>"))
                .collect()
        })
        .unwrap_or_default();
    Err(ProviderError::UnexpectedResponseShape(Vendor::Anthropic, format!(
        "no text or tool_use block in content (stop_reason {stop_reason}, blocks {block_types:?})"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn text_message(role: i32, text: &str) -> ProtoMessage {
        ProtoMessage {
            role,
            content: vec![ContentBlock {
                block: Some(Block::Text(text.to_string())),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn an_unset_max_tokens_is_the_default_budget_not_zero() {
        let req = GenerateCompletionRequest {
            model_alias: "claude-sonnet".to_string(),
            messages: vec![text_message(ProtoRole::User as i32, "hello")],
            ..Default::default()
        };
        let body = build_request_body("claude-sonnet-4-5", &req).unwrap();
        assert_eq!(body["max_tokens"], json!(DEFAULT_MAX_TOKENS));
        let explicit = GenerateCompletionRequest { max_tokens: 123, ..req };
        assert_eq!(build_request_body("claude-sonnet-4-5", &explicit).unwrap()["max_tokens"], json!(123));
    }

    #[test]
    fn request_body_carries_system_messages_and_tools() {
        let req = GenerateCompletionRequest {
            model_alias: "claude-sonnet".to_string(),
            system: "be helpful".to_string(),
            messages: vec![text_message(ProtoRole::User as i32, "hello")],
            tools: vec![ProtoToolSpec {
                name: "get_my_ticket_audit".to_string(),
                description: "audits the caller's own ticket activity".to_string(),
                input_schema_json: json!({"type": "object", "properties": {}}).to_string(),
                ..Default::default()
            }],
            max_tokens: 4096,
            ..Default::default()
        };

        let body = build_request_body("claude-sonnet-4-5", &req).expect("builds");

        assert_eq!(body["model"], "claude-sonnet-4-5");
        assert_eq!(body["system"], "be helpful");
        assert_eq!(body["messages"][0]["role"], "user");
        assert_eq!(body["messages"][0]["content"], "hello");
        assert_eq!(body["tools"][0]["name"], "get_my_ticket_audit");
    }

    #[test]
    fn request_body_omits_tools_when_none_given() {
        let req = GenerateCompletionRequest {
            model_alias: "claude-sonnet".to_string(),
            system: "sys".to_string(),
            messages: vec![],
            tools: vec![],
            max_tokens: 4096,
            ..Default::default()
        };
        let body = build_request_body("claude-sonnet-4-5", &req).expect("builds");
        assert!(body.get("tools").is_none());
    }

    #[test]
    fn tool_use_and_tool_result_round_trip_as_a_content_block_array() {
        let req = GenerateCompletionRequest {
            model_alias: "claude-sonnet".to_string(),
            system: "sys".to_string(),
            messages: vec![
                ProtoMessage {
                    role: ProtoRole::Assistant as i32,
                    content: vec![ContentBlock {
                        block: Some(Block::ToolUse(ProtoToolUse {
                            id: "toolu_1".to_string(),
                            name: "get_my_ticket_audit".to_string(),
                            input_json: json!({"chain_id": "c-1"}).to_string(),
                            ..Default::default()
                        })),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
                ProtoMessage {
                    role: ProtoRole::User as i32,
                    content: vec![ContentBlock {
                        block: Some(Block::ToolResult(llmproxy_model::types::services::llmproxy::llmproxy::ToolResult {
                            tool_use_id: "toolu_1".to_string(),
                            content: "{}".to_string(),
                            ..Default::default()
                        })),
                        ..Default::default()
                    }],
                    ..Default::default()
                },
            ],
            tools: vec![],
            max_tokens: 4096,
            ..Default::default()
        };

        let body = build_request_body("claude-sonnet-4-5", &req).expect("builds");

        assert_eq!(body["messages"][0]["content"][0]["type"], "tool_use");
        assert_eq!(body["messages"][0]["content"][0]["id"], "toolu_1");
        assert_eq!(body["messages"][1]["content"][0]["type"], "tool_result");
        assert_eq!(body["messages"][1]["content"][0]["tool_use_id"], "toolu_1");
    }

    #[test]
    fn an_output_schema_is_sent_as_output_config_format() {
        let schema = json!({"type": "object", "properties": {"answer": {"type": "string"}}, "required": ["answer"]});
        let req = GenerateCompletionRequest {
            messages: vec![text_message(ProtoRole::User as i32, "hello")],
            output_schema_json: schema.to_string(),
            ..Default::default()
        };
        let body = build_request_body("claude-sonnet-4-5", &req).unwrap();
        assert_eq!(body["output_config"], json!({"format": {"type": "json_schema", "schema": schema}}));

        let plain = GenerateCompletionRequest { output_schema_json: String::new(), ..req };
        assert!(build_request_body("claude-sonnet-4-5", &plain).unwrap().get("output_config").is_none());
    }

    #[test]
    fn an_output_schema_that_is_not_a_json_object_is_refused() {
        for bad in ["{not json", "[]", "\"object\""] {
            let req = GenerateCompletionRequest {
                messages: vec![text_message(ProtoRole::User as i32, "hello")],
                output_schema_json: bad.to_string(),
                ..Default::default()
            };
            let err = build_request_body("claude-sonnet-4-5", &req).unwrap_err();
            assert!(matches!(err, ProviderError::InvalidRequest(_)), "{bad}: {err:?}");
        }
    }

    #[test]
    fn parses_text_reply() {
        let body = json!({
            "id": "msg_1",
            "type": "message",
            "role": "assistant",
            "content": [{"type": "text", "text": "the answer is 4"}],
            "usage": {"input_tokens": 10, "output_tokens": 5},
        });

        let parsed = parse_response(&body).expect("parses");
        assert_eq!(parsed.result, Some(GenResult::Text("the answer is 4".to_string())));
        assert_eq!(parsed.usage.unwrap().input_tokens, 10);
    }

    #[test]
    fn a_turn_reply_carries_the_cache_read_tokens() {
        let body = json!({
            "content": [{"type": "text", "text": "hi"}],
            "usage": {"input_tokens": 10, "output_tokens": 5, "cache_read_input_tokens": 90},
        });
        let reply = parse_turn_reply(&body).expect("parses");
        assert_eq!((reply.input_tokens, reply.output_tokens, reply.cache_read_input_tokens), (10, 5, 90));

        let body = json!({"content": [], "usage": {"input_tokens": 10, "output_tokens": 5}});
        assert_eq!(parse_turn_reply(&body).expect("parses").cache_read_input_tokens, 0);
    }

    #[test]
    fn parses_tool_use_reply() {
        let body = json!({
            "id": "msg_2",
            "type": "message",
            "role": "assistant",
            "content": [
                {"type": "tool_use", "id": "toolu_1", "name": "get_my_ticket_audit", "input": {"ticket_id": "t-1"}}
            ],
        });

        let parsed = parse_response(&body).expect("parses");
        match parsed.result {
            Some(GenResult::ToolUse(tu)) => {
                assert_eq!(tu.id, "toolu_1");
                assert_eq!(tu.name, "get_my_ticket_audit");
                assert_eq!(
                    serde_json::from_str::<serde_json::Value>(&tu.input_json).unwrap(),
                    json!({"ticket_id": "t-1"})
                );
            }
            other => panic!("expected ToolUse, got {other:?}"),
        }
    }

    #[test]
    fn rejects_response_with_no_recognized_block() {
        let body = json!({"content": []});
        let err = parse_response(&body).unwrap_err();
        assert!(matches!(err, ProviderError::UnexpectedResponseShape(Vendor::Anthropic, _)));
    }
}
