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
    /// Apply every write except column updates.
    DropColumnUpdates,
}

#[derive(Default)]
struct Fake {
    /// Boards as the index reports them, each with its ordered `columns`.
    boards: Vec<Value>,
    /// Tag names, as `/tags.json` lists them.
    tags: Vec<&'static str>,
    tag_lookup: Option<Value>,
    tag_extras: Value,
    /// Categories as `(id, name)`, as `/categories.json` lists them.
    categories: Vec<(i64, &'static str)>,
    /// Groups as `(id, name)`, as `/admin/groups.json` lists them.
    groups: Vec<(i64, &'static str)>,
    /// Users as `(id, username)`, as `/u/:username.json` finds them.
    users: Vec<(i64, &'static str)>,
    /// Whether the API user is staff, as `/session/current.json` reports.
    staff: bool,
    /// Topic cards outside the board's scope: the scope preview counts them,
    /// and an applied board update removes them.
    cards_outside_scope: u64,
    /// Board and column keys a create silently ignores, as Discourse ignores
    /// a column colour.
    ignored_create_keys: Vec<&'static str>,
    /// The access list the detail GET reports; the index never does.
    acl: Value,
    /// Each tag's topic list, served two topics to a page.
    tag_topics: Vec<(&'static str, Vec<Value>)>,
    /// Every request as `METHOD path`, with the body on following lines.
    requests: Vec<String>,
    detail_gets: usize,
    write: WriteMode,
}

impl Fake {
    fn with_boards(boards: Vec<Value>) -> Self {
        Self {
            boards,
            tags: vec!["alpha", "beta"],
            categories: vec![(4, "General"), (9, "Staff")],
            groups: vec![(1, "admins"), (41, "support-team")],
            users: vec![(7, "jane"), (-1212, "helper_bot")],
            staff: true,
            ..Self::default()
        }
    }

    /// Requests that can change state: all but GETs and the read-only scope
    /// preview.
    fn writes(&self) -> Vec<String> {
        self.requests
            .iter()
            .filter(|request| !request.starts_with("GET ") && !is_scope_preview(request))
            .cloned()
            .collect()
    }

    /// Scope preview requests, each with its body.
    fn previews(&self) -> Vec<String> {
        self.requests
            .iter()
            .filter(|request| is_scope_preview(request))
            .cloned()
            .collect()
    }

    fn board(&mut self, id: i64) -> Option<&mut Value> {
        self.boards.iter_mut().find(|board| board["id"] == id)
    }
}

fn is_scope_preview(request: &str) -> bool {
    request
        .lines()
        .next()
        .is_some_and(|line| line.starts_with("POST ") && line.ends_with("/constraint-preview.json"))
}

/// A tag's ID in the fake, by its position in `tags`, or null.
fn tag_id(tags: &[&str], name: &Value) -> Value {
    name.as_str()
        .and_then(|name| tags.iter().position(|tag| *tag == name))
        .map_or(Value::Null, |index| json!(index + 1))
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
    let apply = fake.write != WriteMode::Drop;

    match (method, path.split('?').next().unwrap_or_default()) {
        ("GET", "/tags.json") => {
            let tags: Vec<Value> = (1..)
                .zip(&fake.tags)
                .map(|(id, name)| json!({ "id": id, "text": name, "count": 0, "pm_count": 0 }))
                .collect();
            return (
                200,
                json!({ "tags": tags, "extras": fake.tag_extras }).to_string(),
            );
        }
        ("GET", "/tags/list.json") => {
            return match &fake.tag_lookup {
                Some(reply) => (200, reply.to_string()),
                None => (403, "{}".into()),
            };
        }
        ("GET", "/session/current.json") => {
            let user = json!({ "id": 1, "username": "system", "admin": fake.staff });
            return (200, json!({ "current_user": user }).to_string());
        }
        ("GET", "/admin/groups.json") => {
            let groups: Vec<Value> = fake
                .groups
                .iter()
                .map(|(id, name)| json!({ "id": id, "name": name }))
                .collect();
            return (200, json!({ "groups": groups }).to_string());
        }
        ("GET", list) if list.starts_with("/tag/") => {
            let name = list.trim_start_matches("/tag/").trim_end_matches(".json");
            let page: usize = path
                .split_once("?page=")
                .and_then(|(_, page)| page.parse().ok())
                .unwrap_or(0);
            let Some((_, topics)) = fake.tag_topics.iter().find(|(tag, _)| *tag == name) else {
                return (404, r#"{"errors":["not found"]}"#.to_string());
            };
            let shown: Vec<&Value> = topics.iter().skip(page * 2).take(2).collect();
            let more =
                (topics.len() > (page + 1) * 2).then(|| format!("/tag/{name}?page={}", page + 1));
            return (
                200,
                json!({ "topic_list": { "topics": shown, "more_topics_url": more } }).to_string(),
            );
        }
        ("GET", user) if user.starts_with("/u/") => {
            let name = user.trim_start_matches("/u/").trim_end_matches(".json");
            return match fake
                .users
                .iter()
                .find(|(_, username)| username.eq_ignore_ascii_case(name))
            {
                Some((id, username)) => (
                    200,
                    json!({ "user": { "id": id, "username": username } }).to_string(),
                ),
                None => (404, r#"{"errors":["not found"]}"#.to_string()),
            };
        }
        ("GET", "/categories.json") => {
            let categories: Vec<Value> = fake
                .categories
                .iter()
                .map(|(id, name)| {
                    json!({
                        "id": id, "name": name, "slug": name.to_lowercase(),
                        "topic_url": format!("/t/about-the-{}-category/{}", name.to_lowercase(), 1000 + id),
                    })
                })
                .collect();
            return (
                200,
                json!({ "category_list": { "categories": categories } }).to_string(),
            );
        }
        _ => {}
    }

    match (
        method,
        path.starts_with("/boards/api/boards"),
        segments.as_slice(),
    ) {
        ("GET", true, []) => (200, json!({ "boards": fake.boards }).to_string()),
        ("GET", true, [_]) => {
            fake.detail_gets += 1;
            let acl = fake.acl.clone();
            match board_id.and_then(|id| fake.board(id)) {
                Some(board) => {
                    let mut shown = board.clone();
                    shown["acl"] = acl;
                    (
                        200,
                        json!({ "board": shown, "columns": board["columns"] }).to_string(),
                    )
                }
                None => (404, r#"{"errors":["not found"]}"#.to_string()),
            }
        }
        ("POST", true, []) => {
            let request: Value = serde_json::from_str(body).unwrap_or_default();
            let Some(spec) = request.get("board").cloned() else {
                return (400, r#"{"errors":["param is missing: board"]}"#.to_string());
            };
            let id = fake
                .boards
                .iter()
                .filter_map(|board| board["id"].as_i64())
                .max()
                .unwrap_or(0)
                + 1;
            let planned = spec["columns"].as_array().cloned().unwrap_or_default();
            let columns: Vec<Value> = (1..)
                .zip(&planned)
                .map(|(position, planned)| {
                    let mut created = column(
                        id * 100 + position,
                        planned["title"].as_str().unwrap_or_default(),
                    );
                    // Create takes these column fields and ignores a colour.
                    for key in [
                        "icon",
                        "default_sort",
                        "tag_name",
                        "move_to_category_id",
                        "move_to_assigned",
                        "move_to_status",
                    ] {
                        if let Some(value) = planned.get(key)
                            && !fake.ignored_create_keys.contains(&key)
                        {
                            created[key] = value.clone();
                        }
                    }
                    created["tag_id"] = tag_id(&fake.tags, &created["tag_name"]);
                    created
                })
                .collect();
            let mut board = roadmap();
            for key in [
                "name",
                "slug",
                "category_ids",
                "tag_names",
                "card_style",
                "show_tags",
                "show_topic_thumbnail",
                "require_confirmation",
            ] {
                if let Some(value) = spec.get(key)
                    && !fake.ignored_create_keys.contains(&key)
                {
                    board[key] = value.clone();
                }
            }
            board["id"] = json!(id);
            board["columns"] = json!(columns);
            if apply {
                fake.boards.push(board.clone());
            }
            (201, json!({ "board": board }).to_string())
        }
        ("PUT", true, [_, "columns", column_id]) => {
            let request: Value = serde_json::from_str(body).unwrap_or_default();
            let Some(spec) = request.get("column").cloned() else {
                return (
                    400,
                    r#"{"errors":["param is missing: column"]}"#.to_string(),
                );
            };
            let column_id: i64 = column_id.parse().unwrap_or_default();
            let tag = tag_id(&fake.tags, &spec["tag_name"]);
            let apply = fake.write == WriteMode::Apply;
            let Some(column) = board_id
                .and_then(|id| fake.board(id))
                .and_then(|board| board["columns"].as_array_mut())
                .and_then(|columns| columns.iter_mut().find(|column| column["id"] == column_id))
            else {
                return (404, String::new());
            };
            if apply {
                // A column update replaces every field.
                for key in [
                    "title",
                    "icon",
                    "default_sort",
                    "tag_name",
                    "move_to_category_id",
                    "move_to_assigned",
                    "move_to_status",
                    "color",
                ] {
                    column[key] = spec.get(key).cloned().unwrap_or(Value::Null);
                }
                column["tag_id"] = tag;
            }
            (200, json!({ "column": column }).to_string())
        }
        ("PUT", true, [_]) => {
            let request: Value = serde_json::from_str(body).unwrap_or_default();
            let Some(changes) = request.get("board").and_then(Value::as_object).cloned() else {
                return (400, r#"{"errors":["param is missing: board"]}"#.to_string());
            };
            // Discourse fails on a null setting and on an unknown card style.
            if changes.values().any(Value::is_null)
                || changes
                    .get("card_style")
                    .is_some_and(|style| style != "detailed" && style != "simple")
            {
                return (500, r#"{"errors":["internal server error"]}"#.to_string());
            }
            let removed = if apply {
                std::mem::take(&mut fake.cards_outside_scope)
            } else {
                0
            };
            let Some(board) = board_id.and_then(|id| fake.board(id)) else {
                return (404, String::new());
            };
            if apply {
                for (key, value) in changes {
                    board[key.as_str()] = value;
                }
            }
            let mut response = json!({ "board": board });
            if removed > 0 {
                response["cards_removed_count"] = json!(removed);
            }
            (200, response.to_string())
        }
        ("POST", true, [_, "constraint-preview"]) => {
            // dsc always sends the complete scope at the top level; Discourse
            // fails on a tag name that is not a string.
            let request: Value = serde_json::from_str(body).unwrap_or_default();
            let ids = request["category_ids"]
                .as_array()
                .is_some_and(|ids| ids.iter().all(Value::is_i64));
            let names = request["tag_names"]
                .as_array()
                .is_some_and(|names| names.iter().all(Value::is_string));
            if !ids || !names {
                return (500, r#"{"errors":["internal server error"]}"#.to_string());
            }
            (
                200,
                json!({ "cards_to_remove": fake.cards_outside_scope }).to_string(),
            )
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

/// The roadmap board scoped to category 4.
fn scoped_roadmap() -> Value {
    let mut board = roadmap();
    board["category_ids"] = json!([4]);
    board
}

#[test]
fn board_edit_plans_only_the_changed_keys_and_previews_the_scope() {
    let (url, fake) = start(Fake::with_boards(vec![roadmap()]));
    let dir = TempDir::new().expect("tempdir");
    let config = config(&url, &dir);
    let edit = [
        "board",
        "edit",
        "mock",
        "3",
        "--name",
        "Roadmap 2027",
        "--category",
        "9",
        "--category",
        "4",
        "--show-tags",
        "false",
        "--card-style",
        "detailed",
    ];

    let mut dry_run = vec!["--dry-run"];
    dry_run.extend(edit);
    let (plan, stderr, ok) = run(&config, &dry_run);
    assert!(ok, "{stderr}");
    assert!(
        plan.contains("[dry-run] edit board 'Roadmap' (id 3) on mock"),
        "{plan}"
    );
    assert!(
        plan.contains("~ name: 'Roadmap' -> 'Roadmap 2027'"),
        "{plan}"
    );
    assert!(
        plan.contains("~ category_ids: none -> General (4), Staff (9)"),
        "{plan}"
    );
    assert!(plan.contains("~ show_tags: true -> false"), "{plan}");
    assert!(
        !plan.contains("card_style"),
        "an unchanged setting is not planned: {plan}"
    );
    assert!(
        plan.contains("scope preview: no topic cards would be removed"),
        "{plan}"
    );
    assert!(
        plan.contains(
            r#"~ PUT /boards/api/boards/3.json {"board":{"category_ids":[4,9],"name":"Roadmap 2027","show_tags":false}}"#
        ),
        "{plan}"
    );
    {
        let fake = fake.lock().unwrap();
        assert!(fake.writes().is_empty(), "{:?}", fake.writes());
        assert_eq!(
            fake.previews(),
            [
                "POST /boards/api/boards/3/constraint-preview.json\n{\"category_ids\":[4,9],\"tag_names\":[]}"
            ]
        );
    }

    let mut real = edit.to_vec();
    real.extend(["--format", "json"]);
    let (out, stderr, ok) = run(&config, &real);
    assert!(ok, "{stderr}");
    let result: Value = serde_json::from_str(&out).expect("json result");
    assert_eq!(result["action"], "updated");
    assert_eq!(result["board_name"], "Roadmap 2027");
    assert_eq!(result["cards_to_remove"], 0);
    assert_eq!(result["cards_removed"], 0);
    let fake = fake.lock().unwrap();
    assert_eq!(
        fake.writes(),
        [
            "PUT /boards/api/boards/3.json\n{\"board\":{\"category_ids\":[4,9],\"name\":\"Roadmap 2027\",\"show_tags\":false}}"
        ]
    );
    assert_eq!(fake.boards[0]["card_style"], "detailed");
    assert_eq!(fake.detail_gets, 0, "planning must not use the detail GET");
}

#[test]
fn board_edit_needs_yes_when_the_update_would_remove_cards() {
    let (url, fake) = start(Fake {
        cards_outside_scope: 2,
        ..Fake::with_boards(vec![roadmap()])
    });
    let dir = TempDir::new().expect("tempdir");
    let config = config(&url, &dir);
    let edit = [
        "board", "edit", "mock", "3", "--tag", "beta", "--tag", "alpha",
    ];

    let mut dry_run = vec!["--dry-run"];
    dry_run.extend(edit);
    let (plan, stderr, ok) = run(&config, &dry_run);
    assert!(ok, "{stderr}");
    assert!(plan.contains("~ tag_names: none -> alpha, beta"), "{plan}");
    assert!(
        plan.contains(
            "scope preview: 2 topic card(s) fall outside the scope and would be removed; a real run needs --yes"
        ),
        "{plan}"
    );

    let (_, stderr, ok) = run(&config, &edit);
    assert!(!ok);
    assert!(
        stderr.contains("remove 2 topic card(s) outside its scope without --yes"),
        "{stderr}"
    );
    assert!(fake.lock().unwrap().writes().is_empty());

    let mut confirmed = edit.to_vec();
    confirmed.push("--yes");
    let (out, stderr, ok) = run(&config, &confirmed);
    assert!(ok, "{stderr}");
    assert!(out.contains("~ tag_names: none -> alpha, beta"), "{out}");
    assert!(
        out.contains("removed 2 topic card(s) outside the board's scope"),
        "{out}"
    );
    let fake = fake.lock().unwrap();
    assert_eq!(fake.boards[0]["tag_names"], json!(["alpha", "beta"]));
    assert_eq!(fake.previews().len(), 3, "every plan previews the scope");
}

#[test]
fn board_edit_previews_the_complete_scope_when_clearing_part_of_it() {
    let mut board = scoped_roadmap();
    board["tag_names"] = json!(["alpha"]);
    let (url, fake) = start(Fake::with_boards(vec![board]));
    let dir = TempDir::new().expect("tempdir");

    let (out, stderr, ok) = run(
        &config(&url, &dir),
        &["board", "edit", "mock", "3", "--clear-categories"],
    );
    assert!(ok, "{stderr}");
    assert!(out.contains("~ category_ids: General (4) -> none"), "{out}");
    let fake = fake.lock().unwrap();
    // The preview counts against the whole scope the board keeps: an omitted
    // tag list would mean no tag scope, not an unchanged one.
    assert_eq!(
        fake.previews(),
        [
            "POST /boards/api/boards/3/constraint-preview.json\n{\"category_ids\":[],\"tag_names\":[\"alpha\"]}"
        ]
    );
    assert_eq!(
        fake.writes(),
        ["PUT /boards/api/boards/3.json\n{\"board\":{\"category_ids\":[]}}"]
    );
    assert_eq!(fake.boards[0]["tag_names"], json!(["alpha"]));
}

#[test]
fn board_edit_refuses_unknown_tags_and_categories_before_previewing() {
    let (url, fake) = start(Fake::with_boards(vec![roadmap()]));
    let dir = TempDir::new().expect("tempdir");
    let config = config(&url, &dir);

    for (args, error) in [
        (&["--tag", "Alpha"][..], "not in the tag list"),
        (&["--tag", "gamma"], "not in the tag list"),
        (
            &["--category", "99"],
            "category 99 is not visible to the API user",
        ),
    ] {
        let mut command = vec!["board", "edit", "mock", "3"];
        command.extend(args);
        let (_, stderr, ok) = run(&config, &command);
        assert!(!ok, "{args:?}");
        assert!(stderr.contains(error), "{args:?}: {stderr}");
    }
    let fake = fake.lock().unwrap();
    assert!(fake.previews().is_empty(), "{:?}", fake.requests);
    assert!(fake.writes().is_empty(), "{:?}", fake.requests);
}

#[test]
fn board_edit_refuses_an_api_user_who_cannot_see_every_tag() {
    let (url, fake) = start(Fake {
        staff: false,
        ..Fake::with_boards(vec![roadmap()])
    });
    let dir = TempDir::new().expect("tempdir");

    let (_, stderr, ok) = run(
        &config(&url, &dir),
        &["board", "edit", "mock", "3", "--name", "Renamed"],
    );
    assert!(!ok);
    assert!(stderr.contains("the API user is not staff"), "{stderr}");
    let fake = fake.lock().unwrap();
    assert!(fake.previews().is_empty() && fake.writes().is_empty());
}

#[test]
fn board_edit_refuses_a_slug_discourse_would_rewrite_or_another_board_uses() {
    let mut ideas = roadmap();
    ideas["id"] = json!(4);
    ideas["name"] = json!("Ideas");
    ideas["slug"] = json!("ideas");
    let (url, fake) = start(Fake::with_boards(vec![roadmap(), ideas]));
    let dir = TempDir::new().expect("tempdir");
    let config = config(&url, &dir);

    for (slug, error) in [
        (
            "Road_Map",
            "must use lowercase letters, digits and single hyphens",
        ),
        (
            "road--map",
            "must use lowercase letters, digits and single hyphens",
        ),
        ("2027", "needs a letter"),
        ("ideas", "board 'Ideas' (id 4) already uses slug 'ideas'"),
    ] {
        let (_, stderr, ok) = run(&config, &["board", "edit", "mock", "3", "--slug", slug]);
        assert!(!ok, "{slug}");
        assert!(stderr.contains(error), "{slug}: {stderr}");
    }
    // The board's own slug is no change at all.
    let (out, stderr, ok) = run(
        &config,
        &["board", "edit", "mock", "3", "--slug", "roadmap"],
    );
    assert!(ok, "{stderr}");
    assert!(
        out.contains("already has these settings; no changes made"),
        "{out}"
    );
    let fake = fake.lock().unwrap();
    assert!(fake.previews().is_empty() && fake.writes().is_empty());
}

#[test]
fn board_edit_with_the_current_settings_sends_nothing() {
    let (url, fake) = start(Fake::with_boards(vec![scoped_roadmap()]));
    let dir = TempDir::new().expect("tempdir");
    let config = config(&url, &dir);

    let (out, stderr, ok) = run(
        &config,
        &[
            "board",
            "edit",
            "mock",
            "3",
            "--name",
            "Roadmap",
            "--category",
            "4",
            "--show-tags",
            "true",
        ],
    );
    assert!(ok, "{stderr}");
    assert!(
        out.contains("The board 'Roadmap' (id 3) already has these settings; no changes made."),
        "{out}"
    );
    let (out, stderr, ok) = run(
        &config,
        &[
            "--dry-run",
            "board",
            "edit",
            "mock",
            "3",
            "--card-style",
            "detailed",
        ],
    );
    assert!(ok, "{stderr}");
    assert!(out.starts_with("[dry-run] The board"), "{out}");
    let fake = fake.lock().unwrap();
    assert!(fake.previews().is_empty() && fake.writes().is_empty());
}

#[test]
fn board_edit_is_not_reported_when_the_index_shows_other_settings() {
    let (url, _fake) = start(Fake {
        write: WriteMode::Drop,
        ..Fake::with_boards(vec![roadmap()])
    });
    let dir = TempDir::new().expect("tempdir");

    let (_, stderr, ok) = run(
        &config(&url, &dir),
        &["board", "edit", "mock", "3", "--name", "Renamed"],
    );
    assert!(!ok);
    assert!(
        stderr.contains(
            r#"verification failed: the board index shows name "Roadmap" where the plan set "Renamed""#
        ),
        "{stderr}"
    );
}

const SUPPORT_DEFINITION: &str = "version: 1
board_name: Support queue
board:
  name: Support queue
  slug: support-queue
  category_ids: [4]
  tag_names: []
  require_confirmation: true
  show_tags: true
  card_style: detailed
  show_topic_thumbnail: false
  acl:
    - type: Group
      name: support-team
      permission: edit
    - type: User
      username: jane
      permission: view
columns:
  - title: New
    tag_name: alpha
  - title: Doing
    tag_name: beta
    default_sort: recency
  - title: Done
    color: 2f7ed8
";

fn write_definition(dir: &TempDir, yaml: &str) -> String {
    let path = dir.path().join("board.yaml");
    std::fs::write(&path, yaml).expect("write board definition");
    path.display().to_string()
}

#[test]
fn board_tag_plans_resolve_grouped_and_missing_names_once_without_writes() {
    for grouped in [true, false] {
        let mut state = Fake::with_boards(vec![roadmap()]);
        if grouped {
            let group = json!({"tags":[{"text":"future","id":161}]});
            state.tag_extras = json!({"tag_groups":[group,group]});
        } else {
            state.tag_lookup = Some(
                json!({"list_tags":[{"id":161,"name":"future"}],"meta":{"total_rows_list_tags":1}}),
            );
        }
        let (url, fake) = start(state);
        let dir = TempDir::new().unwrap();
        let config = config(&url, &dir);
        let file = write_definition(
            &dir,
            &SUPPORT_DEFINITION
                .replace("tag_name: beta", "tag_name: future")
                .replace("tag_names: []", "tag_names: [future]"),
        );
        for args in [
            &["-n", "board", "create", "mock", &file][..],
            &["-n", "board", "edit", "mock", "3", "--tag", "future"],
            &[
                "-n", "board", "column", "create", "mock", "3", "Next", "--tag", "future",
            ],
            &[
                "-n", "board", "column", "edit", "mock", "3", "1", "--tag", "future",
            ],
        ] {
            let (out, err, ok) = run(&config, args);
            assert!(ok && out.contains("future"), "{args:?}: {out} {err}");
            let mut f = fake.lock().unwrap();
            assert!(f.writes().is_empty());
            assert_eq!(f.detail_gets, 0);
            let gets: Vec<_> = f
                .requests
                .iter()
                .filter(|r| r.starts_with("GET /tags"))
                .map(String::as_str)
                .collect();
            let mut expected = vec!["GET /tags.json"];
            if !grouped {
                expected.push("GET /tags/list.json?only_tags=future");
            }
            assert_eq!(gets, expected);
            f.requests.clear();
        }
    }
}

#[test]
fn board_tag_fallback_refuses_hidden_ambiguous_or_incomplete_matches() {
    for (rows, total) in [
        (json!([]), 0),
        (json!([{"name":"Future","id":161}]), 1),
        (
            json!([{"name":"future","id":161},{"name":"future","id":162}]),
            2,
        ),
        (json!([{"name":"future","id":161}]), 2),
        (json!([{"name":"future","id":1}]), 1),
        (json!([{"name":"future","id":0}]), 1),
    ] {
        let mut state = Fake::with_boards(vec![roadmap()]);
        state.tag_lookup = Some(json!({"list_tags":rows,"meta":{"total_rows_list_tags":total}}));
        let (url, fake) = start(state);
        let dir = TempDir::new().unwrap();
        let (_, err, ok) = run(
            &config(&url, &dir),
            &["board", "edit", "mock", "3", "--tag", "future"],
        );
        assert!(!ok, "{err}");
        let state = fake.lock().unwrap();
        assert!(state.writes().is_empty() && state.previews().is_empty());
        assert_eq!(
            state
                .requests
                .iter()
                .filter(|r| r.starts_with("GET /tags/list"))
                .count(),
            1
        );
    }
}

#[test]
fn board_create_plans_from_a_definition_then_creates_and_verifies_it() {
    let (url, fake) = start(Fake::with_boards(vec![roadmap()]));
    let dir = TempDir::new().expect("tempdir");
    let config = config(&url, &dir);
    let file = write_definition(&dir, SUPPORT_DEFINITION);

    let (plan, stderr, ok) = run(&config, &["--dry-run", "board", "create", "mock", &file]);
    assert!(ok, "{stderr}");
    for line in [
        "[dry-run] create board 'Support queue' (slug support-queue) on mock from ",
        "scope: categories General (4); tags none",
        "access: admins manage (always); system owner (the creator); support-team (group) edit; jane (user) view",
        "  1. New  [tag alpha]",
        "  2. Doing  [tag beta, sort recency]",
        "  3. Done  [colour 2f7ed8]",
        "~ POST /boards/api/boards.json {\"board\":",
        "~ then one column PUT for each of 1 column colour(s)",
    ] {
        assert!(plan.contains(line), "{line}\n{plan}");
    }
    {
        let fake = fake.lock().unwrap();
        assert!(fake.writes().is_empty(), "{:?}", fake.writes());
        assert!(
            fake.requests
                .iter()
                .any(|request| request == "GET /u/jane.json?skip_track_visit=true"),
            "a user lookup must not count as a profile visit: {:?}",
            fake.requests
        );
    }

    let (out, stderr, ok) = run(
        &config,
        &["board", "create", "mock", &file, "--format", "json"],
    );
    assert!(ok, "{stderr}");
    let result: Value = serde_json::from_str(&out).expect("json result");
    assert_eq!(result["action"], "created");
    assert_eq!(result["board_id"], 4);
    assert_eq!(
        result["request"]["board"]["acl"],
        json!([
            {"type": "group", "id": 41, "permission": "edit"},
            {"type": "user", "id": 7, "permission": "view"},
        ])
    );
    let fake = fake.lock().unwrap();
    let writes = fake.writes();
    assert_eq!(writes.len(), 2, "{writes:?}");
    assert!(
        writes[0].starts_with("POST /boards/api/boards.json\n"),
        "{writes:?}"
    );
    assert!(
        !writes[0].contains("color"),
        "create never carries a colour: {}",
        writes[0]
    );
    assert!(
        writes[1].starts_with("PUT /boards/api/boards/4/columns/403.json\n"),
        "{writes:?}"
    );
    let board = &fake.boards[1];
    assert_eq!(board["slug"], "support-queue");
    assert_eq!(board["category_ids"], json!([4]));
    let columns: Vec<(&str, &Value, &str, &Value)> = board["columns"]
        .as_array()
        .expect("columns")
        .iter()
        .map(|column| {
            (
                column["title"].as_str().unwrap_or_default(),
                &column["tag_name"],
                column["default_sort"].as_str().unwrap_or_default(),
                &column["color"],
            )
        })
        .collect();
    assert_eq!(
        columns,
        [
            ("New", &json!("alpha"), "priority", &Value::Null),
            ("Doing", &json!("beta"), "recency", &Value::Null),
            ("Done", &Value::Null, "priority", &json!("2f7ed8")),
        ]
    );
    assert_eq!(fake.detail_gets, 0, "planning must not use the detail GET");
}

#[test]
fn board_create_refuses_a_file_with_cards_unless_told_to_leave_them_out() {
    let (url, fake) = start(Fake::with_boards(vec![roadmap()]));
    let dir = TempDir::new().expect("tempdir");
    let config = config(&url, &dir);
    let file = write_definition(
        &dir,
        &SUPPORT_DEFINITION.replacen(
            "  - title: New\n    tag_name: alpha\n",
            "  - id: 10\n    title: New\n    tag_name: alpha\n    cards:\n      - id: 100\n        \
             card_type: floater\n        title: Write spec\n        notes: null\n        \
             topic_id: null\n        assigned_to: null\n",
            1,
        ),
    );

    let (_, stderr, ok) = run(&config, &["board", "create", "mock", &file]);
    assert!(!ok);
    assert!(
        stderr.contains("the file has 1 card(s)") && stderr.contains("--skip-cards"),
        "{stderr}"
    );
    assert!(
        fake.lock().unwrap().requests.is_empty(),
        "a file refused on its own makes no request"
    );

    let (plan, stderr, ok) = run(
        &config,
        &[
            "--dry-run",
            "board",
            "create",
            "mock",
            &file,
            "--skip-cards",
        ],
    );
    assert!(ok, "{stderr}");
    assert!(
        plan.contains("note: 1 card(s) in the file are left out (--skip-cards)"),
        "{plan}"
    );
    assert!(
        plan.contains("note: the IDs in the file belong to the board it came from and are ignored"),
        "{plan}"
    );
}

#[test]
fn board_create_refuses_what_it_cannot_resolve_exactly_before_any_write() {
    let (url, fake) = start(Fake::with_boards(vec![roadmap()]));
    let dir = TempDir::new().expect("tempdir");
    let config = config(&url, &dir);

    for (old, new, error) in [
        (
            "slug: support-queue",
            "slug: roadmap",
            "board 'Roadmap' (id 3) already uses slug 'roadmap'",
        ),
        (
            "tag_name: beta",
            "tag_name: gamma",
            "tag 'gamma' is not in the tag list",
        ),
        (
            "tag_names: []",
            "tag_names: [Alpha]",
            "tag 'Alpha' is not in the tag list",
        ),
        (
            "category_ids: [4]",
            "category_ids: [99]",
            "category 99 is not visible to the API user",
        ),
        (
            "name: support-team",
            "name: Support-Team",
            "group 'Support-Team' is not in the group list visible to the API user (did you mean 'support-team'?)",
        ),
        (
            "username: jane",
            "username: ghost",
            "looking up user 'ghost'",
        ),
        (
            "username: jane",
            "username: helper_bot",
            "user 'helper_bot' (id -1212) is a system or bot account",
        ),
    ] {
        assert_eq!(SUPPORT_DEFINITION.matches(old).count(), 1, "{old}");
        let file = write_definition(&dir, &SUPPORT_DEFINITION.replacen(old, new, 1));
        let (_, stderr, ok) = run(&config, &["board", "create", "mock", &file]);
        assert!(!ok, "{new}");
        assert!(stderr.contains(error), "{new}: {stderr}");
    }
    let fake = fake.lock().unwrap();
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
}

#[test]
fn board_create_is_not_reported_when_the_index_does_not_show_the_board() {
    let (url, _fake) = start(Fake {
        write: WriteMode::Drop,
        ..Fake::with_boards(vec![roadmap()])
    });
    let dir = TempDir::new().expect("tempdir");
    let file = write_definition(&dir, SUPPORT_DEFINITION);

    let (_, stderr, ok) = run(&config(&url, &dir), &["board", "create", "mock", &file]);
    assert!(!ok);
    for part in [
        "board create verification failed",
        "board 4 is not in the board index",
        "dsc board delete mock 4 --yes",
    ] {
        assert!(stderr.contains(part), "{part}: {stderr}");
    }
}

#[test]
fn board_create_is_not_reported_when_a_column_colour_does_not_stick() {
    let (url, _fake) = start(Fake {
        write: WriteMode::DropColumnUpdates,
        ..Fake::with_boards(vec![roadmap()])
    });
    let dir = TempDir::new().expect("tempdir");
    let file = write_definition(&dir, SUPPORT_DEFINITION);

    let (_, stderr, ok) = run(&config(&url, &dir), &["board", "create", "mock", &file]);
    assert!(!ok);
    assert!(
        stderr.contains("column 'Done' has colour null where the plan set \"2f7ed8\""),
        "{stderr}"
    );
}

#[test]
fn board_create_is_not_reported_when_a_setting_or_column_field_does_not_stick() {
    for (ignored, error) in [
        (
            "require_confirmation",
            "the board index shows require_confirmation false where the plan set true",
        ),
        (
            "default_sort",
            "column 'Doing' has default_sort \"priority\" where the plan set \"recency\"",
        ),
    ] {
        let (url, _fake) = start(Fake {
            ignored_create_keys: vec![ignored],
            ..Fake::with_boards(vec![roadmap()])
        });
        let dir = TempDir::new().expect("tempdir");
        let file = write_definition(&dir, SUPPORT_DEFINITION);

        let (_, stderr, ok) = run(&config(&url, &dir), &["board", "create", "mock", &file]);
        assert!(!ok, "{ignored}");
        assert!(stderr.contains(error), "{ignored}: {stderr}");
    }
}

#[test]
fn board_create_grants_unlisted_automatic_groups_by_their_fixed_ids() {
    let (url, _fake) = start(Fake::with_boards(vec![roadmap()]));
    let dir = TempDir::new().expect("tempdir");
    let file = write_definition(
        &dir,
        &SUPPORT_DEFINITION.replacen(
            "    - type: User\n      username: jane\n      permission: view\n",
            "    - type: Group\n      name: logged_in_users\n      permission: view\n    \
             - type: Group\n      name: anonymous_users\n      permission: view\n",
            1,
        ),
    );

    let (out, stderr, ok) = run(
        &config(&url, &dir),
        &[
            "--dry-run",
            "board",
            "create",
            "mock",
            &file,
            "--format",
            "json",
        ],
    );
    assert!(ok, "{stderr}");
    let plan: Value = serde_json::from_str(&out).expect("json plan");
    assert_eq!(plan["action"], "planned");
    assert_eq!(
        plan["request"]["board"]["acl"],
        json!([
            {"type": "group", "id": 41, "permission": "edit"},
            {"type": "group", "id": 5, "permission": "view"},
            {"type": "group", "id": 4, "permission": "view"},
        ])
    );
}

fn roadmap_acl() -> Value {
    json!([
        {"type": "group", "id": 1, "permission": "manage", "mandatory": true, "display_name": "Admins"},
        {"type": "user", "id": 1, "permission": "owner", "mandatory": false, "display_name": "Marcus", "username": "marcus"},
        {"type": "group", "id": 41, "permission": "edit", "mandatory": false, "display_name": "Support Team"},
        {"type": "group", "id": 5, "permission": "view", "mandatory": false, "display_name": "Logged in users"},
        {"type": "group", "id": 77, "permission": "view", "mandatory": false, "display_name": "Hidden Group"},
    ])
}

#[test]
fn acl_show_names_each_row_and_lists_the_grants_a_definition_can_carry() {
    let (url, fake) = start(Fake {
        acl: roadmap_acl(),
        ..Fake::with_boards(vec![roadmap()])
    });
    let dir = TempDir::new().expect("tempdir");
    let config = config(&url, &dir);

    let (out, stderr, ok) = run(&config, &["board", "acl", "show", "mock", "3"]);
    assert!(ok, "{stderr}");
    let rows: Vec<Vec<&str>> = out
        .lines()
        .skip(1)
        .take(5)
        .map(|line| line.split_whitespace().collect())
        .collect();
    assert!(
        out.starts_with("Access to board 'Roadmap' (id 3) on mock:\n"),
        "{out}"
    );
    assert_eq!(rows[0], ["group", "admins", "manage", "(always)"]);
    assert_eq!(rows[1], ["user", "marcus", "owner"]);
    assert_eq!(rows[2], ["group", "support-team", "edit"]);
    assert_eq!(rows[3], ["group", "logged_in_users", "view"]);
    assert!(
        out.contains("Hidden Group (id 77, name not visible)"),
        "{out}"
    );

    let (out, stderr, ok) = run(
        &config,
        &["board", "acl", "show", "mock", "3", "--format", "json"],
    );
    assert!(ok, "{stderr}");
    let result: Value = serde_json::from_str(&out).expect("json result");
    assert_eq!(
        result["grants"],
        json!([
            {"type": "Group", "name": "support-team", "permission": "edit"},
            {"type": "Group", "name": "logged_in_users", "permission": "view"},
        ]),
        "owners, the mandatory row and unnamed groups are not grants"
    );
    assert_eq!(result["access"][4]["name"], Value::Null);
    let fake = fake.lock().unwrap();
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
    assert_eq!(fake.detail_gets, 2);
}

#[test]
fn acl_show_refuses_before_the_detail_get_when_discourse_would_not_report_the_list() {
    let mut archived = roadmap();
    archived["archived"] = json!(true);
    let mut unmanaged = roadmap();
    unmanaged["id"] = json!(4);
    unmanaged["slug"] = json!("other");
    unmanaged["can_manage"] = json!(false);
    let (url, fake) = start(Fake {
        acl: roadmap_acl(),
        ..Fake::with_boards(vec![archived, unmanaged])
    });
    let dir = TempDir::new().expect("tempdir");
    let config = config(&url, &dir);

    for (board, error) in [
        ("3", "unarchive board 'Roadmap' first"),
        ("4", "only to its managers"),
    ] {
        let (_, stderr, ok) = run(&config, &["board", "acl", "show", "mock", board]);
        assert!(!ok, "{board}");
        assert!(stderr.contains(error), "{board}: {stderr}");
    }
    assert_eq!(
        fake.lock().unwrap().detail_gets,
        0,
        "a refusal must not cost a card sync and a recorded view"
    );
}

fn bound_column(id: i64, title: &str, tag_id: i64, tag_name: &str) -> Value {
    let mut bound = column(id, title);
    bound["tag_id"] = json!(tag_id);
    bound["tag_name"] = json!(tag_name);
    bound
}

fn listed(id: i64, category_id: i64, bumped_at: &str, tags: &[(i64, &str)]) -> Value {
    json!({
        "id": id, "category_id": category_id, "bumped_at": bumped_at,
        "visible": true, "archetype": "regular",
        "tags": tags.iter().map(|(id, name)| json!({"id": id, "name": name, "slug": name})).collect::<Vec<_>>(),
    })
}

fn topic_card(id: i64, topic_id: i64) -> Value {
    json!({ "id": id, "card_type": "topic", "topic_id": topic_id })
}

/// A board scoped to category 4: New is bound to alpha, Doing to beta, and
/// Reference has no tag. The tag lists put 105, 101 and 102 in New, 105 and
/// 104 in Doing; 103 is outside the category, and 1004 is General's About
/// topic.
fn workflow_fake(cards: [Vec<Value>; 3]) -> Fake {
    let [new, doing, reference] = cards;
    let mut board = roadmap();
    board["category_ids"] = json!([4]);
    let mut columns = [
        bound_column(1, "New", 1, "alpha"),
        bound_column(2, "Doing", 2, "beta"),
        column(3, "Reference"),
    ];
    for (column, cards) in columns.iter_mut().zip([new, doing, reference]) {
        column["cards"] = json!(cards);
    }
    board["columns"] = json!(columns);
    Fake {
        tag_topics: vec![
            (
                "alpha",
                vec![
                    listed(101, 4, "2026-12-03T10:00:00.000Z", &[(1, "alpha")]),
                    listed(102, 4, "2026-12-02T10:00:00.000Z", &[(1, "alpha")]),
                    listed(103, 9, "2026-12-09T10:00:00.000Z", &[(1, "alpha")]),
                    listed(
                        105,
                        4,
                        "2026-12-05T10:00:00.000Z",
                        &[(1, "alpha"), (2, "beta")],
                    ),
                    listed(1004, 4, "2026-12-10T10:00:00.000Z", &[(1, "alpha")]),
                ],
            ),
            (
                "beta",
                vec![
                    listed(104, 4, "2026-12-04T10:00:00.000Z", &[(2, "beta")]),
                    listed(
                        105,
                        4,
                        "2026-12-05T10:00:00.000Z",
                        &[(1, "alpha"), (2, "beta")],
                    ),
                ],
            ),
        ],
        ..Fake::with_boards(vec![board])
    }
}

#[test]
fn verify_lists_the_cards_the_tag_lists_put_on_each_column_without_the_detail_get() {
    let (url, fake) = start(workflow_fake([vec![], vec![], vec![]]));
    let dir = TempDir::new().expect("tempdir");

    let (out, stderr, ok) = run(&config(&url, &dir), &["board", "verify", "mock", "3"]);
    assert!(ok, "{stderr}");
    for line in [
        "scope: categories General (4); tags none",
        "  1. New [tag alpha]: 3 topic(s): 105, 101, 102",
        "  2. Doing [tag beta]: 2 topic(s): 105, 104",
        "  3. Reference: no tag, so Discourse places no cards here automatically",
        "note: topic 105 has a card in New and Doing, because it carries each column's tag",
        "note: --sync compares these with the board's cards",
    ] {
        assert!(out.contains(line), "{line}\n{out}");
    }
    let fake = fake.lock().unwrap();
    assert_eq!(fake.detail_gets, 0, "the inventory must not sync cards");
    assert!(fake.writes().is_empty(), "{:?}", fake.writes());
    assert!(
        fake.requests
            .iter()
            .any(|request| request == "GET /tag/alpha.json?page=2"),
        "every page of a tag list is read: {:?}",
        fake.requests
    );
}

#[test]
fn verify_sync_passes_when_the_board_holds_exactly_the_expected_cards() {
    let (url, fake) = start(workflow_fake([
        vec![topic_card(1, 105), topic_card(2, 101), topic_card(3, 102)],
        vec![topic_card(4, 105), topic_card(5, 104)],
        vec![json!({ "id": 6, "card_type": "floater", "title": "Notes" })],
    ]));
    let dir = TempDir::new().expect("tempdir");

    let (out, stderr, ok) = run(
        &config(&url, &dir),
        &["board", "verify", "mock", "3", "--sync"],
    );
    assert!(ok, "{stderr}");
    for line in [
        "after Discourse's card sync, against the tag topic lists",
        "  1. New [tag alpha]: 3 expected, 3 on the board",
        "  3. Reference: no tag; 0 topic card(s) placed by hand, 1 floater card(s)",
    ] {
        assert!(out.contains(line), "{line}\n{out}");
    }
    assert_eq!(fake.lock().unwrap().detail_gets, 1);
}

#[test]
fn verify_sync_reports_missing_and_extra_cards_and_fails() {
    let (url, _fake) = start(workflow_fake([
        vec![topic_card(1, 105), topic_card(2, 101), topic_card(9, 999)],
        vec![topic_card(4, 105), topic_card(5, 104)],
        vec![topic_card(6, 104), topic_card(7, 555)],
    ]));
    let dir = TempDir::new().expect("tempdir");

    let (out, stderr, ok) = run(
        &config(&url, &dir),
        &["board", "verify", "mock", "3", "--sync", "--format", "json"],
    );
    assert!(!ok);
    assert!(
        stderr.contains("board verify found 3 difference(s)"),
        "{stderr}"
    );
    let result: Value = serde_json::from_str(&out).expect("the report prints before the error");
    assert_eq!(result["columns"][0]["missing"], json!([102]));
    assert_eq!(result["columns"][0]["extra"], json!([999]));
    assert_eq!(
        result["columns"][2]["extra"],
        json!([104]),
        "a hand-placed card for a topic that belongs in a tagged column would have been removed"
    );
    assert_eq!(result["columns"][2]["actual"], json!([104, 555]));
}

#[test]
fn verify_refuses_an_archived_board_or_a_non_staff_api_user() {
    let mut archived = workflow_fake([vec![], vec![], vec![]]);
    archived.boards[0]["archived"] = json!(true);
    let mut not_staff = workflow_fake([vec![], vec![], vec![]]);
    not_staff.staff = false;

    for (fake, error) in [
        (
            archived,
            "Discourse no longer syncs an archived board's cards",
        ),
        (not_staff, "board verify needs a staff API user"),
    ] {
        let (url, fake) = start(fake);
        let dir = TempDir::new().expect("tempdir");
        let (_, stderr, ok) = run(
            &config(&url, &dir),
            &["board", "verify", "mock", "3", "--sync"],
        );
        assert!(!ok);
        assert!(stderr.contains(error), "{error}: {stderr}");
        assert_eq!(fake.lock().unwrap().detail_gets, 0);
    }
}
