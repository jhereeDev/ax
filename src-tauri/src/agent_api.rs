//! Bounded direct-provider agent loop. Only guarded file tools; never a shell.
use crate::{
    agent_accounts::Account,
    agent_cli::{provider_error_kind, FailureKind},
    services,
    workspace::Workspace,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    io::Read,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
const MAX_BODY: usize = 2 * 1024 * 1024;
const MAX_CONTEXT: usize = 256 * 1024;
#[derive(Serialize)]
pub struct ApiResult {
    pub output: String,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub tool_events: Vec<String>,
}
fn check(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Acquire) {
        Err("Run cancelled".into())
    } else {
        Ok(())
    }
}
fn endpoint(a: &Account) -> Result<url::Url, String> {
    let default = match a.provider.as_str() {
        "openai" => "https://api.openai.com/v1",
        "anthropic" => "https://api.anthropic.com/v1",
        "openai-compatible" => a
            .endpoint
            .as_deref()
            .ok_or("Compatible provider requires endpoint")?,
        _ => return Err("Not an API account".into()),
    };
    let mut u = url::Url::parse(a.endpoint.as_deref().unwrap_or(default))
        .map_err(|_| "Invalid API endpoint")?;
    let local = u.host_str().is_some_and(|h| {
        h == "localhost"
            || h == "[::1]"
            || h.parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if !(u.scheme() == "https" || (u.scheme() == "http" && local))
        || u.host_str().is_none()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return Err("Invalid API endpoint".into());
    }
    let leaf = if a.provider == "anthropic" {
        "messages"
    } else {
        "chat/completions"
    };
    let base = u.path().trim_end_matches('/');
    let path = if base.ends_with(leaf) {
        base.to_string()
    } else if base.is_empty() {
        format!("/v1/{leaf}")
    } else {
        format!("{base}/{leaf}")
    };
    u.set_path(&path);
    Ok(u)
}
fn definitions(write: bool, anthropic: bool) -> Vec<Value> {
    let mut entries = vec![
        (
            "list_files",
            "List a relative folder",
            json!({"path":{"type":"string"}}),
            vec!["path"],
        ),
        (
            "read_file",
            "Read UTF-8 file, optionally a 1-based inclusive line range (maximum 1000 lines per range)",
            json!({"path":{"type":"string"},"start_line":{"type":"integer","minimum":1},"end_line":{"type":"integer","minimum":1}}),
            vec!["path"],
        ),
        (
            "search_files",
            "Literal workspace text search",
            json!({"query":{"type":"string"}}),
            vec!["query"],
        ),
    ];
    if write {
        entries.extend([("write_file","Replace existing file only if expected matches its current text",json!({"path":{"type":"string"},"expected":{"type":"string"},"text":{"type":"string"}}),vec!["path","expected","text"]),("create_file","Create a new UTF-8 file; refuses existing paths",json!({"path":{"type":"string"},"text":{"type":"string"}}),vec!["path","text"])]);
    }
    entries.into_iter().map(|(name,description,properties,required)|{let schema=json!({"type":"object","properties":properties,"required":required,"additionalProperties":false});if anthropic{json!({"name":name,"description":description,"input_schema":schema})}else{json!({"type":"function","function":{"name":name,"description":description,"parameters":schema}})}}).collect()
}
fn argument<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    args.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("Missing {key}"))
}
fn text_ok(text: &str) -> Result<(), String> {
    let without = text.replace("\r\n", "");
    if text.contains('\0')
        || without.contains('\r')
        || (text.contains("\r\n") && without.contains('\n'))
    {
        return Err("Binary or mixed newline content is not supported".into());
    }
    if text.len() > MAX_CONTEXT {
        return Err("Tool text exceeds limit".into());
    }
    Ok(())
}
fn tool(
    ws: &Workspace,
    name: &str,
    args: &Value,
    write: bool,
    cancel: &AtomicBool,
) -> Result<Value, String> {
    check(cancel)?;
    match name {
        "list_files" => serde_json::to_value(ws.list(argument(args, "path")?)?)
            .map_err(|_| "Cannot encode listing".into()),
        "read_file" => {
            let text = ws.read(argument(args, "path")?)?;
            if args.get("start_line").is_none() && args.get("end_line").is_none() {
                return Ok(json!({"text":text}));
            }
            let start = args
                .get("start_line")
                .map(|v| v.as_u64().filter(|n| *n > 0).ok_or("Invalid start_line"))
                .transpose()?
                .unwrap_or(1);
            let end = args
                .get("end_line")
                .map(|v| v.as_u64().filter(|n| *n > 0).ok_or("Invalid end_line"))
                .transpose()?
                .unwrap_or(start.saturating_add(199));
            if end < start || end - start >= 1000 {
                return Err("Line range must contain 1 to 1000 lines".into());
            }
            let lines: Vec<&str> = text.split_inclusive('\n').collect();
            if start > lines.len() as u64 {
                return Err("start_line is past end of file".into());
            }
            let last = (end as usize).min(lines.len());
            let selected = lines[start as usize - 1..last].concat();
            if selected.len() > 48 * 1024 {
                return Err("Selected lines exceed 48 KiB; request fewer lines".into());
            }
            Ok(
                json!({"text":selected,"start_line":start,"end_line":last,"total_lines":lines.len()}),
            )
        }
        "search_files" => serde_json::to_value(services::search(ws, argument(args, "query")?)?)
            .map_err(|_| "Cannot encode search".into()),
        "write_file" | "create_file" => {
            if !write {
                return Err("This role has read-only access".into());
            }
            let path = argument(args, "path")?;
            let text = argument(args, "text")?;
            text_ok(text)?;
            check(cancel)?;
            if name == "create_file" {
                services::create(ws, path, false)?;
                check(cancel)?;
                let warning = ws.save(path, "", text)?;
                Ok(json!({"saved":true,"warning":warning}))
            } else {
                let expected = argument(args, "expected")?;
                text_ok(expected)?;
                let warning = ws.save(path, expected, text)?;
                Ok(json!({"saved":true,"warning":warning}))
            }
        }
        _ => Err("Unsupported tool".into()),
    }
}
#[derive(Serialize)]
pub struct ApiFailure {
    pub message: String,
    pub kind: FailureKind,
    pub partial: ApiResult,
}
pub fn run(
    account: &Account,
    key: &str,
    workspace: &Path,
    prompt: &str,
    write: bool,
    max_turns: u32,
    max_output_tokens: u32,
    cancel: Arc<AtomicBool>,
) -> Result<ApiResult, String> {
    run_detailed(
        account,
        key,
        workspace,
        prompt,
        write,
        max_turns,
        max_output_tokens,
        cancel,
    )
    .map_err(|failure| failure.message)
}
pub fn run_detailed(
    account: &Account,
    key: &str,
    workspace: &Path,
    prompt: &str,
    write: bool,
    max_turns: u32,
    max_output_tokens: u32,
    cancel: Arc<AtomicBool>,
) -> Result<ApiResult, ApiFailure> {
    let mut result = ApiResult {
        output: String::new(),
        input_tokens: 0,
        output_tokens: 0,
        tool_events: vec![],
    };
    let mut kind = FailureKind::Other;
    match run_inner(
        account,
        key,
        workspace,
        prompt,
        write,
        max_turns,
        max_output_tokens,
        cancel,
        &mut result,
        &mut kind,
    ) {
        Ok(()) => Ok(result),
        Err(message) => Err(ApiFailure {
            message,
            kind,
            partial: result,
        }),
    }
}
fn run_inner(
    account: &Account,
    key: &str,
    workspace: &Path,
    prompt: &str,
    write: bool,
    max_turns: u32,
    max_output_tokens: u32,
    cancel: Arc<AtomicBool>,
    result: &mut ApiResult,
    failure_kind: &mut FailureKind,
) -> Result<(), String> {
    check(&cancel)?;
    if account.model.trim().is_empty()
        || account.model.len() > 256
        || account.model.chars().any(char::is_control)
        || !(1..=32).contains(&max_turns)
        || !(1..=32768).contains(&max_output_tokens)
        || prompt.len() > MAX_CONTEXT
        || key.is_empty()
        || key.len() > 16384
        || key.chars().any(char::is_control)
    {
        return Err("Invalid API run configuration".into());
    }
    let ws = Workspace::open(workspace.to_str().ok_or("Workspace path is not UTF-8")?)?;
    let url = endpoint(account)?;
    let anthropic = account.provider == "anthropic";
    let client = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10))
        .build()
        .map_err(|_| "Cannot initialize API client")?;
    let mut messages = vec![json!({"role":"user","content":prompt})];
    let started = Instant::now();
    for turn in 0..max_turns {
        check(&cancel)?;
        if started.elapsed() > Duration::from_secs(300) {
            return Err("API run time limit reached".into());
        }
        let mut body =
            json!({"model":account.model,"messages":messages,"tools":definitions(write,anthropic)});
        body[if account.provider == "openai" {
            "max_completion_tokens"
        } else {
            "max_tokens"
        }] = json!(max_output_tokens);
        let bytes = serde_json::to_vec(&body).map_err(|_| "Cannot encode API request")?;
        if bytes.len() > MAX_CONTEXT {
            return Err("API conversation reached its size limit".into());
        }
        let mut request = client
            .post(url.clone())
            .header("content-type", "application/json")
            .body(bytes);
        if anthropic {
            request = request
                .header("x-api-key", key)
                .header("anthropic-version", "2023-06-01");
        } else {
            request = request.bearer_auth(key);
        }
        let response = request
            .send()
            .map_err(|_| "API request failed or timed out")?;
        check(&cancel)?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            // Parse only a bounded error envelope. Never retain or expose its body/message.
            let mut body = Vec::new();
            let read = response.take(65537).read_to_end(&mut body);
            let envelope = if read.is_ok() && body.len() <= 65536 {
                serde_json::from_slice::<Value>(&body).ok()
            } else {
                None
            };
            let error = envelope
                .as_ref()
                .map(|v| &v["error"])
                .unwrap_or(&Value::Null);
            check(&cancel)?;
            *failure_kind = provider_error_kind(error, Some(status));
            return Err(format!("API returned HTTP {status}"));
        }
        if response
            .content_length()
            .is_some_and(|n| n > MAX_BODY as u64)
        {
            return Err("API response exceeds size limit".into());
        }
        let mut bytes = Vec::new();
        response
            .take(MAX_BODY as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| "Cannot read API response")?;
        check(&cancel)?;
        if bytes.len() > MAX_BODY {
            return Err("API response exceeds size limit".into());
        }
        let response: Value =
            serde_json::from_slice(&bytes).map_err(|_| "Invalid API JSON response")?;
        let usage = &response["usage"];
        result.input_tokens = result.input_tokens.saturating_add(
            usage[if anthropic {
                "input_tokens"
            } else {
                "prompt_tokens"
            }]
            .as_u64()
            .unwrap_or(0),
        );
        result.output_tokens = result.output_tokens.saturating_add(
            usage[if anthropic {
                "output_tokens"
            } else {
                "completion_tokens"
            }]
            .as_u64()
            .unwrap_or(0),
        );
        let mut calls: Vec<(String, String, Value)> = vec![];
        let mut text = String::new();
        if anthropic {
            let content = response["content"]
                .as_array()
                .ok_or("Missing API content")?;
            let mut safe = vec![];
            for block in content {
                match block["type"].as_str() {
                    Some("text") => {
                        if let Some(t) = block["text"].as_str() {
                            text.push_str(t);
                            safe.push(json!({"type":"text","text":t}));
                        }
                    }
                    Some("tool_use") => {
                        let id = argument(block, "id")?.to_string();
                        let name = argument(block, "name")?.to_string();
                        let input = block["input"].clone();
                        safe.push(json!({"type":"tool_use","id":id,"name":name,"input":input}));
                        calls.push((id, name, input));
                    }
                    _ => {}
                }
            }
            messages.push(json!({"role":"assistant","content":safe}));
        } else {
            let message = &response["choices"][0]["message"];
            if !message.is_object() {
                return Err("Missing API message".into());
            }
            text = message["content"].as_str().unwrap_or("").into();
            let mut safe_calls = vec![];
            if let Some(tools) = message["tool_calls"].as_array() {
                for call in tools {
                    let id = argument(call, "id")?.to_string();
                    let name = argument(&call["function"], "name")?.to_string();
                    let args = argument(&call["function"], "arguments")?;
                    let input = serde_json::from_str(args).map_err(|_| "Invalid tool arguments")?;
                    safe_calls.push(json!({"id":id,"type":"function","function":{"name":name,"arguments":args}}));
                    calls.push((id, name, input));
                }
            }
            let mut safe = json!({"role":"assistant","content":text});
            if !safe_calls.is_empty() {
                safe["tool_calls"] = json!(safe_calls);
            }
            messages.push(safe);
        }
        if calls.len() > 16 {
            return Err("API returned too many tool calls".into());
        }
        result.output = text.clone();
        if calls.is_empty() {
            let complete = if anthropic {
                response["stop_reason"].as_str() == Some("end_turn")
            } else {
                response["choices"][0]["finish_reason"].as_str() == Some("stop")
            };
            if !complete {
                return Err("API response did not complete; truncated or interrupted output is not a successful result".into());
            }
            if text.is_empty() {
                return Err("API returned no final text".into());
            }
            result.output = text;
            return Ok(());
        }
        if turn + 1 == max_turns {
            return Err("API turn limit reached before tools completed".into());
        }
        let mut anthropic_results = vec![];
        for (id, name, args) in calls {
            check(&cancel)?;
            let outcome = tool(&ws, &name, &args, write, &cancel);
            check(&cancel)?;
            let ok = outcome.is_ok();
            let event_name = match name.as_str() {
                "list_files" | "read_file" | "search_files" | "write_file" | "create_file" => {
                    name.as_str()
                }
                _ => "unsupported",
            };
            result.tool_events.push(format!(
                "{event_name}: {}",
                if ok { "completed" } else { "failed" }
            ));
            let value = match outcome {
                Ok(v) => v,
                Err(e) => json!({"error":e}),
            };
            let mut content = value.to_string();
            if content.len() > 64 * 1024 {
                content =
                    json!({"error":"Tool result exceeds 64 KiB; choose a smaller file or query"})
                        .to_string();
            }
            if anthropic {
                anthropic_results.push(
                    json!({"type":"tool_result","tool_use_id":id,"content":content,"is_error":!ok}),
                );
            } else {
                messages.push(json!({"role":"tool","tool_call_id":id,"content":content}));
            }
        }
        if anthropic {
            messages.push(json!({"role":"user","content":anthropic_results}));
        }
    }
    Err("API turn limit reached".into())
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };
    fn server(replies: Vec<(u16, String)>) -> (String, thread::JoinHandle<Vec<Value>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let handle = thread::spawn(move || {
            let mut requests = vec![];
            for (status, body) in replies {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut reader = BufReader::new(socket.try_clone().unwrap());
                let mut length = 0;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" {
                        break;
                    }
                    if line.to_lowercase().starts_with("content-length:") {
                        length = line.split(':').nth(1).unwrap().trim().parse().unwrap();
                    }
                }
                let mut data = vec![0; length];
                reader.read_exact(&mut data).unwrap();
                requests.push(serde_json::from_slice(&data).unwrap());
                write!(socket,"HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
            }
            requests
        });
        (url, handle)
    }
    fn account(endpoint: String) -> Account {
        Account {
            id: "test".into(),
            name: "Test".into(),
            provider: "openai-compatible".into(),
            model: "fake".into(),
            endpoint: Some(endpoint),
            auth_mode: "api-key".into(),
            env_key: None,
            config_dir: None,
            runtime: "native".into(),
        }
    }
    fn fixture() -> std::path::PathBuf {
        static SERIAL: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "lean-api-test-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("a.txt"), "old").unwrap();
        path
    }
    fn final_response() -> String {
        json!({"choices":[{"finish_reason":"stop","message":{"content":"done","reasoning_content":"never expose"}}],"usage":{"prompt_tokens":2,"completion_tokens":3}}).to_string()
    }
    fn write_call(expected: &str) -> String {
        json!({"choices":[{"message":{"content":null,"tool_calls":[{"id":"call1","function":{"name":"write_file","arguments":json!({"path":"a.txt","expected":expected,"text":"new"}).to_string()}}]}}]}).to_string()
    }
    #[test]
    fn truncated_provider_text_is_not_success() {
        for anthropic in [false, true] {
            let path = fixture();
            let body = if anthropic {
                json!({"stop_reason":"max_tokens","content":[{"type":"text","text":"looks complete"}]})
            } else {
                json!({"choices":[{"finish_reason":"length","message":{"content":"looks complete"}}]})
            };
            let (url, server) = server(vec![(200, body.to_string())]);
            let mut a = account(url);
            if anthropic {
                a.provider = "anthropic".into();
            }
            let err = run(
                &a,
                "fake",
                &path,
                "review",
                false,
                2,
                100,
                Arc::new(AtomicBool::new(false)),
            )
            .err()
            .unwrap();
            assert!(err.contains("did not complete"));
            server.join().unwrap();
            std::fs::remove_dir_all(path).unwrap();
        }
    }
    #[test]
    fn failed_run_retains_usage_and_completed_tool_events() {
        let path = fixture();
        let first: Value = serde_json::from_str(&write_call("old")).unwrap();
        let mut first = first;
        first["usage"] = json!({"prompt_tokens":12,"completion_tokens":4});
        let (url, server) = server(vec![
            (200, first.to_string()),
            (401, "private error body".into()),
        ]);
        let failure = run_detailed(
            &account(url),
            "fake",
            &path,
            "edit",
            true,
            3,
            100,
            Arc::new(AtomicBool::new(false)),
        )
        .err()
        .unwrap();
        assert_eq!(failure.partial.input_tokens, 12);
        assert_eq!(failure.partial.output_tokens, 4);
        assert_eq!(failure.partial.tool_events, vec!["write_file: completed"]);
        assert!(!failure.message.contains("private error body"));
        server.join().unwrap();
        std::fs::remove_dir_all(path).unwrap();
    }
    #[test]
    fn large_file_can_be_read_in_line_ranges() {
        let path = fixture();
        std::fs::write(path.join("large.txt"), "line text\n".repeat(10000)).unwrap();
        let ws = Workspace::open(path.to_str().unwrap()).unwrap();
        let value = tool(
            &ws,
            "read_file",
            &json!({"path":"large.txt","start_line":100,"end_line":102}),
            false,
            &AtomicBool::new(false),
        )
        .unwrap();
        assert_eq!(value["text"], "line text\nline text\nline text\n");
        assert_eq!(value["total_lines"], 10000);
        assert!(tool(
            &ws,
            "read_file",
            &json!({"path":"large.txt","start_line":0}),
            false,
            &AtomicBool::new(false)
        )
        .is_err());
        std::fs::remove_dir_all(path).unwrap();
    }
    #[test]
    fn multi_turn_write_and_usage() {
        let path = fixture();
        let (url, server) = server(vec![(200, write_call("old")), (200, final_response())]);
        let result = run(
            &account(url),
            "fake-key",
            &path,
            "edit",
            true,
            3,
            100,
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        assert_eq!(result.output, "done");
        assert_eq!(result.input_tokens, 2);
        assert_eq!(result.output_tokens, 3);
        assert_eq!(std::fs::read_to_string(path.join("a.txt")).unwrap(), "new");
        assert_eq!(result.tool_events, vec!["write_file: completed"]);
        let requests = server.join().unwrap();
        assert!(requests[1]["messages"].to_string().contains("saved"));
        assert!(!requests[1].to_string().contains("fake-key"));
        std::fs::remove_dir_all(path).unwrap();
    }
    #[test]
    fn readonly_and_expected_guard() {
        for (write, expected) in [(false, "old"), (true, "stale")] {
            let path = fixture();
            let (url, server) = server(vec![(200, write_call(expected)), (200, final_response())]);
            let result = run(
                &account(url),
                "fake-key",
                &path,
                "edit",
                write,
                3,
                100,
                Arc::new(AtomicBool::new(false)),
            )
            .unwrap();
            assert_eq!(std::fs::read_to_string(path.join("a.txt")).unwrap(), "old");
            assert_eq!(result.tool_events, vec!["write_file: failed"]);
            server.join().unwrap();
            std::fs::remove_dir_all(path).unwrap();
        }
    }
    #[test]
    fn cancelled_after_http_never_writes() {
        let path = fixture();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let cancel = Arc::new(AtomicBool::new(false));
        let server_cancel = cancel.clone();
        let handle = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(socket.try_clone().unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if line == "\r\n" {
                    break;
                }
                if line.to_lowercase().starts_with("content-length:") {
                    length = line.split(':').nth(1).unwrap().trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            server_cancel.store(true, Ordering::Release);
            let body = write_call("old");
            let _ = write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        });
        assert_eq!(
            run(&account(url), "fake", &path, "edit", true, 3, 100, cancel)
                .err()
                .unwrap(),
            "Run cancelled"
        );
        handle.join().unwrap();
        assert_eq!(std::fs::read_to_string(path.join("a.txt")).unwrap(), "old");
        std::fs::remove_dir_all(path).unwrap();
    }
    #[test]
    fn cancelled_never_connects() {
        let path = fixture();
        assert_eq!(
            run(
                &account("http://127.0.0.1:1".into()),
                "fake",
                &path,
                "edit",
                true,
                3,
                100,
                Arc::new(AtomicBool::new(true))
            )
            .err()
            .unwrap(),
            "Run cancelled"
        );
        std::fs::remove_dir_all(path).unwrap();
    }
    #[test]
    fn status_and_size_errors_exclude_body() {
        for (status, body, expected) in [
            (401, "secret-provider-body".into(), "HTTP 401"),
            (200, "x".repeat(MAX_BODY + 1), "size limit"),
        ] {
            let path = fixture();
            let (url, server) = server(vec![(status, body)]);
            let error = run(
                &account(url),
                "fake-key",
                &path,
                "edit",
                true,
                3,
                100,
                Arc::new(AtomicBool::new(false)),
            )
            .err()
            .unwrap();
            assert!(error.contains(expected));
            assert!(!error.contains("secret-provider-body"));
            assert!(!error.contains("fake-key"));
            let _ = server.join();
            std::fs::remove_dir_all(path).unwrap();
        }
    }
    #[test]
    fn anthropic_tools_ignore_thinking() {
        let path = fixture();
        let first=json!({"content":[{"type":"thinking","thinking":"never expose"},{"type":"tool_use","id":"a","name":"read_file","input":{"path":"a.txt"}}]}).to_string();
        let last=json!({"stop_reason":"end_turn","content":[{"type":"text","text":"done"}],"usage":{"input_tokens":4,"output_tokens":2}}).to_string();
        let (url, server) = server(vec![(200, first), (200, last)]);
        let mut a = account(url);
        a.provider = "anthropic".into();
        let result = run(
            &a,
            "fake-key",
            &path,
            "read",
            false,
            3,
            100,
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        assert_eq!(result.output, "done");
        assert_eq!(result.input_tokens, 4);
        let requests = server.join().unwrap();
        assert!(!requests[1].to_string().contains("never expose"));
        assert!(requests[1]["messages"].to_string().contains("tool_result"));
        std::fs::remove_dir_all(path).unwrap();
    }
    #[test]
    fn typed_http_quota_uses_status_or_error_code_never_error_message() {
        for (status, body, kind) in [
            (
                429,
                json!({"error":{"type":"rate_limit_error","message":"PRIVATE_KEY"}}),
                FailureKind::Quota,
            ),
            (
                403,
                json!({"error":{"code":"insufficient_quota","message":"PRIVATE_KEY"}}),
                FailureKind::Quota,
            ),
            (
                400,
                json!({"error":{"code":"context_length_exceeded","message":"quota exceeded maximum token limit"}}),
                FailureKind::Other,
            ),
            (
                400,
                json!({"error":{"type":"invalid_request_error","message":"usage_limit_reached"}}),
                FailureKind::Other,
            ),
            (
                401,
                json!({"error":{"message":"You've hit your usage limit. PRIVATE_KEY"}}),
                FailureKind::Other,
            ),
        ] {
            let path = fixture();
            let (url, server) = server(vec![(status, body.to_string())]);
            let failure = run_detailed(
                &account(url),
                "fixture-key",
                &path,
                "test",
                false,
                1,
                100,
                Arc::new(AtomicBool::new(false)),
            )
            .err()
            .unwrap();
            assert_eq!(failure.kind, kind);
            assert!(failure.message.contains(&format!("HTTP {status}")));
            let encoded = serde_json::to_string(&failure).unwrap();
            assert!(!encoded.contains("PRIVATE_KEY"));
            assert!(!encoded.contains("fixture-key"));
            server.join().unwrap();
            std::fs::remove_dir_all(path).unwrap();
        }
    }
    #[test]
    fn successful_model_text_mentioning_quota_is_not_an_api_failure() {
        let path = fixture();
        let body = json!({"choices":[{"finish_reason":"stop","message":{"content":"usage_limit_reached AX_REVIEW_FAIL"}}]});
        let (url, server) = server(vec![(200, body.to_string())]);
        let result = run_detailed(
            &account(url),
            "fixture-key",
            &path,
            "test",
            false,
            1,
            100,
            Arc::new(AtomicBool::new(false)),
        )
        .ok()
        .unwrap();
        assert_eq!(result.output, "usage_limit_reached AX_REVIEW_FAIL");
        server.join().unwrap();
        std::fs::remove_dir_all(path).unwrap();
    }
}
