// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! `dsc permalink` against a mock Discourse: exact routes and form payloads,
//! create idempotence and conflict refusal, update/delete reads, and dry-run
//! plans that match the real request while sending nothing mutating.

mod common;
use common::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

/// The forum's permalinks, as `GET /admin/permalinks.json` returns them
/// (newest first, bare array).
const LIST: &str = r#"[
  {"id":12,"url":"t/old-topic/34","topic_id":null,"topic_title":null,"post_id":null,"category_id":null,"category_name":null,"external_url":"https://example.test/blog/old-topic/","tag_id":null,"tag_name":null,"user_id":null,"username":null},
  {"id":11,"url":"t/old-topic/345","topic_id":80,"topic_title":"Kept topic","post_id":null,"category_id":null,"external_url":null,"tag_id":null,"tag_name":null,"user_id":null,"username":null}
]"#;

type Log = Arc<Mutex<Vec<String>>>;

fn respond(method: &str, path: &str) -> (u16, String) {
    let rows = || serde_json::from_str::<Vec<serde_json::Value>>(LIST).expect("permalink fixture");
    let row = |id: u64| {
        rows()
            .into_iter()
            .find(|row| row["id"] == id)
            .expect("known permalink")
    };
    let route = path.split('?').next().unwrap_or(path);
    match (method, route) {
        ("GET", "/admin/permalinks.json") => {
            let filter = path
                .split_once("filter=")
                .map(|(_, f)| f.replace("%2F", "/"))
                .unwrap_or_default();
            let rows: Vec<_> = rows()
                .into_iter()
                .filter(|row| {
                    let url = row["url"].as_str().unwrap_or_default();
                    let external = row["external_url"].as_str().unwrap_or_default();
                    url.contains(&filter) || external.contains(&filter)
                })
                .collect();
            (200, serde_json::to_string(&rows).unwrap())
        }
        // The lookup for 98 deliberately returns 12. The update for 11
        // below also returns 12, but only after a correct lookup.
        ("GET", "/admin/permalinks/12.json" | "/admin/permalinks/98.json") => {
            (200, serde_json::json!({ "permalink": row(12) }).to_string())
        }
        ("GET", "/admin/permalinks/11.json") => (200, row(11).to_string()),
        ("GET", "/admin/permalinks/99.json") => (404, r#"{"errors":["not found"]}"#.to_string()),
        ("GET", "/tags.json") => (
            200,
            r#"{"tags":[{"id":1,"text":"rust","count":1,"pm_count":0}]}"#.to_string(),
        ),
        ("POST", "/admin/permalinks.json") => (
            200,
            r#"{"permalink":{"id":13,"url":"t/retired/9","external_url":"https://example.test/new/","topic_id":null,"tag_id":null,"user_id":null}}"#.to_string(),
        ),
        ("PUT", "/admin/permalinks/11.json" | "/admin/permalinks/12.json") => (
            200,
            r#"{"permalink":{"id":12,"url":"t/old-topic/34","category_id":4,"category_name":"News","external_url":null,"tag_id":null,"user_id":null}}"#.to_string(),
        ),
        ("DELETE", "/admin/permalinks/12.json") => (200, r#"{"success":"OK"}"#.to_string()),
        _ => (404, r#"{"errors":["unexpected route"]}"#.to_string()),
    }
}

fn handle(mut stream: TcpStream, log: &Log) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone stream"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() || request_line.trim().is_empty() {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("/").to_string();
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some(v) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            content_length = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        let _ = reader.read_exact(&mut body);
    }
    log.lock().expect("log").push(format!(
        "{method} {path}\n{}",
        String::from_utf8_lossy(&body)
    ));
    let (status, payload) = respond(&method, &path);
    let reason = if status == 200 { "OK" } else { "Not Found" };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    let _ = stream.write_all(response.as_bytes());
}

fn start_mock() -> (String, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let thread_log = Arc::clone(&log);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            handle(stream, &thread_log);
        }
    });
    (format!("http://{addr}"), log)
}

fn setup() -> (TempDir, PathBuf, Log) {
    let (url, log) = start_mock();
    let dir = TempDir::new().expect("tempdir");
    let config = write_temp_config(
        &dir,
        &format!(
            "[[discourse]]\nname = \"mock\"\nbaseurl = \"{url}\"\napikey = \"key\"\napi_username = \"system\"\n"
        ),
    );
    (dir, config, log)
}

fn requests(log: &Log) -> Vec<String> {
    log.lock().expect("log").clone()
}

fn mutating(log: &Log) -> Vec<String> {
    requests(log)
        .into_iter()
        .filter(|r| !r.starts_with("GET "))
        .collect()
}

fn run(args: &[&str], config: &Path) -> (String, String, bool) {
    let out = run_dsc(args, config);
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.success(),
    )
}

#[test]
fn list_passes_filter_and_formats_rows() {
    let (_dir, config, log) = setup();
    let (stdout, stderr, ok) = run(
        &["permalink", "list", "mock", "--filter", "t/old-topic/34"],
        &config,
    );
    assert!(ok, "{stderr}");
    assert_eq!(
        requests(&log)[0].lines().next().unwrap(),
        "GET /admin/permalinks.json?filter=t%2Fold-topic%2F34"
    );
    assert!(stdout.contains("id:12"), "{stdout}");
    assert!(stdout.contains("external_url:https://example.test/blog/old-topic/"));
    assert!(stdout.contains("id:11") && stdout.contains("topic:80 (Kept topic)"));

    let (json, stderr, ok) = run(&["permalink", "list", "mock", "-f", "json"], &config);
    assert!(ok, "{stderr}");
    let rows: Vec<serde_json::Value> = serde_json::from_str(&json).expect("json");
    assert_eq!(rows.len(), 2);

    let (empty, _, ok) = run(
        &["permalink", "list", "mock", "--filter", "nomatch"],
        &config,
    );
    assert!(ok);
    assert_eq!(empty.trim(), "No permalinks found.");
}

#[test]
fn show_reports_missing_permalinks() {
    let (_dir, config, _log) = setup();
    let (stdout, _, ok) = run(&["permalink", "show", "mock", "12"], &config);
    assert!(ok);
    assert!(stdout.contains("url:    t/old-topic/34"), "{stdout}");
    let (_, stderr, ok) = run(&["permalink", "show", "mock", "99"], &config);
    assert!(!ok);
    assert!(stderr.contains("permalink not found: 99"), "{stderr}");
}

#[test]
fn mismatched_lookup_stops_before_displaying_planning_or_writing() {
    let (_dir, config, log) = setup();
    let cases: &[&[&str]] = &[
        &["permalink", "show", "mock", "98", "-f", "json"],
        &["-n", "permalink", "delete", "mock", "98"],
        &["permalink", "delete", "mock", "98"],
        &["-n", "permalink", "update", "mock", "98", "--to-topic", "4"],
        &["permalink", "update", "mock", "98", "--to-topic", "4"],
    ];
    for args in cases {
        let (stdout, stderr, ok) = run(args, &config);
        assert!(!ok && stdout.is_empty(), "{args:?}: {stdout}");
        assert!(
            stderr.contains("requested permalink 98, got 12"),
            "{args:?}: {stderr}"
        );
    }
    assert_eq!(
        requests(&log),
        vec!["GET /admin/permalinks/98.json\n"; cases.len()]
    );
}

#[test]
fn update_does_not_report_success_for_another_permalink() {
    let (_dir, config, log) = setup();
    let (stdout, stderr, ok) = run(
        &["permalink", "update", "mock", "11", "--to-category", "4"],
        &config,
    );
    assert!(!ok && stdout.is_empty(), "{stdout}");
    assert!(
        stderr.contains("requested permalink 11, got 12"),
        "{stderr}"
    );
    assert!(
        stderr.contains("check its state before retrying"),
        "{stderr}"
    );
    let writes = mutating(&log);
    assert_eq!(writes.len(), 1, "{writes:?}");
    assert!(writes[0].starts_with("PUT /admin/permalinks/11.json\n"));
}

#[test]
fn create_dry_run_plan_matches_the_real_request() {
    let (_dir, config, log) = setup();
    let args = [
        "permalink",
        "create",
        "mock",
        "/t/retired/9",
        "--to-external-url",
        "https://example.test/new/",
    ];
    let mut dry = vec!["-n"];
    dry.extend(args);
    let (plan, stderr, ok) = run(&dry, &config);
    assert!(ok, "{stderr}");
    assert!(
        mutating(&log).is_empty(),
        "dry run mutated: {:?}",
        mutating(&log)
    );
    assert!(plan.starts_with("[dry-run] mock: would create permalink t/retired/9"));
    assert!(plan.contains("permalink[url]=t/retired/9"));
    assert!(plan.contains("permalink[permalink_type]=external_url"));
    assert!(plan.contains("permalink[permalink_type_value]=https://example.test/new/"));

    let mut real = args.to_vec();
    real.extend(["-f", "json"]);
    let (stdout, stderr, ok) = run(&real, &config);
    assert!(ok, "{stderr}");
    let posts = mutating(&log);
    assert_eq!(posts.len(), 1, "{posts:?}");
    let (line, body) = posts[0].split_once('\n').unwrap();
    assert_eq!(line, "POST /admin/permalinks.json");
    let mut fields: Vec<&str> = body.split('&').collect();
    fields.sort_unstable();
    assert_eq!(
        fields,
        [
            "permalink%5Bpermalink_type%5D=external_url",
            "permalink%5Bpermalink_type_value%5D=https%3A%2F%2Fexample.test%2Fnew%2F",
            "permalink%5Burl%5D=t%2Fretired%2F9",
        ]
    );
    let result: serde_json::Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(result["action"], "created");
    assert_eq!(result["permalink"]["id"], 13);
}

#[test]
fn create_is_idempotent_and_refuses_a_different_target() {
    let (_dir, config, log) = setup();
    // `t/old-topic/34` is a substring of `t/old-topic/345`; only the exact
    // row counts.
    let (stdout, stderr, ok) = run(
        &[
            "permalink",
            "create",
            "mock",
            "t/old-topic/34",
            "--to-external-url",
            "https://example.test/blog/old-topic/",
        ],
        &config,
    );
    assert!(ok, "{stderr}");
    assert!(stdout.starts_with("Unchanged permalink id:12"), "{stdout}");

    let (_, stderr, ok) = run(
        &[
            "permalink",
            "create",
            "mock",
            "t/old-topic/34",
            "--to-topic",
            "80",
        ],
        &config,
    );
    assert!(!ok);
    assert!(stderr.contains("already exists (id:12)"), "{stderr}");
    assert!(stderr.contains("dsc permalink update mock 12"), "{stderr}");
    assert!(mutating(&log).is_empty(), "{:?}", mutating(&log));
}

#[test]
fn create_validates_before_any_request() {
    let (_dir, config, log) = setup();
    for args in [
        &[
            "permalink",
            "create",
            "mock",
            "https://forum.example/t/x/1",
            "--to-topic",
            "1",
        ][..],
        &[
            "permalink",
            "create",
            "mock",
            "t/x/1",
            "--to-external-url",
            "example.test/x",
        ],
        &["permalink", "create", "mock", "/", "--to-topic", "1"],
    ] {
        let (_, _, ok) = run(args, &config);
        assert!(!ok, "{args:?} should be refused");
    }
    assert!(requests(&log).is_empty(), "{:?}", requests(&log));

    let (_, stderr, ok) = run(
        &[
            "permalink",
            "create",
            "mock",
            "tags/old",
            "--to-tag",
            "missing",
        ],
        &config,
    );
    assert!(!ok);
    assert!(stderr.contains("tag not found: missing"), "{stderr}");
    assert!(mutating(&log).is_empty());

    let (_, stderr, ok) = run(
        &[
            "-n",
            "permalink",
            "create",
            "mock",
            "tags/old",
            "--to-tag",
            "rust",
        ],
        &config,
    );
    assert!(ok, "{stderr}");
    assert!(mutating(&log).is_empty());
}

#[test]
fn update_keeps_omitted_parts_and_sends_the_full_record() {
    let (_dir, config, log) = setup();
    let (plan, stderr, ok) = run(
        &[
            "-n",
            "permalink",
            "update",
            "mock",
            "12",
            "--to-category",
            "4",
        ],
        &config,
    );
    assert!(ok, "{stderr}");
    assert!(mutating(&log).is_empty());
    // The plan names only the change, and its payload is the whole row.
    assert!(
        plan.contains(
            "would update permalink id:12: target external_url:https://example.test/blog/old-topic/ -> category:4 (PUT /admin/permalinks/12.json"
        ),
        "{plan}"
    );
    assert!(!plan.contains("url t/old-topic/34 ->"), "{plan}");
    assert!(plan.contains("permalink[url]=t/old-topic/34"), "{plan}");

    let (plan, stderr, ok) = run(
        &[
            "-n",
            "permalink",
            "update",
            "mock",
            "12",
            "--url",
            "t/moved/34",
        ],
        &config,
    );
    assert!(ok, "{stderr}");
    assert!(
        plan.contains("would update permalink id:12: url t/old-topic/34 -> t/moved/34 (PUT"),
        "{plan}"
    );
    assert!(mutating(&log).is_empty());

    let (stdout, stderr, ok) = run(
        &["permalink", "update", "mock", "12", "--to-category", "4"],
        &config,
    );
    assert!(ok, "{stderr}");
    assert!(stdout.starts_with("Updated permalink id:12"), "{stdout}");
    let puts = mutating(&log);
    assert_eq!(puts.len(), 1);
    assert!(puts[0].starts_with("PUT /admin/permalinks/12.json\n"));
    assert!(puts[0].contains("permalink%5Burl%5D=t%2Fold-topic%2F34"));
    assert!(puts[0].contains("permalink%5Bpermalink_type%5D=category"));
    assert!(puts[0].contains("permalink%5Bpermalink_type_value%5D=4"));

    // Same URL and target: a reported no-op.
    let (stdout, _, ok) = run(
        &[
            "permalink",
            "update",
            "mock",
            "12",
            "--url",
            "/t/old-topic/34",
        ],
        &config,
    );
    assert!(ok);
    assert!(stdout.starts_with("Unchanged permalink id:12"), "{stdout}");

    // Moving onto another permalink's URL is refused before writing.
    let (_, stderr, ok) = run(
        &[
            "permalink",
            "update",
            "mock",
            "12",
            "--url",
            "t/old-topic/345",
        ],
        &config,
    );
    assert!(!ok);
    assert!(stderr.contains("already exists (id:11)"), "{stderr}");
    assert_eq!(mutating(&log).len(), 1);
}

#[test]
fn delete_reads_first_and_honours_dry_run() {
    let (_dir, config, log) = setup();
    let (plan, _, ok) = run(&["-n", "permalink", "delete", "mock", "12"], &config);
    assert!(ok);
    assert!(mutating(&log).is_empty());
    assert!(
        plan.contains("would delete permalink id:12 t/old-topic/34"),
        "{plan}"
    );

    let (_, stderr, ok) = run(&["permalink", "delete", "mock", "99"], &config);
    assert!(!ok);
    assert!(stderr.contains("permalink not found: 99"));
    assert!(mutating(&log).is_empty());

    let (stdout, stderr, ok) = run(
        &["permalink", "delete", "mock", "12", "-f", "json"],
        &config,
    );
    assert!(ok, "{stderr}");
    let result: serde_json::Value = serde_json::from_str(&stdout).expect("json");
    assert_eq!(result["action"], "deleted");
    assert_eq!(
        mutating(&log),
        vec!["DELETE /admin/permalinks/12.json\n".to_string()]
    );
}
