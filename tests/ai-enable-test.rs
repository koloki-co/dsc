// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! R98 Phase 2: `dsc ai enable|disable` against a mock whose Features API is
//! derived from its own settings, so the read-back verification is real.
//! Shapes follow the koloki-demo capture of 2026-12-06.

mod common;
use common::*;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

#[derive(Default)]
struct Forum {
    settings: BTreeMap<String, Value>,
    spam_llm: Option<i64>,
    writes: Vec<(String, String, String)>,
}

fn forum(ai_on: bool, default_llm: &str) -> Forum {
    let mut settings = BTreeMap::new();
    settings.insert("discourse_ai_enabled".to_string(), json!(ai_on));
    settings.insert("ai_default_llm_model".to_string(), json!(default_llm));
    settings.insert("ai_summarization_enabled".to_string(), json!(false));
    settings.insert("ai_spam_detection_enabled".to_string(), json!(false));
    Forum {
        settings,
        ..Default::default()
    }
}

fn on(forum: &Forum, name: &str) -> bool {
    forum.settings.get(name) == Some(&json!(true))
}

fn features(forum: &Forum) -> Value {
    let default_llm = forum.settings["ai_default_llm_model"] != json!("");
    let llm = json!([{"id": 4, "name": "GPT-5.6 Sol"}]);
    let spam_on = on(forum, "ai_spam_detection_enabled");
    json!({"ai_features": [
        {"id": 1, "module_name": "summarization", "module_enabled": on(forum, "ai_summarization_enabled"),
         "enabled_setting": {"name": "ai_summarization_enabled",
                             "value": on(forum, "ai_summarization_enabled"), "can_enable": default_llm},
         "features": [{"name": "topic_summaries", "enabled": true,
                       "llm_models": if default_llm { llm.clone() } else { json!([]) },
                       "agents": [{"id": -11, "name": "Summarizer",
                                   "allowed_groups": [{"id": 3, "name": "staff"}]}]}]},
        {"id": 8, "module_name": "spam", "module_enabled": spam_on,
         "enabled_setting": {"name": "ai_spam_detection_enabled", "value": spam_on,
                             "can_enable": forum.spam_llm.is_some()},
         "features": [{"name": "inspect_posts", "enabled": true, "agents": [],
                       "llm_models": if forum.spam_llm.is_some() { llm } else { json!([]) }}]}
    ]})
}

fn start_mock(state: Forum) -> (String, Arc<Mutex<Forum>>) {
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

fn handle(mut stream: TcpStream, state: &Mutex<Forum>) {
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

    let mut forum = state.lock().expect("state");
    if method != "GET" {
        forum
            .writes
            .push((method.clone(), path.clone(), body.clone()));
    }
    let response = match (method.as_str(), path.as_str()) {
        ("GET", "/admin/site_settings.json") => json!({"site_settings": forum
            .settings
            .iter()
            .map(|(name, value)| json!({"setting": name, "value": value}))
            .collect::<Vec<_>>()}),
        ("PUT", p) if p.starts_with("/admin/site_settings/") => {
            let (name, value) = body.split_once('=').expect("form body");
            forum
                .settings
                .insert(name.to_string(), json!(value == "true"));
            json!({})
        }
        ("GET", "/admin/plugins/discourse-ai/ai-features.json") => features(&forum),
        ("GET", "/admin/plugins/discourse-ai/ai-spam.json") => json!({
            "is_enabled": on(&forum, "ai_spam_detection_enabled"), "llm_id": forum.spam_llm,
            "ai_agent_id": -31, "available_llms": []}),
        ("PUT", "/admin/plugins/discourse-ai/ai-spam.json") => {
            let fields: Value = serde_json::from_str(&body).expect("spam JSON");
            if let Some(llm) = fields["llm_model_id"].as_i64() {
                forum.spam_llm = Some(llm);
            }
            if let Some(enabled) = fields["is_enabled"].as_bool() {
                forum
                    .settings
                    .insert("ai_spam_detection_enabled".to_string(), json!(enabled));
            }
            json!({})
        }
        _ => json!({}),
    };
    drop(forum);
    let response = response.to_string();
    let _ = stream.write_all(
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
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

fn stderr(output: &std::process::Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn enable_switches_on_a_module_and_spam_and_verifies_them() {
    let (url, state) = start_mock(forum(true, "4"));
    let dir = TempDir::new().expect("tempdir");
    let config = config_for(&url, &dir);

    let plan = run_dsc(
        &[
            "--dry-run",
            "ai",
            "enable",
            "alpha",
            "summarization",
            "spam",
        ],
        &config,
    );
    assert!(plan.status.success(), "{}", stderr(&plan));
    assert!(state.lock().expect("state").writes.is_empty());

    let output = run_dsc(
        &[
            "ai",
            "enable",
            "alpha",
            "summarization",
            "spam",
            "--format",
            "json",
        ],
        &config,
    );
    assert!(output.status.success(), "{}", stderr(&output));
    let result: Value = serde_json::from_slice(&output.stdout).expect("JSON");
    assert_eq!(result["outcome"], "applied");
    let states: Vec<(&str, &str)> = result["features"]
        .as_array()
        .expect("features")
        .iter()
        .map(|f| (f["feature"].as_str().unwrap(), f["state"].as_str().unwrap()))
        .collect();
    assert_eq!(
        states,
        [
            ("summarization/topic_summaries", "on"),
            ("spam/inspect_posts", "on")
        ]
    );
    let state = state.lock().expect("state");
    let spam = state
        .writes
        .iter()
        .find(|(_, path, _)| path.ends_with("/ai-spam.json"))
        .expect("spam write");
    assert_eq!(
        serde_json::from_str::<Value>(&spam.2).expect("JSON"),
        json!({"is_enabled": true, "llm_model_id": 4})
    );
}

#[test]
fn enable_refuses_what_discourse_would_reject_before_writing() {
    let (url, state) = start_mock(forum(true, ""));
    let dir = TempDir::new().expect("tempdir");
    let config = config_for(&url, &dir);
    let output = run_dsc(&["ai", "enable", "alpha", "summarization"], &config);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("needs a default LLM first"));
    let output = run_dsc(&["ai", "enable", "alpha", "spam"], &config);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("spam detection needs an LLM"));
    assert!(state.lock().expect("state").writes.is_empty());

    let (url, state) = start_mock(forum(false, "4"));
    let config = config_for(&url, &dir);
    let output = run_dsc(&["ai", "enable", "alpha", "summarization"], &config);
    assert!(!output.status.success());
    assert!(stderr(&output).contains("Discourse AI is off"));
    assert!(state.lock().expect("state").writes.is_empty());
}

#[test]
fn disable_switches_off_and_a_repeat_changes_nothing() {
    let mut start = forum(true, "4");
    start
        .settings
        .insert("ai_summarization_enabled".to_string(), json!(true));
    let (url, state) = start_mock(start);
    let dir = TempDir::new().expect("tempdir");
    let config = config_for(&url, &dir);

    for expected in ["applied", "unchanged"] {
        let output = run_dsc(
            &[
                "ai",
                "disable",
                "alpha",
                "summarization",
                "--format",
                "json",
            ],
            &config,
        );
        assert!(output.status.success(), "{}", stderr(&output));
        let result: Value = serde_json::from_slice(&output.stdout).expect("JSON");
        assert_eq!(result["outcome"], expected);
        assert_eq!(result["features"][0]["state"], "off");
    }
    assert_eq!(state.lock().expect("state").writes.len(), 1);

    let output = run_dsc(
        &["ai", "disable", "alpha", "summarization/topic_summaries"],
        &config,
    );
    assert!(!output.status.success());
    assert!(stderr(&output).contains("switch off the module summarization instead"));
}
