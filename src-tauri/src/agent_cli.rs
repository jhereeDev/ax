//! Provider-specific CLI arguments and public-result parsing. Never returns reasoning/tool logs.
use crate::{
    agent_accounts::Account,
    agent_process::{resolve_builtin, ProcessResult, Request},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, path::Path};
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentResult {
    pub output: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: Option<f64>,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum FailureKind {
    Quota,
    #[default]
    Other,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CliFailure {
    pub message: String,
    pub kind: FailureKind,
}
impl CliFailure {
    fn other(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind: FailureKind::Other,
        }
    }
}
fn quota_code(code: &str) -> bool {
    matches!(
        code,
        "insufficient_quota"
            | "quota_exceeded"
            | "usage_limit_reached"
            | "usage_limit_exceeded"
            | "rate_limit_exceeded"
            | "rate_limit_error"
            | "spend_limit_reached"
            | "credits_required"
            | "usageLimitExceeded"
            | "gatewaySpendLimitExceeded"
            | "apiKeySpendLimitExceeded"
            | "projectSpendLimitExceeded"
            | "organizationSpendLimitExceeded"
    )
}
fn non_quota_code(code: &str) -> bool {
    matches!(
        code,
        "context_length_exceeded"
            | "context_window_exceeded"
            | "contextWindowExceeded"
            | "max_tokens"
            | "max_output_tokens"
            | "max_turns"
            | "error_max_turns"
            | "error_max_budget_usd"
            | "error_max_structured_output_retries"
            | "request_too_large"
    )
}
/// Call only on a provider error envelope, never assistant/tool text. No error body is retained.
pub(crate) fn provider_error_kind(error: &Value, status: Option<u16>) -> FailureKind {
    if ["code", "type", "error_code", "subtype", "codexErrorInfo"]
        .iter()
        .any(|k| error[*k].as_str().is_some_and(non_quota_code))
    {
        return FailureKind::Other;
    }
    if status == Some(429)
        || ["status", "status_code", "http_status", "http_status_code"]
            .iter()
            .any(|k| error[*k].as_u64() == Some(429))
        || ["code", "type", "error_code", "codexErrorInfo"]
            .iter()
            .any(|k| error[*k].as_str().is_some_and(quota_code))
    {
        FailureKind::Quota
    } else {
        FailureKind::Other
    }
}
fn quota_message(provider: &str, message: &str) -> bool {
    // Codex's exec error channel currently exposes only message (exec_events.rs ThreadErrorEvent).
    // Match fixed provider sentence prefixes, never generic "limit" or an arbitrary substring.
    let message = message
        .trim()
        .chars()
        .take(512)
        .collect::<String>()
        .replace('’', "'")
        .to_lowercase();
    match provider {
        "codex" => {
            message == "quota exceeded. check your plan and billing details."
                || message.starts_with("you've hit your usage limit.")
                || message.starts_with("you've hit your usage limit for ")
                || message.starts_with("your workspace is out of credits.")
                || message.starts_with("you hit your spend cap set in your workspace.")
                || message.starts_with("you hit your spend cap set by the owner of your workspace.")
        }
        "claude" => {
            message.starts_with("you've hit your limit · resets ")
                || message.starts_with("you've hit your limit • resets ")
                || message.starts_with("you've hit your limit. resets ")
                || message.starts_with("api error: 429 ")
        }
        _ => false,
    }
}
fn error_event_kind(provider: &str, event: &Value, hint: bool) -> FailureKind {
    if event["subtype"].as_str().is_some_and(non_quota_code) {
        return FailureKind::Other;
    }
    let error = if event["error"].is_object() {
        &event["error"]
    } else {
        event
    };
    if ["code", "type", "error_code", "subtype", "codexErrorInfo"]
        .iter()
        .any(|k| error[*k].as_str().is_some_and(non_quota_code))
    {
        return FailureKind::Other;
    }
    if provider_error_kind(error, None) == FailureKind::Quota
        || provider_error_kind(event, None) == FailureKind::Quota
        || hint
    {
        return FailureKind::Quota;
    }
    let message = if provider == "claude" {
        event["result"].as_str()
    } else {
        error["message"].as_str()
    };
    if message.is_some_and(|m| quota_message(provider, m)) {
        FailureKind::Quota
    } else {
        FailureKind::Other
    }
}
fn runtime_key(key: &str) -> bool {
    matches!(
        key.to_ascii_uppercase().as_str(),
        "PATH"
            | "HOME"
            | "USERPROFILE"
            | "APPDATA"
            | "LOCALAPPDATA"
            | "SYSTEMROOT"
            | "WINDIR"
            | "COMSPEC"
            | "TEMP"
            | "TMP"
            | "TMPDIR"
            | "PATHEXT"
            | "LANG"
            | "LC_ALL"
            | "LC_CTYPE"
            | "LC_MESSAGES"
            | "XDG_RUNTIME_DIR"
            | "XDG_CONFIG_HOME"
            | "XDG_DATA_HOME"
            | "XDG_CACHE_HOME"
            | "DBUS_SESSION_BUS_ADDRESS"
            | "USER"
            | "LOGNAME"
            | "SHELL"
    )
}
pub fn runtime_environment() -> BTreeMap<String, String> {
    std::env::vars()
        .filter(|(key, _)| runtime_key(key))
        .collect()
}
pub fn build_request(
    account: &Account,
    workspace: &Path,
    prompt: &str,
    write: bool,
    timeout: u64,
) -> Result<Request, String> {
    if !matches!(account.provider.as_str(), "codex" | "claude")
        || !matches!(account.auth_mode.as_str(), "cli-current" | "cli-isolated")
    {
        return Err("This account is not a CLI login.".into());
    }
    if account.endpoint.is_some() || account.env_key.is_some() {
        return Err("CLI login cannot override API credentials or endpoints.".into());
    }
    let cwd = std::fs::canonicalize(workspace).map_err(|_| "Agent workspace unavailable.")?;
    let mut env = runtime_environment();
    if account.auth_mode == "cli-isolated" {
        let directory = account
            .config_dir
            .as_ref()
            .ok_or("Select an isolated CLI config directory.")?;
        let directory = Path::new(directory);
        if !directory.is_absolute() {
            return Err("CLI config directory must be absolute.".into());
        }
        let config = std::fs::canonicalize(directory)
            .map_err(|_| "CLI config directory does not exist. Complete account setup first.")?;
        if !config.is_dir() || config.starts_with(&cwd) {
            return Err("CLI config directory must be outside the workspace.".into());
        }
        env.insert(
            if account.provider == "codex" {
                "CODEX_HOME"
            } else {
                "CLAUDE_CONFIG_DIR"
            }
            .into(),
            dunce::simplified(&config)
                .to_str()
                .ok_or("CLI config path must be Unicode.")?
                .into(),
        );
    } else if account.config_dir.is_some() {
        return Err("Current CLI login cannot specify a config directory.".into());
    }
    let mut args: Vec<String> = if account.provider == "codex" {
        [
            "exec",
            "--json",
            "--ephemeral",
            "--ignore-user-config",
            "--sandbox",
            if write {
                "workspace-write"
            } else {
                "read-only"
            },
            "--skip-git-repo-check",
            "--color",
            "never",
            "--model",
            if account.model.trim().is_empty() {
                "gpt-6-astra"
            } else {
                account.model.as_str()
            },
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    } else {
        [
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--setting-sources",
            "user",
            "--strict-mcp-config",
            "--permission-prompts",
            "none",
            "--permission-mode",
            if write { "acceptEdits" } else { "plan" },
            "--tools",
            if write {
                "Read,Glob,Grep,Edit,Write"
            } else {
                "Read,Glob,Grep"
            },
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    };
    if account.provider == "claude" && !account.model.trim().is_empty() {
        args.extend(["--model".into(), account.model.clone()]);
    }
    if account.provider == "codex" {
        args.push("-".into());
    }
    Ok(Request {
        program: resolve_builtin(&account.provider, &cwd)?,
        args,
        cwd,
        env,
        remove_env: vec![
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CODEX_API_KEY",
            "CODEX_ACCESS_TOKEN",
            "OPENAI_API_KEY",
            "OPENAI_BASE_URL",
            "ANTHROPIC_BASE_URL",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            "CLAUDE_CODE_USE_FOUNDRY",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect(),
        stdin: prompt.into(),
        timeout_seconds: timeout,
    })
}
/// Retains only public result fields, regardless of the amount of tool/reasoning traffic.
/// Failures are sticky: a later completion cannot turn an earlier failure into success.
pub struct StreamCollector {
    provider: String,
    message: Option<Value>,
    assistant_text: Option<String>,
    completion: Option<Value>,
    failure: bool,
    failure_kind: FailureKind,
    quota_hint: bool,
    invalid: bool,
    overflow: bool,
}
impl StreamCollector {
    pub fn new(provider: &str) -> Self {
        Self {
            provider: provider.into(),
            message: None,
            assistant_text: None,
            completion: None,
            failure: false,
            failure_kind: FailureKind::Other,
            quota_hint: false,
            invalid: false,
            overflow: false,
        }
    }
    fn failed(&mut self, kind: FailureKind) {
        if !self.failure {
            self.failure_kind = kind;
        }
        self.failure = true;
    }
    pub fn push(&mut self, line: &str) {
        if line.trim().is_empty() {
            return;
        }
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            self.invalid = true;
            return;
        };
        let text = |v: &Value| -> Option<Value> { v.as_str().map(|s| Value::String(s.into())) };
        let usage = serde_json::json!({
            "input_tokens": value["usage"]["input_tokens"].as_u64().unwrap_or(0),
            "output_tokens": value["usage"]["output_tokens"].as_u64().unwrap_or(0)
        });
        match (self.provider.as_str(), value["type"].as_str()) {
            ("claude", Some("result")) => {
                if value["is_error"].as_bool().unwrap_or(false)
                    || value["subtype"].as_str() != Some("success")
                {
                    let kind = if value["is_error"].as_bool() == Some(true) {
                        error_event_kind("claude", &value, self.quota_hint)
                    } else {
                        FailureKind::Other
                    };
                    self.failed(kind);
                    return; // Error result text is not a public model answer and may contain secrets.
                }
                self.quota_hint = false;
                let public = text(&value["result"]);
                if public
                    .as_ref()
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.len() > 1024 * 1024)
                {
                    self.overflow = true;
                    return;
                }
                self.completion = Some(serde_json::json!({"type":"result", "subtype":"success",
                    "is_error":false, "result":public, "usage":usage,
                    "total_cost_usd":value["total_cost_usd"].as_f64()}));
            }
            ("codex", Some("error" | "turn.failed")) => {
                self.failed(error_event_kind("codex", &value, false))
            }
            ("claude", Some("assistant"))
                if value["parent_tool_use_id"].is_null()
                    && value["agent_id"].is_null()
                    && value["error"] == "rate_limit" =>
            {
                self.quota_hint = true
            }
            ("claude", Some("assistant"))
                if value["parent_tool_use_id"].is_null() && value["agent_id"].is_null() =>
            {
                self.quota_hint = false;
                // Only the public text of the top-level assistant. Never keep reasoning,
                // nested agents, tool payloads, synthetic or provider error messages.
                let m = &value["message"];
                if value["error"].is_null()
                    && m["role"] == "assistant"
                    && m["type"] == "message"
                    && m["model"]
                        .as_str()
                        .is_some_and(|name| !name.is_empty() && name != "<synthetic>")
                {
                    if let Some(parts) = m["content"].as_array() {
                        if let Some(text) = parts
                            .iter()
                            .rev()
                            .filter(|p| p["type"] == "text")
                            .find_map(|p| {
                                p["text"]
                                    .as_str()
                                    .filter(|t| !t.is_empty() && t.len() <= 1024 * 1024)
                            })
                        {
                            self.assistant_text = Some(text.to_owned());
                        }
                    }
                }
            }
            ("claude", Some("rate_limit_event"))
                if matches!(
                    value["rate_limit_info"]["status"].as_str(),
                    Some("allowed" | "allowed_warning")
                ) =>
            {
                self.quota_hint = false
            }
            ("claude", Some("rate_limit_event"))
                if value["rate_limit_info"]["status"] == "rejected"
                    && value["rate_limit_info"]["errorCode"] == "credits_required" =>
            {
                self.quota_hint = true
            }
            ("codex", Some("item.completed")) if value["item"]["type"] == "agent_message" => {
                let public = text(&value["item"]["text"]);
                if public
                    .as_ref()
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.len() > 1024 * 1024)
                {
                    self.overflow = true;
                    return;
                }
                self.message = Some(serde_json::json!({"type":"item.completed",
                    "item":{"type":"agent_message","text":public}}));
            }
            ("codex", Some("turn.completed")) => {
                self.completion = Some(serde_json::json!({"type":"turn.completed","usage":usage}));
            }
            _ => {}
        }
    }
    /// Ignore only recognized non-public event kinds; never accept a truncated public result.
    pub fn push_oversized(&mut self, prefix: &str) {
        let kind = prefix_type(prefix, false);
        let private = match (self.provider.as_str(), kind.as_deref()) {
            (
                "claude",
                Some(
                    "assistant" | "user" | "system" | "stream_event" | "tool_progress"
                    | "tool_use_summary",
                ),
            ) => true,
            ("codex", Some("item.started" | "item.updated")) => true,
            ("codex", Some("item.completed")) => matches!(
                prefix_type(prefix, true).as_deref(),
                Some(
                    "command_execution"
                        | "file_change"
                        | "mcp_tool_call"
                        | "reasoning"
                        | "web_search"
                        | "todo_list"
                )
            ),
            _ => false,
        };
        if !private {
            self.overflow = true;
        }
    }
    pub fn public_text(&self) -> Option<&str> {
        if self.provider == "claude" {
            self.completion
                .as_ref()
                .and_then(|v| v["result"].as_str())
                .or(self.assistant_text.as_deref())
        } else {
            self.message.as_ref()?.get("item")?.get("text")?.as_str()
        }
    }
    pub fn finish(&self, result: ProcessResult) -> Result<AgentResult, String> {
        self.finish_detailed(result)
            .map_err(|failure| failure.message)
    }
    pub fn finish_detailed(&self, mut result: ProcessResult) -> Result<AgentResult, CliFailure> {
        if result.cancelled {
            return Err(CliFailure::other("Agent run cancelled."));
        }
        if self.overflow {
            return Err(CliFailure::other(
                "Agent public result exceeds the 1 MiB limit.",
            ));
        }
        if self.invalid {
            return Err(CliFailure::other("Agent returned an invalid JSON event."));
        }
        if self.failure {
            return Err(CliFailure {
                message: if self.failure_kind == FailureKind::Quota {
                    "Provider reported exhausted usage quota or a rate limit."
                } else {
                    "Agent reported a failed run. No successful result was accepted."
                }
                .into(),
                kind: self.failure_kind,
            });
        }
        if result.exit_code != 0 && self.quota_hint {
            return Err(CliFailure {
                message: "Provider reported exhausted usage quota or a rate limit.".into(),
                kind: FailureKind::Quota,
            });
        }
        result.stdout = self
            .message
            .iter()
            .chain(self.completion.iter())
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        parse_public_result(&self.provider, result).map_err(CliFailure::other)
    }
}
// A visitor can stop after the discriminator without decoding an enormous ignored payload.
// Unknown/orderings whose discriminator is beyond the bounded prefix fail closed.
fn prefix_type(prefix: &str, item: bool) -> Option<String> {
    use serde::de::{DeserializeSeed, MapAccess, Visitor};
    struct Kind<'a>(bool, &'a std::cell::RefCell<Option<String>>);
    impl<'de> DeserializeSeed<'de> for Kind<'_> {
        type Value = ();
        fn deserialize<D: serde::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
            d.deserialize_map(self)
        }
    }
    impl<'de> Visitor<'de> for Kind<'_> {
        type Value = ();
        fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
            f.write_str("event discriminator")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<(), M::Error> {
            while let Some(key) = map.next_key::<String>()? {
                if self.0 && key == "item" {
                    return map.next_value_seed(Kind(false, self.1));
                }
                if !self.0 && key == "type" {
                    *self.1.borrow_mut() = Some(map.next_value::<String>()?);
                    // Stop deliberately before the rest of the huge payload is parsed.
                    return Err(serde::de::Error::custom("discriminator obtained"));
                }
                map.next_value::<serde::de::IgnoredAny>()?;
            }
            Ok(())
        }
    }
    let found = std::cell::RefCell::new(None);
    let _ = Kind(item, &found).deserialize(&mut serde_json::Deserializer::from_str(prefix));
    found.into_inner()
}
pub fn parse_result(provider: &str, result: ProcessResult) -> Result<AgentResult, String> {
    parse_result_detailed(provider, result).map_err(|failure| failure.message)
}
pub fn parse_result_detailed(
    provider: &str,
    result: ProcessResult,
) -> Result<AgentResult, CliFailure> {
    let mut collector = StreamCollector::new(provider);
    for line in result.stdout.lines() {
        collector.push(line);
    }
    collector.finish_detailed(result)
}
fn parse_public_result(provider: &str, result: ProcessResult) -> Result<AgentResult, String> {
    if result.cancelled {
        return Err("Agent run cancelled.".into());
    }
    if result.exit_code != 0 {
        return Err(format!(
            "Agent process exited with code {}. No successful result was accepted.",
            result.exit_code
        ));
    }
    let mut answer = AgentResult {
        output: String::new(),
        input_tokens: 0,
        output_tokens: 0,
        cost_usd: None,
    };
    let mut completed = false;
    for line in result.stdout.lines().filter(|s| !s.trim().is_empty()) {
        let value: Value =
            serde_json::from_str(line).map_err(|_| "Agent returned an invalid JSON event.")?;
        match provider {
            "claude" => {
                if value["type"] == "result" {
                    if value["is_error"].as_bool().unwrap_or(false)
                        || value["subtype"].as_str() != Some("success")
                    {
                        return Err(
                            "Claude reported a failed run. No successful result was accepted."
                                .into(),
                        );
                    }
                    answer.output = value["result"]
                        .as_str()
                        .ok_or("Claude result contains no public text.")?
                        .into();
                    answer.input_tokens = value["usage"]["input_tokens"].as_u64().unwrap_or(0);
                    answer.output_tokens = value["usage"]["output_tokens"].as_u64().unwrap_or(0);
                    answer.cost_usd = value["total_cost_usd"].as_f64();
                    completed = true;
                }
            }
            "codex" => match value["type"].as_str() {
                Some("turn.failed" | "error") => {
                    return Err(
                        "Codex reported a failed run. No successful result was accepted.".into(),
                    )
                }
                Some("item.completed") if value["item"]["type"] == "agent_message" => {
                    answer.output = value["item"]["text"]
                        .as_str()
                        .ok_or("Codex message contains no public text.")?
                        .into();
                }
                Some("turn.completed") => {
                    answer.input_tokens = value["usage"]["input_tokens"].as_u64().unwrap_or(0);
                    answer.output_tokens = value["usage"]["output_tokens"].as_u64().unwrap_or(0);
                    completed = true;
                }
                _ => {}
            },
            _ => return Err("Unsupported CLI provider.".into()),
        }
    }
    if !completed || answer.output.trim().is_empty() {
        return Err("Agent exited without a complete public result.".into());
    }
    Ok(answer)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn result(stdout: &str) -> ProcessResult {
        ProcessResult {
            exit_code: 0,
            stdout: stdout.into(),
            stderr: String::new(),
            cancelled: false,
        }
    }
    #[test]
    fn oversized_private_events_are_skipped_but_public_and_unknown_are_not() {
        let mut c = StreamCollector::new("codex");
        c.push_oversized(
            r#"{"type":"item.completed","item":{"type":"command_execution","output":"very long"#,
        );
        c.push(r#"{"type":"item.completed","item":{"type":"agent_message","text":"Done"}}"#);
        c.push(r#"{"type":"turn.completed","usage":{}}"#);
        assert_eq!(c.finish(result("")).unwrap().output, "Done");
        c.push_oversized(
            r#"{"type":"item.completed","item":{"type":"agent_message","text":"very long"#,
        );
        assert!(c.finish(result("")).is_err());
        let mut c = StreamCollector::new("claude");
        c.push_oversized(r#"{"type":"assistant","message":"very long"#);
        c.push(r#"{"type":"result","subtype":"success","is_error":false,"result":"Done"}"#);
        assert!(c.finish(result("")).is_ok());
        c.push_oversized(r#"{"payload":"unknown huge payload"#);
        assert!(c.finish(result("")).is_err());
    }
    #[test]
    fn private_reasoning_and_tool_content_are_never_returned() {
        let text="{\"type\":\"item.completed\",\"item\":{\"type\":\"reasoning\",\"text\":\"PRIVATE\"}}\n{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"Public\"}}\n{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":12,\"output_tokens\":3}}";
        let parsed = parse_result("codex", result(text)).unwrap();
        assert_eq!(parsed.output, "Public");
        assert_eq!(parsed.input_tokens, 12);
    }
    #[test]
    fn claude_error_flag_overrides_success_subtype() {
        assert!(parse_result(
            "claude",
            result(
                r#"{"type":"result","subtype":"success","is_error":true,"result":"not success"}"#
            )
        )
        .is_err());
    }
    #[test]
    fn completion_and_exit_are_both_required() {
        assert!(parse_result(
            "codex",
            result(
                r#"{"type":"item.completed","item":{"type":"agent_message","text":"unfinished"}}"#
            )
        )
        .is_err());
        let mut r = result(r#"{"type":"result","subtype":"success","result":"done"}"#);
        r.exit_code = 1;
        assert!(parse_result("claude", r).is_err());
    }
    #[test]
    fn runtime_allowlist_excludes_provider_and_loader_overrides() {
        for key in [
            "ANTHROPIC_API_KEY",
            "CODEX_API_KEY",
            "OPENAI_API_KEY",
            "LD_PRELOAD",
            "NODE_OPTIONS",
            "PYTHONPATH",
            "AWS_SECRET_ACCESS_KEY",
            "CODEX_HOME",
            "CLAUDE_CONFIG_DIR",
            "XDG_FAKE_SECRET",
        ] {
            assert!(!runtime_key(key), "{key}");
        }
        assert!(runtime_key("SystemRoot"));
        assert!(runtime_key("PATH"));
    }
}

#[cfg(test)]
mod streaming_tests {
    use super::*;
    fn success() -> ProcessResult {
        ProcessResult {
            stdout: "ignored process tail".into(),
            stderr: String::new(),
            exit_code: 0,
            cancelled: false,
        }
    }
    #[test]
    fn large_private_transcript_retains_only_last_public_result() {
        let mut collector = StreamCollector::new("codex");
        let thinking = serde_json::json!({"type":"item.completed", "item":{"type":"reasoning", "text":"PRIVATE".repeat(200)}}).to_string();
        let tool = serde_json::json!({"type":"item.completed", "item":{"type":"command_execution", "aggregated_output":"TOOL".repeat(300)}}).to_string();
        for _ in 0..3000 {
            collector.push(&thinking);
            collector.push(&tool);
        }
        assert!(collector.message.is_none() && collector.completion.is_none());
        collector.push(r#"{"type":"item.completed","item":{"type":"agent_message","text":"old","reasoning":"PRIVATE"}}"#);
        collector.push(r#"{"type":"item.completed","item":{"type":"agent_message","text":"Public","reasoning":"PRIVATE"}}"#);
        collector.push(r#"{"type":"turn.completed","usage":{"input_tokens":12,"output_tokens":4},"reasoning":"PRIVATE"}"#);
        let result = collector.finish(success()).unwrap();
        assert_eq!(result.output, "Public");
        assert_eq!((result.input_tokens, result.output_tokens), (12, 4));
        assert!(!collector.message.unwrap().to_string().contains("PRIVATE"));
    }
    #[test]
    fn failures_invalid_json_and_overflow_cannot_be_evicted() {
        for failure in [r#"{"type":"error"}"#, "invalid", &serde_json::json!({"type":"item.completed","item":{"type":"agent_message","text":"x".repeat(1024*1024+1)}}).to_string()] {
            let mut collector = StreamCollector::new("codex");
            collector.push(failure);
            collector.push(r#"{"type":"item.completed","item":{"type":"agent_message","text":"Public"}}"#);
            collector.push(r#"{"type":"turn.completed"}"#);
            assert!(collector.finish(success()).is_err());
        }
    }
    #[test]
    fn claude_retains_only_public_result_and_sticky_error() {
        let mut collector = StreamCollector::new("claude");
        collector.push(r#"{"type":"result","subtype":"success","result":"Public","usage":{"input_tokens":2},"total_cost_usd":0.01,"reasoning":"PRIVATE"}"#);
        assert_eq!(collector.finish(success()).unwrap().output, "Public");
        assert!(!collector
            .completion
            .as_ref()
            .unwrap()
            .to_string()
            .contains("PRIVATE"));
        collector
            .push(r#"{"type":"result","subtype":"success","is_error":true,"result":"Partial"}"#);
        collector.push(r#"{"type":"result","subtype":"success","result":"Late"}"#);
        assert!(collector.finish(success()).is_err());
    }
    #[cfg(unix)]
    #[test]
    fn supervised_stream_over_two_mib_still_completes() {
        use std::sync::{atomic::AtomicBool, Arc, Mutex};
        let collector = Arc::new(Mutex::new(StreamCollector::new("codex")));
        let sink = collector.clone();
        let worker_started = std::sync::atomic::AtomicBool::new(false);
        let request = Request {
            program: "/usr/bin/python3".into(),
            args: vec!["-c".into(), "import json; [print(json.dumps({'type':'item.completed','item':{'type':'reasoning','text':'PRIVATE'*200}})) for _ in range(3000)]; print(json.dumps({'type':'item.completed','item':{'type':'agent_message','text':'Public'}})); print(json.dumps({'type':'turn.completed','usage':{'output_tokens':3}}))".into()],
            cwd: std::env::temp_dir(), env: BTreeMap::new(), remove_env: vec![], stdin: String::new(), timeout_seconds: 10,
        };
        let result = crate::agent_process::run_with_lines(
            request,
            Arc::new(AtomicBool::new(false)),
            Arc::new(move |stream, line| {
                if matches!(stream, crate::agent_process::Stream::Stdout) {
                    // The test binary prints harness text before the ignored worker entry.
                    // Production workers have no harness and no marker.
                    let line = if let Some((_, line)) = line.split_once('\x1e') {
                        worker_started.store(true, std::sync::atomic::Ordering::Relaxed);
                        line
                    } else if worker_started.load(std::sync::atomic::Ordering::Relaxed) {
                        line
                    } else {
                        return;
                    };
                    sink.lock().unwrap().push(line);
                }
            }),
        )
        .unwrap();
        let public = collector.lock().unwrap().finish(result).unwrap();
        assert_eq!(public.output, "Public");
        assert_eq!(public.output_tokens, 3);
    }
}

#[cfg(test)]
mod quota_tests {
    use super::*;
    fn process(code: i32) -> ProcessResult {
        ProcessResult {
            exit_code: code,
            stdout: String::new(),
            stderr: "usage_limit_reached PRIVATE_KEY should never be inspected".into(),
            cancelled: false,
        }
    }
    fn classify(provider: &str, line: &str) -> CliFailure {
        let mut c = StreamCollector::new(provider);
        c.push(line);
        c.finish_detailed(process(1)).unwrap_err()
    }
    #[test]
    fn quota_requires_a_provider_error_not_model_words_or_review_verdict() {
        for provider in ["codex", "claude"] {
            let mut c = StreamCollector::new(provider);
            if provider == "codex" {
                c.push(r#"{"type":"item.completed","item":{"type":"agent_message","text":"You've hit your usage limit. AX_REVIEW_FAIL","code":"insufficient_quota"}}"#);
                c.push(r#"{"type":"turn.completed","usage":{}}"#);
            } else {
                c.push(r#"{"type":"result","subtype":"success","is_error":false,"result":"You've hit your limit · resets 8pm. AX_REVIEW_FAIL","error":{"code":"insufficient_quota"}}"#);
            }
            assert!(c.finish_detailed(process(0)).is_ok());
            assert_eq!(
                c.finish_detailed(process(1)).unwrap_err().kind,
                FailureKind::Other
            );
        }
    }
    #[test]
    fn explicit_codes_statuses_and_provider_error_sentences_classify_quota() {
        for line in [
            r#"{"type":"turn.failed","error":{"code":"usage_limit_reached","message":"PRIVATE_KEY"}}"#,
            r#"{"type":"error","status":429,"message":"PRIVATE_KEY"}"#,
            r#"{"type":"error","message":"You’ve hit your usage limit. Try again later."}"#,
            r#"{"type":"error","message":"Quota exceeded. Check your plan and billing details."}"#,
        ] {
            let e = classify("codex", line);
            assert_eq!(e.kind, FailureKind::Quota);
            assert!(!e.message.contains("PRIVATE_KEY"));
        }
        for line in [
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"You've hit your limit · resets 8pm (Asia/Manila)"}"#,
            r#"{"type":"result","subtype":"success","is_error":true,"error":{"type":"rate_limit_error"},"result":"PRIVATE_KEY"}"#,
            r#"{"type":"result","subtype":"success","is_error":true,"result":"API Error: 429 private provider details"}"#,
        ] {
            let e = classify("claude", line);
            assert_eq!(e.kind, FailureKind::Quota);
            assert!(!e.message.contains("PRIVATE_KEY"));
        }
    }
    #[test]
    fn context_turn_budget_and_generic_limit_errors_never_trigger_fallback() {
        for line in [
            r#"{"type":"result","subtype":"error_max_turns","is_error":true,"error":{"code":"usage_limit_reached"},"result":"You've hit your limit · resets 8pm"}"#,
            r#"{"type":"result","subtype":"error_max_budget_usd","is_error":true,"result":"maximum budget limit"}"#,
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"API Error: 400 maximum context token limit exceeded"}"#,
            r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"The maximum number of tokens was exceeded"}"#,
        ] {
            assert_eq!(classify("claude", line).kind, FailureKind::Other);
        }
        for line in [
            r#"{"type":"error","error":{"code":"context_length_exceeded","status":429}}"#,
            r#"{"type":"error","message":"exceeded retry limit, last status: 500"}"#,
            r#"{"type":"error","message":"Model wrote: You've hit your usage limit."}"#,
        ] {
            assert_eq!(classify("codex", line).kind, FailureKind::Other);
        }
    }
    #[test]
    fn sticky_failure_cannot_be_replaced_by_success_or_private_traffic() {
        let mut c = StreamCollector::new("codex");
        c.push(r#"{"type":"turn.failed","error":{"code":"usage_limit_reached"}}"#);
        for _ in 0..100 {
            c.push(r#"{"type":"item.completed","item":{"type":"reasoning","text":"PRIVATE"}}"#);
        }
        c.push(r#"{"type":"item.completed","item":{"type":"agent_message","text":"Done"}}"#);
        c.push(r#"{"type":"turn.completed"}"#);
        assert_eq!(
            c.finish_detailed(process(0)).unwrap_err().kind,
            FailureKind::Quota
        );
        c.push("not JSON quota_exceeded");
        assert_eq!(
            c.finish_detailed(process(0)).unwrap_err().kind,
            FailureKind::Other
        );
        let mut cancelled = process(1);
        cancelled.cancelled = true;
        assert_eq!(
            c.finish_detailed(cancelled).unwrap_err().kind,
            FailureKind::Other
        );
    }
    #[test]
    fn claude_informational_limits_and_recovered_hints_do_not_fail_a_run() {
        let mut c = StreamCollector::new("claude");
        c.push(r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed_warning","utilization":0.99}}"#);
        assert_eq!(
            c.finish_detailed(process(1)).unwrap_err().kind,
            FailureKind::Other
        );
        c.push(r#"{"type":"assistant","parent_tool_use_id":null,"error":"rate_limit","message":{"content":[{"type":"thinking","thinking":"PRIVATE"}]}}"#);
        assert_eq!(
            c.finish_detailed(process(1)).unwrap_err().kind,
            FailureKind::Quota
        );
        assert!(c.public_text().is_none());
        c.push(r#"{"type":"assistant","parent_tool_use_id":null,"message":{"content":[]}}"#);
        assert_eq!(
            c.finish_detailed(process(1)).unwrap_err().kind,
            FailureKind::Other
        );
        c.push(r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","errorCode":"credits_required"}}"#);
        assert_eq!(
            c.finish_detailed(process(1)).unwrap_err().kind,
            FailureKind::Quota
        );
        c.push(r#"{"type":"result","subtype":"success","is_error":false,"result":"Recovered"}"#);
        assert_eq!(c.finish_detailed(process(0)).unwrap().output, "Recovered");
        assert_eq!(
            c.finish_detailed(process(1)).unwrap_err().kind,
            FailureKind::Other
        );
    }
    #[test]
    fn error_result_text_and_stderr_are_not_retained_as_public_output() {
        let mut c = StreamCollector::new("claude");
        c.push(r#"{"type":"result","subtype":"success","is_error":true,"result":"PRIVATE_KEY"}"#);
        assert!(c.public_text().is_none());
        assert_eq!(
            c.finish_detailed(process(1)).unwrap_err().kind,
            FailureKind::Other
        );
        let c = StreamCollector::new("codex");
        assert_eq!(
            c.finish_detailed(process(1)).unwrap_err().kind,
            FailureKind::Other
        );
    }
}

#[cfg(test)]
#[test]
fn partial_claude_reply_excludes_nested_tools_thinking_and_errors() {
    let mut c = StreamCollector::new("claude");
    c.push(r#"{"type":"assistant","message":{"type":"message","model":"test","role":"assistant","content":[{"type":"text","text":"partial reply"},{"type":"thinking","thinking":"private"}]}}"#);
    for field in [
        r#""agent_id":"child""#,
        r#""error":"rate_limit""#,
        r#""parent_tool_use_id":"tool""#,
    ] {
        c.push(&format!(r#"{{"type":"assistant",{},"message":{{"type":"message","model":"test","role":"assistant","content":[{{"type":"text","text":"hidden"}}]}}}}"#,field));
    }
    assert_eq!(c.public_text(), Some("partial reply"));
}
