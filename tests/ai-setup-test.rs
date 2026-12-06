// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! R98 Phase 2: `dsc ai secret create`, `ai llm create --preset`, `ai llm
//! update --preset` and `ai llm default` against a stateful mock of the
//! Discourse AI admin API, shaped from the koloki-demo capture of 2026-12-06.
//! Canaries prove that keys never reach output and that a model switch never
//! sends the endpoint, secret or provider parameters.

mod common;
use common::*;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

const KEY: &str = "sk-piped-key-canary";

#[derive(Default)]
struct AiMock {
    llms: Vec<Value>,
    secrets: Vec<Value>,
    default_llm: String,
    /// Every non-GET request as (method, path, body).
    writes: Vec<(String, String, String)>,
    gets: Vec<String>,
}

fn mock_with_sol() -> AiMock {
    AiMock {
        llms: vec![json!({
            "id": 4, "display_name": "GPT-5.6 Sol", "name": "gpt-5.6-sol", "provider": "open_ai",
            "url": "https://custom.example.test/v1/chat/completions", "api_key": "stored-key-canary",
            "max_prompt_tokens": 1050000, "max_output_tokens": 128000, "ai_secret_id": 1
        })],
        secrets: vec![json!({"id": 1, "name": "openai", "secret": "********", "used_by": []})],
        ..Default::default()
    }
}

fn catalogue_meta() -> Value {
    json!({
        "presets": [
            {"id": "open_ai", "provider": "open_ai", "tokenizer": "DiscourseAi::Tokenizer::OpenAiTokenizer",
             "endpoint": "https://api.openai.com/v1/chat/completions",
             "models": [
                {"name": "gpt-5.6-sol", "display_name": "GPT-5.6 Sol", "tokens": 1050000,
                 "max_output_tokens": 128000, "input_cost": 5.0, "output_cost": 30.0, "vision_enabled": true},
                {"name": "gpt-6.1-sol", "display_name": "GPT-6.1 Sol", "tokens": 2000000,
                 "max_output_tokens": 256000, "input_cost": 6.0, "output_cost": 36.0}]},
            {"id": "anthropic", "provider": "anthropic", "endpoint": "https://api.anthropic.com/v1/messages",
             "models": [{"name": "claude-opus-5", "display_name": "Claude Opus 5"}]}
        ],
        "provider_params": {"open_ai": {
            "organization": "text",
            "reasoning_effort": {"type": "enum", "values": ["default", "high"], "default": "default"}}},
        "ai_secrets": [{"id": 1, "name": "openai", "secret": "meta-secret-canary"}]
    })
}

fn start_mock(state: AiMock) -> (String, Arc<Mutex<AiMock>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
    let address = listener.local_addr().expect("mock address");
    let state = Arc::new(Mutex::new(state));
    let thread_state = Arc::clone(&state);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            handle(stream, &thread_state);
        }
    });
    (format!("http://{address}"), state)
}

fn handle(mut stream: TcpStream, state: &Mutex<AiMock>) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).expect("read body");
    let body = String::from_utf8_lossy(&body).into_owned();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();

    let mut state = state.lock().expect("state");
    if method == "GET" {
        state.gets.push(path.clone());
    } else {
        state
            .writes
            .push((method.clone(), path.clone(), body.clone()));
    }
    let (status, response) = match (method.as_str(), path.as_str()) {
        ("GET", "/admin/site_settings.json") => (
            "200 OK",
            json!({"site_settings": [{"setting": "ai_default_llm_model", "value": state.default_llm}]}),
        ),
        ("PUT", "/admin/site_settings/ai_default_llm_model.json") => {
            state.default_llm = body
                .strip_prefix("ai_default_llm_model=")
                .unwrap_or_default()
                .to_string();
            ("200 OK", json!({}))
        }
        ("GET", "/admin/plugins/discourse-ai/ai-llms.json") => (
            "200 OK",
            json!({"ai_llms": state.llms, "meta": catalogue_meta()}),
        ),
        ("POST", "/admin/plugins/discourse-ai/ai-llms.json") => {
            let request: Value = serde_json::from_str(&body).expect("LLM JSON");
            let mut llm = request["ai_llm"].clone();
            llm["id"] = json!(10 + state.llms.len());
            llm["api_key"] = json!("created-key-canary");
            state.llms.push(llm.clone());
            ("201 Created", json!({ "ai_llm": llm }))
        }
        ("PUT", p) if p.starts_with("/admin/plugins/discourse-ai/ai-llms/") => {
            let id: i64 = p
                .trim_start_matches("/admin/plugins/discourse-ai/ai-llms/")
                .trim_end_matches(".json")
                .parse()
                .expect("LLM id");
            let request: Value = serde_json::from_str(&body).expect("LLM JSON");
            let llm = state
                .llms
                .iter_mut()
                .find(|llm| llm["id"] == id)
                .expect("existing LLM");
            for (key, value) in request["ai_llm"].as_object().expect("fields") {
                llm[key] = value.clone();
            }
            ("200 OK", json!({ "ai_llm": llm.clone() }))
        }
        ("GET", "/admin/plugins/discourse-ai/ai-secrets.json") => {
            ("200 OK", json!({ "ai_secrets": state.secrets }))
        }
        ("POST", "/admin/plugins/discourse-ai/ai-secrets.json") => {
            let request: Value = serde_json::from_str(&body).expect("secret JSON");
            let id = 1 + state.secrets.len();
            let secret = json!({"id": id, "name": request["ai_secret"]["name"],
                                "secret": "********", "used_by": []});
            state.secrets.push(secret.clone());
            ("201 Created", json!({ "ai_secret": secret }))
        }
        _ => ("404 Not Found", json!({})),
    };
    drop(state);
    let response = response.to_string();
    let _ = stream.write_all(
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
            response.len()
        )
        .as_bytes(),
    );
}

fn config_for(url: &str, dir: &TempDir) -> std::path::PathBuf {
    write_temp_config(
        dir,
        &format!(
            "[[discourse]]\nname = \"alpha\"\nbaseurl = \"{url}\"\napikey = \"k\"\napi_username = \"tester\"\n"
        ),
    )
}

/// Run dsc with `stdin` piped in, as `pass show key | dsc ...` would.
fn run_with_stdin(args: &[&str], config: &std::path::Path, stdin: &str) -> std::process::Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_dsc"))
        .arg("-c")
        .arg(config)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dsc");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(stdin.as_bytes())
        .expect("write stdin");
    child.wait_with_output().expect("dsc output")
}

fn all_output(output: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

fn assert_no_canaries(text: &str) {
    for canary in [
        KEY,
        "stored-key-canary",
        "created-key-canary",
        "meta-secret-canary",
    ] {
        assert!(!text.contains(canary), "{canary} leaked: {text}");
    }
}

#[test]
fn secret_create_sends_the_piped_key_once_and_never_prints_it() {
    let (url, state) = start_mock(mock_with_sol());
    let dir = TempDir::new().expect("tempdir");
    let config = config_for(&url, &dir);
    let args = [
        "ai",
        "secret",
        "create",
        "alpha",
        "anthropic",
        "--secret-stdin",
        "--format",
        "json",
    ];

    let mut dry_args = vec!["--dry-run"];
    dry_args.extend_from_slice(&args);
    let dry = run_with_stdin(&dry_args, &config, &format!("{KEY}\n"));
    assert!(dry.status.success(), "{}", all_output(&dry));
    assert_no_canaries(&all_output(&dry));
    assert!(String::from_utf8_lossy(&dry.stdout).contains("<read from stdin>"));
    assert!(state.lock().expect("state").writes.is_empty());

    let output = run_with_stdin(&args, &config, &format!("{KEY}\n"));
    assert!(output.status.success(), "{}", all_output(&output));
    assert_no_canaries(&all_output(&output));
    let result: Value = serde_json::from_slice(&output.stdout).expect("JSON");
    assert_eq!(result["outcome"], "applied");
    assert_eq!(result["id"], 2);

    let state = state.lock().expect("state");
    let posts: Vec<&(String, String, String)> = state
        .writes
        .iter()
        .filter(|(method, path, _)| method == "POST" && path.ends_with("/ai-secrets.json"))
        .collect();
    assert_eq!(posts.len(), 1);
    let sent: Value = serde_json::from_str(&posts[0].2).expect("sent JSON");
    assert_eq!(
        sent,
        json!({"ai_secret": {"name": "anthropic", "secret": KEY}})
    );
    assert!(
        !state.gets.iter().any(|path| path.contains("/ai-secrets/")),
        "the single-secret route returns the key unmasked"
    );
}

#[test]
fn secret_create_refuses_an_existing_name_and_empty_input() {
    let (url, state) = start_mock(mock_with_sol());
    let dir = TempDir::new().expect("tempdir");
    let config = config_for(&url, &dir);

    let existing = run_with_stdin(
        &[
            "ai",
            "secret",
            "create",
            "alpha",
            "openai",
            "--secret-stdin",
        ],
        &config,
        &format!("{KEY}\n"),
    );
    assert!(!existing.status.success());
    assert!(all_output(&existing).contains("never overwrites a secret"));

    let empty = run_with_stdin(
        &["ai", "secret", "create", "alpha", "fresh", "--secret-stdin"],
        &config,
        "\n",
    );
    assert!(!empty.status.success());
    assert!(all_output(&empty).contains("no secret on stdin"));
    assert!(state.lock().expect("state").writes.is_empty());
}

#[test]
fn llm_create_builds_the_preset_request_and_sets_the_default() {
    let (url, state) = start_mock(mock_with_sol());
    let dir = TempDir::new().expect("tempdir");
    let config = config_for(&url, &dir);
    let args = [
        "ai",
        "llm",
        "create",
        "alpha",
        "--preset",
        "open_ai/gpt-6.1-sol",
        "--secret",
        "openai",
        "--default",
        "--format",
        "json",
    ];

    let output = run_dsc(&args, &config);
    assert!(output.status.success(), "{}", all_output(&output));
    assert_no_canaries(&all_output(&output));
    let result: Value = serde_json::from_slice(&output.stdout).expect("JSON");
    assert_eq!(result["outcome"], "applied");
    assert_eq!(result["id"], 11);

    {
        let state = state.lock().expect("state");
        let (_, _, body) = state
            .writes
            .iter()
            .find(|(method, path, _)| method == "POST" && path.ends_with("/ai-llms.json"))
            .expect("LLM create");
        let llm = &serde_json::from_str::<Value>(body).expect("JSON")["ai_llm"];
        assert_eq!(llm["provider"], "open_ai");
        assert_eq!(llm["name"], "gpt-6.1-sol");
        assert_eq!(llm["display_name"], "GPT-6.1 Sol");
        assert_eq!(llm["url"], "https://api.openai.com/v1/chat/completions");
        assert_eq!(llm["max_prompt_tokens"], 2000000);
        assert_eq!(llm["ai_secret_id"], 1);
        assert_eq!(
            llm["provider_params"],
            json!({"organization": null, "reasoning_effort": "default"})
        );
        assert!(llm.get("api_key").is_none());
        assert_eq!(state.default_llm, "11");
    }

    let repeat = run_dsc(&args, &config);
    assert!(repeat.status.success(), "{}", all_output(&repeat));
    let result: Value = serde_json::from_slice(&repeat.stdout).expect("JSON");
    assert_eq!(result["outcome"], "unchanged");
    let creates = state
        .lock()
        .expect("state")
        .writes
        .iter()
        .filter(|(method, path, _)| method == "POST" && path.ends_with("/ai-llms.json"))
        .count();
    assert_eq!(creates, 1, "a repeat must not create a second LLM");
}

#[test]
fn llm_update_switches_the_model_in_place_and_keeps_endpoint_and_secret() {
    let (url, state) = start_mock(mock_with_sol());
    let dir = TempDir::new().expect("tempdir");
    let config = config_for(&url, &dir);

    let plan = run_dsc(
        &[
            "--dry-run",
            "ai",
            "llm",
            "update",
            "alpha",
            "GPT-5.6 Sol",
            "--preset",
            "open_ai/gpt-6.1-sol",
        ],
        &config,
    );
    assert!(plan.status.success(), "{}", all_output(&plan));
    let text = String::from_utf8_lossy(&plan.stdout);
    assert!(
        text.contains("~ name: \"gpt-5.6-sol\" -> \"gpt-6.1-sol\""),
        "{text}"
    );
    assert!(state.lock().expect("state").writes.is_empty());

    let output = run_dsc(
        &[
            "ai",
            "llm",
            "update",
            "alpha",
            "4",
            "--preset",
            "open_ai/gpt-6.1-sol",
        ],
        &config,
    );
    assert!(output.status.success(), "{}", all_output(&output));
    assert_no_canaries(&all_output(&output));
    let state = state.lock().expect("state");
    let (_, path, body) = state.writes.last().expect("update");
    assert_eq!(path, "/admin/plugins/discourse-ai/ai-llms/4.json");
    let fields = &serde_json::from_str::<Value>(body).expect("JSON")["ai_llm"];
    assert_eq!(fields["name"], "gpt-6.1-sol");
    for kept in [
        "url",
        "ai_secret_id",
        "provider_params",
        "provider",
        "api_key",
    ] {
        assert!(fields.get(kept).is_none(), "{kept} must not be sent");
    }
    assert_eq!(
        state.llms[0]["url"],
        "https://custom.example.test/v1/chat/completions"
    );
}

#[test]
fn llm_update_refuses_another_provider() {
    let (url, state) = start_mock(mock_with_sol());
    let dir = TempDir::new().expect("tempdir");
    let config = config_for(&url, &dir);
    let output = run_dsc(
        &[
            "ai",
            "llm",
            "update",
            "alpha",
            "4",
            "--preset",
            "anthropic/claude-opus-5",
        ],
        &config,
    );
    assert!(!output.status.success());
    assert!(all_output(&output).contains("would all be wrong for another provider"));
    assert!(state.lock().expect("state").writes.is_empty());
}

#[test]
fn llm_default_sets_the_setting_once() {
    let (url, state) = start_mock(mock_with_sol());
    let dir = TempDir::new().expect("tempdir");
    let config = config_for(&url, &dir);
    for expected in ["applied", "unchanged"] {
        let output = run_dsc(
            &[
                "ai",
                "llm",
                "default",
                "alpha",
                "GPT-5.6 Sol",
                "--format",
                "json",
            ],
            &config,
        );
        assert!(output.status.success(), "{}", all_output(&output));
        let result: Value = serde_json::from_slice(&output.stdout).expect("JSON");
        assert_eq!(result["outcome"], expected);
    }
    let state = state.lock().expect("state");
    assert_eq!(state.default_llm, "4");
    assert_eq!(state.writes.len(), 1);
}
