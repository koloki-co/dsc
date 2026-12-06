// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! R98 Phase 1: `dsc ai status` against a mocked Discourse AI admin API whose
//! shapes follow the koloki-demo capture of 2026-12-06. Secret canaries prove
//! that nothing credential-bearing reaches output.

mod common;
use common::*;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

/// A forum with Discourse AI on, one LLM set as the default, and modules in
/// each effective state: working, blocked, and off.
const FEATURES: &str = r#"{"ai_features": [
  {"id": 1, "module_name": "summarization", "module_enabled": true,
   "enabled_setting": {"name": "ai_summarization_enabled", "value": true, "can_enable": true},
   "features": [
     {"name": "topic_summaries", "enabled": true, "llm_models": [{"id": 4, "name": "GPT-5.6 Sol"}],
      "agents": [{"id": -11, "name": "Summarizer", "allowed_groups": [{"id": 3, "name": "staff"}]}]},
     {"name": "gists", "enabled": false,
      "enabled_setting": {"name": "ai_summary_gists_enabled", "value": false, "can_enable": true},
      "llm_models": [{"id": 4, "name": "GPT-5.6 Sol"}],
      "agents": [{"id": -12, "name": "Summarizer (short form)", "allowed_groups": []}]}]},
  {"id": 5, "module_name": "ai_helper", "module_enabled": true,
   "enabled_setting": {"name": "ai_helper_enabled", "value": true, "can_enable": true},
   "features": [
     {"name": "proofread", "enabled": false, "access_by_agent_groups": true,
      "llm_models": [{"id": 4, "name": "GPT-5.6 Sol"}],
      "agents": [{"id": -22, "name": "Proofreader", "allowed_groups": []}]}]},
  {"id": 7, "module_name": "bot", "module_enabled": true,
   "enabled_setting": {"name": "ai_bot_enabled", "value": true, "can_enable": true},
   "features": [
     {"name": "bot", "enabled": true, "agents": [], "llm_models": [],
      "chatbot_agents": [
        {"id": -8, "name": "Discourse Helper", "chatbot": true, "personal_messages": true,
         "allowed_groups": [{"id": 11, "name": "trust_level_1"}], "llm": {"id": 4, "name": "GPT-5.6 Sol"},
         "system_prompt": "prompt-canary"}]}]},
  {"id": 8, "module_name": "spam", "module_enabled": false,
   "enabled_setting": {"name": "ai_spam_detection_enabled", "value": false, "can_enable": false},
   "features": [{"name": "inspect_posts", "enabled": true, "agents": [], "llm_models": []}]}
]}"#;

const LLMS: &str = r#"{"ai_llms": [
  {"id": 4, "display_name": "GPT-5.6 Sol", "name": "gpt-5.6-sol", "provider": "open_ai",
   "url": "https://api.openai.com/v1/chat/completions", "api_key": "api-key-canary",
   "provider_params": {"organization": "provider-canary"}}
], "meta": {"ai_secrets": [{"id": 1, "name": "openai", "secret": "meta-secret-canary"}]}}"#;

const SECRETS: &str = r#"{"ai_secrets": [
  {"id": 1, "name": "openai", "secret": "secret-canary", "used_by": [{"type": "llm", "id": 4}]}
]}"#;

struct Forum {
    ai_enabled: bool,
}

fn settings_body(forum: &Forum) -> String {
    format!(
        r#"{{"site_settings": [
          {{"setting": "discourse_ai_enabled", "value": {}}},
          {{"setting": "ai_default_llm_model", "value": "4"}},
          {{"setting": "title", "value": "Mock"}}]}}"#,
        forum.ai_enabled
    )
}

fn start_mock(forum: Forum) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock listener");
    let address = listener.local_addr().expect("mock address");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let thread_requests = Arc::clone(&requests);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            handle(stream, &forum, &thread_requests);
        }
    });
    (format!("http://{address}"), requests)
}

fn handle(mut stream: TcpStream, forum: &Forum, requests: &Mutex<Vec<String>>) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    while {
        let mut line = String::new();
        reader.read_line(&mut line).is_ok() && line != "\r\n" && line != "\n"
    } {}
    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("")
        .to_string();
    requests.lock().expect("requests").push(path.clone());
    let ai_route = path.starts_with("/admin/plugins/discourse-ai/");
    let (status, body) = match path.as_str() {
        _ if ai_route && !forum.ai_enabled => ("404 Not Found", "{}".to_string()),
        "/admin/site_settings.json" => ("200 OK", settings_body(forum)),
        "/about.json" => (
            "200 OK",
            r#"{"about": {"version": "2026.12.0-latest"}}"#.to_string(),
        ),
        "/admin/plugins/discourse-ai/ai-features.json" => ("200 OK", FEATURES.to_string()),
        "/admin/plugins/discourse-ai/ai-llms.json" => ("200 OK", LLMS.to_string()),
        "/admin/plugins/discourse-ai/ai-secrets.json" => ("200 OK", SECRETS.to_string()),
        _ => ("404 Not Found", "{}".to_string()),
    };
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
}

fn config_for(forums: &[(&str, &str)], dir: &TempDir) -> std::path::PathBuf {
    let entries: String = forums
        .iter()
        .map(|(name, url)| {
            format!(
                "[[discourse]]\nname = \"{name}\"\nbaseurl = \"{url}\"\napikey = \"k\"\napi_username = \"tester\"\n"
            )
        })
        .collect();
    write_temp_config(dir, &entries)
}

fn assert_no_canaries(output: &str) {
    for canary in [
        "api-key-canary",
        "provider-canary",
        "secret-canary",
        "meta-secret-canary",
        "prompt-canary",
    ] {
        assert!(!output.contains(canary), "{canary} leaked: {output}");
    }
}

fn feature<'a>(report: &'a serde_json::Value, module: &str, name: &str) -> &'a serde_json::Value {
    report["modules"]
        .as_array()
        .expect("modules")
        .iter()
        .find(|m| m["name"] == module)
        .and_then(|m| m["features"].as_array())
        .and_then(|features| features.iter().find(|f| f["name"] == name))
        .unwrap_or_else(|| panic!("{module}/{name} missing"))
}

#[test]
fn status_reports_effective_states_without_secrets() {
    let (url, requests) = start_mock(Forum { ai_enabled: true });
    let dir = TempDir::new().expect("tempdir");
    let config = config_for(&[("alpha", &url)], &dir);

    let output = run_dsc(&["ai", "status", "alpha", "--format", "json"], &config);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_no_canaries(&stdout);
    let report: serde_json::Value = serde_json::from_str(&stdout).expect("status JSON");
    assert_eq!(report["ai_enabled"], true);
    assert_eq!(report["discourse_version"], "2026.12.0-latest");
    assert_eq!(report["default_llm"]["name"], "GPT-5.6 Sol");
    assert_eq!(report["secrets"][0]["name"], "openai");
    assert_eq!(report["secrets"][0]["used_by"], 1);
    assert_eq!(
        feature(&report, "summarization", "topic_summaries")["state"],
        "on"
    );
    assert_eq!(feature(&report, "summarization", "gists")["state"], "off");
    let proofread = feature(&report, "ai_helper", "proofread");
    assert_eq!(proofread["state"], "blocked");
    assert!(
        proofread["reason"]
            .as_str()
            .expect("reason")
            .contains("no allowed groups")
    );
    assert_eq!(feature(&report, "bot", "bot")["state"], "on");
    assert_eq!(feature(&report, "spam", "inspect_posts")["state"], "off");
    let problems = report["problems"].as_array().expect("problems");
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0]
            .as_str()
            .expect("problem")
            .starts_with("ai_helper/proofread")
    );

    let text = run_dsc(&["ai", "status", "alpha"], &config);
    let text = String::from_utf8_lossy(&text.stdout);
    assert_no_canaries(&text);
    assert!(text.contains("Default LLM   GPT-5.6 Sol (id 4, open_ai gpt-5.6-sol)"));
    assert!(text.contains("needs a spam detection LLM"));
    assert!(text.contains("1 chat agents, 1 can chat: Discourse Helper"));

    let requests = requests.lock().expect("requests");
    assert!(
        !requests
            .iter()
            .any(|path| path.starts_with("/admin/plugins/discourse-ai/ai-secrets/")),
        "the single-secret route returns the secret unmasked: {requests:?}"
    );
}

#[test]
fn status_stops_at_the_master_switch() {
    let (url, requests) = start_mock(Forum { ai_enabled: false });
    let dir = TempDir::new().expect("tempdir");
    let config = config_for(&[("alpha", &url)], &dir);

    let output = run_dsc(&["ai", "status", "alpha", "--format", "json"], &config);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).expect("status JSON");
    assert_eq!(report["ai_enabled"], false);
    assert_eq!(
        report["problems"][0],
        "Discourse AI is off (discourse_ai_enabled)"
    );
    assert!(
        !requests
            .lock()
            .expect("requests")
            .iter()
            .any(|path| path.starts_with("/admin/plugins/discourse-ai/")),
        "AI routes 404 while the plugin is off, so status must not call them"
    );
}

#[test]
fn fleet_status_reports_every_forum_and_fails_when_one_cannot_be_read() {
    let (url, _requests) = start_mock(Forum { ai_enabled: true });
    let dir = TempDir::new().expect("tempdir");
    let config = config_for(&[("alpha", &url), ("beta", "http://127.0.0.1:1")], &dir);

    let output = run_dsc(&["ai", "status", "--all", "--format", "json"], &config);
    assert!(
        !output.status.success(),
        "one forum failed, so must exit non-zero"
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_no_canaries(&stdout);
    let results: serde_json::Value = serde_json::from_str(&stdout).expect("fleet JSON");
    let results = results.as_array().expect("array");
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["forum"], "alpha");
    assert_eq!(results[0]["ai_enabled"], true);
    assert_eq!(results[1]["forum"], "beta");
    assert!(results[1]["error"].is_string());
    assert!(String::from_utf8_lossy(&output.stderr).contains("beta: AI status failed"));

    let text = run_dsc(&["ai", "status", "--all"], &config);
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.lines().next().expect("header").starts_with("FORUM"));
    assert!(text.contains("summarization, ai_helper, bot"));
}
