// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! Behavioural guarantee for the global `--dry-run` contract.
//!
//! The pre-existing dry-run tests check two things: that the *refusing*
//! commands short-circuit before configuration is resolved, and that
//! `dry_run_refusal_reason` classifies each command as refuse/allow. Neither
//! asserts what a non-refusing command actually *does*. That gap is not
//! hypothetical: `dsc explorer run` was added to the "allowed" list while it
//! still issued `POST .../run.json` under `--dry-run`, and every test passed.
//!
//! This test closes it end to end. Each mutating command runs against a local
//! mock Discourse that records every request method, and the run fails if any
//! command issues a POST, PUT, or DELETE. `dry_run_coverage` then walks the
//! real clap tree so a newly added command cannot silently escape triage.

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

// ─── mock Discourse ───────────────────────────────────────────────────────────

fn webhook_list_body(path: &str) -> String {
    let offset = path
        .split_once('?')
        .and_then(|(_, query)| {
            query.split('&').find_map(|pair| {
                pair.split_once("offset=")
                    .and_then(|(_, value)| value.parse::<u64>().ok())
            })
        })
        .unwrap_or(0);
    let ids: Vec<u64> = match offset {
        0 => (1..=50).collect(),
        50 => vec![51],
        _ => Vec::new(),
    };
    let web_hooks = ids
        .into_iter()
        .map(|id| {
            format!(
                r#"{{"id":{id},"payload_url":"https://user:url-canary@example.test/hooks/{id}","content_type":1,"active":true,"wildcard_web_hook":true,"secret":"secret-canary","verify_certificate":true,"last_delivery_status":3,"category_ids":[],"group_ids":[],"tags":[],"web_hook_event_types":[]}}"#
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    format!(
        r#"{{"web_hooks":[{web_hooks}],"extras":{{"default_event_types":[{{"id":201,"name":"post_created","group":"post"}},{{"id":202,"name":"post_edited","group":"post"}},{{"id":203,"name":"post_destroyed","group":"post"}},{{"id":204,"name":"topic_created","group":"topic"}}]}},"total_rows_web_hooks":51,"load_more_web_hooks":"/admin/api/web_hooks.json?limit=50&offset=50"}}"#
    )
}

/// Canned GET bodies, shaped just well enough that each command reaches its
/// dry-run decision point instead of erroring on a malformed response.
fn get_body(path: &str) -> String {
    let p = path.split('?').next().unwrap_or(path);
    let post = r#"{"id":1,"topic_id":7,"post_number":1,"raw":"hello","cooked":"<p>hello</p>","username":"tester","created_at":"2026-01-01T00:00:00.000Z","category_id":4}"#;
    let category = r#"{"id":4,"name":"Test","slug":"test","color":"0088CC","text_color":"FFFFFF","style_type":"icon","icon":"star","emoji":null,"position":1,"description":"d","read_restricted":false,"permission":1,"topic_template":"","allowed_tags":[],"allowed_tag_groups":[]}"#;
    let theme = r#"{"id":1,"name":"Test theme","component":false,"enabled":true,"user_selectable":true,"default":false,"color_scheme_id":19,"theme_fields":[{"target":"common","name":"scss","value":"body{}","type_id":1}],"settings":[{"setting":"k","value":"old","type":"string","default":"old"}],"child_themes":[{"id":2,"name":"Child"}],"remote_theme":null}"#;
    let group =
        r#"{"id":41,"name":"testgroup","full_name":"Test Group","user_count":1,"automatic":false}"#;

    if p == "/site.json" {
        return r#"{"site":{"title":"Mock"}}"#.to_string();
    }
    if p == "/about.json" {
        return r#"{"about":{"version":"3.0.0","installed_version":"3.0.0"}}"#.to_string();
    }
    if p == "/admin/api/web_hooks.json" {
        return webhook_list_body(path);
    }
    if let Some(id) = p
        .strip_prefix("/admin/api/web_hooks/")
        .and_then(|s| s.strip_suffix(".json"))
        .and_then(|s| s.parse::<u64>().ok())
    {
        return format!(
            r#"{{"web_hook":{{"id":{id},"payload_url":"https://user:url-canary@example.test/hooks/path-canary","secret":"secret-canary"}}}}"#
        );
    }
    if p == "/admin/permalinks.json" {
        return r#"[{"id":5,"url":"t/old-topic/7","topic_id":7,"topic_title":"Test topic","external_url":null,"tag_id":null,"user_id":null}]"#.to_string();
    }
    if p.starts_with("/admin/permalinks/") {
        return r#"{"permalink":{"id":5,"url":"t/old-topic/7","topic_id":7,"topic_title":"Test topic","external_url":null,"tag_id":null,"user_id":null}}"#.to_string();
    }
    if p == "/t/888.json" {
        return r#"{"id":888,"title":"Deleted topic","slug":"deleted-topic","category_id":4,"posts_count":1,"deleted_at":"2026-06-25T00:00:00.000Z","post_stream":{"posts":[],"stream":[]}}"#.to_string();
    }
    if p.starts_with("/t/") && p.ends_with("/posts.json") {
        return format!(r#"{{"post_stream":{{"posts":[{post}]}}}}"#);
    }
    if p.starts_with("/t/") {
        return format!(
            r#"{{"id":7,"title":"Test topic","slug":"test-topic","category_id":4,"posts_count":1,"tags":["alpha"],"created_at":"2026-01-01T00:00:00.000Z","post_stream":{{"posts":[{post}],"stream":[1]}}}}"#
        );
    }
    if p == "/posts/999.json" {
        return r#"{"id":999,"topic_id":888,"post_number":3,"raw":"hello","cooked":"<p>hello</p>","username":"tester","created_at":"2026-01-01T00:00:00.000Z","category_id":4,"deleted_at":"2026-06-30T14:31:08Z"}"#.to_string();
    }
    if matches!(
        p,
        "/posts/1/revisions/2.json" | "/posts/1/revisions/latest.json"
    ) {
        return r#"{"post_id":1,"current_revision":2}"#.to_string();
    }
    if p.starts_with("/posts/") {
        return post.to_string();
    }
    if p.starts_with("/categories.json") {
        // A second category gives `topic move` a destination other than the
        // test topic's own category 4.
        return format!(
            r#"{{"category_list":{{"categories":[{category},{{"id":5,"name":"Other","slug":"other"}}]}}}}"#
        );
    }
    if p == "/c/5/show.json" {
        return r#"{"category":{"id":5,"name":"Other","slug":"other"}}"#.to_string();
    }
    if p.starts_with("/c/") {
        return format!(
            r#"{{"category":{category},"topic_list":{{"topics":[{{"id":7,"title":"Test topic","slug":"test-topic","posts_count":1,"category_id":4}}],"more_topics_url":null}}}}"#
        );
    }
    if p == "/admin/themes.json" {
        return format!(r#"{{"themes":[{theme}]}}"#);
    }
    if p.starts_with("/admin/themes/") {
        return format!(r#"{{"theme":{theme}}}"#);
    }
    if p == "/admin/config/upcoming-changes.json" {
        return r#"{"upcoming_changes":[{"setting":"enable_generated_llms_txt","value":false,"depends_on_met":true,"upcoming_change":{"status":"beta","enabled_for":"no_one"}}]}"#.to_string();
    }
    if p == "/admin/site_settings.json" {
        return r#"{"site_settings":[{"setting":"title","value":"Mock","default":"Discourse","type":"string","category":"required","description":"t"},{"setting":"discourse_ai_enabled","value":true,"default":false,"type":"bool","category":"discourse_ai","description":"d"},{"setting":"llms_txt","value":"","type":"upload"}]}"#.to_string();
    }
    if p == "/admin/plugins/discourse-ai/ai-llms.json" {
        return r#"{"ai_llms":[{"id":4,"display_name":"GPT-5.6 Sol","name":"gpt-5.6-sol","provider":"open_ai","max_prompt_tokens":1050000,"max_output_tokens":128000}],"meta":{"presets":[{"id":"open_ai","provider":"open_ai","endpoint":"https://api.openai.com/v1/chat/completions","models":[{"name":"gpt-5.6-sol","display_name":"GPT-5.6 Sol","tokens":1050000,"max_output_tokens":128000},{"name":"gpt-5.6-luna","display_name":"GPT-5.6 Luna"},{"name":"gpt-6.1-sol","display_name":"GPT-6.1 Sol","tokens":2000000,"max_output_tokens":256000}]}],"provider_params":{}}}"#.to_string();
    }
    if p == "/admin/plugins/discourse-ai/ai-features.json" {
        return r#"{"ai_features":[{"id":1,"module_name":"summarization","module_enabled":false,"enabled_setting":{"name":"ai_summarization_enabled","value":false,"can_enable":true},"features":[{"name":"topic_summaries","enabled":true,"llm_models":[{"id":4,"name":"GPT-5.6 Sol"}],"agents":[{"id":-11,"name":"Summarizer","allowed_groups":[{"id":3,"name":"staff"}]}]}]},{"id":7,"module_name":"bot","module_enabled":true,"enabled_setting":{"name":"ai_bot_enabled","value":true,"can_enable":true},"features":[{"name":"bot","enabled":true,"chatbot_agents":[]}]}]}"#.to_string();
    }
    if p == "/admin/plugins/discourse-ai/ai-secrets.json" {
        return r#"{"ai_secrets":[{"id":1,"name":"openai","secret":"********","used_by":[]}]}"#
            .to_string();
    }
    if p == "/boards/api/boards.json" {
        return r#"{"boards":[{"id":3,"name":"Roadmap","slug":"roadmap","category_ids":[],"tag_names":[],"card_style":"detailed","show_tags":true,"show_topic_thumbnail":false,"require_confirmation":true,"can_manage":true,"can_archive":true,"columns":[{"id":1,"title":"Backlog","icon":null,"default_sort":"priority","tag_id":null,"tag_name":null,"move_to_category_id":null,"move_to_assigned":null,"move_to_status":null,"color":null}]}]}"#.to_string();
    }
    if p == "/session/current.json" {
        return r#"{"current_user":{"id":1,"username":"system","admin":true}}"#.to_string();
    }
    if p == "/tags.json" {
        return r#"{"tags":[{"id":1,"text":"alpha","count":1,"pm_count":0,"description":"d"}]}"#
            .to_string();
    }
    if p.starts_with("/tag/") {
        return r#"{"tag":{"id":1,"text":"alpha"},"topic_list":{"topics":[],"more_topics_url":null}}"#.to_string();
    }
    if p == "/tag_groups.json" {
        return r#"{"tag_groups":[{"id":1,"name":"G","tag_names":["alpha"],"one_per_topic":false,"parent_tag_name":null,"permissions":{}}]}"#.to_string();
    }
    if p.starts_with("/groups/") && p.ends_with("/members.json") {
        // `group add` planning: the group has one other member.
        return r#"{"members":[{"id":9,"username":"someone"}],"owners":[],"meta":{"total":1}}"#
            .to_string();
    }
    if p.starts_with("/groups/") {
        return format!(r#"{{"group":{group}}}"#);
    }
    if p.contains("groups") {
        return format!(r#"{{"groups":[{group}]}}"#);
    }
    if p.starts_with("/admin/users/list/") {
        return r#"[{"id":2,"username":"tester","email":"t@example.com"}]"#.to_string();
    }
    if p.starts_with("/admin/users/") || p.starts_with("/u/") {
        return r#"{"user":{"id":2,"username":"Tester","email":"t@example.com"}}"#.to_string();
    }
    if p == "/admin/customize/colors.json" {
        return r#"[{"id":19,"name":"Palette","colors":[],"base_scheme_id":null}]"#.to_string();
    }
    if p == "/admin/color_schemes.json" {
        return r#"[{"id":19,"name":"Palette","colors":[{"name":"primary","hex":"000000"}],"base_scheme_id":null}]"#.to_string();
    }
    if p == "/admin/backups.json" {
        return "[]".to_string();
    }
    if p == "/admin/customize/emojis.json" {
        return r#"{"emojis":[{"name":"partytime","url":"/images/emoji/adventuretime/partytime.png"}]}"#.to_string();
    }
    "{}".to_string()
}

fn handle(mut stream: TcpStream, log: &Arc<Mutex<Vec<String>>>) {
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() || request_line.trim().is_empty() {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("/").to_string();

    // Drain headers, then any body, so the client always sees a clean exchange.
    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).is_err() || line == "\r\n" || line == "\n" {
            break;
        }
        let lower = line.to_ascii_lowercase();
        if let Some(v) = lower.strip_prefix("content-length:") {
            content_length = v.trim().parse().unwrap_or(0);
        }
    }
    let mut request_body = vec![0u8; content_length];
    if content_length > 0 {
        let _ = reader.read_exact(&mut request_body);
    }
    let request_body = String::from_utf8_lossy(&request_body);

    log.lock()
        .expect("mock log poisoned")
        .push(format!("{method} {path}\n{request_body}"));

    let body = if method == "GET" {
        get_body(&path)
    } else if method == "POST" && path == "/admin/api/web_hooks.json" {
        r#"{"web_hook":{"id":999,"payload_url":"https://user:server-url-canary@example.test/hook","content_type":1,"active":true,"wildcard_web_hook":true,"secret":"server-secret-canary","verify_certificate":true,"last_delivery_status":3,"category_ids":[],"group_ids":[],"tags":[],"web_hook_event_types":[]}}"#.to_string()
    } else if method == "POST" && path == "/categories" {
        r#"{"category":{"id":999}}"#.to_string()
    } else if method == "POST" && path.ends_with("/constraint-preview.json") {
        r#"{"cards_to_remove":0}"#.to_string()
    } else {
        r#"{"success":"OK","id":999,"topic_id":999}"#.to_string()
    };
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

/// Start a mock Discourse on an ephemeral port. Returns its base URL and the
/// shared request log. The listener thread is detached; it dies with the test.
fn start_mock() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock listener");
    let addr = listener.local_addr().expect("mock addr");
    let log = Arc::new(Mutex::new(Vec::new()));
    let thread_log = Arc::clone(&log);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            handle(stream, &thread_log);
        }
    });
    (format!("http://{addr}"), log)
}

fn mutating(log: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    log.lock()
        .expect("mock log poisoned")
        .iter()
        .filter(|entry| {
            (entry.starts_with("POST ") && !is_read_only_post(entry))
                || entry.starts_with("PUT ")
                || entry.starts_with("DELETE ")
        })
        .cloned()
        .collect()
}

/// The one POST a dry run may send, because Discourse serves it read-only:
/// the Boards scope preview, a POST only because it takes a JSON body.
/// `board edit` sends it to count the topic cards an update would remove.
fn is_read_only_post(entry: &str) -> bool {
    entry
        .lines()
        .next()
        .and_then(|line| line.strip_prefix("POST /boards/api/boards/"))
        .and_then(|rest| rest.strip_suffix("/constraint-preview.json"))
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
}

fn run_dsc(args: &[&str], config: &Path) -> (String, bool) {
    run_dsc_with_input(args, config, None)
}

fn run_dsc_with_input(args: &[&str], config: &Path, input: Option<&str>) -> (String, bool) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_dsc"));
    command
        .args(args)
        .env("DSC_CONFIG", config)
        .env_remove("DSC_CONFIG_HOME")
        // The SSH-templated commands render these into their dry-run plan.
        .env("DSC_SSH_PLUGIN_INSTALL_CMD", "echo plugin install {url}")
        .env("DSC_SSH_PLUGIN_REMOVE_CMD", "echo plugin remove {name}")
        .env("DSC_SSH_THEME_REMOVE_CMD", "echo theme remove {name}")
        // Keep `update check` off the real GitHub.
        .env("DSC_TEST_GITHUB_BASE", "http://127.0.0.1:9");
    let out = if let Some(input) = input {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn dsc");
        child
            .stdin
            .take()
            .expect("dsc stdin")
            .write_all(input.as_bytes())
            .expect("write dsc stdin");
        child.wait_with_output().expect("wait for dsc")
    } else {
        command.output().expect("run dsc")
    };
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (combined, out.status.success())
}

// ─── the commands under test ──────────────────────────────────────────────────

/// `(leaf command, argv after `-n`, must print the `[dry-run]` marker)`.
///
/// `false` in the third slot means the command legitimately stops earlier on a
/// validation path (so no plan is printed); the no-mutation assertion still
/// applies, which is the property this test exists to protect.
type Case = (&'static str, &'static [&'static str], bool);

const CASES: &[Case] = &[
    ("list rm", &["list", "rm", "mock"], true),
    (
        "ai secret create",
        &[
            "ai",
            "secret",
            "create",
            "mock",
            "anthropic",
            "--secret-stdin",
        ],
        true,
    ),
    (
        "ai llm create",
        &[
            "ai",
            "llm",
            "create",
            "mock",
            "--preset",
            "open_ai/gpt-5.6-luna",
            "--secret",
            "openai",
            "--default",
        ],
        true,
    ),
    (
        "ai llm update",
        &[
            "ai",
            "llm",
            "update",
            "mock",
            "4",
            "--preset",
            "open_ai/gpt-6.1-sol",
        ],
        true,
    ),
    (
        "ai llm default",
        &["ai", "llm", "default", "mock", "4"],
        true,
    ),
    (
        "ai enable",
        &["ai", "enable", "mock", "summarization"],
        true,
    ),
    ("ai disable", &["ai", "disable", "mock", "bot"], true),
    ("board show", &["board", "show", "mock", "3"], true),
    ("board pull", &["board", "pull", "mock", "3"], true),
    (
        "board acl show",
        &["board", "acl", "show", "mock", "3"],
        true,
    ),
    // Without --sync, board verify only reads; --sync is refused.
    (
        "board verify",
        &["board", "verify", "mock", "3", "--sync"],
        true,
    ),
    (
        "board scaffold",
        &["board", "scaffold", "mock", "to-do"],
        true,
    ),
    (
        "board column create",
        &[
            "board", "column", "create", "mock", "3", "Review", "--tag", "alpha",
        ],
        true,
    ),
    (
        "board column edit",
        &[
            "board", "column", "edit", "mock", "3", "1", "--tag", "alpha",
        ],
        true,
    ),
    // The fixture board has one column, so a move is an edge no-op; the
    // move's planned request is covered in `tests/board-admin-test.rs`.
    (
        "board column move",
        &["board", "column", "move", "mock", "3", "1", "right"],
        true,
    ),
    (
        "board column delete",
        &["board", "column", "delete", "mock", "3", "1"],
        true,
    ),
    ("board delete", &["board", "delete", "mock", "3"], true),
    ("board archive", &["board", "archive", "mock", "3"], true),
    (
        "board create",
        &["board", "create", "mock", "BOARDDEF"],
        true,
    ),
    // Sends the read-only scope preview POST that `is_read_only_post` allows.
    (
        "board edit",
        &[
            "board",
            "edit",
            "mock",
            "3",
            "--name",
            "Renamed",
            "--category",
            "4",
            "--tag",
            "alpha",
        ],
        true,
    ),
    // The fixture board is open, so an unarchive is a no-op; its planned
    // request is covered in `tests/board-admin-test.rs`.
    (
        "board unarchive",
        &["board", "unarchive", "mock", "3"],
        true,
    ),
    (
        "upcoming-change enable",
        &[
            "upcoming-change",
            "enable",
            "mock",
            "enable_generated_llms_txt",
        ],
        true,
    ),
    (
        "upcoming-change disable",
        &[
            "upcoming-change",
            "disable",
            "mock",
            "enable_generated_llms_txt",
        ],
        true,
    ),
    (
        "topic reply",
        &["topic", "reply", "mock", "7", "BODY"],
        true,
    ),
    (
        "topic new",
        &[
            "topic",
            "new",
            "mock",
            "4",
            "--title",
            "A new topic title",
            "BODY",
        ],
        true,
    ),
    ("topic push", &["topic", "push", "mock", "7", "BODY"], true),
    ("topic sync", &["topic", "sync", "mock", "7", "BODY"], true),
    (
        "topic title",
        &["topic", "title", "mock", "7", "Renamed topic title"],
        true,
    ),
    ("topic delete", &["topic", "delete", "mock", "7"], true),
    ("topic restore", &["topic", "restore", "mock", "7"], true),
    ("topic move", &["topic", "move", "mock", "7", "5"], true),
    ("topic close", &["topic", "close", "mock", "7"], true),
    ("topic reopen", &["topic", "reopen", "mock", "7"], true),
    ("topic tag", &["topic", "tag", "mock", "7", "beta"], true),
    (
        "topic untag",
        &["topic", "untag", "mock", "7", "alpha"],
        true,
    ),
    ("post push", &["post", "push", "mock", "1", "BODY"], true),
    ("post delete", &["post", "delete", "mock", "1"], true),
    (
        "post revision revert",
        &["post", "revision", "revert", "mock", "1", "2"],
        true,
    ),
    (
        "post move",
        &["post", "move", "mock", "1", "--to-topic", "8"],
        true,
    ),
    (
        "pm send",
        &[
            "pm",
            "send",
            "mock",
            "tester",
            "--title",
            "A private message",
            "BODY",
        ],
        true,
    ),
    (
        "setting set",
        &["setting", "set", "mock", "title", "New Title"],
        true,
    ),
    (
        "setting upload",
        &["setting", "upload", "mock", "llms_txt", "BODY"],
        true,
    ),
    (
        "setting push",
        &["setting", "push", "mock", "SETTINGS"],
        true,
    ),
    ("tag push", &["tag", "push", "mock", "TAGS"], true),
    (
        "tag rename",
        &["tag", "rename", "mock", "alpha", "gamma"],
        true,
    ),
    (
        "category push",
        &["category", "push", "mock", "4", "CATDIR"],
        true,
    ),
    (
        "category rename",
        &["category", "rename", "mock", "4", "New Category Name"],
        true,
    ),
    ("theme push", &["theme", "push", "mock", "THEME"], true),
    ("theme delete", &["theme", "delete", "mock", "1"], true),
    ("theme enable", &["theme", "enable", "mock", "1"], true),
    ("theme disable", &["theme", "disable", "mock", "1"], true),
    // The mock theme already has child 2, so attach a different component.
    ("theme attach", &["theme", "attach", "mock", "1", "3"], true),
    ("theme detach", &["theme", "detach", "mock", "1", "2"], true),
    (
        "theme setting set",
        &["theme", "setting", "set", "mock", "1", "k", "v"],
        true,
    ),
    (
        "theme field push",
        &["theme", "field", "push", "mock", "1", "common/scss", "BODY"],
        true,
    ),
    (
        "theme asset set",
        &["theme", "asset", "set", "mock", "1", "logo", "BODY"],
        true,
    ),
    // Refuses first when the named asset is absent from the mock theme.
    (
        "theme asset unset",
        &["theme", "asset", "unset", "mock", "1", "logo"],
        false,
    ),
    ("user suspend", &["user", "suspend", "mock", "tester"], true),
    (
        "user unsuspend",
        &["user", "unsuspend", "mock", "tester"],
        true,
    ),
    ("user silence", &["user", "silence", "mock", "tester"], true),
    (
        "user unsilence",
        &["user", "unsilence", "mock", "tester"],
        true,
    ),
    (
        "user promote",
        &["user", "promote", "mock", "tester", "--role", "moderator"],
        true,
    ),
    (
        "user demote",
        &["user", "demote", "mock", "tester", "--role", "moderator"],
        true,
    ),
    (
        "user create",
        &["user", "create", "mock", "n@example.com", "newbie"],
        true,
    ),
    (
        "user password-reset",
        &["user", "password-reset", "mock", "tester"],
        true,
    ),
    (
        "user email-set",
        &["user", "email-set", "mock", "tester", "new@example.com"],
        true,
    ),
    (
        "user groups add",
        &["user", "groups", "add", "mock", "tester", "41"],
        true,
    ),
    (
        "user groups remove",
        &["user", "groups", "remove", "mock", "tester", "41"],
        true,
    ),
    ("group add", &["group", "add", "mock", "41", "EMAILS"], true),
    (
        "group copy",
        &["group", "copy", "mock", "41", "--target", "mock"],
        true,
    ),
    ("group destroy", &["group", "destroy", "mock", "41"], true),
    (
        "invite send",
        &["invite", "send", "mock", "n@example.com"],
        true,
    ),
    ("invite bulk", &["invite", "bulk", "mock", "EMAILS"], true),
    (
        "api-key create",
        &["api-key", "create", "mock", "audit key"],
        true,
    ),
    ("api-key revoke", &["api-key", "revoke", "mock", "1"], true),
    (
        "api-key undo-revoke",
        &["api-key", "undo-revoke", "mock", "1"],
        true,
    ),
    ("api-key delete", &["api-key", "delete", "mock", "1"], true),
    (
        "webhook create",
        &[
            "webhook",
            "create",
            "mock",
            "https://user:url-canary@example.test/hook",
        ],
        true,
    ),
    (
        "permalink create",
        &[
            "permalink",
            "create",
            "mock",
            "t/retired/9",
            "--to-external-url",
            "https://example.test/new/",
        ],
        true,
    ),
    (
        "permalink update",
        &["permalink", "update", "mock", "5", "--to-category", "4"],
        true,
    ),
    (
        "permalink delete",
        &["permalink", "delete", "mock", "5"],
        true,
    ),
    ("webhook delete", &["webhook", "delete", "mock", "1"], true),
    ("webhook ping", &["webhook", "ping", "mock", "1"], true),
    ("backup create", &["backup", "create", "mock"], true),
    (
        "backup restore",
        &["backup", "restore", "mock", "some-backup.tar.gz"],
        true,
    ),
    ("emoji push", &["emoji", "push", "mock", "BODY"], true),
    (
        "emoji delete",
        &["emoji", "delete", "mock", "partytime"],
        true,
    ),
    ("upload", &["upload", "mock", "BODY"], true),
    (
        "notification read",
        &["notification", "read", "mock", "--all"],
        true,
    ),
    ("explorer run", &["explorer", "run", "mock", "1"], true),
    (
        "explorer run --csv",
        &["explorer", "run", "mock", "1", "--csv", "CSVOUT"],
        true,
    ),
    ("topic tags", &["topic", "tags", "mock", "7", "beta"], true),
    (
        "topic change-owner",
        &["topic", "change-owner", "mock", "7", "tester"],
        true,
    ),
    (
        "post change-owner",
        &["post", "change-owner", "mock", "1", "tester"],
        true,
    ),
    (
        "category copy",
        &["category", "copy", "mock", "4", "--target", "mock"],
        true,
    ),
    (
        "category def push",
        &["category", "def", "push", "mock", "CATDEF"],
        true,
    ),
    ("backup push", &["backup", "push", "mock", "BODY"], true),
    (
        "theme setting push",
        &["theme", "setting", "push", "mock", "1", "THEMESET"],
        true,
    ),
    // Refuse-before-dispatch commands: the marker is the refusal, not a plan.
    (
        "theme duplicate",
        &["theme", "duplicate", "mock", "1"],
        true,
    ),
    ("theme update", &["theme", "update", "mock", "1"], true),
    (
        "palette push",
        &["palette", "push", "mock", "PALETTE"],
        true,
    ),
    (
        "theme palette push",
        &["theme", "palette", "push", "mock", "PALETTE"],
        true,
    ),
    // The mock does not expose user-field reads, but this still verifies that
    // a dry-run push cannot issue a POST while planning fails.
    (
        "user-field push",
        &["user-field", "push", "mock", "USERFIELDS"],
        false,
    ),
    // A read-only check, so it prints a report without the [dry-run] marker.
    ("update", &["update", "mock"], false),
    ("update check", &["update", "check", "mock"], false),
    ("update report", &["update", "report", "mock", "BODY"], true),
    // SSH-driven mutations: a dry run must describe the remote command only.
    (
        "theme install",
        &["theme", "install", "mock", "https://example.invalid/t.git"],
        true,
    ),
    (
        "theme remove",
        &["theme", "remove", "mock", "Test theme"],
        true,
    ),
    (
        "plugin install",
        &["plugin", "install", "mock", "https://example.invalid/p.git"],
        true,
    ),
    (
        "plugin remove",
        &["plugin", "remove", "mock", "someplugin"],
        true,
    ),
    (
        "app env set",
        &["app", "env", "set", "mock", "DISCOURSE_KEY", "value"],
        false,
    ),
    (
        "app env unset",
        &["app", "env", "unset", "mock", "DISCOURSE_KEY"],
        false,
    ),
    ("backup setup-s3", &["backup", "setup-s3", "mock"], true),
    ("snapshot pull", &["snapshot", "pull", "mock"], true),
    (
        "snapshot local",
        &["snapshot", "local", "BODY", "--image", "fixture:local"],
        false,
    ),
    (
        "snapshot push",
        &["snapshot", "push", "mock", "BODY"],
        false,
    ),
    (
        "file push",
        &["file", "push", "mock", "BODY", "/remote/path.sh"],
        true,
    ),
];

#[test]
fn dry_run_never_issues_a_mutating_request() {
    let (baseurl, log) = start_mock();
    let dir = TempDir::new().expect("tempdir");

    let config = dir.path().join("dsc.toml");
    std::fs::write(
        &config,
        format!(
            "[[discourse]]\nname = \"mock\"\nbaseurl = \"{baseurl}\"\napikey = \"mock-key\"\n\
             api_username = \"tester\"\nssh_host = \"mock.invalid\"\nchangelog_topic_id = 7\n"
        ),
    )
    .expect("write config");

    let body = dir.path().join("body.md");
    std::fs::write(&body, "some body text\n").expect("write body");
    let settings = dir.path().join("settings.yaml");
    std::fs::write(
        &settings,
        "version: 1\ncomplete: true\nsettings:\n  - name: title\n    value: Changed\n",
    )
    .expect("write settings");
    let tags = dir.path().join("tags.yaml");
    std::fs::write(
        &tags,
        "version: 1\ntags:\n  - name: alpha\n    description: changed\ntag_groups: []\n",
    )
    .expect("write tags");
    let theme = dir.path().join("theme.json");
    std::fs::write(&theme, "{\"name\":\"New theme\"}\n").expect("write theme");
    let emails = dir.path().join("emails.txt");
    std::fs::write(&emails, "n@example.com\n").expect("write emails");
    let catdir = dir.path().join("catdir");
    std::fs::create_dir_all(&catdir).expect("catdir");
    std::fs::write(catdir.join("t.md"), "---\ntopic_id: 7\n---\nnew body\n").expect("write cat");
    let catdef = dir.path().join("categories.yaml");
    std::fs::write(
        &catdef,
        "version: 2\ncategories:\n  - id: 4\n    name: Renamed Test\n    slug: test\n    style_type: emoji\n    emoji: wave\n",
    )
    .expect("write catdef");
    let themeset = dir.path().join("theme-settings.yaml");
    std::fs::write(
        &themeset,
        "version: 1\ntheme_id: 1\nsettings:\n  - setting: k\n    value: v\n",
    )
    .expect("write themeset");
    let palette = dir.path().join("palette.json");
    std::fs::write(
        &palette,
        "{\"name\":\"Palette\",\"colors\":{\"primary\":\"111111\"}}\n",
    )
    .expect("write palette");
    let user_fields = dir.path().join("user-fields.yaml");
    std::fs::write(
        &user_fields,
        format!(
            "version: 1\nsource: {baseurl}\nuser_fields:\n  - name: Department\n    description: Your department\n    field_type: text\n    editable: true\n    requirement: optional\n    show_on_profile: false\n    show_on_signup: false\n    show_on_user_card: false\n    searchable: false\n"
        ),
    )
    .expect("write user fields");
    let csvout = dir.path().join("result.csv");
    let boarddef = dir.path().join("board.yaml");
    std::fs::write(
        &boarddef,
        "version: 1\nboard_name: Planning\nboard:\n  name: Planning\n  slug: planning\n  \
         category_ids: [4]\n  require_confirmation: true\n  show_tags: true\n  \
         show_topic_thumbnail: false\n  acl:\n    - type: Group\n      name: testgroup\n      \
         permission: edit\n    - type: User\n      username: tester\n      permission: view\n\
         columns:\n  - title: Doing\n    tag_name: alpha\n  - title: Done\n    color: 2f7ed8\n",
    )
    .expect("write board definition");

    let substitute = |arg: &str| -> String {
        match arg {
            "BODY" => body.display().to_string(),
            "SETTINGS" => settings.display().to_string(),
            "TAGS" => tags.display().to_string(),
            "THEME" => theme.display().to_string(),
            "EMAILS" => emails.display().to_string(),
            "CATDIR" => catdir.display().to_string(),
            "CATDEF" => catdef.display().to_string(),
            "THEMESET" => themeset.display().to_string(),
            "PALETTE" => palette.display().to_string(),
            "USERFIELDS" => user_fields.display().to_string(),
            "CSVOUT" => csvout.display().to_string(),
            "BOARDDEF" => boarddef.display().to_string(),
            other => other.to_string(),
        }
    };

    let mut failures: Vec<String> = Vec::new();
    for (label, argv, expects_plan) in CASES {
        let before = mutating(&log).len();
        let mut args: Vec<String> = vec!["-n".to_string()];
        args.extend(argv.iter().map(|a| substitute(a)));
        let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
        let (output, _ok) = run_dsc(&borrowed, &config);
        let after = mutating(&log);

        if after.len() != before {
            failures.push(format!(
                "{label}: issued {} mutating request(s) under --dry-run: {:?}",
                after.len() - before,
                &after[before..]
            ));
            continue;
        }
        if *expects_plan && !output.contains("[dry-run]") {
            failures.push(format!(
                "{label}: printed no [dry-run] plan or refusal, so it may have stopped \
                 before its dry-run decision point. Output: {}",
                output.lines().take(2).collect::<Vec<_>>().join(" | ")
            ));
        }
        if matches!(*label, "webhook create" | "webhook delete") && output.contains("-canary") {
            failures.push(format!(
                "{label}: leaked a secret or URL credential in dry-run output: {output}"
            ));
        }
    }

    assert!(
        failures.is_empty(),
        "--dry-run must never mutate the server:\n  {}",
        failures.join("\n  ")
    );

    // A CSV/export destination must not be written during a dry run either.
    assert!(
        !csvout.exists(),
        "explorer run --csv wrote {} during a dry run",
        csvout.display()
    );
}

#[test]
fn only_the_board_scope_preview_is_a_read_only_post() {
    assert!(is_read_only_post(
        "POST /boards/api/boards/3/constraint-preview.json\n{}"
    ));
    for entry in [
        "POST /boards/api/boards/3/archive.json\n{}",
        "POST /boards/api/boards/3/constraint-preview.json.bak\n{}",
        "POST /boards/api/boards//constraint-preview.json\n{}",
        "POST /boards/api/boards/3/columns/constraint-preview.json\n{}",
        "PUT /boards/api/boards/3/constraint-preview.json\n{}",
    ] {
        assert!(!is_read_only_post(entry), "{entry}");
    }
}

#[test]
fn category_definition_style_contract_is_enforced_before_dry_run_writes() {
    let (baseurl, log) = start_mock();
    let dir = TempDir::new().expect("tempdir");
    let config = dir.path().join("dsc.toml");
    std::fs::write(
        &config,
        format!(
            "[[discourse]]\nname = \"mock\"\nbaseurl = \"{baseurl}\"\napikey = \"mock-key\"\napi_username = \"tester\"\n"
        ),
    )
    .expect("write config");

    let pulled = dir.path().join("categories.yaml");
    let (output, ok) = run_dsc(
        &[
            "category",
            "def",
            "pull",
            "mock",
            pulled.to_str().expect("UTF-8 path"),
        ],
        &config,
    );
    assert!(ok, "category def pull failed: {output}");
    let snapshot = std::fs::read_to_string(&pulled).expect("read categories snapshot");
    assert!(snapshot.contains("version: 2"));
    assert!(snapshot.contains("style_type: icon"));
    assert!(snapshot.contains("icon: star"));

    let invalid = dir.path().join("invalid-categories.yaml");
    std::fs::write(
        &invalid,
        "version: 2\ncategories:\n  - id: 4\n    name: Test\n    style_type: emoji\n",
    )
    .expect("write invalid category definition");
    let before = mutating(&log).len();
    let (output, ok) = run_dsc(
        &[
            "-n",
            "category",
            "def",
            "push",
            "mock",
            invalid.to_str().expect("UTF-8 path"),
        ],
        &config,
    );
    assert!(!ok, "invalid category style unexpectedly passed: {output}");
    assert!(output.contains("uses style_type 'emoji' but has no emoji"));
    assert_eq!(mutating(&log).len(), before);
}

#[test]
fn category_definition_parent_cycles_are_rejected_before_writes() {
    let (baseurl, log) = start_mock();
    let dir = TempDir::new().expect("tempdir");
    let config = dir.path().join("dsc.toml");
    std::fs::write(
        &config,
        format!(
            "[[discourse]]\nname = \"mock\"\nbaseurl = \"{baseurl}\"\napikey = \"mock-key\"\napi_username = \"tester\"\n"
        ),
    )
    .expect("write config");
    let categories = dir.path().join("categories.yaml");
    std::fs::write(
        &categories,
        "version: 2\ncategories:\n  - id: 4\n    name: Test\n    slug: test\n    parent: test\n",
    )
    .expect("write category definition");

    let before = mutating(&log).len();
    let (output, ok) = run_dsc(
        &[
            "category",
            "def",
            "push",
            "mock",
            categories.to_str().expect("UTF-8 path"),
        ],
        &config,
    );
    assert!(!ok, "category cycle unexpectedly passed: {output}");
    assert!(output.contains("circular parent reference"));
    assert_eq!(mutating(&log).len(), before);
}

#[test]
fn category_definition_creates_a_same_file_parent_before_its_child() {
    let (baseurl, log) = start_mock();
    let dir = TempDir::new().expect("tempdir");
    let config = dir.path().join("dsc.toml");
    std::fs::write(
        &config,
        format!(
            "[[discourse]]\nname = \"mock\"\nbaseurl = \"{baseurl}\"\napikey = \"mock-key\"\napi_username = \"tester\"\n"
        ),
    )
    .expect("write config");
    let categories = dir.path().join("categories.yaml");
    std::fs::write(
        &categories,
        "version: 2\ncategories:\n  - name: Child\n    parent: Parent\n  - name: Parent\n",
    )
    .expect("write category definition");

    let (output, ok) = run_dsc(
        &[
            "category",
            "def",
            "push",
            "mock",
            categories.to_str().expect("UTF-8 path"),
        ],
        &config,
    );
    assert!(ok, "category def push failed: {output}");
    let writes = mutating(&log);
    assert_eq!(writes.len(), 2, "unexpected writes: {writes:?}");
    assert!(
        writes[0].contains("name=Parent"),
        "parent was not created first: {writes:?}"
    );
    assert!(
        writes[1].contains("name=Child"),
        "child was not created second: {writes:?}"
    );
    assert!(
        writes[1].contains("parent_category_id=999"),
        "child did not use the created parent id: {writes:?}"
    );
}

#[test]
fn category_definition_explicit_null_parent_is_sent_as_a_top_level_move() {
    let (baseurl, log) = start_mock();
    let dir = TempDir::new().expect("tempdir");
    let config = dir.path().join("dsc.toml");
    std::fs::write(
        &config,
        format!(
            "[[discourse]]\nname = \"mock\"\nbaseurl = \"{baseurl}\"\napikey = \"mock-key\"\napi_username = \"tester\"\n"
        ),
    )
    .expect("write config");
    let categories = dir.path().join("categories.yaml");
    std::fs::write(
        &categories,
        "version: 2\ncategories:\n  - id: 4\n    name: Renamed Test\n    slug: test\n    parent: null\n",
    )
    .expect("write category definition");

    let (output, ok) = run_dsc(
        &[
            "category",
            "def",
            "push",
            "mock",
            categories.to_str().expect("UTF-8 path"),
        ],
        &config,
    );
    assert!(ok, "category def push failed: {output}");
    let writes = mutating(&log);
    assert_eq!(writes.len(), 1, "unexpected writes: {writes:?}");
    assert!(writes[0].starts_with("PUT /categories/4.json"));
    assert!(
        writes[0].contains("parent_category_id="),
        "explicit null parent was omitted: {writes:?}"
    );
}

#[test]
fn palette_push_dry_run_prints_complete_create_and_update_plans_without_writing() {
    let (baseurl, log) = start_mock();
    let dir = TempDir::new().expect("tempdir");
    let config = dir.path().join("dsc.toml");
    std::fs::write(
        &config,
        format!(
            "[[discourse]]\nname = \"mock\"\nbaseurl = \"{baseurl}\"\napikey = \"mock-key\"\napi_username = \"tester\"\n"
        ),
    )
    .expect("write config");

    let create = dir.path().join("create.json");
    let create_source = "{\"name\":\"New palette\",\"colors\":{\"primary\":\"111111\"}}\n";
    std::fs::write(&create, create_source).expect("write create palette");
    let before = mutating(&log).len();
    let (create_output, create_ok) = run_dsc(
        &[
            "-n",
            "theme",
            "palette",
            "push",
            "mock",
            create.to_str().expect("UTF-8 path"),
        ],
        &config,
    );
    assert!(create_ok, "create dry-run failed: {create_output}");
    assert!(create_output.contains("[dry-run] mock: palette create plan for \"New palette\""));
    assert!(create_output.contains("POST /admin/color_schemes.json"));
    assert!(create_output.contains("write palette snapshot with assigned ID"));
    assert!(create_output.contains("write refreshed palette snapshot"));
    assert_eq!(
        std::fs::read_to_string(&create).expect("read create palette"),
        create_source
    );
    assert_eq!(mutating(&log).len(), before);

    let update = dir.path().join("update.json");
    let update_source = concat!(
        "{\"id\":19,\"name\":\"Renamed palette\",\"colors\":{\"primary\":\"111111\"},",
        "\"pulled\":{\"name\":\"Palette\",\"colors\":{\"primary\":\"000000\"}}}\n"
    );
    std::fs::write(&update, update_source).expect("write update palette");
    let before = mutating(&log).len();
    let (update_output, update_ok) = run_dsc(
        &[
            "-n",
            "theme",
            "palette",
            "push",
            "mock",
            update.to_str().expect("UTF-8 path"),
        ],
        &config,
    );
    assert!(update_ok, "update dry-run failed: {update_output}");
    assert!(update_output.contains("[dry-run] mock: palette push plan for 19 (\"Palette\")"));
    assert!(update_output.contains("~ name: \"Palette\" -> \"Renamed palette\""));
    assert!(update_output.contains("PUT /admin/color_schemes/19.json"));
    assert_eq!(
        std::fs::read_to_string(&update).expect("read update palette"),
        update_source
    );
    assert_eq!(mutating(&log).len(), before);
}

#[test]
fn palette_push_rejects_an_empty_name_before_planning_or_writing() {
    let (baseurl, log) = start_mock();
    let dir = TempDir::new().expect("tempdir");
    let config = dir.path().join("dsc.toml");
    std::fs::write(
        &config,
        format!(
            "[[discourse]]\nname = \"mock\"\nbaseurl = \"{baseurl}\"\napikey = \"mock-key\"\napi_username = \"tester\"\n"
        ),
    )
    .expect("write config");

    let palette = dir.path().join("palette.json");
    std::fs::write(
        &palette,
        "{\"name\":\"  \",\"colors\":{\"primary\":\"111111\"}}\n",
    )
    .expect("write palette");
    let before = mutating(&log).len();

    let (output, ok) = run_dsc(
        &[
            "-n",
            "theme",
            "palette",
            "push",
            "mock",
            palette.to_str().expect("UTF-8 path"),
        ],
        &config,
    );

    assert!(!ok, "empty palette name unexpectedly succeeded: {output}");
    assert!(output.contains("palette file contains an empty name"));
    assert_eq!(mutating(&log).len(), before);
}

// ─── coverage: every command must be triaged ──────────────────────────────────

/// Leaf commands that never mutate the forum: they only read, print, or write
/// local files. They still accept `--dry-run` (some refuse under it), but they
/// cannot violate the property this file protects, so they need no case above.
///
/// Keep this list honest. Listing a forum-mutating command here instead of in
/// `CASES` silently reopens the hole that let `explorer run` POST under a dry
/// run: `--dry-run` would go untested for it.
const NO_SERVER_MUTATION_LEAVES: &[&str] = &[
    "add",
    "ai llm list",
    "ai llm presets",
    "ai llm show",
    "ai secret list",
    "ai status",
    "analytics",
    "api-key list",
    "api-key show",
    "app env audit",
    "app env get",
    "app env list",
    "backup health",
    "backup list",
    "backup pull",
    "board list",
    "board templates",
    "category def pull",
    "category diff",
    "category get",
    "category list",
    "category pull",
    "category set",
    "category show",
    "completions install",
    "config check",
    "doctor",
    "emoji list",
    "emoji pull",
    "explorer list",
    "explorer show",
    "file audit",
    "file pull",
    "snapshot verify",
    "snapshot list",
    "group info",
    "group list",
    "group members",
    "harden",
    "import",
    "install",
    "list tidy",
    "log staff",
    "man",
    "notification list",
    "open",
    "palette list",
    "palette pull",
    "permalink list",
    "permalink show",
    "plugin list",
    "pm list",
    "post info",
    "post revision list",
    "post revision show",
    "post pull",
    "render",
    "report",
    "sar",
    "search",
    "setting audit",
    "setting diff",
    "setting get",
    "setting list",
    "setting pull",
    "tag list",
    "tag pull",
    "theme asset list",
    "theme field list",
    "theme field pull",
    "theme list",
    "theme palette list",
    "theme palette pull",
    "theme pull",
    "theme setting get",
    "theme setting list",
    "theme setting pull",
    "theme show",
    "topic list",
    "topic pull",
    "upcoming-change list",
    "upcoming-change show",
    "update log",
    "user activity",
    "user find",
    "user groups list",
    "user info",
    "user list",
    "user-field diff",
    "user-field list",
    "user-field pull",
    "user-field show",
    "version",
    "webhook list",
];

#[test]
fn webhook_output_never_emits_secrets_or_url_credentials() {
    let (baseurl, _log) = start_mock();
    let dir = TempDir::new().expect("tempdir");
    let config = dir.path().join("dsc.toml");
    std::fs::write(
        &config,
        format!(
            "[[discourse]]\nname = \"mock\"\nbaseurl = \"{baseurl}\"\napikey = \"mock-key\"\napi_username = \"tester\"\n"
        ),
    )
    .expect("write config");

    for args in [
        &["webhook", "list", "mock"] as &[&str],
        &["webhook", "list", "mock", "--format", "json"],
        &["webhook", "list", "mock", "--format", "yaml"],
    ] {
        let (output, ok) = run_dsc(args, &config);
        assert!(ok, "webhook list failed: {output}");
        assert!(!output.contains("secret-canary"), "secret leaked: {output}");
        assert!(
            !output.contains("url-canary"),
            "URL credential leaked: {output}"
        );
    }

    let (json, ok) = run_dsc(&["webhook", "list", "mock", "--format", "json"], &config);
    assert!(ok, "webhook JSON list failed: {json}");
    let rows: Vec<serde_json::Value> = serde_json::from_str(&json).expect("webhook JSON");
    assert_eq!(rows.len(), 51, "webhook list should follow offset pages");
}

#[test]
fn post_info_never_emits_raw_or_author() {
    let (baseurl, _log) = start_mock();
    let dir = TempDir::new().expect("tempdir");
    let config = dir.path().join("dsc.toml");
    std::fs::write(
        &config,
        format!(
            "[[discourse]]\nname = \"mock\"\nbaseurl = \"{baseurl}\"\napikey = \"mock-key\"\napi_username = \"tester\"\n"
        ),
    )
    .expect("write config");

    for args in [
        &["post", "info", "mock", "1"] as &[&str],
        &["post", "info", "mock", "1", "--format", "json"],
        &["post", "info", "mock", "1", "--format", "yaml"],
    ] {
        let (output, ok) = run_dsc(args, &config);
        assert!(ok, "post info failed: {output}");
        assert!(!output.contains("hello"), "raw body leaked: {output}");
        assert!(!output.contains("tester"), "author leaked: {output}");
        assert!(!output.contains("<p>"), "cooked HTML leaked: {output}");
    }

    let (json, ok) = run_dsc(&["post", "info", "mock", "1", "--format", "json"], &config);
    assert!(ok, "post info JSON failed: {json}");
    let value: serde_json::Value = serde_json::from_str(&json).expect("post info JSON");
    assert_eq!(value["id"], 1);
    assert_eq!(value["topic"]["id"], 7);
    assert_eq!(value["topic"]["title"], "Test topic");
    assert_eq!(value["topic"]["slug"], "test-topic");
    assert_eq!(value["topic"]["category_id"], 4);
    assert_eq!(value["post_number"], 1);
    assert_eq!(value["url"], format!("{baseurl}/t/test-topic/7/1"));

    // A soft-deleted post in a soft-deleted topic still resolves, and the
    // deletion state on both post and topic is surfaced.
    let (deleted_json, ok) = run_dsc(
        &["post", "info", "mock", "999", "--format", "json"],
        &config,
    );
    assert!(ok, "post info (deleted) failed: {deleted_json}");
    assert!(
        !deleted_json.contains("hello") && !deleted_json.contains("tester"),
        "raw/author leaked for deleted post: {deleted_json}"
    );
    let deleted: serde_json::Value = serde_json::from_str(&deleted_json).expect("post info JSON");
    assert_eq!(deleted["id"], 999);
    assert_eq!(deleted["topic"]["id"], 888);
    assert_eq!(deleted["topic"]["title"], "Deleted topic");
    assert_eq!(deleted["deleted_at"], "2026-06-30T14:31:08Z");
    assert_eq!(deleted["topic"]["deleted_at"], "2026-06-25T00:00:00.000Z");
}

#[test]
fn topic_change_owner_uses_the_canonical_username() {
    let (baseurl, log) = start_mock();
    let dir = TempDir::new().expect("tempdir");
    let config = dir.path().join("dsc.toml");
    std::fs::write(
        &config,
        format!(
            "[[discourse]]\nname = \"mock\"\nbaseurl = \"{baseurl}\"\napikey = \"mock-key\"\napi_username = \"tester\"\n"
        ),
    )
    .expect("write config");

    let (output, ok) = run_dsc(&["topic", "change-owner", "mock", "7", "tester"], &config);
    assert!(ok, "topic change-owner failed: {output}");
    assert!(
        output.contains("tester → Tester"),
        "unexpected output: {output}"
    );

    let requests = log.lock().expect("mock log poisoned");
    let request = requests
        .iter()
        .find(|request| request.starts_with("POST /t/7/change-owner.json\n"))
        .expect("change-owner request");
    assert!(
        request.contains("username=Tester"),
        "unexpected request: {request}"
    );
    assert!(
        request.contains("post_ids%5B%5D=1"),
        "unexpected request: {request}"
    );
}

#[test]
fn post_change_owner_resolves_topic_and_scopes_to_the_one_post() {
    let (baseurl, log) = start_mock();
    let dir = TempDir::new().expect("tempdir");
    let config = dir.path().join("dsc.toml");
    std::fs::write(
        &config,
        format!(
            "[[discourse]]\nname = \"mock\"\nbaseurl = \"{baseurl}\"\napikey = \"mock-key\"\napi_username = \"tester\"\n"
        ),
    )
    .expect("write config");

    let (output, ok) = run_dsc(&["post", "change-owner", "mock", "1", "tester"], &config);
    assert!(ok, "post change-owner failed: {output}");
    assert!(
        output.contains("post 1 in topic 7 reassigned: tester → Tester"),
        "unexpected output: {output}"
    );

    let requests = log.lock().expect("mock log poisoned");
    let request = requests
        .iter()
        .find(|request| request.starts_with("POST /t/7/change-owner.json\n"))
        .expect("change-owner request");
    assert!(
        request.contains("post_ids%5B%5D=1"),
        "unexpected request: {request}"
    );
}

#[test]
fn webhook_secret_stdin_is_redacted_in_dry_run() {
    let (baseurl, log) = start_mock();
    let dir = TempDir::new().expect("tempdir");
    let config = dir.path().join("dsc.toml");
    std::fs::write(
        &config,
        format!(
            "[[discourse]]\nname = \"mock\"\nbaseurl = \"{baseurl}\"\napikey = \"mock-key\"\napi_username = \"tester\"\n"
        ),
    )
    .expect("write config");

    let (output, ok) = run_dsc_with_input(
        &[
            "-n",
            "webhook",
            "create",
            "mock",
            "https://user:url-canary@example.test/hook",
            "--secret-stdin",
        ],
        &config,
        Some("secret-canary\n"),
    );
    assert!(ok, "webhook dry run failed: {output}");
    assert!(output.contains("event_types:201,202,203,204"));
    assert!(output.contains("secret:provided"));
    assert!(!output.contains("secret-canary"));
    assert!(!output.contains("url-canary"));
    assert!(
        mutating(&log).is_empty(),
        "dry run mutated: {:?}",
        mutating(&log)
    );
}

#[test]
fn webhook_mutations_use_verified_routes_and_payload() {
    let (baseurl, log) = start_mock();
    let dir = TempDir::new().expect("tempdir");
    let config = dir.path().join("dsc.toml");
    std::fs::write(
        &config,
        format!(
            "[[discourse]]\nname = \"mock\"\nbaseurl = \"{baseurl}\"\napikey = \"mock-key\"\napi_username = \"tester\"\n"
        ),
    )
    .expect("write config");

    let (create_output, create_ok) = run_dsc(
        &[
            "webhook",
            "create",
            "mock",
            "https://hooks.example.test/discourse",
            "--format",
            "json",
        ],
        &config,
    );
    assert!(create_ok, "webhook create failed: {create_output}");
    assert!(!create_output.contains("server-secret-canary"));
    assert!(!create_output.contains("server-url-canary"));

    // A delete must read only the requested webhook, even on a multi-page forum.
    for format in ["json", "yaml"] {
        let before = log.lock().unwrap().len();
        let (output, ok) = run_dsc(
            &["webhook", "delete", "mock", "51", "--format", format],
            &config,
        );
        assert!(ok && !output.contains("-canary"), "{format}: {output}");
        let result: serde_json::Value = match format {
            "json" => serde_json::from_str(&output).unwrap(),
            _ => serde_yaml::from_str(&output).unwrap(),
        };
        assert_eq!(result, serde_json::json!({"id":51, "action":"deleted"}));
        assert_eq!(
            &log.lock().unwrap()[before..],
            [
                "GET /admin/api/web_hooks/51.json\n",
                "DELETE /admin/api/web_hooks/51.json\n"
            ]
        );
    }
    // A ping reads the same single webhook before its POST.
    for format in ["json", "yaml"] {
        let before = log.lock().unwrap().len();
        let (output, ok) = run_dsc(
            &["webhook", "ping", "mock", "51", "--format", format],
            &config,
        );
        assert!(ok && !output.contains("-canary"), "{format}: {output}");
        let result: serde_json::Value = match format {
            "json" => serde_json::from_str(&output).unwrap(),
            _ => serde_yaml::from_str(&output).unwrap(),
        };
        assert_eq!(result, serde_json::json!({"id":51, "action":"pinged"}));
        assert_eq!(
            &log.lock().unwrap()[before..],
            [
                "GET /admin/api/web_hooks/51.json\n",
                "POST /admin/api/web_hooks/51/ping.json\n"
            ]
        );
    }

    let requests = log.lock().expect("mock log poisoned");
    let create = requests
        .iter()
        .find(|request| request.starts_with("POST /admin/api/web_hooks.json\n"))
        .expect("webhook create request");
    assert!(
        create.contains("web_hook%5Bpayload_url%5D=https%3A%2F%2Fhooks.example.test%2Fdiscourse")
    );
    assert!(create.contains("web_hook%5Bwildcard_web_hook%5D=true"));
    for event_type_id in [201, 202, 203, 204] {
        assert!(create.contains(&format!(
            "web_hook%5Bweb_hook_event_type_ids%5D%5B%5D={event_type_id}"
        )));
    }
}

fn leaf_commands(cmd: &clap::Command, prefix: &str, out: &mut BTreeSet<String>) {
    let subs: Vec<_> = cmd
        .get_subcommands()
        .filter(|s| s.get_name() != "help")
        .collect();
    if subs.is_empty() {
        if !prefix.is_empty() {
            out.insert(prefix.to_string());
        }
        return;
    }
    for sub in subs {
        let next = if prefix.is_empty() {
            sub.get_name().to_string()
        } else {
            format!("{prefix} {}", sub.get_name())
        };
        leaf_commands(sub, &next, out);
    }
}

#[test]
fn every_command_is_triaged_for_dry_run() {
    use clap::CommandFactory;

    let mut leaves = BTreeSet::new();
    leaf_commands(&dsc::cli::Cli::command(), "", &mut leaves);

    let covered: BTreeSet<String> = CASES
        .iter()
        .map(|(label, _, _)| label.trim_end_matches(" --csv").to_string())
        .collect();
    let no_mutation: BTreeSet<String> = NO_SERVER_MUTATION_LEAVES
        .iter()
        .map(|s| s.to_string())
        .collect();

    let untriaged: Vec<&String> = leaves
        .iter()
        .filter(|leaf| !covered.contains(*leaf) && !no_mutation.contains(*leaf))
        .collect();

    assert!(
        untriaged.is_empty(),
        "these commands are not triaged for --dry-run. If a command changes server \
         or local state, add it to CASES in this file so its dry-run behaviour is \
         actually exercised; if it is genuinely read-only, add it to \
         NO_SERVER_MUTATION_LEAVES:\n  {untriaged:?}"
    );

    // Guard the guard: a stale entry means the surface moved under us.
    let stale: Vec<&String> = no_mutation
        .iter()
        .filter(|r| !leaves.contains(*r))
        .collect();
    assert!(
        stale.is_empty(),
        "NO_SERVER_MUTATION_LEAVES lists commands that no longer exist: {stale:?}"
    );
}
