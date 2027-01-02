// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

mod common;
use common::*;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Output;
use std::time::{Duration, Instant};
use tempfile::TempDir;

struct MockResponse {
    status: &'static str,
    body: String,
}

fn ok(body: impl Into<String>) -> MockResponse {
    MockResponse {
        status: "200 OK",
        body: body.into(),
    }
}

fn run_key_command(args: &[&str], responses: Vec<MockResponse>) -> (Output, Vec<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock listener");
    listener
        .set_nonblocking(true)
        .expect("configure mock listener");
    let addr = listener.local_addr().expect("mock addr");
    let handle = std::thread::spawn(move || {
        let mut requests = Vec::new();
        for response in responses {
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
            requests.push(handle_request(stream, response));
        }
        requests
    });
    let dir = TempDir::new().expect("tempdir");
    let output = run_dsc(args, &config_for(&format!("http://{addr}"), &dir));
    (output, handle.join().expect("mock thread"))
}

fn handle_request(mut stream: TcpStream, response: MockResponse) -> String {
    let mut reader = BufReader::new(&stream);
    let mut request_line = String::new();
    reader.read_line(&mut request_line).expect("request line");
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).expect("request header");
        if line == "\r\n" || line == "\n" || line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().expect("content length");
        }
    }
    std::io::copy(&mut reader.take(length), &mut std::io::sink()).expect("request body");
    let raw = format!(
        "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        response.status,
        response.body.len(),
        response.body
    );
    stream.write_all(raw.as_bytes()).expect("mock response");
    request_line.trim().to_string()
}

fn config_for(url: &str, dir: &TempDir) -> std::path::PathBuf {
    write_temp_config(
        dir,
        &format!(
            "[[discourse]]\nname = \"mock\"\nbaseurl = \"{url}\"\napikey = \"key\"\napi_username = \"system\"\n"
        ),
    )
}

fn active_key() -> MockResponse {
    ok(r#"{"key":{"id":42,"user":null,"revoked_at":null}}"#)
}

fn assert_private_failure(output: &Output) {
    assert!(
        !output.status.success() && output.stdout.is_empty(),
        "{output:?}"
    );
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(
        error.contains("api key") && !error.contains("canary"),
        "{error}"
    );
}

#[test]
fn api_key_list_follows_offset_pagination() {
    let keys: Vec<_> = (1..=50).map(|id| json!({"id":id})).collect();
    let (output, requests) = run_key_command(
        &["api-key", "list", "mock", "--format", "json"],
        vec![
            ok(json!({"keys":keys}).to_string()),
            ok(r#"{"keys":[{"id":50},{"id":51,"user":{"username":"alice"}}]}"#),
        ],
    );

    assert!(output.status.success(), "{output:?}");
    let result: Value = serde_json::from_slice(&output.stdout).expect("parse list");
    assert_eq!(result.as_array().expect("array").len(), 51);
    assert_eq!(result[50]["username"], "alice");
    assert_eq!(
        requests,
        [
            "GET /admin/api/keys.json?offset=0&limit=50 HTTP/1.1",
            "GET /admin/api/keys.json?offset=50&limit=50 HTTP/1.1",
        ]
    );
}

// Regression test: `dsc api-key revoke` used to send DELETE to the plain
// `/admin/api/keys/:id.json` endpoint - Discourse's *permanent* destroy
// route - instead of the reversible `POST .../revoke` endpoint, silently
// destroying the key record whenever a user asked only to revoke it.
#[test]
fn api_key_revoke_uses_reversible_revoke_endpoint() {
    let (output, requests) = run_key_command(
        &["api-key", "revoke", "mock", "42"],
        vec![
            active_key(),
            ok("{}"),
            ok(r#"{"key":{"id":42,"revoked_at":"2026-12-01T00:00:00.123Z"}}"#),
        ],
    );

    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("Revoked api key id:42"));
    assert_eq!(
        requests,
        [
            "GET /admin/api/keys/42.json HTTP/1.1",
            "POST /admin/api/keys/42/revoke.json HTTP/1.1",
            "GET /admin/api/keys/42.json HTTP/1.1",
        ]
    );
}

#[test]
fn api_key_revoke_requires_an_unambiguous_read_back() {
    for after in [
        ok(r#"{"key":{"id":42,"revoked_at":"time-canary"}}"#),
        ok(r#"{"key":{"id":42,"revoked_at":true}}"#),
        ok(r#"{"key":{"id":42,"revoked_at":"2026-01-01T00:00:00Z","errors":["body-canary"]}}"#),
        ok(r#"{"key":{"id":43,"revoked_at":"2026-01-01T00:00:00Z"}}"#),
        MockResponse {
            status: "404 Not Found",
            body: "key-canary".into(),
        },
        MockResponse {
            status: "403 Forbidden",
            body: "key-canary".into(),
        },
    ] {
        let (output, _) = run_key_command(
            &["api-key", "revoke", "mock", "42", "-f", "yaml"],
            vec![active_key(), ok("{}"), after],
        );
        assert_private_failure(&output);
        assert!(String::from_utf8_lossy(&output.stderr).contains("verify"));
    }
}

#[test]
fn api_key_errors_never_echo_credentials() {
    for args in [
        &["api-key", "list", "mock"][..],
        &["api-key", "show", "mock", "42"],
        &["api-key", "create", "mock", "bot"],
        &["api-key", "revoke", "mock", "42"],
        &["api-key", "undo-revoke", "mock", "42"],
        &["api-key", "delete", "mock", "42"],
    ] {
        let mut responses = Vec::new();
        if args[1] == "revoke" {
            responses.push(active_key());
        }
        responses.push(MockResponse {
            status: "403 Forbidden",
            body: r#"{"errors":["secret-canary"]}"#.into(),
        });
        let (output, _) = run_key_command(args, responses);
        assert_private_failure(&output);
        assert!(String::from_utf8_lossy(&output.stderr).contains("403 Forbidden"));
    }
}

#[test]
fn api_key_actions_reject_failed_responses_even_on_http_200() {
    for command in ["revoke", "undo-revoke", "delete"] {
        for response in [
            r#"{"failed":"FAILED","error":"key-canary"}"#,
            r#"{"api_key":{"id":99,"revoked_at":"2026-01-01T00:00:00Z"}}"#,
            r#"{"success":"OK","key":{"id":42,"errors":["key-canary"],"revoked_at":null}}"#,
            "<html>key-canary</html>",
        ] {
            let mut responses = Vec::new();
            if command == "revoke" {
                responses.push(active_key());
            }
            responses.push(ok(response));
            let (output, _) = run_key_command(&["api-key", command, "mock", "42"], responses);
            assert_private_failure(&output);
            assert!(
                String::from_utf8_lossy(&output.stderr).contains(command),
                "{output:?}"
            );
        }
    }
}

#[test]
fn api_key_actions_reject_the_opposite_state() {
    let (output, _) = run_key_command(
        &["api-key", "revoke", "mock", "42"],
        vec![active_key(), active_key()],
    );
    assert_private_failure(&output);
    assert!(String::from_utf8_lossy(&output.stderr).contains("unexpected key state"));
    let (output, _) = run_key_command(
        &["api-key", "undo-revoke", "mock", "42"],
        vec![ok(r#"{"id":42,"revoked_at":"2026-01-01T00:00:00Z"}"#)],
    );
    assert_private_failure(&output);
    assert!(String::from_utf8_lossy(&output.stderr).contains("unexpected key state"));
}

#[test]
fn api_key_list_and_show_use_the_nested_actor_and_quote_control_characters() {
    for (args, reply) in [
        (
            &["api-key", "list", "mock"][..],
            r#"{"keys":[{"id":42,"user":{"username":"alice"},"description":"bot\nsecond","revoked_at":null}]}"#,
        ),
        (
            &["api-key", "show", "mock", "42"],
            r#"{"key":{"id":42,"user":{"username":"alice"},"description":"bot\nsecond","revoked_at":null}}"#,
        ),
    ] {
        let (output, _) = run_key_command(args, vec![ok(reply)]);
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(
            text.contains("alice") && text.contains(r"bot\nsecond"),
            "{text}"
        );
    }
}

#[test]
fn api_key_show_checks_the_id_and_preserves_scopes_without_a_secret() {
    let args = ["api-key", "show", "mock", "42", "--format", "json"];
    let (output, _) = run_key_command(&args, vec![ok(r#"{"key":{"id":43,"revoked_at":null}}"#)]);
    assert_private_failure(&output);
    let reply = r#"{"key":{"id":42,"key":"secret-canary","generated_api_key":"new-canary","truncated_key":"abcd","api_key_scopes":[{"action":"read"}],"revoked_at":null}}"#;
    let (output, _) = run_key_command(&args, vec![ok(reply)]);
    assert!(output.status.success(), "{output:?}");
    let key: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(key["api_key_scopes"][0]["action"], "read");
    assert_eq!(key["truncated_key"], "abcd");
    assert!(!key.to_string().contains("canary"));
}

#[test]
fn api_key_create_shows_the_secret_only_for_a_valid_creation() {
    let args = [
        "api-key", "create", "mock", "bot", "-u", "system", "-f", "json",
    ];
    for body in [
        r#"{"key":{"id":42,"key":"secret-canary"},"failed":"FAILED"}"#,
        r#"{"key":{"id":"id-canary","key":"secret-canary"}}"#,
        r#"{"key":{"id":42,"key":"\nsecret-canary"}}"#,
    ] {
        let (output, _) = run_key_command(&args, vec![ok(body)]);
        assert_private_failure(&output);
    }
    let reply = r#"{"key":{"id":42,"key":"new-secret","user":{"id":-1,"username":"system"}}}"#;
    let (output, requests) = run_key_command(&args, vec![ok(reply)]);
    assert!(output.status.success(), "{output:?}");
    assert_eq!(requests, ["POST /admin/api/keys.json HTTP/1.1"]);
    let key: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(key["key"], "new-secret");
    assert_eq!(key["username"], "system");
}

#[test]
fn api_key_undo_revoke_reactivates_the_key() {
    let (output, requests) = run_key_command(
        &["api-key", "undo-revoke", "mock", "42", "--format", "json"],
        vec![ok(r#"{"api_key":{"id":42,"revoked_at":null}}"#)],
    );

    assert!(output.status.success(), "{output:?}");
    let result: Value = serde_json::from_slice(&output.stdout).expect("parse structured result");
    assert_eq!(result, json!({ "id": 42, "action": "restored" }));
    assert_eq!(
        requests,
        ["POST /admin/api/keys/42/undo-revoke.json HTTP/1.1"]
    );
}

#[test]
fn api_key_delete_permanently_removes_via_delete_verb() {
    let (output, requests) = run_key_command(
        &["api-key", "delete", "mock", "42"],
        vec![ok(r#"{"success":"OK"}"#)],
    );

    assert!(output.status.success(), "{output:?}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("Permanently deleted api key id:42"));
    assert_eq!(requests, ["DELETE /admin/api/keys/42.json HTTP/1.1"]);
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
    let reply = r#"{"key":{"id":42,"description":"bot","user_username":"system","truncated_key":"abcd","revoked_at":null}}"#;
    let (output, requests) = run_key_command(
        &["api-key", "show", "mock", "42", "--format", "json"],
        vec![ok(reply)],
    );
    assert!(output.status.success(), "{output:?}");
    let key: Value = serde_json::from_slice(&output.stdout).expect("parse key");
    assert_eq!(key, serde_json::from_str::<Value>(reply).unwrap()["key"]);
    assert_eq!(requests, ["GET /admin/api/keys/42.json HTTP/1.1"]);
}
