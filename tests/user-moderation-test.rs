// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! Check the HTTP methods, paths and form bodies sent by `dsc user`.
//! A moderation preview can look up an account but must never change it.

mod common;
use common::*;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

struct CapturedRequest {
    method: String,
    path: String,
    body: String,
    xhr: bool,
}

struct MockResponse {
    status: &'static str,
    body: &'static str,
}

/// Starts a mock Discourse that replies to each request in order with the
/// corresponding entry in `responses`, capturing method/path/body for
/// later assertion.
fn start_mock(responses: Vec<MockResponse>) -> (String, Arc<Mutex<Vec<CapturedRequest>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock listener");
    let addr = listener.local_addr().expect("mock addr");
    let requests = Arc::new(Mutex::new(Vec::new()));
    let thread_requests = Arc::clone(&requests);
    std::thread::spawn(move || {
        let mut responses = VecDeque::from(responses);
        for stream in listener.incoming().flatten() {
            let Some(response) = responses.pop_front() else {
                break;
            };
            handle_request(stream, response, &thread_requests);
        }
    });
    (format!("http://{addr}"), requests)
}

fn handle_request(
    mut stream: TcpStream,
    response: MockResponse,
    requests: &Mutex<Vec<CapturedRequest>>,
) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone mock stream"));
    let mut request_line = String::new();
    reader.read_line(&mut request_line).expect("request line");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("/").to_string();

    let mut content_length = 0usize;
    let mut xhr = false;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).expect("request header");
        if line == "\r\n" || line == "\n" || line.is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            if key.eq_ignore_ascii_case("content-length") {
                content_length = value.trim().parse().expect("content length");
            } else if key.eq_ignore_ascii_case("x-requested-with") {
                xhr = value.trim() == "XMLHttpRequest";
            }
        }
    }
    let mut body_bytes = vec![0u8; content_length];
    if content_length > 0 {
        reader.read_exact(&mut body_bytes).expect("request body");
    }
    let body = String::from_utf8_lossy(&body_bytes).into_owned();

    requests.lock().expect("request log").push(CapturedRequest {
        method,
        path,
        body,
        xhr,
    });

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

/// Decode one `application/x-www-form-urlencoded` body into a lookup map.
fn decode_form(body: &str) -> std::collections::HashMap<String, String> {
    body.split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (decode_form_component(key), decode_form_component(value))
        })
        .collect()
}

fn decode_form_component(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                match u8::from_str_radix(hex, 16) {
                    Ok(byte) => {
                        out.push(byte);
                        i += 3;
                    }
                    Err(_) => {
                        out.push(bytes[i]);
                        i += 1;
                    }
                }
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

const USER_DETAIL_BODY: &str = r#"{"user":{"id":42,"username":"troublemaker"}}"#;

#[test]
fn user_suspend_sends_the_exact_until_and_reason() {
    let (url, requests) = start_mock(vec![
        MockResponse {
            status: "200 OK",
            body: USER_DETAIL_BODY,
        },
        MockResponse {
            status: "200 OK",
            body: "{}",
        },
    ]);
    let dir = TempDir::new().expect("tempdir");
    let output = run_dsc(
        &[
            "user",
            "suspend",
            "mock",
            "troublemaker",
            "--until",
            "2027-01-01T00:00:00Z",
            "--reason",
            "spam",
        ],
        &config_for(&url, &dir),
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let seen = requests.lock().expect("request log");
    assert_eq!(seen[0].method, "GET");
    // The lookup must not count as a visit to the user's profile.
    assert_eq!(seen[0].path, "/u/troublemaker.json?skip_track_visit=true");
    assert_eq!(seen[1].method, "PUT");
    assert_eq!(seen[1].path, "/admin/users/42/suspend.json");
    let form = decode_form(&seen[1].body);
    assert_eq!(
        form.get("suspend_until").map(String::as_str),
        Some("2027-01-01T00:00:00Z")
    );
    assert_eq!(form.get("reason").map(String::as_str), Some("spam"));
}

#[test]
fn user_paths_keep_a_mistyped_username_in_one_segment() {
    for args in [
        &["--dry-run", "user", "unsilence", "mock", "Jane#1"][..],
        &["user", "groups", "list", "mock", "Jane#1"],
        &["user", "email-set", "mock", "Jane#1", "jane@example.test"],
    ] {
        let (url, requests) = start_mock(vec![MockResponse {
            status: "404 Not Found",
            body: "{}",
        }]);
        let dir = TempDir::new().expect("tempdir");
        let output = run_dsc(args, &config_for(&url, &dir));
        assert!(!output.status.success(), "{args:?} must fail");
        assert!(output.stdout.is_empty(), "{args:?}: {output:?}");
        let seen = requests.lock().expect("request log");
        assert_eq!(seen.len(), 1, "{args:?}");
        assert_eq!(seen[0].method, "GET", "{args:?}");
        assert_eq!(seen[0].path, "/u/Jane%231.json?skip_track_visit=true");
    }
}

#[test]
fn user_email_set_refuses_unsafe_usernames_before_lookup() {
    let (url, requests) = start_mock(vec![MockResponse {
        status: "200 OK",
        body: USER_DETAIL_BODY,
    }]);
    let dir = TempDir::new().expect("tempdir");
    let config = config_for(&url, &dir);
    for username in [".", "..", "a\nb", "a\x1bb", "a b"] {
        let args = [
            "-n",
            "user",
            "email-set",
            "mock",
            username,
            "a@example.test",
        ];
        for args in [&args[..], &args[1..]] {
            let output = run_dsc(args, &config);
            assert!(
                !output.status.success() && output.stdout.is_empty(),
                "{args:?}"
            );
            assert!(String::from_utf8_lossy(&output.stderr).contains("username"));
        }
    }
    assert!(requests.lock().expect("request log").is_empty());
}

#[test]
fn user_email_set_stops_at_an_invalid_profile_without_disclosing_it() {
    for (status, body) in [
        ("403 Forbidden", "profile-canary"),
        (
            "200 OK",
            r#"{"user":{"id":"profile-canary","username":"alice"}}"#,
        ),
        ("200 OK", r#"{"user":[1,"alice"]}"#),
        (
            "200 OK",
            r#"{"failed":"FAILED","user":{"id":1,"username":"alice"}}"#,
        ),
        (
            "200 OK",
            r#"{"user":{"id":1,"username":"alice","errors":["profile-canary"]}}"#,
        ),
    ] {
        let (url, requests) = start_mock(vec![
            MockResponse { status, body },
            MockResponse { status, body },
        ]);
        let dir = TempDir::new().expect("tempdir");
        let config = config_for(&url, &dir);
        let args = ["-n", "user", "email-set", "mock", "alice", "a@example.test"];
        for args in [&args[..], &args[1..]] {
            let output = run_dsc(args, &config);
            assert!(
                !output.status.success() && output.stdout.is_empty(),
                "{body}"
            );
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(
                error.contains("user detail") && !error.contains("canary"),
                "{error}"
            );
        }
        let seen = requests.lock().expect("request log");
        assert_eq!(seen.len(), 2);
        assert!(seen.iter().all(|request| request.method == "GET"));
    }
}

/// Exercise the alias and check the complete request even when the PUT fails.
fn run_email_change(reply: MockResponse) -> std::process::Output {
    let (url, requests) = start_mock(vec![
        MockResponse {
            status: "200 OK",
            body: r#"{"user":{"id":42,"username":"Zoë"}}"#,
        },
        reply,
    ]);
    let dir = TempDir::new().expect("tempdir");
    let output = run_dsc(
        &["user", "email", "mock", "zoË", "a+b@example.test"],
        &config_for(&url, &dir),
    );
    let seen = requests.lock().expect("request log");
    assert_eq!(seen.len(), 2, "{output:?}");
    assert_eq!(seen[0].method, "GET");
    assert_eq!(seen[0].path, "/u/zo%C3%8B.json?skip_track_visit=true");
    assert_eq!(seen[1].method, "PUT");
    assert_eq!(seen[1].path, "/u/Zo%C3%AB/preferences/email.json");
    assert_eq!(seen[1].body, "email=a%2Bb%40example.test");
    output
}

#[test]
fn user_email_alias_sends_one_put_to_the_canonical_username() {
    let output = run_email_change(MockResponse {
        status: "204 No Content",
        body: "",
    });
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "Requested a+b@example.test as the primary email for Zoë (id:42)\n"
    );
}

#[test]
fn user_email_set_rejects_unconfirmed_requests_without_disclosing_the_reply() {
    for (status, body) in [
        ("200 OK", r#"{"failed":"FAILED"}"#),
        ("200 OK", r#"{"success":"OK","errors":["email-canary"]}"#),
        ("200 OK", "<html>email-canary</html>"),
        ("422 Unprocessable Entity", "email-canary"),
    ] {
        let output = run_email_change(MockResponse { status, body });
        assert!(
            !output.status.success() && output.stdout.is_empty(),
            "{body}"
        );
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(
            error.contains("email") && !error.contains("canary"),
            "{error}"
        );
    }
}

#[test]
fn user_unsuspend_sends_no_body() {
    let (url, requests) = start_mock(vec![
        MockResponse {
            status: "200 OK",
            body: USER_DETAIL_BODY,
        },
        MockResponse {
            status: "200 OK",
            body: "{}",
        },
    ]);
    let dir = TempDir::new().expect("tempdir");
    let output = run_dsc(
        &["user", "unsuspend", "mock", "troublemaker"],
        &config_for(&url, &dir),
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let seen = requests.lock().expect("request log");
    assert_eq!(seen[1].method, "PUT");
    assert_eq!(seen[1].path, "/admin/users/42/unsuspend.json");
    assert!(seen[1].body.is_empty());
}

#[test]
fn user_silence_omits_empty_until_and_reason() {
    let (url, requests) = start_mock(vec![
        MockResponse {
            status: "200 OK",
            body: USER_DETAIL_BODY,
        },
        MockResponse {
            status: "200 OK",
            body: "{}",
        },
    ]);
    let dir = TempDir::new().expect("tempdir");
    let output = run_dsc(
        &["user", "silence", "mock", "troublemaker"],
        &config_for(&url, &dir),
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let seen = requests.lock().expect("request log");
    assert_eq!(seen[1].method, "PUT");
    assert_eq!(seen[1].path, "/admin/users/42/silence.json");
    assert!(
        seen[1].body.is_empty(),
        "no --until/--reason must send no form fields, got {:?}",
        seen[1].body
    );
}

#[test]
fn user_silence_sends_supplied_until_and_reason() {
    let (url, requests) = start_mock(vec![
        MockResponse {
            status: "200 OK",
            body: USER_DETAIL_BODY,
        },
        MockResponse {
            status: "200 OK",
            body: "{}",
        },
    ]);
    let dir = TempDir::new().expect("tempdir");
    let output = run_dsc(
        &[
            "user",
            "silence",
            "mock",
            "troublemaker",
            "--until",
            "2027-02-01T00:00:00Z",
            "--reason",
            "flooding",
        ],
        &config_for(&url, &dir),
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    let seen = requests.lock().expect("request log");
    let form = decode_form(&seen[1].body);
    assert_eq!(
        form.get("silenced_till").map(String::as_str),
        Some("2027-02-01T00:00:00Z")
    );
    assert_eq!(form.get("reason").map(String::as_str), Some("flooding"));
}

fn run_grant_admin(response: MockResponse) -> std::process::Output {
    let (url, requests) = start_mock(vec![
        MockResponse {
            status: "200 OK",
            body: USER_DETAIL_BODY,
        },
        response,
    ]);
    let dir = TempDir::new().expect("tempdir");
    let output = run_dsc(
        &["user", "promote", "mock", "TroubleMaker", "--role", "admin"],
        &config_for(&url, &dir),
    );

    let seen = requests.lock().expect("request log");
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].method, "GET");
    assert_eq!(seen[0].path, "/u/TroubleMaker.json?skip_track_visit=true");
    assert_eq!(seen[1].method, "PUT");
    assert_eq!(seen[1].path, "/admin/users/42/grant_admin.json");
    assert!(
        seen[1].xhr,
        "request a JSON challenge instead of a redirect"
    );
    assert!(seen[1].body.is_empty());
    output
}

#[test]
fn user_promote_admin_reports_the_resolved_account() {
    let output = run_grant_admin(MockResponse {
        status: "200 OK",
        body: r#"{"success":"OK"}"#,
    });
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, b"Granted admin to troublemaker (id:42)\n");
}

#[test]
fn user_promote_admin_does_not_report_a_pending_grant_as_complete() {
    let output = run_grant_admin(MockResponse {
        status: "200 OK",
        body: r#"{"success":"OK","email_confirmation_required":true}"#,
    });
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("email confirmation"), "{error}");
}

#[test]
fn user_promote_admin_does_not_print_a_second_factor_challenge() {
    let output = run_grant_admin(MockResponse {
        status: "403 Forbidden",
        body: r#"{"second_factor_challenge_nonce":"mock-challenge"}"#,
    });
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(error.contains("second factor"), "{error}");
    assert!(!error.contains("mock-challenge"));
}

#[test]
fn user_demote_moderator_hits_revoke_moderation() {
    let (url, requests) = start_mock(vec![
        MockResponse {
            status: "200 OK",
            body: USER_DETAIL_BODY,
        },
        MockResponse {
            status: "200 OK",
            body: "{}",
        },
    ]);
    let dir = TempDir::new().expect("tempdir");
    let output = run_dsc(
        &[
            "user",
            "demote",
            "mock",
            "troublemaker",
            "--role",
            "moderator",
        ],
        &config_for(&url, &dir),
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );

    assert_eq!(
        output.stdout,
        b"Revoked moderator from troublemaker (id:42)\n"
    );
    let seen = requests.lock().expect("request log");
    assert_eq!(seen[1].method, "PUT");
    assert_eq!(seen[1].path, "/admin/users/42/revoke_moderation.json");
}

#[test]
fn mismatched_profile_stops_the_preview_and_the_write() {
    for command in [
        &["user", "groups", "add", "mock", "other", "41"][..],
        &["user", "groups", "remove", "mock", "other", "41"],
        &["user", "groups", "list", "mock", "other"],
        &["user", "promote", "mock", "other", "--role", "moderator"],
        &["user", "email-set", "mock", "other", "a@example.test"],
    ] {
        let (url, requests) = start_mock(vec![
            MockResponse {
                status: "200 OK",
                body: USER_DETAIL_BODY,
            },
            MockResponse {
                status: "200 OK",
                body: USER_DETAIL_BODY,
            },
        ]);
        let dir = TempDir::new().expect("tempdir");
        let config = config_for(&url, &dir);
        let preview = [&["--dry-run"][..], command].concat();
        for args in [&preview[..], command] {
            let output = run_dsc(args, &config);
            assert!(!output.status.success(), "{args:?}");
            assert!(output.stdout.is_empty(), "{args:?}");
            let error = String::from_utf8_lossy(&output.stderr);
            assert!(error.contains("different account"), "{args:?}: {error}");
        }
        let seen = requests.lock().expect("request log");
        assert_eq!(seen.len(), 2);
        for request in seen.iter() {
            assert_eq!(request.method, "GET");
            assert_eq!(request.path, "/u/other.json?skip_track_visit=true");
        }
    }
}

#[test]
fn user_groups_refuses_a_list_of_names_before_any_request() {
    let (url, requests) = start_mock(vec![MockResponse {
        status: "200 OK",
        body: USER_DETAIL_BODY,
    }]);
    let dir = TempDir::new().expect("tempdir");
    let config = config_for(&url, &dir);
    for verb in ["add", "remove"] {
        let args = ["-n", "user", "groups", verb, "mock", "alice,bob", "41"];
        for args in [&args[..], &args[1..]] {
            let output = run_dsc(args, &config);
            assert!(!output.status.success(), "{args:?}");
            assert!(output.stdout.is_empty());
            assert!(String::from_utf8_lossy(&output.stderr).contains("single non-empty username"));
        }
    }
    assert!(requests.lock().expect("request log").is_empty());
}

#[test]
fn user_groups_preview_encodes_the_canonical_username_and_shows_a_signed_id() {
    let (url, requests) = start_mock(vec![MockResponse {
        status: "200 OK",
        body: r#"{"user":{"id":-2,"username":"Zoë"}}"#,
    }]);
    let dir = TempDir::new().expect("tempdir");
    let output = run_dsc(
        &["-n", "user", "groups", "remove", "mock", "zoË", "41"],
        &config_for(&url, &dir),
    );
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "[dry-run] mock: would remove Zoë (id:-2) from group 41 (DELETE /groups/41/members.json?usernames=Zo%C3%AB)\n"
    );
    let seen = requests.lock().expect("request log");
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].method, "GET");
    assert_eq!(seen[0].path, "/u/zo%C3%8B.json?skip_track_visit=true");
}

fn run_group_change(verb: &str, reply: &'static str) -> std::process::Output {
    let (url, requests) = start_mock(vec![
        MockResponse {
            status: "200 OK",
            body: r#"{"user":{"id":42,"username":"Zoë"}}"#,
        },
        MockResponse {
            status: "200 OK",
            body: reply,
        },
    ]);
    let dir = TempDir::new().expect("tempdir");
    let output = run_dsc(
        &["user", "groups", verb, "mock", "zoË", "41"],
        &config_for(&url, &dir),
    );
    let seen = requests.lock().expect("request log");
    assert_eq!(seen.len(), 2, "{output:?}");
    assert_eq!(seen[0].method, "GET");
    assert_eq!(seen[0].path, "/u/zo%C3%8B.json?skip_track_visit=true");
    let write = &seen[1];
    match verb {
        "add" => {
            assert_eq!(write.method, "PUT");
            assert_eq!(write.path, "/groups/41/members.json");
            assert_eq!(write.body, "usernames=Zo%C3%AB&notify_users=false");
        }
        "remove" => {
            assert_eq!(write.method, "DELETE");
            assert_eq!(write.path, "/groups/41/members.json?usernames=Zo%C3%AB");
            assert!(
                write.body.is_empty(),
                "unexpected DELETE body: {:?}",
                write.body
            );
        }
        _ => unreachable!(),
    }
    output
}

#[test]
fn user_groups_reports_the_change_for_the_resolved_account() {
    for (verb, reply, expected) in [
        (
            "add",
            r#"{"success":"OK","usernames":["Zoë"],"emails":[]}"#,
            "Added Zoë to group 41",
        ),
        (
            "remove",
            r#"{"success":"OK","usernames":["Zoë"],"skipped_usernames":[]}"#,
            "Removed Zoë from group 41",
        ),
        (
            "remove",
            r#"{"success":"OK","usernames":[],"skipped_usernames":["Zoë"]}"#,
            "Zoë was not a member of group 41",
        ),
    ] {
        let output = run_group_change(verb, reply);
        assert!(output.status.success(), "{output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim_end(), expected);
    }
}

#[test]
fn user_groups_does_not_claim_unconfirmed_changes() {
    for (verb, reply) in [
        ("add", r#"{"success":"OK","usernames":["other"]}"#),
        ("add", r#"{"success":"OK","usernames":["Zoë",42]}"#),
        ("add", r#"{"success":false,"usernames":["Zoë"]}"#),
        ("add", r#"{"errors":["could not add user"]}"#),
        ("remove", r#"{"success":"OK","usernames":["other"]}"#),
        ("remove", r#"{"failed":"FAILED","usernames":["Zoë"]}"#),
        (
            "remove",
            r#"{"errors":["could not remove user"],"usernames":["Zoë"]}"#,
        ),
        (
            "remove",
            r#"{"success":"OK","usernames":["Zoë"],"skipped_usernames":["Zoë"]}"#,
        ),
        ("remove", r#"{"usernames":[],"skipped_usernames":[]}"#),
        ("remove", "<html>Unexpected response</html>"),
    ] {
        let output = run_group_change(verb, reply);
        assert!(!output.status.success(), "{verb} {reply}");
        assert!(output.stdout.is_empty(), "{verb} {reply}");
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(error.contains("group 41"), "{verb} {reply}: {error}");
    }
}
