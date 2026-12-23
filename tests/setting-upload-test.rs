// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! The upload, binding and verification requests all go to this loopback server.
//! Wire examples: Discourse 93e3861, `spec/requests/uploads_controller_spec.rb`
//! and `spec/requests/admin/site_settings_controller_spec.rb`.

mod common;

use common::{run_dsc, write_temp_config};
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::Output;
use std::time::Duration;
use tempfile::TempDir;

const GET: &str = "GET /admin/site_settings.json";
const POST: &str = "POST /uploads.json";
const PUT: &str = "PUT /admin/site_settings/llms_txt.json";
const CONTENT: &str = "private-upload-content";
const OLD: &str = "/uploads/old.txt";
const NEW: &str = "/uploads/default/new.txt";
const OTHER: &str = "/uploads/another-admin.txt";

type Step = (&'static str, u16, Value);

fn catalogue(value: impl Into<Value>) -> Step {
    (
        GET,
        200,
        json!({"site_settings": [
            {"setting":"other", "type":"string", "value":"secret-canary"},
            {"setting":"llms_txt", "type":"upload", "value":value.into()}
        ]}),
    )
}

fn uploaded() -> Step {
    (
        POST,
        200,
        json!({"id": 123, "url": NEW, "short_url": "upload://short.txt"}),
    )
}

fn check_multipart(content_type: &str, body: &str) {
    let boundary = content_type
        .strip_prefix("multipart/form-data; boundary=")
        .unwrap();
    let parts: Vec<_> = body.split(&format!("--{boundary}")).collect();
    assert_eq!(parts.len(), 7, "expected five multipart fields");
    for (field, value) in [
        ("file\"; filename=\"llms.txt", CONTENT),
        ("upload_type", "site_setting"),
        ("for_site_setting", "true"),
        ("site_setting_name", "llms_txt"),
        ("synchronous", "true"),
    ] {
        let part =
            format!("\r\nContent-Disposition: form-data; name=\"{field}\"\r\n\r\n{value}\r\n");
        assert!(parts.contains(&part.as_str()), "missing {field}: {parts:?}");
    }
}

fn serve(listener: TcpListener, steps: Vec<Step>) {
    let mut expected = steps.into_iter();
    for stream in listener.incoming() {
        let mut stream = stream.unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(&stream);
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap() == 0 {
            break; // The test closes a final empty connection after the CLI exits.
        }
        let (request, status, response) = expected
            .next()
            .unwrap_or_else(|| panic!("unexpected {line}"));
        assert_eq!(line.trim_end(), format!("{request} HTTP/1.1"));
        let mut headers = std::collections::BTreeMap::new();
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            let (key, value) = line.split_once(':').unwrap();
            headers.insert(key.to_ascii_lowercase(), value.trim().to_owned());
        }
        assert_eq!(headers["api-key"], "key-canary");
        assert_eq!(headers["api-username"], "operator");
        let length = headers
            .get("content-length")
            .map_or(0, |s| s.parse().unwrap());
        let mut bytes = vec![0; length];
        reader.read_exact(&mut bytes).unwrap();
        let body = String::from_utf8(bytes).unwrap();
        match request {
            GET => assert!(body.is_empty()),
            POST => check_multipart(&headers["content-type"], &body),
            PUT => {
                assert_eq!(headers["content-type"], "application/x-www-form-urlencoded");
                assert_eq!(body, "llms_txt=%2Fuploads%2Fdefault%2Fnew.txt");
            }
            _ => unreachable!(),
        }
        if status == 0 {
            continue; // Drop the connection after receiving the request.
        }
        let text = if status == 204 {
            String::new()
        } else {
            response.to_string()
        };
        write!(stream, "HTTP/1.1 {status} Mock\r\nConnection: close\r\nContent-Type: application/json\r\nRetry-After: 1\r\nContent-Length: {}\r\n\r\n{text}", text.len()).unwrap();
    }
    assert!(expected.next().is_none(), "missing requests");
}

fn run(steps: Vec<Step>, flags: &[&str]) -> Output {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("llms.txt");
    fs::write(&file, CONTENT).unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let config = write_temp_config(
        &dir,
        &format!(
            "[[discourse]]\nname = 'mock'\nbaseurl = 'http://{addr}'\napikey = 'key-canary'\napi_username = 'operator'\n"
        ),
    );
    let server = std::thread::spawn(move || serve(listener, steps));
    let mut args = vec![
        "setting",
        "upload",
        "mock",
        "llms_txt",
        file.to_str().unwrap(),
    ];
    args.extend_from_slice(flags);
    let out = run_dsc(&args, &config);
    let _ = TcpStream::connect(addr);
    server.join().unwrap();
    for stream in [&out.stdout, &out.stderr] {
        let text = String::from_utf8_lossy(stream);
        for sensitive in [CONTENT, "key-canary", "secret-canary"] {
            assert!(!text.contains(sensitive), "leaked {sensitive}: {text}");
        }
    }
    out
}

fn failure(steps: Vec<Step>) -> String {
    let out = run(steps, &["-f", "json"]);
    assert!(!out.status.success(), "{out:?}");
    assert!(out.stdout.is_empty(), "{out:?}");
    String::from_utf8(out.stderr).unwrap()
}

#[test]
fn preview_describes_upload_and_conditional_binding_without_writes() {
    let out = run(vec![catalogue(OLD)], &["-n", "-f", "json"]);
    assert!(out.status.success(), "{out:?}");
    let plan: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(plan["status"], "planned");
    assert_eq!(plan["previous_value"], OLD);
    assert_eq!(plan["size_bytes"], CONTENT.len());
    assert!(plan["file"].as_str().unwrap().ends_with("llms.txt"));
    assert_eq!(
        plan["upload"],
        json!({
            "method":"POST", "path":"/uploads.json", "fields":{
                "upload_type":"site_setting", "for_site_setting":"true",
                "site_setting_name":"llms_txt", "synchronous":"true"
            }
        })
    );
    assert_eq!(plan["bind"]["path"], "/admin/site_settings/llms_txt.json");
    assert_eq!(plan["bind"]["field"], "llms_txt");
    assert_eq!(plan["bind"]["source"], "url");
    assert_eq!(plan["bind"]["if_unchanged"], true);
    assert_eq!(plan["recheck"], "/admin/site_settings.json");
    assert_eq!(plan["verify"], "/admin/site_settings.json");
    let text = run(vec![catalogue(OLD)], &["--dry-run"]);
    assert!(text.status.success());
    let stdout = String::from_utf8(text.stdout).unwrap();
    for expected in [POST, PUT, GET, OLD, "llms.txt", "upload_type=site_setting"] {
        assert!(stdout.contains(expected), "{stdout}");
    }
}

#[test]
fn upload_retries_only_a_rejection_then_binds_raw_url_and_verifies() {
    let out = run(
        vec![
            catalogue(OLD),
            (POST, 429, Value::Null),
            uploaded(),
            catalogue(OLD),
            (PUT, 204, Value::Null),
            catalogue(NEW),
        ],
        &["-f", "json"],
    );
    assert!(out.status.success(), "{out:?}");
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        result,
        json!({
            "discourse":"mock", "setting":"llms_txt", "previous_value":OLD,
            "status":"updated", "upload_id":123, "upload_url":NEW, "value":NEW
        })
    );
}

#[test]
fn first_upload_preserves_the_unset_value_for_rollback() {
    for previous in [Value::Null, json!("")] {
        let out = run(
            vec![
                catalogue(previous.clone()),
                uploaded(),
                catalogue(previous.clone()),
                (PUT, 204, Value::Null),
                catalogue(NEW),
            ],
            &["-f", "json"],
        );
        assert!(out.status.success(), "{out:?}");
        let result: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(result.get("previous_value"), Some(&previous));
        assert_eq!(result["status"], "updated");
        assert_eq!(result["value"], NEW);
    }
    let out = run(vec![catalogue(NEW), uploaded(), catalogue(NEW)], &[]);
    assert!(out.status.success(), "{out:?}");
    assert_eq!(
        String::from_utf8(out.stdout).unwrap().trim(),
        format!("mock: llms_txt unchanged: {NEW} (upload 123, previous: {NEW})")
    );
}

#[test]
fn reuse_skips_put_and_a_concurrent_change_blocks_it() {
    let out = run(
        vec![catalogue(NEW), uploaded(), catalogue(NEW)],
        &["-f", "yaml"],
    );
    assert!(out.status.success(), "{out:?}");
    let result: Value = serde_yaml::from_slice(&out.stdout).unwrap();
    assert_eq!(result["status"], "unchanged");
    assert_eq!(result["value"], NEW);
    let error = failure(vec![catalogue(OLD), uploaded(), catalogue(OTHER)]);
    assert!(
        error.contains("changed during upload") && error.contains(OTHER),
        "{error}"
    );
    let error = failure(vec![catalogue(OLD), uploaded(), (GET, 403, Value::Null)]);
    for expected in ["upload 123", NEW, OLD, "no binding attempted", "403"] {
        assert!(error.contains(expected), "missing {expected}: {error}");
    }
}

#[test]
fn upload_rejects_invalid_catalogue_entries_before_post() {
    let valid = json!({"setting":"llms_txt","type":"upload","value":null});
    for rows in [
        json!([]),
        json!([{"setting":"llms_txt_alt","type":"upload","value":null}]),
        json!([valid, valid]),
        json!([{"setting":"llms_txt","type":"string","value":"secret-canary"}]),
        json!([{"setting":"llms_txt","type":"uploaded_image_list","value":""}]),
        json!([{"setting":"llms_txt","type":"upload","secret":true,"value":null}]),
        json!([{"setting":"llms_txt","type":"upload","hidden":true,"value":""}]),
        json!([{"setting":"llms_txt","type":"upload","configurable":false,"value":""}]),
        json!([{"setting":"llms_txt","type":"upload","hard_deprecated":true,"value":null}]),
        json!([{"setting":"llms_txt","type":"upload","deprecated":{"override":false},"value":null}]),
        json!([{"setting":"llms_txt","type":"upload","value":"//user:secret-canary@cdn/file"}]),
        json!([{"setting":"llms_txt","type":"upload"}]),
    ] {
        failure(vec![(GET, 200, json!({"site_settings":rows}))]);
    }
}

#[test]
fn invalid_or_unconfirmed_uploads_never_bind_or_retry() {
    for (status, response) in [
        (0, Value::Null),
        (422, json!({"errors":[CONTENT]})),
        (200, json!({"url":NEW})),
        (200, json!({"id":0,"url":NEW})),
        (200, json!({"id":123,"url":" "})),
        (200, json!({"id":123,"url":"upload://short.txt"})),
        (200, json!({"id":123,"url":"/file?token=secret-canary"})),
        (200, json!({"id":123,"short_url":"upload://short.txt"})),
    ] {
        let error = failure(vec![catalogue(Value::Null), (POST, status, response)]);
        assert!(error.contains("upload"), "{error}");
        if status == 422 {
            assert!(
                error.contains("422") && error.contains("file type"),
                "{error}"
            );
        }
    }
}

#[test]
fn bind_and_verification_failures_report_recovery_details_without_rollback() {
    for (put_status, readback, message) in [
        (422, catalogue(OLD), "observed value"),
        (0, catalogue(NEW), "binding failed"),
        (
            422,
            (GET, 503, json!({"error":"secret-canary"})),
            "current value unknown",
        ),
        (204, catalogue(OTHER), OTHER),
        (204, catalogue(""), "observed <unset>"),
        (204, (GET, 403, Value::Null), "current value unknown"),
    ] {
        let error = failure(vec![
            catalogue(OLD),
            uploaded(),
            catalogue(OLD),
            (PUT, put_status, json!({"error":"secret-canary"})),
            readback,
        ]);
        for expected in ["upload 123", NEW, OLD, message] {
            assert!(error.contains(expected), "missing {expected}: {error}");
        }
    }
}

#[test]
fn invalid_input_never_reaches_the_forum() {
    let dir = TempDir::new().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let server = std::thread::spawn(move || serve(listener, vec![]));
    let config = write_temp_config(
        &dir,
        &format!(
            "[[discourse]]\nname = 'mock'\nbaseurl = 'http://{addr}'\napikey = 'key-canary'\napi_username = 'operator'\n\
             [[discourse]]\nname = 'no-key'\nbaseurl = 'http://{addr}/other'\n"
        ),
    );
    let empty = dir.path().join("empty");
    fs::write(&empty, "").unwrap();
    for (name, file) in [
        ("logo", dir.path()),
        ("logo", &empty),
        ("logo", &dir.path().join("missing")),
        ("logo?other", &config),
        ("bulk_update", &config),
    ] {
        for mode in [&["--dry-run"][..], &[][..]] {
            let mut args = vec!["setting", "upload", "mock", name, file.to_str().unwrap()];
            args.extend_from_slice(mode);
            assert!(!run_dsc(&args, &config).status.success());
        }
    }
    let out = run_dsc(
        &[
            "setting",
            "upload",
            "no-key",
            "logo",
            config.to_str().unwrap(),
        ],
        &config,
    );
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("apikey/api_username"),
        "{out:?}"
    );
    let _ = TcpStream::connect(addr);
    server.join().unwrap();
}
