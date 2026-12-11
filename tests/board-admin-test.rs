// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! `dsc board` administration against a stateful fake of the Boards plugin
//! API: writes change the fake's state the way Discourse applies them, so a
//! test can check the plan, the request and the verified result together.
//! Every request is logged, so a dry run can be shown to send no write, and
//! detail GETs are counted, because Discourse's detail GET syncs cards and
//! records a view.

mod common;
use common::*;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

/// How the fake treats the next write.
#[derive(Clone, Copy, Default, PartialEq)]
enum WriteMode {
    /// Apply it, as Discourse would.
    #[default]
    Apply,
    /// Answer success but change nothing: a dropped write.
    Drop,
}

#[derive(Default)]
struct Fake {
    /// Boards as the index reports them, each with its ordered `columns`.
    boards: Vec<Value>,
    /// Every request as `METHOD path`, with the body on following lines.
    requests: Vec<String>,
    detail_gets: usize,
    write: WriteMode,
}

impl Fake {
    fn with_boards(boards: Vec<Value>) -> Self {
        Self {
            boards,
            ..Self::default()
        }
    }

    fn writes(&self) -> Vec<String> {
        self.requests
            .iter()
            .filter(|request| !request.starts_with("GET "))
            .cloned()
            .collect()
    }

    fn board(&mut self, id: i64) -> Option<&mut Value> {
        self.boards.iter_mut().find(|board| board["id"] == id)
    }
}

fn column(id: i64, title: &str) -> Value {
    json!({
        "id": id, "title": title, "icon": null, "default_sort": "priority",
        "tag_id": null, "tag_name": null, "move_to_category_id": null,
        "move_to_assigned": null, "move_to_status": null, "color": null,
    })
}

fn roadmap() -> Value {
    json!({
        "id": 3, "name": "Roadmap", "slug": "roadmap", "category_ids": [], "tag_names": [],
        "card_style": "detailed", "show_tags": true, "show_topic_thumbnail": false,
        "require_confirmation": false, "can_write": true, "can_manage": true,
        "archived": false, "old_slug_used": false, "can_archive": true, "can_unarchive": false,
        "columns": [column(1, "Backlog"), column(2, "Doing"), column(3, "Done")],
    })
}

fn start(fake: Fake) -> (String, Arc<Mutex<Fake>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind fake");
    let addr = listener.local_addr().expect("fake addr");
    let state = Arc::new(Mutex::new(fake));
    let thread_state = Arc::clone(&state);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            handle(stream, &thread_state);
        }
    });
    (format!("http://{addr}"), state)
}

fn handle(mut stream: TcpStream, state: &Arc<Mutex<Fake>>) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone fake stream"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() || request_line.trim().is_empty() {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();
    let mut content_length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            content_length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; content_length];
    if content_length > 0 {
        let _ = reader.read_exact(&mut body);
    }
    let body = String::from_utf8_lossy(&body).into_owned();

    let (status, out) = respond(&mut state.lock().expect("fake lock"), &method, &path, &body);
    let reason = match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        404 => "Not Found",
        _ => "Error",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
        out.len()
    );
    let _ = stream.write_all(response.as_bytes());
}

fn respond(fake: &mut Fake, method: &str, path: &str, body: &str) -> (u16, String) {
    fake.requests.push(if body.is_empty() {
        format!("{method} {path}")
    } else {
        format!("{method} {path}\n{body}")
    });
    let segments: Vec<&str> = path
        .trim_start_matches("/boards/api/boards")
        .trim_end_matches(".json")
        .split('/')
        .filter(|segment| !segment.is_empty())
        .collect();
    let board_id = segments.first().and_then(|id| id.parse::<i64>().ok());
    let apply = fake.write == WriteMode::Apply;

    match (
        method,
        path.starts_with("/boards/api/boards"),
        segments.as_slice(),
    ) {
        ("GET", true, []) => (200, json!({ "boards": fake.boards }).to_string()),
        ("GET", true, [_]) => {
            fake.detail_gets += 1;
            match board_id.and_then(|id| fake.board(id)) {
                Some(board) => (
                    200,
                    json!({ "board": board, "columns": board["columns"] }).to_string(),
                ),
                None => (404, r#"{"errors":["not found"]}"#.to_string()),
            }
        }
        ("DELETE", true, [_]) => {
            let Some(id) = board_id else {
                return (404, String::new());
            };
            if apply {
                fake.boards.retain(|board| board["id"] != id);
            }
            (204, String::new())
        }
        ("POST", true, [_, "move-column"]) => {
            let request: Value = serde_json::from_str(body).unwrap_or_default();
            let Some(board) = board_id.and_then(|id| fake.board(id)) else {
                return (404, String::new());
            };
            let columns = board["columns"].as_array_mut().expect("fake columns");
            let from = columns
                .iter()
                .position(|column| column["id"] == request["column_id"])
                .expect("moved column exists");
            let to = from as i64 + request["direction"].as_i64().unwrap_or(0);
            if apply && (0..columns.len() as i64).contains(&to) {
                columns.swap(from, to as usize);
            }
            let order: Vec<Value> = columns.iter().map(|column| column["id"].clone()).collect();
            (200, json!({ "column_order": order }).to_string())
        }
        ("POST", true, [_, action @ ("archive" | "unarchive")]) => {
            let request: Value = serde_json::from_str(body).unwrap_or_default();
            let Some(board) = board_id.and_then(|id| fake.board(id)) else {
                return (404, String::new());
            };
            let archive = *action == "archive";
            if board["archived"] == archive {
                return (403, r#"{"errors":["invalid access"]}"#.to_string());
            }
            if apply {
                if archive {
                    board["original_slug"] = board["slug"].clone();
                    board["slug"] = json!(format!(
                        "{}-archived-20261211",
                        board["slug"].as_str().unwrap_or_default()
                    ));
                } else {
                    board["slug"] = match request.get("slug") {
                        Some(slug) => slug.clone(),
                        None => board["original_slug"].clone(),
                    };
                }
                board["archived"] = json!(archive);
                board["can_manage"] = json!(!archive);
                board["can_write"] = json!(!archive);
                board["can_archive"] = json!(!archive);
                board["can_unarchive"] = json!(archive);
            }
            (200, json!({ "board": board }).to_string())
        }
        ("DELETE", true, [_, "columns", column_id]) => {
            let column_id: i64 = column_id.parse().unwrap_or_default();
            let Some(board) = board_id.and_then(|id| fake.board(id)) else {
                return (404, String::new());
            };
            if apply {
                board["columns"]
                    .as_array_mut()
                    .expect("fake columns")
                    .retain(|column| column["id"] != column_id);
            }
            (204, String::new())
        }
        _ => (404, r#"{"errors":["unexpected route"]}"#.to_string()),
    }
}

fn config(url: &str, dir: &TempDir) -> std::path::PathBuf {
    write_temp_config(
        dir,
        &format!(
            "[[discourse]]\nname = \"mock\"\nbaseurl = \"{url}\"\napikey = \"key\"\napi_username = \"system\"\n"
        ),
    )
}

/// Run `dsc` and return (stdout, stderr, success).
fn run(config: &std::path::Path, args: &[&str]) -> (String, String, bool) {
    let output = run_dsc(args, config);
    (
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
        output.status.success(),
    )
}

fn column_ids(fake: &Arc<Mutex<Fake>>, board_id: i64) -> Vec<i64> {
    let mut fake = fake.lock().expect("fake lock");
    fake.board(board_id).expect("board")["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .map(|column| column["id"].as_i64().expect("column id"))
        .collect()
}

#[test]
fn column_move_plans_from_the_index_and_verifies_the_new_order() {
    let (url, fake) = start(Fake::with_boards(vec![roadmap()]));
    let dir = TempDir::new().expect("tempdir");
    let config = config(&url, &dir);

    let (plan, stderr, ok) = run(
        &config,
        &[
            "--dry-run",
            "board",
            "column",
            "move",
            "mock",
            "3",
            "2",
            "left",
        ],
    );
    assert!(ok, "{stderr}");
    assert!(
        plan.contains("columns before: Backlog -> Doing -> Done"),
        "{plan}"
    );
    assert!(
        plan.contains("columns after:  Doing -> Backlog -> Done"),
        "{plan}"
    );
    assert!(
        plan.contains(
            r#"~ POST /boards/api/boards/3/move-column.json {"column_id":2,"direction":-1}"#
        ),
        "{plan}"
    );
    assert!(fake.lock().unwrap().writes().is_empty());

    let (out, stderr, ok) = run(
        &config,
        &[
            "board", "column", "move", "mock", "3", "2", "left", "--format", "json",
        ],
    );
    assert!(ok, "{stderr}");
    let result: Value = serde_json::from_str(&out).expect("json result");
    assert_eq!(result["action"], "moved");
    assert_eq!(result["direction"], "left");
    assert_eq!(column_ids(&fake, 3), [2, 1, 3]);

    // Already leftmost: a no-op that sends nothing.
    let (out, stderr, ok) = run(
        &config,
        &["board", "column", "move", "mock", "3", "2", "left"],
    );
    assert!(ok, "{stderr}");
    assert!(out.contains("already the leftmost column"), "{out}");
    let fake = fake.lock().unwrap();
    assert_eq!(fake.writes().len(), 1, "{:?}", fake.writes());
    assert_eq!(fake.detail_gets, 0, "planning must not use the detail GET");
}

#[test]
fn column_move_is_not_reported_when_the_index_shows_another_order() {
    let (url, fake) = start(Fake {
        write: WriteMode::Drop,
        ..Fake::with_boards(vec![roadmap()])
    });
    let dir = TempDir::new().expect("tempdir");
    let (_, stderr, ok) = run(
        &config(&url, &dir),
        &["board", "column", "move", "mock", "3", "1", "right"],
    );
    assert!(!ok);
    assert!(stderr.contains("verification failed"), "{stderr}");
    assert!(stderr.contains("Backlog -> Doing -> Done"), "{stderr}");
    assert_eq!(column_ids(&fake, 3), [1, 2, 3]);
}

#[test]
fn column_delete_needs_yes_and_verifies_the_column_is_gone() {
    let (url, fake) = start(Fake::with_boards(vec![roadmap()]));
    let dir = TempDir::new().expect("tempdir");
    let config = config(&url, &dir);

    let (plan, stderr, ok) = run(
        &config,
        &["--dry-run", "board", "column", "delete", "mock", "3", "2"],
    );
    assert!(ok, "{stderr}");
    assert!(plan.contains("columns after:  Backlog -> Done"), "{plan}");
    assert!(
        plan.contains("- DELETE /boards/api/boards/3/columns/2.json"),
        "{plan}"
    );

    let (_, stderr, ok) = run(&config, &["board", "column", "delete", "mock", "3", "2"]);
    assert!(!ok);
    assert!(stderr.contains("without --yes"), "{stderr}");
    assert!(fake.lock().unwrap().writes().is_empty());

    let (out, stderr, ok) = run(
        &config,
        &["board", "column", "rm", "mock", "3", "2", "--yes"],
    );
    assert!(ok, "{stderr}");
    assert!(
        out.contains("Deleted column 'Doing' (id 2) from board 'Roadmap'"),
        "{out}"
    );
    assert_eq!(column_ids(&fake, 3), [1, 3]);
    assert_eq!(
        fake.lock().unwrap().writes(),
        ["DELETE /boards/api/boards/3/columns/2.json"]
    );
}

#[test]
fn board_delete_needs_yes_plans_from_the_index_and_verifies_the_board_is_gone() {
    let (url, fake) = start(Fake::with_boards(vec![roadmap()]));
    let dir = TempDir::new().expect("tempdir");
    let config = config(&url, &dir);

    let (plan, stderr, ok) = run(&config, &["--dry-run", "board", "delete", "mock", "3"]);
    assert!(ok, "{stderr}");
    assert!(
        plan.contains("[dry-run] delete board 'Roadmap' (id 3)"),
        "{plan}"
    );
    assert!(plan.contains("columns: Backlog -> Doing -> Done"), "{plan}");
    assert!(
        plan.contains("- DELETE /boards/api/boards/3.json"),
        "{plan}"
    );

    let (_, stderr, ok) = run(&config, &["board", "delete", "mock", "3"]);
    assert!(!ok);
    assert!(stderr.contains("without --yes"), "{stderr}");

    let (out, stderr, ok) = run(
        &config,
        &["board", "delete", "mock", "3", "--yes", "--format", "json"],
    );
    assert!(ok, "{stderr}");
    let result: Value = serde_json::from_str(&out).expect("json result");
    assert_eq!(result["action"], "deleted");
    assert_eq!(result["columns"], json!(["Backlog", "Doing", "Done"]));
    let fake = fake.lock().unwrap();
    assert!(fake.boards.is_empty());
    assert_eq!(fake.writes(), ["DELETE /boards/api/boards/3.json"]);
    assert_eq!(fake.detail_gets, 0, "planning must not use the detail GET");
}

#[test]
fn archive_makes_the_board_read_only_and_unarchive_restores_its_slug() {
    let (url, fake) = start(Fake::with_boards(vec![roadmap()]));
    let dir = TempDir::new().expect("tempdir");
    let config = config(&url, &dir);

    let (plan, stderr, ok) = run(&config, &["--dry-run", "board", "archive", "mock", "3"]);
    assert!(ok, "{stderr}");
    assert!(
        plan.contains("[dry-run] archive board 'Roadmap' (id 3)"),
        "{plan}"
    );
    assert!(
        plan.contains("~ POST /boards/api/boards/3/archive.json {}"),
        "{plan}"
    );
    assert!(fake.lock().unwrap().writes().is_empty());

    let (out, stderr, ok) = run(&config, &["board", "archive", "mock", "3"]);
    assert!(ok, "{stderr}");
    assert!(
        out.contains("Archived board 'Roadmap' (id 3); slug roadmap -> roadmap-archived-20261211."),
        "{out}"
    );

    // An archived board is read-only, so every write is refused up front.
    for args in [
        &["board", "delete", "mock", "3", "--yes"][..],
        &["board", "column", "move", "mock", "3", "2", "left"],
        &["board", "column", "delete", "mock", "3", "2", "--yes"],
        &["board", "column", "create", "mock", "3", "Review"],
    ] {
        let (_, stderr, ok) = run(&config, args);
        assert!(!ok, "{args:?}");
        assert!(
            stderr.contains("is archived and read-only; unarchive it first"),
            "{args:?}: {stderr}"
        );
    }
    let (out, _, ok) = run(&config, &["board", "archive", "mock", "3"]);
    assert!(ok);
    assert!(out.contains("already archived"), "{out}");

    let (out, stderr, ok) = run(
        &config,
        &["board", "unarchive", "mock", "3", "--format", "json"],
    );
    assert!(ok, "{stderr}");
    let result: Value = serde_json::from_str(&out).expect("json result");
    assert_eq!(result["action"], "unarchived");
    assert_eq!(result["slug_after"], "roadmap");
    assert_eq!(
        fake.lock().unwrap().writes(),
        [
            "POST /boards/api/boards/3/archive.json\n{}",
            "POST /boards/api/boards/3/unarchive.json\n{}"
        ]
    );
}

#[test]
fn unarchive_needs_a_new_slug_when_another_board_took_the_original() {
    let mut board = roadmap();
    for (key, value) in [
        ("archived", json!(true)),
        ("slug", json!("roadmap-archived-20261211")),
        ("original_slug", json!("roadmap")),
        ("old_slug_used", json!(true)),
        ("can_manage", json!(false)),
        ("can_archive", json!(false)),
        ("can_unarchive", json!(true)),
    ] {
        board[key] = value;
    }
    let (url, fake) = start(Fake::with_boards(vec![board]));
    let dir = TempDir::new().expect("tempdir");
    let config = config(&url, &dir);

    let (_, stderr, ok) = run(&config, &["board", "unarchive", "mock", "3"]);
    assert!(!ok);
    assert!(stderr.contains("choose a new one with --slug"), "{stderr}");
    assert!(fake.lock().unwrap().writes().is_empty());

    let (plan, stderr, ok) = run(
        &config,
        &[
            "--dry-run",
            "board",
            "unarchive",
            "mock",
            "3",
            "--slug",
            "roadmap-2027",
        ],
    );
    assert!(ok, "{stderr}");
    assert!(
        plan.contains(r#"~ POST /boards/api/boards/3/unarchive.json {"slug":"roadmap-2027"}"#),
        "{plan}"
    );
    let (out, stderr, ok) = run(
        &config,
        &["board", "unarchive", "mock", "3", "--slug", "roadmap-2027"],
    );
    assert!(ok, "{stderr}");
    assert!(
        out.contains("slug roadmap-archived-20261211 -> roadmap-2027"),
        "{out}"
    );
}

#[test]
fn board_delete_is_not_reported_while_the_board_is_still_listed() {
    let (url, _fake) = start(Fake {
        write: WriteMode::Drop,
        ..Fake::with_boards(vec![roadmap()])
    });
    let dir = TempDir::new().expect("tempdir");
    let (_, stderr, ok) = run(
        &config(&url, &dir),
        &["board", "delete", "mock", "3", "--yes"],
    );
    assert!(!ok);
    assert!(stderr.contains("still in the board index"), "{stderr}");
}
