// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

mod common;
use common::*;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;

struct MockResponse {
    status: &'static str,
    body: &'static str,
}

fn start_mock(
    responses: Vec<MockResponse>,
) -> (String, Arc<Mutex<Vec<String>>>, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock listener");
    listener
        .set_nonblocking(true)
        .expect("configure mock listener");
    let addr = listener.local_addr().expect("mock addr");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let thread_requests = Arc::clone(&requests);
    let handle = std::thread::spawn(move || {
        let mut responses = VecDeque::from(responses);
        while let Some(response) = responses.pop_front() {
            let deadline = Instant::now() + Duration::from_secs(10);
            let stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "missing mock request");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("accept mock request: {error}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("set mock read timeout");
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .expect("set mock write timeout");
            handle_request(stream, response, &thread_requests);
        }
    });
    (format!("http://{addr}"), requests, handle)
}

fn handle_request(mut stream: TcpStream, response: MockResponse, requests: &Mutex<Vec<String>>) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone mock stream"));
    let mut request_line = String::new();
    reader.read_line(&mut request_line).expect("request line");
    requests
        .lock()
        .expect("request log")
        .push(request_line.trim().to_string());
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).expect("request header");
        if line == "\r\n" || line == "\n" || line.is_empty() {
            break;
        }
    }
    let raw = format!(
        "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        response.status,
        response.body.len(),
        response.body
    );
    stream.write_all(raw.as_bytes()).expect("mock response");
}

fn config_for(url: &str, dir: &TempDir) -> std::path::PathBuf {
    write_temp_config(
        dir,
        &format!(
            "[[discourse]]\nname = \"mock\"\nbaseurl = \"{url}\"\napikey = \"key\"\napi_username = \"system\"\n"
        ),
    )
}

#[test]
fn api_key_list_follows_offset_pagination() {
    let full: &'static str = Box::leak(
        format!(
            "{{\"keys\":[{}]}}",
            (1..=50)
                .map(|i| format!("{{\"id\":{i}}}"))
                .collect::<Vec<_>>()
                .join(",")
        )
        .into_boxed_str(),
    );
    let responses = vec![
        MockResponse {
            status: "200 OK",
            body: full,
        },
        MockResponse {
            status: "200 OK",
            body: "{\"keys\":[{\"id\":51}]}",
        },
    ];
    let (url, requests, handle) = start_mock(responses);
    let dir = TempDir::new().expect("tempdir");
    let output = run_dsc(
        &["api-key", "list", "mock", "--format", "json"],
        &config_for(&url, &dir),
    );
    handle.join().expect("mock thread");

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value = serde_json::from_slice(&output.stdout).expect("parse list");
    assert_eq!(result.as_array().expect("array").len(), 51);
    let seen = requests.lock().expect("request log");
    assert_eq!(
        *seen,
        vec![
            "GET /admin/api/keys.json?offset=0&limit=50 HTTP/1.1".to_string(),
            "GET /admin/api/keys.json?offset=50&limit=50 HTTP/1.1".to_string(),
        ]
    );
}

// Regression test: `dsc api-key revoke` used to send DELETE to the plain
// `/admin/api/keys/:id.json` endpoint - Discourse's *permanent* destroy
// route - instead of the reversible `POST .../revoke` endpoint, silently
// destroying the key record whenever a user asked only to revoke it.
#[test]
fn api_key_revoke_uses_reversible_revoke_endpoint() {
    let responses = vec![
        MockResponse {
            status: "200 OK",
            body: r#"{"key":{"id":42,"description":"bot","user":null,"revoked_at":null}}"#,
        },
        MockResponse {
            status: "200 OK",
            body: "{}",
        },
        MockResponse {
            status: "200 OK",
            body: r#"{"key":{"id":42,"description":"bot","user":null,"revoked_at":"2026-12-01T00:00:00Z"}}"#,
        },
    ];
    let (url, requests, handle) = start_mock(responses);
    let dir = TempDir::new().expect("tempdir");
    let output = run_dsc(
        &["api-key", "revoke", "mock", "42"],
        &config_for(&url, &dir),
    );
    handle.join().expect("mock thread");

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("Revoked api key id:42"));
    assert_eq!(
        requests.lock().expect("request log").as_slice(),
        [
            "GET /admin/api/keys/42.json HTTP/1.1",
            "POST /admin/api/keys/42/revoke.json HTTP/1.1",
            "GET /admin/api/keys/42.json HTTP/1.1",
        ]
    );
}

#[test]
fn api_key_undo_revoke_reactivates_the_key() {
    let responses = vec![MockResponse {
        status: "200 OK",
        body: "{}",
    }];
    let (url, requests, handle) = start_mock(responses);
    let dir = TempDir::new().expect("tempdir");
    let output = run_dsc(
        &["api-key", "undo-revoke", "mock", "42", "--format", "json"],
        &config_for(&url, &dir),
    );
    handle.join().expect("mock thread");

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let result: serde_json::Value =
        serde_json::from_slice(&output.stdout).expect("parse structured result");
    assert_eq!(
        result,
        serde_json::json!({ "id": 42, "action": "restored" })
    );
    assert!(
        requests
            .lock()
            .expect("request log")
            .contains(&"POST /admin/api/keys/42/undo-revoke.json HTTP/1.1".to_string())
    );
}

#[test]
fn api_key_delete_permanently_removes_via_delete_verb() {
    let responses = vec![MockResponse {
        status: "200 OK",
        body: "{}",
    }];
    let (url, requests, handle) = start_mock(responses);
    let dir = TempDir::new().expect("tempdir");
    let output = run_dsc(
        &["api-key", "delete", "mock", "42"],
        &config_for(&url, &dir),
    );
    handle.join().expect("mock thread");

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("Permanently deleted api key id:42"));
    assert!(
        requests
            .lock()
            .expect("request log")
            .contains(&"DELETE /admin/api/keys/42.json HTTP/1.1".to_string())
    );
}

#[test]
fn api_key_delete_dry_run_makes_no_request() {
    let dir = TempDir::new().expect("tempdir");
    let config_path = write_temp_config(
        &dir,
        "[[discourse]]\nname = \"mock\"\nbaseurl = \"http://127.0.0.1:1\"\napikey = \"key\"\napi_username = \"system\"\n",
    );
    let output = run_dsc(&["-n", "api-key", "delete", "mock", "42"], &config_path);
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("would permanently delete api key id:42")
    );
}

#[test]
fn api_key_id_commands_reject_zero_id_before_network_access() {
    let dir = TempDir::new().expect("tempdir");
    let config_path = write_temp_config(
        &dir,
        "[[discourse]]\nname = \"mock\"\nbaseurl = \"http://127.0.0.1:1\"\napikey = \"key\"\napi_username = \"system\"\n",
    );

    for command in ["show", "revoke", "undo-revoke", "delete"] {
        let output = run_dsc(&["api-key", command, "mock", "0"], &config_path);
        assert!(!output.status.success(), "{command} accepted key ID zero");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("0 is not in 1.."),
            "unexpected {command} error: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn api_key_show_fetches_one_key_without_secret() {
    let responses = vec![MockResponse {
        status: "200 OK",
        body: r#"{"key":{"id":42,"description":"bot","user_username":"system","truncated_key":"abcd","revoked_at":null}}"#,
    }];
    let (url, requests, handle) = start_mock(responses);
    let dir = TempDir::new().expect("tempdir");
    let output = run_dsc(
        &["api-key", "show", "mock", "42", "--format", "json"],
        &config_for(&url, &dir),
    );
    handle.join().expect("mock thread");

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let key: serde_json::Value = serde_json::from_slice(&output.stdout).expect("parse key");
    assert_eq!(key["id"], 42);
    assert_eq!(key["description"], "bot");
    assert_eq!(
        requests.lock().expect("request log").as_slice(),
        ["GET /admin/api/keys/42.json HTTP/1.1".to_string()]
    );
}
