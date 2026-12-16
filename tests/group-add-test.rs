// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! `dsc group add` against a stateful fake that adds members by email the way
//! Discourse's `GroupMemberAdder` does at 567de4f: an address that belongs to
//! an account, by its primary or a secondary address, adds that account; any
//! other address is invited; and a request whose accounts are all members
//! already is refused. The admin user lookup matches primary addresses only,
//! as `AdminUserIndexQuery` does for `email=`.

mod common;
use common::*;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

const GROUP_ID: u64 = 42;

struct Account {
    id: i64,
    username: &'static str,
    primary: &'static str,
    secondary: &'static [&'static str],
}

#[derive(Default)]
struct Fake {
    accounts: Vec<Account>,
    /// Usernames of the group's members, in listing order.
    members: Vec<&'static str>,
    invited: Vec<String>,
    /// Members per page, below the 1,000 dsc asks for, so paging is exercised.
    page_size: usize,
    /// Answer an add request with success but add nobody.
    drop_adds: bool,
    /// Every request as `METHOD path`, with the decoded body on the next line.
    requests: Vec<String>,
}

impl Fake {
    fn new() -> Self {
        Self {
            accounts: vec![
                Account {
                    id: 1,
                    username: "alice",
                    primary: "alice@example.test",
                    secondary: &[],
                },
                Account {
                    id: 2,
                    username: "bob",
                    primary: "bob+groups@example.test",
                    secondary: &[],
                },
                Account {
                    id: 3,
                    username: "dave",
                    primary: "dave@example.test",
                    secondary: &["dave.alt@example.test"],
                },
            ],
            members: vec!["zed1", "zed2", "zed3", "alice"],
            page_size: 2,
            ..Self::default()
        }
    }

    fn account_by_primary(&self, email: &str) -> Option<&Account> {
        self.accounts
            .iter()
            .find(|account| account.primary.eq_ignore_ascii_case(email))
    }

    fn account_by_any_address(&self, email: &str) -> Option<&Account> {
        self.accounts.iter().find(|account| {
            account.primary.eq_ignore_ascii_case(email)
                || account
                    .secondary
                    .iter()
                    .any(|address| address.eq_ignore_ascii_case(email))
        })
    }

    fn puts(&self) -> Vec<&String> {
        self.requests
            .iter()
            .filter(|request| request.starts_with("PUT "))
            .collect()
    }
}

/// Percent-decode a query value or form field; `+` is a space in forms.
fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).expect("ascii hex");
                out.push(u8::from_str_radix(hex, 16).expect("hex escape"));
                index += 3;
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8(out).expect("utf-8")
}

fn form_fields(body: &str) -> Vec<(String, String)> {
    body.split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            (decode(key), decode(value))
        })
        .collect()
}

fn query_value(path: &str, key: &str) -> Option<String> {
    path.split_once('?')?
        .1
        .split('&')
        .find_map(|pair| pair.strip_prefix(&format!("{key}=")).map(decode))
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
    let response = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
        if status == 200 { "OK" } else { "Error" },
        out.len()
    );
    let _ = stream.write_all(response.as_bytes());
}

fn respond(fake: &mut Fake, method: &str, path: &str, body: &str) -> (u16, String) {
    let fields = form_fields(body);
    fake.requests.push(if fields.is_empty() {
        format!("{method} {path}")
    } else {
        let decoded: Vec<String> = fields.iter().map(|(k, v)| format!("{k}={v}")).collect();
        format!("{method} {path}\n{}", decoded.join("&"))
    });
    let route = path.split('?').next().unwrap_or_default();
    let members_route = format!("/groups/{GROUP_ID}/members.json");

    match (method, route) {
        ("GET", route) if route == members_route => {
            let offset: usize = query_value(path, "offset")
                .and_then(|offset| offset.parse().ok())
                .unwrap_or(0);
            let page: Vec<Value> = fake
                .members
                .iter()
                .skip(offset)
                .take(fake.page_size)
                .map(|username| json!({ "id": 100, "username": username }))
                .collect();
            let total = fake.members.len();
            (
                200,
                json!({ "members": page, "owners": [], "meta": { "total": total, "offset": offset } })
                    .to_string(),
            )
        }
        ("GET", "/admin/users/list/all.json") => {
            let email = query_value(path, "email").unwrap_or_default();
            let users: Vec<Value> = fake
                .account_by_primary(&email)
                .map(|account| json!({ "id": account.id, "username": account.username }))
                .into_iter()
                .collect();
            (200, json!(users).to_string())
        }
        ("PUT", route) if route == members_route => {
            let emails: Vec<String> = fields
                .iter()
                .find(|(key, _)| key == "emails")
                .map(|(_, value)| {
                    value
                        .split(',')
                        .map(str::trim)
                        .filter(|email| !email.is_empty())
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let mut matched: Vec<&'static str> = Vec::new();
            let mut invites: Vec<String> = Vec::new();
            for email in &emails {
                match fake.account_by_any_address(email) {
                    Some(account) => matched.push(account.username),
                    None => invites.push(email.clone()),
                }
            }
            let new_members: Vec<&'static str> = matched
                .iter()
                .copied()
                .filter(|username| !fake.members.contains(username))
                .collect();
            if new_members.is_empty() && invites.is_empty() {
                return (
                    422,
                    json!({ "errors": ["These users are already members"] }).to_string(),
                );
            }
            if !fake.drop_adds {
                fake.members.extend(new_members);
                fake.invited.extend(invites.iter().cloned());
            }
            (
                200,
                json!({ "success": "OK", "usernames": matched, "emails": invites }).to_string(),
            )
        }
        _ => (404, r#"{"errors":["not found"]}"#.to_string()),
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

fn addresses(dir: &TempDir, lines: &str) -> String {
    let path = dir.path().join("emails.txt");
    std::fs::write(&path, lines).expect("write addresses");
    path.display().to_string()
}

#[test]
fn group_add_says_who_is_added_invited_or_already_a_member_and_sends_only_what_is_needed() {
    let (url, fake) = start(Fake::new());
    let dir = TempDir::new().expect("tempdir");
    let config = config(&url, &dir);
    let file = addresses(
        &dir,
        "alice@example.test\nbob+groups@example.test\ncarol@example.test\n",
    );

    let (plan, stderr, ok) = run(&config, &["--dry-run", "group", "add", "mock", "42", &file]);
    assert!(ok, "{stderr}");
    for line in [
        "[dry-run] mock: group 42: add 1 account(s), invite 1 address(es), 1 already member(s)",
        "already in the group:\n  alice@example.test (alice)",
        "add to the group:\n  bob+groups@example.test (bob)",
        "invite by email (no account):\n  carol@example.test",
        "~ PUT /groups/42/members.json emails=bob+groups@example.test,carol@example.test\n",
        "note: added accounts are not notified; pass --notify to notify them",
        "note: Discourse emails each invitation",
    ] {
        assert!(plan.contains(line), "{line}\n{plan}");
    }
    {
        let fake = fake.lock().unwrap();
        assert!(fake.puts().is_empty(), "{:?}", fake.puts());
        assert!(
            fake.requests
                .iter()
                .any(|request| request.contains("members.json?limit=1000&offset=2")),
            "every page of members is read: {:?}",
            fake.requests
        );
    }

    let (out, stderr, ok) = run(&config, &["group", "add", "mock", "42", &file]);
    assert!(ok, "{stderr}");
    for line in [
        "Group 42 on mock: added 1 account(s), invited 1 address(es), 1 already member(s).",
        "already in the group:\n  alice@example.test (alice)",
        "added to the group:\n  bob+groups@example.test (bob)",
        "invited by email (no account):\n  carol@example.test",
    ] {
        assert!(out.contains(line), "{line}\n{out}");
    }
    let fake = fake.lock().unwrap();
    assert_eq!(
        fake.puts(),
        ["PUT /groups/42/members.json\nemails=bob+groups@example.test,carol@example.test"],
        "already members are not sent, and without --notify neither is notify_users"
    );
    assert!(fake.members.contains(&"bob"));
    assert_eq!(fake.invited, ["carol@example.test"]);
}

#[test]
fn group_add_with_notify_asks_discourse_to_notify_added_accounts() {
    let (url, fake) = start(Fake::new());
    let dir = TempDir::new().expect("tempdir");
    let config = config(&url, &dir);
    let file = addresses(&dir, "bob+groups@example.test\n");

    let (plan, stderr, ok) = run(
        &config,
        &["--dry-run", "group", "add", "mock", "42", &file, "--notify"],
    );
    assert!(ok, "{stderr}");
    assert!(
        plan.contains(
            "~ PUT /groups/42/members.json emails=bob+groups@example.test notify_users=true"
        ),
        "{plan}"
    );
    assert!(
        plan.contains("note: Discourse notifies each added account (--notify)"),
        "{plan}"
    );

    let (_, stderr, ok) = run(&config, &["group", "add", "mock", "42", &file, "--notify"]);
    assert!(ok, "{stderr}");
    assert_eq!(
        fake.lock().unwrap().puts(),
        ["PUT /groups/42/members.json\nemails=bob+groups@example.test&notify_users=true"]
    );
}

#[test]
fn group_add_sends_nothing_when_every_address_belongs_to_a_member() {
    let (url, fake) = start(Fake::new());
    let dir = TempDir::new().expect("tempdir");
    let config = config(&url, &dir);
    let file = addresses(&dir, "alice@example.test\n");

    for (args, prefix) in [
        (
            &["--dry-run", "group", "add", "mock", "42", file.as_str()][..],
            "[dry-run] ",
        ),
        (&["group", "add", "mock", "42", file.as_str()][..], ""),
    ] {
        let (out, stderr, ok) = run(&config, args);
        assert!(ok, "{args:?}: {stderr}");
        assert!(
            out.starts_with(&format!(
                "{prefix}Every address belongs to a member of group 42 already; no changes made."
            )),
            "{args:?}: {out}"
        );
    }
    assert!(
        fake.lock().unwrap().puts().is_empty(),
        "Discourse refuses a request whose accounts are all members, so none is sent"
    );
}

#[test]
fn group_add_is_not_reported_while_an_account_is_missing_from_the_group() {
    let (url, _fake) = start(Fake {
        drop_adds: true,
        ..Fake::new()
    });
    let dir = TempDir::new().expect("tempdir");
    let file = addresses(&dir, "bob+groups@example.test\n");

    let (_, stderr, ok) = run(&config(&url, &dir), &["group", "add", "mock", "42", &file]);
    assert!(!ok);
    assert!(
        stderr.contains("group add verification failed: bob not in group 42 after the request"),
        "{stderr}"
    );
}

#[test]
fn group_add_reports_an_address_matched_by_a_secondary_address_as_added() {
    let (url, fake) = start(Fake::new());
    let dir = TempDir::new().expect("tempdir");
    let config = config(&url, &dir);
    let file = addresses(&dir, "dave.alt@example.test\n");

    // The lookup sees primary addresses only, so the plan expects an
    // invitation; Discourse matches the secondary address and adds dave.
    let (plan, stderr, ok) = run(&config, &["--dry-run", "group", "add", "mock", "42", &file]);
    assert!(ok, "{stderr}");
    assert!(
        plan.contains("invite by email (no account):\n  dave.alt@example.test"),
        "{plan}"
    );

    let (out, stderr, ok) = run(&config, &["group", "add", "mock", "42", &file]);
    assert!(ok, "{stderr}");
    assert!(
        out.contains("added 1 account(s), invited 0 address(es), 0 already member(s)"),
        "{out}"
    );
    assert!(
        out.contains(
            "added to the group:\n  dave.alt@example.test (an existing account, matched by a secondary address)"
        ),
        "{out}"
    );
    let fake = fake.lock().unwrap();
    assert!(fake.members.contains(&"dave"));
    assert!(fake.invited.is_empty());
}
