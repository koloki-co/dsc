// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! R73: check a dry-run plan against what a real run actually does.
//!
//! `dry-run-mutation-test.rs` already proves `--dry-run` issues zero
//! mutating requests. It does not prove the plan `--dry-run` *prints* is an
//! accurate description of what a real run would do - those are two
//! independent claims. A command could, for instance, print "would change
//! `x`" while the real apply path reads a different field, skips `x`, or
//! sends a different value, and the existing zero-mutation test would not
//! catch it.
//!
//! This file runs the same command twice - once under `--dry-run`, once for
//! real - against the same frozen mock state (the GET response never
//! changes, regardless of how many PUTs land), then compares the dry-run
//! plan's stated targets and values against the PUT requests the real run
//! actually made. Starting with `dsc setting push`, per the roadmap's R73
//! phasing; broaden to other declarative-push families once this harness
//! shape is proven.

mod common;
use common::*;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;

/// Frozen server-side settings, as `GET /admin/site_settings.json` always
/// returns them - a real run's PUTs must not be able to change what the next
/// request sees, or "same frozen state for both phases" would not hold.
const SERVER_SETTINGS_JSON: &str = r#"{"site_settings":[
    {"setting":"max_tag_length","value":20,"default":20,"type":"integer"},
    {"setting":"setting_a","value":"old_a","default":"old_a","type":"string"},
    {"setting":"setting_b","value":"same_b","default":"same_b","type":"string"},
    {"setting":"setting_c","value":"old_c","default":"old_c","type":"string"}
]}"#;

/// The local file pushed in both phases. `setting_a`/`setting_c` differ from
/// the server (planned changes), `setting_b` matches it (planned no-op),
/// `setting_d` does not exist on the server (planned skip).
const SETTINGS_FILE: &str = r#"version: 1
provenance:
  source: https://reviewed-staging.example.test
  exporter_version: 0.1.0
complete: false
settings:
  - name: setting_a
    value: new_a
  - name: setting_b
    value: same_b
  - name: setting_c
    value: new_c
  - name: setting_d
    value: whatever
"#;

/// Frozen server-side theme, as `GET /admin/themes/42.json` always returns it.
/// `header_links` holds spaced JSON so the test also exercises the
/// list-setting normalisation (file side is compact JSON, so it must plan as
/// unchanged, not as a spurious change).
const SERVER_THEME_JSON: &str = r#"{"theme":{"id":42,"name":"mock theme","settings":[
    {"setting":"setting_a","value":"old_a","default":"old_a","type":"string"},
    {"setting":"setting_b","value":"same_b","default":"same_b","type":"string"},
    {"setting":"setting_c","value":"old_c","default":"old_c","type":"string"},
    {"setting":"header_links","value":"[{\"id\": 1}]","default":"[]","type":"string"}
]}}"#;

/// Theme settings file: `setting_a`/`setting_c` change, `setting_b` and
/// `header_links` match the server, `setting_d` is unknown (skipped).
const THEME_SETTINGS_FILE: &str = r#"version: 1
provenance:
  source: https://reviewed-staging.example.test
  exporter_version: 0.1.0
theme_id: 42
settings:
  - setting: setting_a
    value: new_a
  - setting: setting_b
    value: same_b
  - setting: setting_c
    value: new_c
  - setting: header_links
    value:
      - id: 1
  - setting: setting_d
    value: whatever
"#;

/// Frozen server-side palette list, as `GET /admin/color_schemes.json` always
/// returns it. Palette 19 is what the pushed file was pulled from. Palette
/// 23 is the one the create-path mock `POST` reports as created: the list is
/// frozen, so it is already present for the real run's follow-up GET (the
/// create plan reads no server state, so its presence cannot affect it).
const SERVER_PALETTES_JSON: &str = r#"[{"id":19,"name":"Palette","colors":[
    {"name":"primary","hex":"000000"},
    {"name":"secondary","hex":"ffffff"},
    {"name":"tertiary","hex":"0088cc"}
]},{"id":23,"name":"Fresh palette","colors":[
    {"name":"primary","hex":"222222"},
    {"name":"secondary","hex":"f0f0f0"}
]}]"#;

/// Palette create file: no `id` and no pulled baseline, so `palette push`
/// takes the create path and sends every colour.
const PALETTE_CREATE_FILE: &str = r#"{"name":"Fresh palette",
"colors":{"primary":"222222","secondary":"f0f0f0"}}
"#;

/// Palette file: renamed, `primary`/`tertiary` edited against the pulled
/// baseline, `secondary` untouched (planned no-op).
const PALETTE_FILE: &str = r#"{"id":19,"name":"Renamed palette",
"colors":{"primary":"111111","secondary":"ffffff","tertiary":"abcdef"},
"pulled":{"name":"Palette","colors":{"primary":"000000","secondary":"ffffff","tertiary":"0088cc"}}}
"#;

/// Frozen server-side tags, as `GET /tags.json` always returns them. Both
/// file tags already exist on the server, so this fixture stays clear of
/// "groupless_missing" tags entirely: `tag_push`'s real-run apply path
/// `bail!`s at the end if any file tag is in no group and absent from the
/// server, even after successfully applying every achievable change, which
/// would make the real run's exit status fail for reasons unrelated to
/// what this test is checking.
const SERVER_TAGS_JSON: &str = r#"{"tags":[
    {"id":1,"text":"tag_a","description":"old description"},
    {"id":2,"text":"tag_b","description":"same description"}
]}"#;

/// No tag groups on the server; the file declares none either, so the
/// group-reconciliation half of `tag push` plans no changes and this test
/// covers only the description-update path.
const SERVER_TAG_GROUPS_JSON: &str = r#"{"tag_groups":[]}"#;

/// Taxonomy file: `tag_a`'s description differs from the server (planned
/// change), `tag_b`'s matches (planned no-op).
const TAG_FILE: &str = r#"version: 1
complete: true
tags:
  - name: tag_a
    description: new description
  - name: tag_b
    description: same description
"#;

/// Frozen category 7: two existing topics. `alpha.md` routes to 101 by
/// filename/slug, `beta.md` to 102; `gamma.md` matches neither (a create).
const SERVER_CATEGORY_JSON: &str = r#"{"category":{"name":"Docs","slug":"docs"},
"topic_list":{"topics":[
    {"id":101,"title":"Alpha","slug":"alpha"},
    {"id":102,"title":"Beta","slug":"beta"}
]}}"#;

const SERVER_TOPIC_101_JSON: &str = r#"{"id":101,"category_id":7,
"post_stream":{"posts":[{"id":1003,"post_number":2,"raw":"reply"},{"id":1001,"post_number":1,"raw":"old alpha body"}]}}"#;

const SERVER_TOPIC_102_JSON: &str = r#"{"id":102,"category_id":7,
"post_stream":{"posts":[{"id":1002,"post_number":1,"raw":"same beta body"}]}}"#;

/// Frozen post 3003, as `GET /posts/3003.json?include_raw=1` always returns
/// it: currently in topic 101, so `post move` must plan and send the move
/// from that topic.
const SERVER_POST_3003_JSON: &str = r#"{"id":3003,"topic_id":101,"post_number":4,
"raw":"a reply"}"#;

/// Frozen category definitions, as `GET /categories.json?show_permissions=true`
/// always returns them. `General` (id 4) is edited by the file, `Meta` (id 5)
/// is left as-is.
const SERVER_CATEGORY_DEFS_JSON: &str = r#"{"category_list":{"categories":[
    {"id":4,"name":"General","slug":"general","color":"0088CC","text_color":"FFFFFF","position":1,"read_restricted":false,"allowed_tags":[],"allowed_tag_groups":[]},
    {"id":5,"name":"Meta","slug":"meta","color":"AAAAAA","text_color":"FFFFFF","position":2,"read_restricted":false,"allowed_tags":[],"allowed_tag_groups":[]}
]}}"#;

/// Category definition file: `General` changes colour and position (planned
/// update), `Meta` matches the server (planned no-op), `Fresh` has no id and
/// matches nothing (planned create).
const CATEGORY_DEFS_FILE: &str = r#"version: 2
categories:
  - id: 4
    name: General
    slug: general
    color: FF0000
    text_color: FFFFFF
    position: 3
  - id: 5
    name: Meta
    slug: meta
    color: AAAAAA
    text_color: FFFFFF
    position: 2
  - name: Fresh
    color: 00FF00
"#;

/// The frozen value of one scalar field of category `id` in
/// `SERVER_CATEGORY_DEFS_JSON`, for the mock to tell which fields a real-run
/// `PUT /categories/:id.json` actually changes (the apply path sends the
/// entry's full parameter set, not only the changed fields).
fn server_category_field(id: &str, field: &str) -> Option<String> {
    let defs: serde_json::Value =
        serde_json::from_str(SERVER_CATEGORY_DEFS_JSON).expect("category defs fixture");
    let category = defs["category_list"]["categories"]
        .as_array()?
        .iter()
        .find(|c| c["id"].as_u64().map(|n| n.to_string()).as_deref() == Some(id))?;
    match &category[field] {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Null => None,
        other => Some(other.to_string()),
    }
}

/// Frozen server-side theme for `theme field push`, as
/// `GET /admin/themes/43.json` always returns it. `common/scss` exists (the
/// update path), `common/header` does not (the create path), and
/// `desktop/scss` already holds exactly what the unchanged-case file holds.
const SERVER_THEME_FIELDS_JSON: &str = r#"{"theme":{"id":43,"name":"field theme","theme_fields":[
    {"target":"common","name":"scss","value":"a { color: red; }","type_id":1},
    {"target":"desktop","name":"scss","value":"same","type_id":1}
]}}"#;

/// `(target, name)` pairs present in `SERVER_THEME_FIELDS_JSON`, so the mock
/// can classify a real-run upsert as an update or a create the same way the
/// plan's verb claims to.
const SERVER_THEME_FIELD_SPECS: &[(&str, &str)] = &[("common", "scss"), ("desktop", "scss")];

/// Frozen server-side theme for whole-theme `theme push` updates, as
/// `GET /admin/themes/44.json` always returns it. The update plan reads only
/// its name, so the request it states must come from the file, not from here.
const SERVER_THEME_PUSH_JSON: &str = r#"{"theme":{"id":44,"name":"push theme","enabled":true}}"#;

/// Whole-theme update file, shaped like a `theme pull` snapshot: it carries
/// read-only keys (`id`, `default`, `settings`, `created_at`) that must be
/// neither planned nor sent, a null dark palette that must be sent as null,
/// a multi-byte SCSS field (so the planned size must be bytes, not chars),
/// and an upload field with no text value.
const THEME_PUSH_UPDATE_FILE: &str = r#"{"id":44,"name":"Renamed é theme","default":true,
"enabled":false,"user_selectable":true,"component":false,
"color_scheme_id":3,"dark_color_scheme_id":null,
"created_at":"2026-01-01T00:00:00Z",
"settings":[{"setting":"x","value":"y"}],
"theme_fields":[
  {"target":"common","name":"scss","value":"a { content: \"é—\"; }","type_id":1},
  {"target":"common","name":"logo","type_id":2,"upload_id":17}
]}"#;

/// Whole-theme create file: no `id`, and a non-null dark palette, which
/// Discourse's create service ignores, so `theme push` must both send it on
/// the `POST` and apply it with a follow-up `PUT` - and the plan must say so.
const THEME_PUSH_CREATE_FILE: &str = r#"{"name":"Fresh theme","component":false,
"color_scheme_id":3,"dark_color_scheme_id":5,
"theme_fields":[{"target":"desktop","name":"header","value":"<b>hi</b>","type_id":0}]}"#;

/// Record every top-level key of a whole-theme `{"theme":{...}}` request body
/// as `<request> <key> -> value`, in the same rendering `theme push`'s plan
/// uses: compact JSON for scalars, and `theme_field <target>/<name> ->
/// "<N> bytes"` (or `"no value"`) per field.
fn record_theme_push_request(recorder: &Mutex<Recorder>, request: &str, body: &str) {
    let payload: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let mut recorder = recorder.lock().expect("recorder lock");
    for (key, value) in payload["theme"].as_object().into_iter().flatten() {
        if key == "theme_fields" {
            for field in value.as_array().into_iter().flatten() {
                let target = field["target"].as_str().unwrap_or_default();
                let name = field["name"].as_str().unwrap_or_default();
                let size = field["value"]
                    .as_str()
                    .map_or_else(|| "no value".to_string(), |v| format!("{} bytes", v.len()));
                recorder
                    .puts
                    .push((format!("{request} theme_field {target}/{name}"), size));
            }
        } else {
            recorder
                .puts
                .push((format!("{request} {key}"), value.to_string()));
        }
    }
}

/// Frozen server-side user fields, as `GET /admin/config/user_fields.json`
/// always returns them. `Location` is unrelated to the pushed file, so
/// `user-field push` must plan around it rather than touch it. The list stays
/// frozen after the real run's POSTs, so a re-plan never sees the new fields.
const SERVER_USER_FIELDS_JSON: &str = r#"{"user_fields":[
    {"id":1,"name":"Location","description":"Where are you?","field_type":"text","editable":true,"requirement":"optional","show_on_profile":true,"show_on_signup":false,"show_on_user_card":false,"searchable":false}
]}"#;

/// User field snapshot pushed in both phases (`{source}` is replaced with the
/// mock URL, since `user-field push` refuses a snapshot from another forum).
/// Two new fields: a multiselect with a deliberately unsorted option list and
/// a multi-byte, quoted description, and a plain text field that must send no
/// `options` key at all.
const USER_FIELDS_FILE: &str = r#"version: 1
source: {source}
user_fields:
  - name: Movements
    description: "Which \"movements\" é— do you work with?"
    field_type: multiselect
    editable: true
    requirement: on_signup
    show_on_profile: false
    show_on_signup: true
    show_on_user_card: false
    searchable: true
    options:
      - Zebra
      - Alpha
      - "Café \"quoted\""
  - name: Pronouns
    description: How should we refer to you?
    field_type: text
    editable: false
    requirement: optional
    show_on_profile: true
    show_on_signup: false
    show_on_user_card: true
    searchable: false
"#;

/// Frozen server-side custom emojis, as `GET /admin/customize/emojis.json`
/// returns them before any delete. Mixed case so the request's
/// case-insensitive name resolution must plan (and delete) the server's
/// spelling, not the operator's.
const SERVER_EMOJI_NAMES: &[&str] = &["PartyTime", "shipit", "keep_me"];

/// `group destroy` fixtures. Group 77's numeric detail route 404s (the mock's
/// default), so `group destroy` must recover its name from the admin list and
/// fall back to the by-name detail route; group 3 is automatic and must be
/// refused by both phases. `(id, name)` pairs; the DELETE handler maps an ID
/// back to its frozen name so the real run's record is comparable with the
/// plan's `("<name>")`.
const SERVER_GROUPS: &[(u64, &str)] = &[(3, "staff"), (77, "volunteers")];
const SERVER_GROUPS_JSON: &str = r#"{"groups":[{"id":3,"name":"staff","automatic":true},{"id":77,"name":"volunteers","automatic":false}]}"#;
const SERVER_GROUP_VOLUNTEERS_JSON: &str =
    r#"{"group":{"id":77,"name":"volunteers","full_name":"Volunteers","automatic":false}}"#;
const SERVER_GROUP_STAFF_JSON: &str = r#"{"group":{"id":3,"name":"staff","automatic":true}}"#;

/// `topic move` fixture: topic 606 starts in `General` (category 4 of
/// `SERVER_CATEGORY_DEFS_JSON`). Its re-read reports the category a real
/// `PUT /t/606.json` last set (`Recorder::moved_topic_category`), so the real
/// run's post-write verification can pass, while the dry-run - which sends no
/// PUT - always plans from the frozen category 4.
const MOVE_TOPIC_ID: u64 = 606;
const MOVE_TOPIC_START_CATEGORY: u64 = 4;

fn move_topic_json(category_id: u64) -> String {
    format!(
        r#"{{"id":{MOVE_TOPIC_ID},"title":"Movable topic","slug":"movable-topic","category_id":{category_id},"posts_count":3,"post_stream":{{"posts":[]}}}}"#
    )
}

/// `topic close`/`reopen` fixture: topic 707 starts open, topic 708 starts
/// closed; neither is archived. A re-read reports the `closed` state a real
/// `PUT /t/:id/status.json` last set (`Recorder::topic_closed`), so the real
/// run's post-write verification can pass, while the dry-run - which sends no
/// PUT - always plans from the frozen starting state.
const STATUS_TOPICS: &[(u64, bool)] = &[(707, false), (708, true)];

/// `topic tags` fixture: topic 909 starts tagged `bug`, `ops`. Its re-read
/// reports the list a real `PUT /t/909.json` last set (`Recorder::topic_tags`),
/// so the real run's success line reflects the write, while the dry-run -
/// which sends no PUT - always plans from the frozen starting list.
const TAGS_TOPIC_ID: u64 = 909;
const TAGS_TOPIC_START: &[&str] = &["bug", "ops"];

fn tags_topic_json(tags: &[String]) -> String {
    serde_json::json!({
        "id": TAGS_TOPIC_ID,
        "title": "Tagged topic",
        "slug": "tagged-topic",
        "category_id": 4,
        "tags": tags,
        "posts_count": 1,
        "post_stream": {"posts": []},
    })
    .to_string()
}

/// `topic title` fixture: topic 919 is titled `Old title`. The real run reads
/// it once before its PUT and never re-reads it, so the title stays frozen for
/// both phases.
const TITLE_TOPIC_ID: u64 = 919;
const TITLE_TOPIC_JSON: &str = r#"{"id":919,"title":"Old title","slug":"old-title","category_id":4,"posts_count":1,"post_stream":{"posts":[]}}"#;

fn status_topic_json(topic_id: u64, closed: bool) -> String {
    format!(
        r#"{{"id":{topic_id},"title":"Status topic {topic_id}","slug":"status-topic-{topic_id}","category_id":4,"closed":{closed},"archived":false,"posts_count":2,"post_stream":{{"posts":[]}}}}"#
    )
}

/// `upcoming-change enable|disable` fixture: `(setting, starting value,
/// depends_on_met)`. The list a re-read returns reports the value a real
/// `PUT /admin/config/upcoming-changes/toggle.json` last set
/// (`Recorder::upcoming_enabled`), so the real run's post-write verification
/// can pass, while the dry-run - which sends no PUT - always plans from the
/// frozen starting values. The third change has unmet dependencies and must be
/// refused by both phases.
const UPCOMING_CHANGES: &[(&str, bool, bool)] = &[
    ("enable_generated_llms_txt", false, true),
    ("enable_simplified_category_creation", true, true),
    ("enable_experimental_dependent_widget", false, false),
];

fn upcoming_changes_json(overrides: &BTreeMap<String, bool>) -> String {
    let changes: Vec<serde_json::Value> = UPCOMING_CHANGES
        .iter()
        .map(|&(setting, start, deps_met)| {
            serde_json::json!({
                "setting": setting,
                "value": overrides.get(setting).copied().unwrap_or(start),
                "depends_on_met": deps_met,
                "depends_on": if deps_met { serde_json::json!([]) } else { serde_json::json!(["enable_generated_llms_txt"]) },
                "upcoming_change": {"status": "beta", "enabled_for": "everyone"},
            })
        })
        .collect();
    serde_json::json!({ "upcoming_changes": changes }).to_string()
}

/// Frozen permalinks, as `GET /admin/permalinks.json` always returns them
/// (newest first, bare array). Permalink 12 redirects to an external URL;
/// permalink 11 owns `t/kept/35`, the path an update must not move onto.
const SERVER_PERMALINKS_JSON: &str = r#"[
    {"id":12,"url":"t/old-topic/34","external_url":"https://example.test/blog/old-topic/"},
    {"id":11,"url":"t/kept/35","topic_id":80,"topic_title":"Kept topic"}
]"#;

/// The frozen row of permalink `id`, from `SERVER_PERMALINKS_JSON`.
fn server_permalink(id: u64) -> Option<serde_json::Value> {
    serde_json::from_str::<Vec<serde_json::Value>>(SERVER_PERMALINKS_JSON)
        .expect("permalink fixture")
        .into_iter()
        .find(|row| row["id"] == id)
}

/// Frozen `GET /admin/api/web_hooks.json?offset=0`, the page `webhook create`
/// reads its default event types from. The defaults are unsorted, mix the
/// bare-ID and object shapes, repeat one ID and include a non-positive ID, so
/// both phases must apply the same sort, dedup and filter: the plan must name
/// `1,3,5` and the real run must send exactly those IDs in that order.
const SERVER_WEBHOOKS_JSON: &str = r#"{"web_hooks":[],
"extras":{"default_event_types":[5,{"id":1,"name":"topic_event"},3,5,0]},
"total_rows_web_hooks":0}"#;

/// Discourse's show route wraps one webhook and includes its signing secret.
/// The delivery URL can contain a bearer token even in the path.
fn webhook_lookup(path: &str) -> (&'static str, String) {
    let body = match path {
        "/admin/api/web_hooks/7.json" => {
            r#"{"web_hook":{"id":7,"payload_url":"https://user:url-canary@hooks.example.test:8443/services/path-canary?token=query-canary#fragment-canary","secret":"secret-canary"},"extras":{}}"#
        }
        "/admin/api/web_hooks/130.json" => {
            r#"{"web_hook":{"id":130,"payload_url":"https://other.example.test/plain","active":false,"tags":null}}"#
        }
        "/admin/api/web_hooks/9.json" => {
            r#"{"web_hook":{"id":7,"payload_url":"https://wrong.example.test/"}}"#
        }
        "/admin/api/web_hooks/10.json" => r#"{"web_hook":{"id":10,"secret":"secret-canary"}}"#,
        "/admin/api/web_hooks/11.json" => {
            r#"{"web_hook":{"id":"id-canary","payload_url":"https://hooks.example.test/"}}"#
        }
        "/admin/api/web_hooks/12.json" => {
            return (
                "HTTP/1.1 403 Forbidden",
                r#"{"errors":["body-canary"]}"#.into(),
            );
        }
        "/admin/api/web_hooks/13.json" => {
            r#"{"web_hook":{"id":13,"payload_url":"https://hooks.example.test/path-canary"}}"#
        }
        "/admin/api/web_hooks/14.json" => {
            r#"[{"id":14,"payload_url":"https://hooks.example.test/"}]"#
        }
        "/admin/api/web_hooks/15.json" => r#"{"web_hook":[15,"https://hooks.example.test/"]}"#,
        "/admin/api/web_hooks/16.json" => {
            r#"{"web_hook":{"id":16,"payload_url":"https:///path-canary"}}"#
        }
        "/admin/api/web_hooks/17.json" => r#"{"web_hook": "secret-canary"#,
        "/admin/api/web_hooks/18.json" => {
            r#"{"web_hook":{"id":18,"payload_url":"https://hooks.example.test/path-canary"}}"#
        }
        "/admin/api/web_hooks/19.json" => {
            return (
                "HTTP/1.1 302 Found\r\nLocation: /login?token=redirect-canary",
                String::new(),
            );
        }
        _ => return ("HTTP/1.1 404 Not Found", "{}".into()),
    };
    ("HTTP/1.1 200 OK", body.into())
}

fn webhook_write(method: &str, resource: &str) -> (&'static str, String) {
    match (method, resource) {
        ("DELETE", "13.json") | ("POST", "13/ping.json") => (
            "HTTP/1.1 403 Forbidden",
            r#"{"errors":["write-canary"]}"#.into(),
        ),
        ("DELETE", "18.json") | ("POST", "18/ping.json") => (
            "HTTP/1.1 200 OK",
            r#"{"failed":"FAILED","detail":"write-canary"}"#.into(),
        ),
        ("DELETE", "7.json" | "130.json") | ("POST", "7/ping.json" | "130/ping.json") => {
            ("HTTP/1.1 200 OK", r#"{"success":"OK"}"#.into())
        }
        _ => ("HTTP/1.1 404 Not Found", "{}".into()),
    }
}

/// Frozen `GET /admin/api/keys/:id.json` for `api-key revoke`. Key 42's
/// description needs quoting; 43 is a global key; 44 is already revoked.
/// Key 48 accepts the revoke but never records it. All other lookups fail.
fn api_key_lookup(path: &str, revoked: &BTreeSet<u64>) -> (&'static str, String) {
    use serde_json::json;

    let id: u64 = path
        .strip_suffix(".json")
        .and_then(|id| id.parse().ok())
        .unwrap_or(0);
    let ok = |body: serde_json::Value| ("HTTP/1.1 200 OK", body.to_string());
    let revoked_at = (revoked.contains(&id) || id == 44).then_some("2026-12-01T00:00:00Z");
    let (description, user) = match id {
        42 => ("ops (bot)\nsecond line", json!({"id":7,"username":"alice"})),
        43 | 48 => ("fleet", json!(null)),
        44 => ("old", json!({"id":-1,"username":"system"})),
        45 => return ok(json!({"key":{"id":46,"revoked_at":null}})),
        47 => {
            return (
                "HTTP/1.1 403 Forbidden",
                r#"{"errors":["body-canary"]}"#.into(),
            );
        }
        49 => return ("HTTP/1.1 200 OK", r#"{"key": "body-canary"#.into()),
        50 => return ok(json!({"key":{"id":id,"revoked_at":false}})),
        51 => return ok(json!({"key":{"id":id}})),
        52 => return ok(json!({"failed":"FAILED","key":{"id":id,"revoked_at":null}})),
        53 => ("bot", json!({"username":"bob\nname-canary"})),
        _ => return ("HTTP/1.1 404 Not Found", "{}".into()),
    };
    ok(json!({"key":{
        "id": id, "truncated_key": "partial-canary", "description": description,
        "user": user, "revoked_at": revoked_at
    }}))
}

/// The server returns the canonical spelling even for mixed-case lookups.
const SERVER_SUSPEND_USER_JSON: &str =
    r#"{"user":{"id":4242,"username":"troublemaker","suspended_till":null}}"#;

#[derive(Default)]
struct Recorder {
    /// Overrides the `GET /tag_groups.json` body when set; the default is
    /// `SERVER_TAG_GROUPS_JSON` (no groups). Writes update this for verification.
    tag_groups_json: Option<String>,
    drop_group_writes: bool,
    invalid_limit: bool,
    /// Overrides the `GET /tags.json` body when set; the default is
    /// `SERVER_TAGS_JSON`. Frozen for the whole test.
    tags_json: Option<String>,
    /// Every mutating request the plan-fidelity tests compare, as (request
    /// key, normalised body), in arrival order. Despite the name, POST and
    /// DELETE requests are recorded here too.
    puts: Vec<(String, String)>,
    /// Encoded forms sent to the post-update endpoint. Kept separately from
    /// `puts`, whose normalised entries drive plan-fidelity comparisons.
    post_edit_forms: Vec<String>,
    /// Custom emoji names a real `emoji delete` run has removed. Only the
    /// post-delete verification list can see this: the dry-run issues no
    /// DELETE, so the list both phases plan from is identical.
    deleted_emojis: Vec<String>,
    /// The `category_id` a real `topic move` run last sent for topic 606.
    moved_topic_category: Option<u64>,
    /// The `closed` state a real `topic close`/`reopen` run last set, per
    /// status-fixture topic ID.
    topic_closed: BTreeMap<u64, bool>,
    /// The tag list a real `topic tags` run last sent for topic 909.
    topic_tags: Option<Vec<String>>,
    /// The value a real `upcoming-change enable|disable` run last set, per
    /// setting name.
    upcoming_enabled: BTreeMap<String, bool>,
    /// The `web_hook[secret]` each real `webhook create` POST carried (or
    /// `None`), one entry per POST. The plan only says whether a secret is
    /// provided, so the value itself is checked here, not in `puts`.
    webhook_secrets: Vec<Option<String>>,
    /// API keys a real `api-key revoke` run has revoked. Only the re-read
    /// after the write sees this: the dry run sends no POST.
    revoked_api_keys: BTreeSet<u64>,
}

fn start_mock(recorder: Arc<Mutex<Recorder>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock listener");
    let addr = listener.local_addr().expect("mock addr");
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            handle(stream, &recorder);
        }
    });
    format!("http://{addr}")
}

fn handle(mut stream: TcpStream, recorder: &Mutex<Recorder>) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone mock stream"));
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() || request_line.trim().is_empty() {
        return;
    }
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
    let body = String::from_utf8_lossy(&body).to_string();

    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");

    let (status, out) = if method == "GET" && path == "/admin/site_settings.json" {
        if recorder.lock().unwrap().invalid_limit {
            (
                "HTTP/1.1 200 OK",
                r#"{"site_settings":[{"setting":"max_tag_length","value":0}]}"#.to_string(),
            )
        } else {
            ("HTTP/1.1 200 OK", SERVER_SETTINGS_JSON.to_string())
        }
    } else if method == "GET"
        && let Some(query) = path.strip_prefix("/admin/permalinks.json")
    {
        // Discourse's `filter` is a substring match on path and external URL.
        let filter = query
            .strip_prefix("?filter=")
            .map(percent_decode)
            .unwrap_or_default();
        let rows: Vec<serde_json::Value> =
            serde_json::from_str::<Vec<serde_json::Value>>(SERVER_PERMALINKS_JSON)
                .expect("permalink fixture")
                .into_iter()
                .filter(|row| {
                    [&row["url"], &row["external_url"]]
                        .iter()
                        .any(|v| v.as_str().is_some_and(|v| v.contains(&filter)))
                })
                .collect();
        (
            "HTTP/1.1 200 OK",
            serde_json::Value::Array(rows).to_string(),
        )
    } else if method == "GET"
        && let Some(row) = path
            .strip_prefix("/admin/permalinks/")
            .and_then(|rest| rest.strip_suffix(".json"))
            .and_then(|id| id.parse().ok())
            .and_then(server_permalink)
    {
        (
            "HTTP/1.1 200 OK",
            serde_json::json!({ "permalink": row }).to_string(),
        )
    } else if (method == "POST" && path == "/admin/permalinks.json")
        || (method == "PUT" && path.starts_with("/admin/permalinks/"))
    {
        // `permalink create` / `update`: recorded as `<METHOD> <path>` ->
        // every decoded form field in wire order, so an extra, missing,
        // reordered or differently valued field is a mismatch. The response
        // echoes the sent path; the list stays frozen for both phases.
        let fields = decoded_form_fields(&body);
        let sent_url = fields
            .iter()
            .find(|(key, _)| key == "permalink[url]")
            .map(|(_, value)| value.clone())
            .unwrap_or_default();
        let joined = fields
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join("&");
        recorder
            .lock()
            .expect("recorder lock")
            .puts
            .push((format!("{method} {path}"), joined));
        let id = path
            .strip_prefix("/admin/permalinks/")
            .and_then(|rest| rest.strip_suffix(".json"))
            .and_then(|id| id.parse::<u64>().ok())
            .unwrap_or(13);
        (
            "HTTP/1.1 200 OK",
            serde_json::json!({ "permalink": { "id": id, "url": sent_url } }).to_string(),
        )
    } else if method == "DELETE" && path.starts_with("/admin/permalinks/") {
        recorder
            .lock()
            .expect("recorder lock")
            .puts
            .push((format!("DELETE {path}"), body));
        ("HTTP/1.1 200 OK", r#"{"success":"OK"}"#.to_string())
    } else if method == "GET" && path == "/admin/customize/emojis.json" {
        let recorder = recorder.lock().expect("recorder lock");
        let remaining: Vec<serde_json::Value> = SERVER_EMOJI_NAMES
            .iter()
            .filter(|name| !recorder.deleted_emojis.iter().any(|d| d == *name))
            .map(|name| serde_json::json!({"name": name, "url": format!("/uploads/{name}.png")}))
            .collect();
        (
            "HTTP/1.1 200 OK",
            serde_json::Value::Array(remaining).to_string(),
        )
    } else if method == "DELETE"
        && let Some(name) = path
            .strip_prefix("/admin/config/emoji/")
            .and_then(|rest| rest.strip_suffix(".json"))
    {
        // `emoji delete`: recorded as the request the plan line names, so a
        // delete of a differently-cased or duplicated name shows up as a
        // mismatch rather than collapsing into the planned entry.
        let mut recorder = recorder.lock().expect("recorder lock");
        recorder
            .puts
            .push((format!("DELETE emoji {name}"), "deleted".to_string()));
        recorder.deleted_emojis.push(name.to_string());
        ("HTTP/1.1 200 OK", r#"{"success":"OK"}"#.to_string())
    } else if method == "GET" && path == "/admin/groups.json" {
        ("HTTP/1.1 200 OK", SERVER_GROUPS_JSON.to_string())
    } else if method == "GET" && path == "/groups/volunteers.json" {
        // Only the by-name route answers for group 77; `/groups/77.json`
        // falls through to the default 404.
        ("HTTP/1.1 200 OK", SERVER_GROUP_VOLUNTEERS_JSON.to_string())
    } else if method == "GET" && path == "/groups/3.json" {
        ("HTTP/1.1 200 OK", SERVER_GROUP_STAFF_JSON.to_string())
    } else if method == "DELETE"
        && let Some(id) = path
            .strip_prefix("/admin/groups/")
            .and_then(|rest| rest.strip_suffix(".json"))
    {
        // `group destroy`: recorded as the request line the plan names,
        // valued with the frozen name for that ID (or `<unknown>`), so a
        // delete of the wrong ID cannot match the planned entry.
        let name = id
            .parse::<u64>()
            .ok()
            .and_then(|id| SERVER_GROUPS.iter().find(|(gid, _)| *gid == id))
            .map_or("<unknown>", |(_, name)| *name);
        recorder
            .lock()
            .expect("recorder lock")
            .puts
            .push((format!("DELETE {path}"), name.to_string()));
        ("HTTP/1.1 200 OK", r#"{"success":"OK"}"#.to_string())
    } else if method == "GET" && path.starts_with("/groups/41/members.json?") {
        // `group add` planning sees no members, in both phases, because each
        // plans before any PUT. The real run's verification read after its
        // PUT sees bob, the one account that PUT added.
        let added = recorder
            .lock()
            .expect("recorder lock")
            .puts
            .iter()
            .any(|(key, value)| key == "group" && value == "41");
        let body = if added {
            r#"{"members":[{"id":5,"username":"bob"}],"owners":[],"meta":{"total":1}}"#
        } else {
            r#"{"members":[],"owners":[],"meta":{"total":0}}"#
        };
        ("HTTP/1.1 200 OK", body.to_string())
    } else if method == "GET" && path.starts_with("/admin/users/list/all.json?email=") {
        // `group add` planning: only bob has an account.
        let users = if path.ends_with("email=bob%40example.test") {
            r#"[{"id":5,"username":"bob"}]"#
        } else {
            "[]"
        };
        ("HTTP/1.1 200 OK", users.to_string())
    } else if (method == "PUT"
        && path.starts_with("/groups/")
        && path.ends_with("/members.json")
        && form_keys(&body).contains("usernames"))
        || (method == "DELETE" && path.starts_with("/groups/") && path.contains("/members.json?"))
    {
        // The DELETE query stays encoded. Record any unexpected body
        // verbatim, even if a form decoder would discard it.
        let payload = if method == "PUT" {
            recorded_form(body)
        } else {
            body
        };
        recorder
            .lock()
            .expect("recorder lock")
            .puts
            .push((format!("{method} {path}"), payload));
        let body = if method == "PUT" {
            r#"{"success":"OK","usernames":["troublemaker"]}"#
        } else {
            r#"{"success":"OK","usernames":["troublemaker"],"skipped_usernames":[]}"#
        };
        ("HTTP/1.1 200 OK", body.to_string())
    } else if method == "PUT"
        && let Some(id) = path
            .strip_prefix("/groups/")
            .and_then(|rest| rest.strip_suffix("/members.json"))
    {
        // `group add`: recorded in the plan's vocabulary - the target group
        // from the path, every decoded form field under its wire key (so an
        // unplanned field fails the comparison), and the number of addresses
        // Discourse will see once it splits `emails` on commas.
        let mut recorder = recorder.lock().expect("recorder lock");
        recorder.puts.push(("group".to_string(), id.to_string()));
        for (key, value) in decoded_form_fields(&body) {
            if key == "emails" {
                recorder
                    .puts
                    .push(("count".to_string(), value.split(',').count().to_string()));
            }
            recorder.puts.push((key, value));
        }
        // Discourse's reply for this mock's accounts: bob matched, the rest
        // invited.
        (
            "HTTP/1.1 200 OK",
            r#"{"success":"OK","usernames":["bob"],"emails":["alice@example.test","jürgen@example.test"]}"#
                .to_string(),
        )
    } else if method == "GET" && path == "/admin/themes/42.json" {
        ("HTTP/1.1 200 OK", SERVER_THEME_JSON.to_string())
    } else if method == "GET" && path == "/admin/themes/44.json" {
        ("HTTP/1.1 200 OK", SERVER_THEME_PUSH_JSON.to_string())
    } else if method == "PUT" && path == "/admin/themes/44.json" {
        record_theme_push_request(recorder, "PUT /admin/themes/44.json", &body);
        ("HTTP/1.1 200 OK", r#"{"theme":{"id":44}}"#.to_string())
    } else if method == "POST" && path == "/admin/themes.json" {
        record_theme_push_request(recorder, "POST /admin/themes.json", &body);
        ("HTTP/1.1 200 OK", r#"{"theme":{"id":900}}"#.to_string())
    } else if method == "PUT" && path == "/admin/themes/900.json" {
        // The follow-up to the create above. The plan cannot know the
        // assigned ID, so map it back to the plan's `<new id>` placeholder -
        // but only for the ID the create actually returned.
        record_theme_push_request(recorder, "then PUT /admin/themes/<new id>.json", &body);
        ("HTTP/1.1 200 OK", r#"{"theme":{"id":900}}"#.to_string())
    } else if method == "GET" && path == "/admin/themes/43.json" {
        ("HTTP/1.1 200 OK", SERVER_THEME_FIELDS_JSON.to_string())
    } else if method == "PUT" && path == "/admin/themes/43.json" {
        // `theme field push`: JSON `{"theme":{"theme_fields":[{target,name,
        // value,type_id}]}}`; recorded per field as `<verb> theme 43 field
        // <target>/<name> -> value byte length`, the verb derived from
        // whether the field exists in the frozen fixture.
        let payload: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        let mut recorder = recorder.lock().expect("recorder lock");
        for field in payload["theme"]["theme_fields"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let target = field["target"].as_str().unwrap_or_default();
            let name = field["name"].as_str().unwrap_or_default();
            let verb = if SERVER_THEME_FIELD_SPECS.contains(&(target, name)) {
                "update"
            } else {
                "create"
            };
            recorder.puts.push((
                format!("{verb} theme 43 field {target}/{name}"),
                field["value"]
                    .as_str()
                    .unwrap_or_default()
                    .len()
                    .to_string(),
            ));
        }
        ("HTTP/1.1 200 OK", r#"{"theme":{"id":43}}"#.to_string())
    } else if method == "GET" && path == "/admin/config/user_fields.json" {
        ("HTTP/1.1 200 OK", SERVER_USER_FIELDS_JSON.to_string())
    } else if method == "POST" && path == "/admin/config/user_fields.json" {
        // `user-field push`: JSON `{"user_field":{...}}`; every key on the
        // wire is recorded as `<name> <key> -> value` (strings as-is, other
        // values as JSON), so an unplanned key such as a leaked `id` shows up
        // as a mismatch, not only a wrong value.
        let payload: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        let field = &payload["user_field"];
        let name = field["name"].as_str().unwrap_or_default().to_string();
        let mut recorder = recorder.lock().expect("recorder lock");
        for (key, value) in field.as_object().into_iter().flatten() {
            let value = match value {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            recorder.puts.push((format!("{name} {key}"), value));
        }
        // Echo the name back so the apply path's post-write check passes.
        (
            "HTTP/1.1 200 OK",
            serde_json::json!({"user_field": {"id": 50, "name": name}}).to_string(),
        )
    } else if method == "GET" && path == "/admin/color_schemes.json" {
        ("HTTP/1.1 200 OK", SERVER_PALETTES_JSON.to_string())
    } else if method == "GET" && path == "/tags.json" {
        let body = recorder
            .lock()
            .expect("recorder lock")
            .tags_json
            .clone()
            .unwrap_or_else(|| SERVER_TAGS_JSON.to_string());
        ("HTTP/1.1 200 OK", body)
    } else if method == "GET" && path == "/tag_groups.json" {
        let body = recorder
            .lock()
            .expect("recorder lock")
            .tag_groups_json
            .clone()
            .unwrap_or_else(|| SERVER_TAG_GROUPS_JSON.to_string());
        ("HTTP/1.1 200 OK", body)
    } else if (method == "POST" && path == "/tag_groups.json")
        || (method == "PUT" && path.starts_with("/tag_groups/") && path.ends_with(".json"))
    {
        // JSON `{"tag_group":{"name":..,"tag_names":[..]}}`; recorded as
        // `group name -> tag names joined with ", "`.
        let payload: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        let group = &payload["tag_group"];
        let tags: Vec<&str> = group["tag_names"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t.as_str())
            .collect();
        let mut record = recorder.lock().unwrap();
        if !record.drop_group_writes {
            let mut state: serde_json::Value = serde_json::from_str(
                record
                    .tag_groups_json
                    .as_deref()
                    .unwrap_or(SERVER_TAG_GROUPS_JSON),
            )
            .unwrap();
            let groups = state["tag_groups"].as_array_mut().unwrap();
            let mut saved = group.clone();
            if method == "POST" {
                saved["id"] = 77.into();
                groups.push(saved);
            } else {
                let old = groups
                    .iter_mut()
                    .find(|g| format!("/tag_groups/{}.json", g["id"]) == path)
                    .unwrap();
                saved["id"] = old["id"].clone();
                *old = saved;
            }
            record.tag_groups_json = Some(state.to_string());
        }
        record.puts.push((
            group["name"].as_str().unwrap_or_default().to_string(),
            tags.join(", "),
        ));
        (
            "HTTP/1.1 200 OK",
            r#"{"success":"OK","tag_group":{"id":77}}"#.to_string(),
        )
    } else if method == "DELETE" && path.starts_with("/tag/") && path.ends_with(".json") {
        // Recorded as `delete tag <name> -> ""`, matching the plan parser.
        let name = path
            .strip_prefix("/tag/")
            .and_then(|p| p.strip_suffix(".json"))
            .unwrap_or_default();
        recorder
            .lock()
            .expect("recorder lock")
            .puts
            .push((format!("delete tag {name}"), String::new()));
        ("HTTP/1.1 200 OK", r#"{"success":"OK"}"#.to_string())
    } else if method == "DELETE" && path.starts_with("/tag_groups/") && path.ends_with(".json") {
        // The real run deletes by ID; map it back to the frozen fixture's
        // group name so it is comparable with the plan's name-based line.
        let id = path
            .strip_prefix("/tag_groups/")
            .and_then(|p| p.strip_suffix(".json"))
            .unwrap_or_default();
        let name = match id {
            "6" => "stale",
            other => other,
        };
        recorder
            .lock()
            .expect("recorder lock")
            .puts
            .push((format!("delete group {name}"), String::new()));
        ("HTTP/1.1 200 OK", r#"{"success":"OK"}"#.to_string())
    } else if method == "GET" && path.starts_with("/categories.json") {
        ("HTTP/1.1 200 OK", SERVER_CATEGORY_DEFS_JSON.to_string())
    } else if method == "PUT" && path.starts_with("/categories/") && path.ends_with(".json") {
        // `category def push` update: form params for the whole entry;
        // recorded as `update <name> -> fields whose sent value differs from
        // the frozen server value`, sorted, so it is comparable with the
        // plan's `~ update: <name> (<fields>)` line.
        let id = path
            .strip_prefix("/categories/")
            .and_then(|p| p.strip_suffix(".json"))
            .unwrap_or_default();
        let mut changed: Vec<&str> = ["name", "slug", "color", "text_color", "position"]
            .into_iter()
            .filter(|field| {
                body.split('&')
                    .any(|kv| kv.starts_with(&format!("{field}=")))
                    && Some(form_field(&body, field)) != server_category_field(id, field)
            })
            .collect();
        changed.sort_unstable();
        recorder.lock().expect("recorder lock").puts.push((
            format!("update {}", form_field(&body, "name")),
            changed.join(", "),
        ));
        ("HTTP/1.1 200 OK", r#"{"success":"OK"}"#.to_string())
    } else if method == "POST" && path == "/categories" {
        // `category def push` create; recorded as `create <name> -> ""`.
        recorder.lock().expect("recorder lock").puts.push((
            format!("create {}", form_field(&body, "name")),
            String::new(),
        ));
        (
            "HTTP/1.1 200 OK",
            r#"{"category":{"id":900,"name":"created"}}"#.to_string(),
        )
    } else if method == "GET" && path == "/c/7.json" {
        ("HTTP/1.1 200 OK", SERVER_CATEGORY_JSON.to_string())
    } else if let Some(&(topic_id, start_closed)) = STATUS_TOPICS
        .iter()
        .find(|(id, _)| method == "GET" && path == format!("/t/{id}.json"))
    {
        let closed = recorder
            .lock()
            .expect("recorder lock")
            .topic_closed
            .get(&topic_id)
            .copied()
            .unwrap_or(start_closed);
        ("HTTP/1.1 200 OK", status_topic_json(topic_id, closed))
    } else if let Some(&(topic_id, _)) = STATUS_TOPICS
        .iter()
        .find(|(id, _)| method == "PUT" && path == format!("/t/{id}/status.json"))
    {
        // `topic close`/`reopen`: recorded as `PUT <path> -> <every sent form
        // key=value, sorted>`, so an extra wire field (such as `until`, or an
        // `archived` status) fails the comparison as well as a wrong value.
        let mut fields: Vec<String> = form_keys(&body)
            .into_iter()
            .map(|key| format!("{key}={}", form_field(&body, &key)))
            .collect();
        fields.sort_unstable();
        let mut recorder = recorder.lock().expect("recorder lock");
        if form_field(&body, "status") == "closed" {
            recorder
                .topic_closed
                .insert(topic_id, form_field(&body, "enabled") == "true");
        }
        recorder
            .puts
            .push((format!("PUT {path}"), fields.join("&")));
        ("HTTP/1.1 200 OK", r#"{"success":"OK"}"#.to_string())
    } else if method == "GET"
        && let Some(resource) = path.strip_prefix("/admin/api/keys/")
    {
        api_key_lookup(
            resource,
            &recorder.lock().expect("recorder lock").revoked_api_keys,
        )
    } else if let Some(resource) = path.strip_prefix("/admin/api/keys") {
        // Record every write, including the raw body. Key 48 accepts the
        // request without recording the revocation.
        let mut recorder = recorder.lock().expect("recorder lock");
        recorder.puts.push((format!("{method} {path}"), body));
        match (
            method,
            resource
                .strip_prefix('/')
                .and_then(|rest| rest.strip_suffix("/revoke.json")),
        ) {
            ("POST", Some(id @ ("42" | "43"))) => {
                let id: u64 = id.parse().expect("key id");
                recorder.revoked_api_keys.insert(id);
                (
                    "HTTP/1.1 200 OK",
                    serde_json::json!({"api_key":{"id":id,"revoked_at":"2026-12-01T00:00:00Z"}})
                        .to_string(),
                )
            }
            ("POST", Some("48")) => ("HTTP/1.1 200 OK", r#"{"success":"OK"}"#.to_string()),
            _ => ("HTTP/1.1 404 Not Found", "{}".to_string()),
        }
    } else if method == "GET" && path == "/admin/api/web_hooks.json?offset=0" {
        ("HTTP/1.1 200 OK", SERVER_WEBHOOKS_JSON.to_string())
    } else if method == "GET" && path.starts_with("/admin/api/web_hooks/") {
        webhook_lookup(path)
    } else if method == "GET" && path == "/login?token=redirect-canary" {
        // An invalid UTF-8 body makes the response reader report the final URL.
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n\xff");
        return;
    } else if let Some(resource) = path.strip_prefix("/admin/api/web_hooks/") {
        // Record even unexpected writes, including the raw request body.
        recorder
            .lock()
            .expect("recorder lock")
            .puts
            .push((format!("{method} {path}"), body));
        webhook_write(method, resource)
    } else if method == "POST" && path == "/admin/api/web_hooks.json" {
        // `webhook create`: each sent form field is recorded under the name
        // the plan uses for it, in the plan's vocabulary (`content_type` as
        // `json`/`form`, the secret as `provided`, the repeated event-type
        // IDs joined in wire order). A field the plan has no name for is
        // recorded under its raw wire key, so an unplanned field fails the
        // comparison as well as a wrong value.
        let mut recorder = recorder.lock().expect("recorder lock");
        let mut event_types: Vec<String> = Vec::new();
        let mut secret = None;
        for (key, value) in decoded_form_fields(&body) {
            let planned = match key.as_str() {
                "web_hook[payload_url]" => ("payload_url".to_string(), value),
                "web_hook[content_type]" => (
                    "content_type".to_string(),
                    match value.as_str() {
                        "1" => "json".to_string(),
                        "2" => "form".to_string(),
                        other => format!("unknown({other})"),
                    },
                ),
                "web_hook[wildcard_web_hook]" => ("wildcard".to_string(), value),
                "web_hook[active]" => ("active".to_string(), value),
                "web_hook[verify_certificate]" => ("verify_certificate".to_string(), value),
                "web_hook[secret]" => {
                    secret = Some(value);
                    ("secret".to_string(), "provided".to_string())
                }
                "web_hook[web_hook_event_type_ids][]" => {
                    event_types.push(value);
                    continue;
                }
                _ => (key, value),
            };
            recorder.puts.push(planned);
        }
        recorder
            .puts
            .push(("event_types".to_string(), event_types.join(",")));
        if secret.is_none() {
            recorder
                .puts
                .push(("secret".to_string(), "omitted".to_string()));
        }
        recorder.webhook_secrets.push(secret);
        (
            "HTTP/1.1 200 OK",
            r#"{"web_hook":{"id":77,"payload_url":"https://hooks.example.test/in","active":true,"wildcard_web_hook":true,"verify_certificate":true}}"#
                .to_string(),
        )
    } else if method == "GET" && path == "/admin/config/upcoming-changes.json" {
        let overrides = recorder
            .lock()
            .expect("recorder lock")
            .upcoming_enabled
            .clone();
        ("HTTP/1.1 200 OK", upcoming_changes_json(&overrides))
    } else if method == "PUT" && path == "/admin/config/upcoming-changes/toggle.json" {
        // `upcoming-change enable|disable`: recorded as `PUT <path> -> <every
        // sent form key=value, in wire order>`, so a dropped, extra or
        // reordered field fails the comparison as well as a wrong value.
        let fields: Vec<String> = decoded_form_fields(&body)
            .into_iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect();
        let mut recorder = recorder.lock().expect("recorder lock");
        recorder.upcoming_enabled.insert(
            form_field(&body, "setting_name"),
            form_field(&body, "enabled") == "true",
        );
        recorder
            .puts
            .push((format!("PUT {path}"), fields.join("&")));
        ("HTTP/1.1 200 OK", r#"{"success":"OK"}"#.to_string())
    } else if method == "GET" && path == format!("/t/{TAGS_TOPIC_ID}.json") {
        let tags = recorder
            .lock()
            .expect("recorder lock")
            .topic_tags
            .clone()
            .unwrap_or_else(|| TAGS_TOPIC_START.iter().map(|t| t.to_string()).collect());
        ("HTTP/1.1 200 OK", tags_topic_json(&tags))
    } else if method == "PUT" && path == format!("/t/{TAGS_TOPIC_ID}.json") {
        // `topic tags`: recorded as `PUT <path> -> <every sent form key=value,
        // in wire order>`. Order is kept (Discourse stores the list as sent)
        // and repeated `tags[]` keys are kept, so a dropped, extra, reordered
        // or unplanned field (title, category) fails the comparison.
        let fields: Vec<String> = body
            .split('&')
            .filter(|pair| !pair.is_empty())
            .map(|pair| {
                let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
                let key = urlencoding_decode(key)
                    .replace("%5B", "[")
                    .replace("%5D", "]");
                format!("{key}={}", form_field(&format!("k={value}"), "k"))
            })
            .collect();
        let sent: Vec<String> = fields
            .iter()
            .filter_map(|field| field.strip_prefix("tags[]="))
            .filter(|tag| !tag.is_empty())
            .map(str::to_string)
            .collect();
        let mut recorder = recorder.lock().expect("recorder lock");
        recorder.topic_tags = Some(sent);
        recorder
            .puts
            .push((format!("PUT {path}"), fields.join("&")));
        (
            "HTTP/1.1 200 OK",
            format!(r#"{{"basic_topic":{{"id":{TAGS_TOPIC_ID}}}}}"#),
        )
    } else if method == "GET" && path == format!("/t/{TITLE_TOPIC_ID}.json") {
        ("HTTP/1.1 200 OK", TITLE_TOPIC_JSON.to_string())
    } else if method == "PUT" && path == format!("/t/{TITLE_TOPIC_ID}.json") {
        // `topic title`: recorded as `PUT <path> -> <every decoded form
        // key=value, in wire order>`, so an extra field (category, tags), a
        // missing title or a differently encoded value fails the comparison.
        let fields: Vec<String> = decoded_form_fields(&body)
            .into_iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect();
        recorder
            .lock()
            .expect("recorder lock")
            .puts
            .push((format!("PUT {path}"), fields.join("&")));
        (
            "HTTP/1.1 200 OK",
            format!(r#"{{"basic_topic":{{"id":{TITLE_TOPIC_ID}}}}}"#),
        )
    } else if method == "GET" && path == format!("/t/{MOVE_TOPIC_ID}.json") {
        let category = recorder
            .lock()
            .expect("recorder lock")
            .moved_topic_category
            .unwrap_or(MOVE_TOPIC_START_CATEGORY);
        ("HTTP/1.1 200 OK", move_topic_json(category))
    } else if method == "PUT" && path == format!("/t/{MOVE_TOPIC_ID}.json") {
        // `topic move`: recorded as `PUT <path> -> <every sent form key=value,
        // sorted>`, so an extra wire field (title, tags, status) fails the
        // comparison as well as a wrong destination.
        let mut fields: Vec<String> = form_keys(&body)
            .into_iter()
            .map(|key| format!("{key}={}", form_field(&body, &key)))
            .collect();
        fields.sort_unstable();
        let mut recorder = recorder.lock().expect("recorder lock");
        recorder.moved_topic_category = form_field(&body, "category_id").parse().ok();
        recorder
            .puts
            .push((format!("PUT {path}"), fields.join("&")));
        (
            "HTTP/1.1 200 OK",
            format!(r#"{{"basic_topic":{{"id":{MOVE_TOPIC_ID}}}}}"#),
        )
    } else if method == "GET" && path == "/posts/7009.json" {
        (
            "HTTP/1.1 200 OK",
            r#"{"id":7009,"topic_id":701,"post_number":3}"#.to_owned(),
        )
    } else if method == "GET" && path.starts_with("/t/701.json") {
        (
            "HTTP/1.1 200 OK",
            r#"{"id":701,"post_stream":{"stream":[7007,7008,7009],"posts":[
            {"id":7007,"post_number":1,"username":"author"},
            {"id":7008,"post_number":2,"username":"other"}
        ]}}"#
                .to_owned(),
        )
    } else if method == "GET" && path.starts_with("/t/701/posts.json?") {
        (
            "HTTP/1.1 200 OK",
            r#"{"post_stream":{"posts":[{"id":7009,"post_number":3,"username":"third"}]}}"#
                .to_owned(),
        )
    } else if method == "GET" && path == "/t/702.json" {
        ("HTTP/1.1 200 OK", r#"{"id":702,"post_stream":{"posts":[{"id":7010,"post_number":2,"username":"reply"}]}}"#.to_owned())
    } else if method == "POST" && path.ends_with("/change-owner.json") {
        // Preserve repeated keys and order. A map would hide duplicate post IDs.
        let fields = decoded_form_fields(&body)
            .into_iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect::<Vec<_>>()
            .join("&");
        recorder
            .lock()
            .unwrap()
            .puts
            .push((format!("POST {path}"), fields));
        ("HTTP/1.1 200 OK", r#"{"success":"OK"}"#.to_owned())
    } else if method == "GET" && path.starts_with("/t/101.json") {
        ("HTTP/1.1 200 OK", SERVER_TOPIC_101_JSON.to_string())
    } else if method == "GET" && path.starts_with("/t/102.json") {
        ("HTTP/1.1 200 OK", SERVER_TOPIC_102_JSON.to_string())
    } else if method == "PUT" && path == "/posts/1001.json" {
        // Form `post[raw]=...`; recorded as `topic 101 -> raw byte length`
        // (post 1001 is the OP of topic 101 in the frozen fixture).
        let raw = form_field(&body, "post[raw]");
        let mut recorder = recorder.lock().expect("recorder lock");
        recorder
            .puts
            .push(("topic 101".to_string(), raw.len().to_string()));
        recorder.post_edit_forms.push(body);
        ("HTTP/1.1 200 OK", r#"{"success":"OK"}"#.to_string())
    } else if method == "PUT" && path == "/posts/2002.json" {
        // `dsc post push`: form `post[raw]=...`; recorded as
        // `post 2002 -> raw byte length`.
        let raw = form_field(&body, "post[raw]");
        recorder
            .lock()
            .expect("recorder lock")
            .puts
            .push(("post 2002".to_string(), raw.len().to_string()));
        ("HTTP/1.1 200 OK", r#"{"success":"OK"}"#.to_string())
    } else if method == "GET" && path.starts_with("/posts/3003.json") {
        // `dsc post move` looks up the post's current topic first.
        ("HTTP/1.1 200 OK", SERVER_POST_3003_JSON.to_string())
    } else if method == "POST" && path.starts_with("/t/") && path.ends_with("/move-posts.json") {
        // Form `destination_topic_id=D&post_ids[]=P...`; recorded as
        // `move post P from topic S -> topic D` per moved post, with S taken
        // from the request path the real run actually chose.
        let source = path
            .strip_prefix("/t/")
            .and_then(|p| p.strip_suffix("/move-posts.json"))
            .unwrap_or_default()
            .to_string();
        let dest = form_field(&body, "destination_topic_id");
        let mut recorder = recorder.lock().expect("recorder lock");
        for kv in body.split('&') {
            if let Some((k, v)) = kv.split_once('=')
                && urlencoding_decode(k)
                    .replace("%5B", "[")
                    .replace("%5D", "]")
                    == "post_ids[]"
            {
                recorder.puts.push((
                    format!("move post {v} from topic {source}"),
                    format!("topic {dest}"),
                ));
            }
        }
        (
            "HTTP/1.1 200 OK",
            format!(r#"{{"success":"OK","url":"/t/moved/{dest}"}}"#),
        )
    } else if method == "POST" && path == "/posts.json" {
        // Form `title=...&raw=...&category=7`; recorded as
        // `new "<title>" -> raw byte length`.
        let title = form_field(&body, "title");
        let raw = form_field(&body, "raw");
        recorder
            .lock()
            .expect("recorder lock")
            .puts
            .push((format!("new \"{title}\""), raw.len().to_string()));
        (
            "HTTP/1.1 200 OK",
            r#"{"topic_id":900,"id":9000}"#.to_string(),
        )
    } else if method == "PUT" && path.starts_with("/tag/") && path.ends_with(".json") {
        // JSON `{"tag":{"description":"..."}}`; recorded as `name -> desc`.
        let name = path
            .strip_prefix("/tag/")
            .and_then(|p| p.strip_suffix(".json"))
            .unwrap_or_default();
        let payload: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        if payload["tag"].get("id").is_some() {
            // `tag rename`: recorded as `PUT <path> -> <whole JSON body>`, so
            // any key beyond the planned body fails the comparison.
            recorder
                .lock()
                .expect("recorder lock")
                .puts
                .push((format!("PUT {path}"), payload.to_string()));
        } else if let Some(desc) = payload["tag"]["description"].as_str() {
            recorder
                .lock()
                .expect("recorder lock")
                .puts
                .push((name.to_string(), desc.to_string()));
        }
        ("HTTP/1.1 200 OK", r#"{"success":"OK"}"#.to_string())
    } else if method == "POST" && path == "/admin/color_schemes.json" {
        // Same JSON shape as the update PUT; recorded as `create -> name`,
        // `colors -> count`, plus `color -> hex`.
        let payload: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        let scheme = &payload["color_scheme"];
        let colors = scheme["colors"].as_array().cloned().unwrap_or_default();
        let mut recorder = recorder.lock().expect("recorder lock");
        recorder.puts.push((
            "create".to_string(),
            scheme["name"].as_str().unwrap_or_default().to_string(),
        ));
        recorder
            .puts
            .push(("colors".to_string(), colors.len().to_string()));
        for color in &colors {
            recorder.puts.push((
                color["name"].as_str().unwrap_or_default().to_string(),
                color["hex"].as_str().unwrap_or_default().to_string(),
            ));
        }
        (
            "HTTP/1.1 200 OK",
            r#"{"color_scheme":{"id":23}}"#.to_string(),
        )
    } else if method == "PUT" && path == "/admin/color_schemes/19.json" {
        // JSON `{"color_scheme":{"name":?,"colors":[{"name","hex"}]}}`;
        // recorded as `name -> new name` plus `color -> hex`.
        let payload: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
        let scheme = &payload["color_scheme"];
        let mut recorder = recorder.lock().expect("recorder lock");
        if let Some(name) = scheme["name"].as_str() {
            recorder.puts.push(("name".to_string(), name.to_string()));
        }
        for color in scheme["colors"].as_array().into_iter().flatten() {
            recorder.puts.push((
                color["name"].as_str().unwrap_or_default().to_string(),
                color["hex"].as_str().unwrap_or_default().to_string(),
            ));
        }
        ("HTTP/1.1 200 OK", r#"{"success":"OK"}"#.to_string())
    } else if method == "PUT" && path == "/admin/themes/42/setting.json" {
        // Form-encoded `name=<setting>&value=<value>`.
        let field = |key: &str| {
            body.split('&')
                .filter_map(|kv| kv.split_once('='))
                .find(|(k, _)| *k == key)
                .map(|(_, v)| urlencoding_decode(v))
                .unwrap_or_default()
        };
        recorder
            .lock()
            .expect("recorder lock")
            .puts
            .push((field("name"), field("value")));
        ("HTTP/1.1 200 OK", r#"{"success":"OK"}"#.to_string())
    } else if method == "GET"
        && path
            .strip_prefix("/u/")
            .and_then(|rest| rest.strip_suffix(".json?skip_track_visit=true"))
            .is_some_and(|name| name.eq_ignore_ascii_case("troublemaker"))
    {
        ("HTTP/1.1 200 OK", SERVER_SUSPEND_USER_JSON.to_string())
    } else if path == "/u/troublemaker/preferences/email.json" {
        // UsersEmailController#update returns an empty body. POST would add
        // a secondary address. Record the actual method so the test catches it.
        recorder
            .lock()
            .expect("recorder lock")
            .puts
            .push((format!("{method} {path}"), recorded_form(body)));
        ("HTTP/1.1 200 OK", String::new())
    } else if method == "POST" && path == "/invites.json" {
        // `invite send`: every decoded form field in wire order.
        recorder
            .lock()
            .expect("recorder lock")
            .puts
            .push((format!("POST {path}"), recorded_form(body)));
        (
            "HTTP/1.1 200 OK",
            r#"{"invite":{"id":515,"link":"https://forum.example.test/invites/abc"}}"#.to_string(),
        )
    } else if method == "PUT" && path.starts_with("/admin/users/") {
        let payload = if path.ends_with("/suspend.json") || path.ends_with("/silence.json") {
            recorded_form(body)
        } else {
            body
        };
        recorder
            .lock()
            .expect("recorder lock")
            .puts
            .push((format!("PUT {path}"), payload));
        ("HTTP/1.1 200 OK", r#"{"success":"OK"}"#.to_string())
    } else if method == "PUT" {
        if let Some(name) = path
            .strip_prefix("/admin/site_settings/")
            .and_then(|p| p.strip_suffix(".json"))
        {
            // Form-encoded `name=value`, matching `site_setting_form`.
            let value = body
                .split_once('=')
                .map(|(_, v)| urlencoding_decode(v))
                .unwrap_or_default();
            recorder
                .lock()
                .expect("recorder lock")
                .puts
                .push((name.to_string(), value));
        }
        ("HTTP/1.1 200 OK", r#"{"success":"OK"}"#.to_string())
    } else {
        ("HTTP/1.1 404 Not Found", "{}".to_string())
    };
    let response = format!(
        "{status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
        out.len()
    );
    let _ = stream.write_all(response.as_bytes());
}

/// Minimal `application/x-www-form-urlencoded` value decoder - just enough
/// for the plain alphanumeric values this test sends (`new_a`, `new_c`).
fn urlencoding_decode(s: &str) -> String {
    s.replace('+', " ")
}

/// Full `application/x-www-form-urlencoded` field lookup (percent-decoding
/// multi-byte UTF-8 and newlines), for bodies where length matters.
fn form_field(body: &str, key: &str) -> String {
    let encoded = body
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .find(|(k, _)| {
            urlencoding_decode(k)
                .replace("%5B", "[")
                .replace("%5D", "]")
                == key
        })
        .map(|(_, v)| v)
        .unwrap_or_default();
    percent_decode(encoded)
}

/// Every `key=value` pair of a form body, both sides fully decoded, in wire
/// order.
fn decoded_form_fields(body: &str) -> Vec<(String, String)> {
    body.split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(key, value)| (percent_decode(key), percent_decode(value)))
        .collect()
}

/// Compare decoded fields in wire order, preserving any malformed body
/// that the form decoder would otherwise silently shorten.
fn recorded_form(body: String) -> String {
    if body.split('&').any(|field| !field.contains('=')) {
        return body;
    }
    decoded_form_fields(&body)
        .iter()
        .map(|(key, value)| match key.as_str() {
            "custom_message" => format!("{key}={value:?}"),
            _ => format!("{key}={value}"),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Decode one `application/x-www-form-urlencoded` component (`+` and
/// `%XX`, including multi-byte UTF-8).
fn percent_decode(encoded: &str) -> String {
    let bytes = encoded.replace('+', " ").into_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(b) = u8::from_str_radix(&String::from_utf8_lossy(&bytes[i + 1..i + 3]), 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn form_keys(body: &str) -> BTreeSet<String> {
    body.split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, _)| {
            urlencoding_decode(key)
                .replace("%5B", "[")
                .replace("%5D", "]")
        })
        .collect()
}

fn assert_supported_no_bump_form(recorder: &Mutex<Recorder>) {
    let recorder = recorder.lock().expect("recorder lock");
    let forms = &recorder.post_edit_forms;
    assert_eq!(forms.len(), 1, "expected exactly one post edit request");
    assert_eq!(
        form_keys(&forms[0]),
        BTreeSet::from(["post[raw]".to_string(), "post[bypass_bump]".to_string()]),
        "a no-bump edit must use only Discourse's supported bypass_bump field"
    );
    assert_eq!(form_field(&forms[0], "post[bypass_bump]"), "true");
}

fn mock_config(dir: &TempDir, url: &str) -> PathBuf {
    write_temp_config(
        dir,
        &format!(
            "[[discourse]]\nname = \"mock\"\nbaseurl = \"{url}\"\napikey = \"k\"\napi_username = \"tester\"\n"
        ),
    )
}

fn write_file(dir: &TempDir, name: &str, content: &str) -> PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, content).expect("write temp file");
    path
}

/// Compare the printed plan and recorded writes against the same frozen
/// state. Return the real run's output so callers can check its report
/// without repeating the mutation.
fn assert_dry_run_plan_matches_real_run(
    config_path: &Path,
    recorder: &Mutex<Recorder>,
    dry_run_args: &[&str],
    real_args: &[&str],
    parse_plan: impl Fn(&str) -> BTreeMap<String, String>,
    expected_plan: &BTreeMap<String, String>,
) -> Output {
    assert_dry_run_plan_matches_real_run_with_stdin(
        config_path,
        recorder,
        dry_run_args,
        real_args,
        None,
        parse_plan,
        expected_plan,
    )
}

/// `assert_dry_run_plan_matches_real_run`, feeding the same `stdin` to both
/// phases (for commands such as `webhook create --secret-stdin` that read an
/// input from stdin rather than a file).
fn assert_dry_run_plan_matches_real_run_with_stdin(
    config_path: &Path,
    recorder: &Mutex<Recorder>,
    dry_run_args: &[&str],
    real_args: &[&str],
    stdin: Option<&str>,
    parse_plan: impl Fn(&str) -> BTreeMap<String, String>,
    expected_plan: &BTreeMap<String, String>,
) -> Output {
    let run = |args: &[&str]| match stdin {
        Some(input) => run_dsc_with_stdin(args, config_path, input),
        None => run_dsc(args, config_path),
    };

    // Phase 1: dry-run. Capture the plan; the mock's GET response is frozen
    // (constant regardless of PUT traffic), so phase 2 sees identical state.
    let dry_run_output = run(dry_run_args);
    assert!(
        dry_run_output.status.success(),
        "{}",
        String::from_utf8_lossy(&dry_run_output.stderr)
    );
    assert!(
        recorder.lock().expect("recorder lock").puts.is_empty(),
        "dry-run must issue no writes"
    );
    let planned = parse_plan(&String::from_utf8_lossy(&dry_run_output.stdout));
    assert_eq!(&planned, expected_plan, "unexpected dry-run plan");

    // Phase 2: the real run, against the identical frozen GET response.
    let real_output = run(real_args);
    assert!(
        real_output.status.success(),
        "{}",
        String::from_utf8_lossy(&real_output.stderr)
    );
    let actual: BTreeMap<String, String> = recorder
        .lock()
        .expect("recorder lock")
        .puts
        .iter()
        .cloned()
        .collect();

    // The core R73 assertion: the plan's stated targets and values are
    // exactly the requests the real run made against the same state - not a
    // subset, not a superset, and not merely "the same names with some other
    // value".
    assert_eq!(
        planned, actual,
        "the dry-run plan's stated changes must exactly match the real run's \
         writes against the same frozen server state"
    );
    real_output
}

/// Check the full description and the one request printed in parentheses.
/// Descriptions can contain parentheses, including text that looks like a request.
fn assert_single_request(args: &[&str], description: &str, request: &str, body: &str) -> Output {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let dir = TempDir::new().expect("tempdir");
    let config = mock_config(&dir, &start_mock(Arc::clone(&recorder)));
    let dry_args = [&["--dry-run"][..], args].concat();
    let prefix = format!("[dry-run] mock: would {description} (");
    let output = assert_dry_run_plan_matches_real_run(
        &config,
        &recorder,
        &dry_args,
        args,
        |stdout| {
            let planned = stdout
                .trim_end()
                .strip_prefix(&prefix)
                .and_then(|s| s.strip_suffix(')'))
                .unwrap_or_else(|| panic!("unexpected {dry_args:?} plan: {stdout}"));
            let (method, rest) = planned.split_once(' ').expect("method and path");
            let (path, fields) = rest.split_once(' ').unwrap_or((rest, ""));
            BTreeMap::from([(format!("{method} {path}"), fields.to_string())])
        },
        &BTreeMap::from([(request.to_string(), body.to_string())]),
    );
    assert_eq!(
        recorder.lock().expect("recorder lock").puts.len(),
        1,
        "{args:?} must send exactly one write"
    );
    output
}

/// Both phases must stop at validation or lookup, without a plan or a write.
fn assert_refused_before_write(args: &[&str], reason: &str) {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let dir = TempDir::new().expect("tempdir");
    let config = mock_config(&dir, &start_mock(Arc::clone(&recorder)));
    let dry_args = [&["--dry-run"][..], args].concat();
    for command in [&dry_args[..], args] {
        let output = run_dsc(command, &config);
        assert!(!output.status.success(), "{command:?} must fail");
        assert!(output.stdout.is_empty(), "{command:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(reason), "{command:?}: {stderr}");
        assert!(!stderr.contains("-canary"), "{command:?}: {stderr}");
        assert!(
            recorder.lock().expect("recorder lock").puts.is_empty(),
            "{command:?} must stop before writing"
        );
    }
}

/// Parse `dsc setting push`'s plan output for its `~ name: "from" → "to"`
/// change lines, returning `name -> to` for each. This is the "stated
/// targets and values" half of R73's comparison - deliberately reading the
/// same text a human reviewing `--dry-run` output would read, not an
/// internal data structure, so the test fails if the printed plan and the
/// wire requests ever disagree for any reason, including a future change
/// that splits their current shared code path.
fn parse_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    let mut changes = BTreeMap::new();
    for line in stdout.lines() {
        let Some(rest) = line.trim_start().strip_prefix("~ ") else {
            continue;
        };
        let Some((name, arrow_part)) = rest.split_once(": ") else {
            continue;
        };
        let Some((_from, to)) = arrow_part.split_once(" \u{2192} ") else {
            continue;
        };
        let to = to.trim_matches('"').to_string();
        changes.insert(name.to_string(), to);
    }
    changes
}

#[test]
fn setting_push_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);
    let settings_path = write_file(&dir, "settings.yaml", SETTINGS_FILE);
    let settings_path = settings_path.to_str().expect("utf-8 temp path");

    assert_dry_run_plan_matches_real_run(
        &config_path,
        &recorder,
        &["--dry-run", "setting", "push", "mock", settings_path],
        &["setting", "push", "mock", settings_path],
        parse_planned_changes,
        // setting_b is unchanged and setting_d is unknown on the server, so
        // only setting_a/setting_c should be planned changes.
        &BTreeMap::from([
            ("setting_a".to_string(), "new_a".to_string()),
            ("setting_c".to_string(), "new_c".to_string()),
        ]),
    );
}

/// Parse `dsc theme setting push`'s `  name: from -> to` plan lines into
/// `name -> to`. Same principle as `parse_planned_changes`: read the printed
/// text a reviewer would read, not an internal structure.
fn parse_theme_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    let mut changes = BTreeMap::new();
    for line in stdout.lines() {
        if !line.starts_with("  ") {
            continue;
        }
        let Some((name, change)) = line.trim().split_once(": ") else {
            continue;
        };
        let Some((_from, to)) = change.split_once(" -> ") else {
            continue;
        };
        changes.insert(name.to_string(), to.to_string());
    }
    changes
}

#[test]
fn theme_setting_push_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);
    let file = write_file(&dir, "theme-settings.yaml", THEME_SETTINGS_FILE);
    let file = file.to_str().expect("utf-8 temp path");

    assert_dry_run_plan_matches_real_run(
        &config_path,
        &recorder,
        &["--dry-run", "theme", "setting", "push", "mock", "42", file],
        &["theme", "setting", "push", "mock", "42", file],
        parse_theme_planned_changes,
        // setting_b and header_links match the server (one via a plain
        // value, the other via JSON-list normalisation of spaced vs
        // compact JSON) and setting_d is unknown, so only setting_a/
        // setting_c should be planned changes.
        &BTreeMap::from([
            ("setting_a".to_string(), "new_a".to_string()),
            ("setting_c".to_string(), "new_c".to_string()),
        ]),
    );
}

/// Parse `dsc palette push`'s `  ~ name: "from" -> "to"` plan lines (palette
/// rename and colour edits alike) into `name -> to`.
fn parse_palette_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    let mut changes = BTreeMap::new();
    for line in stdout.lines() {
        let Some(rest) = line.trim_start().strip_prefix("~ ") else {
            continue;
        };
        let Some((name, change)) = rest.split_once(": ") else {
            continue;
        };
        let Some((_from, to)) = change.split_once(" -> ") else {
            continue;
        };
        changes.insert(name.to_string(), to.trim_matches('"').to_string());
    }
    changes
}

#[test]
fn palette_push_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);
    // A real run rewrites the file with a refreshed snapshot, so each phase
    // gets its own identical copy.
    let dry_file = write_file(&dir, "palette-dry.json", PALETTE_FILE);
    let real_file = write_file(&dir, "palette-real.json", PALETTE_FILE);
    let dry_file = dry_file.to_str().expect("utf-8 temp path");
    let real_file = real_file.to_str().expect("utf-8 temp path");

    assert_dry_run_plan_matches_real_run(
        &config_path,
        &recorder,
        &["--dry-run", "palette", "push", "mock", dry_file],
        &["palette", "push", "mock", real_file],
        parse_palette_planned_changes,
        // secondary is unchanged, so only the rename and the two edited
        // colours should be planned.
        &BTreeMap::from([
            ("name".to_string(), "Renamed palette".to_string()),
            ("primary".to_string(), "111111".to_string()),
            ("tertiary".to_string(), "abcdef".to_string()),
        ]),
    );
}

/// Parse `dsc palette push`'s create plan: the `  + create: "name" (N
/// colors)` line into `create -> name` and `colors -> N`, and each
/// `    + color: "hex"` line into `color -> hex`.
fn parse_palette_create_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    let mut changes = BTreeMap::new();
    for line in stdout.lines() {
        let Some(rest) = line.trim_start().strip_prefix("+ ") else {
            continue;
        };
        let Some((name, value)) = rest.split_once(": ") else {
            continue;
        };
        if name == "create" {
            let Some((palette, count)) = value.rsplit_once(" (") else {
                continue;
            };
            let count = count.split_whitespace().next().unwrap_or_default();
            changes.insert("create".to_string(), palette.trim_matches('"').to_string());
            changes.insert("colors".to_string(), count.to_string());
        } else {
            changes.insert(name.to_string(), value.trim_matches('"').to_string());
        }
    }
    changes
}

#[test]
fn palette_push_create_plan_matches_the_real_run_against_the_same_frozen_state() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);
    // The real run rewrites its file with the assigned ID, so each phase
    // gets its own identical copy.
    let dry_path = write_file(&dir, "palette-create-dry.json", PALETTE_CREATE_FILE);
    let real_path = write_file(&dir, "palette-create-real.json", PALETTE_CREATE_FILE);
    let dry_file = dry_path.to_str().expect("utf-8 temp path");
    let real_file = real_path.to_str().expect("utf-8 temp path");

    assert_dry_run_plan_matches_real_run(
        &config_path,
        &recorder,
        &["--dry-run", "palette", "push", "mock", dry_file],
        &["palette", "push", "mock", real_file],
        parse_palette_create_planned_changes,
        &BTreeMap::from([
            ("create".to_string(), "Fresh palette".to_string()),
            ("colors".to_string(), "2".to_string()),
            ("primary".to_string(), "222222".to_string()),
            ("secondary".to_string(), "f0f0f0".to_string()),
        ]),
    );

    // The plan also states the snapshot is rewritten with the assigned ID;
    // the dry-run copy must be untouched and the real one must carry it.
    assert_eq!(
        std::fs::read_to_string(&dry_path).expect("read dry-run file"),
        PALETTE_CREATE_FILE,
        "dry-run must not rewrite the palette file"
    );
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&real_path).expect("read real-run file"))
            .expect("real-run palette file is JSON");
    assert_eq!(written["id"], 23, "real run must record the assigned ID");
}

/// Parse `dsc tag push`'s `  ~ set description: name ("desc")` plan lines
/// into `name -> desc`. Scoped to the description-update path only - tag
/// group create/update/delete have their own
/// differently-shaped plan lines, deliberately not covered here (see the
/// roadmap's R73 entry for what's left).
fn parse_tag_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    let mut changes = BTreeMap::new();
    for line in stdout.lines() {
        let Some(rest) = line.trim_start().strip_prefix("~ set description: ") else {
            continue;
        };
        let Some((name, desc_part)) = rest.split_once(" (") else {
            continue;
        };
        let desc = desc_part
            .trim_end_matches(')')
            .trim_matches('"')
            .to_string();
        changes.insert(name.to_string(), desc);
    }
    changes
}

#[test]
fn tag_push_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);
    let file = write_file(&dir, "tags.yaml", TAG_FILE);
    let file = file.to_str().expect("utf-8 temp path");

    assert_dry_run_plan_matches_real_run(
        &config_path,
        &recorder,
        &["--dry-run", "tag", "push", "mock", file],
        &["tag", "push", "mock", file],
        parse_tag_planned_changes,
        // tag_b already matches the server, so only tag_a's description
        // should be planned.
        &BTreeMap::from([("tag_a".to_string(), "new description".to_string())]),
    );
}

/// Frozen server tag groups: `colours` exists with a stale tag set (planned
/// update), `sizes` is absent (planned create), `shapes` already matches the
/// file (planned no-op).
const SERVER_TAG_GROUPS_RECONCILE_JSON: &str = r#"{"tag_groups":[
    {"id":5,"name":"colours","tag_names":["red","blue"]},
    {"id":6,"name":"shapes","tag_names":["circle"]}
]}"#;

/// Taxonomy file for the group-reconciliation test. Every file tag lives in a
/// group, so nothing is `groupless_missing` and the real run exits cleanly.
const TAG_GROUP_FILE: &str = r#"version: 1
complete: true
tag_groups:
  - name: colours
    tags: [red, green]
  - name: sizes
    tags: [small, large]
  - name: shapes
    tags: [circle]
"#;

/// Parse `dsc tag push`'s `+ create group:` / `~ update group:` plan lines
/// into `group -> "tag, tag"`, matching the recorded group payloads.
fn parse_tag_group_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    let mut changes = BTreeMap::new();
    for line in stdout.lines() {
        let line = line.trim_start();
        let Some(rest) = line
            .strip_prefix("+ create group: ")
            .or_else(|| line.strip_prefix("~ update group: "))
        else {
            continue;
        };
        let Some((name, tags_part)) = rest.split_once(" (tags: [") else {
            continue;
        };
        let tags = tags_part.trim_end_matches(')').trim_end_matches(']');
        changes.insert(name.to_string(), tags.to_string());
    }
    changes
}

#[test]
fn tag_push_refuses_truncation_and_unusable_limits_before_writes() {
    for (name, invalid_limit) in [
        ("abcdefghijabcdefghijone", false),
        ("ééééééééééééééééééééé", false),
        ("short", true),
    ] {
        let recorder = Arc::new(Mutex::new(Recorder {
            invalid_limit,
            ..Recorder::default()
        }));
        let dir = TempDir::new().unwrap();
        let config = mock_config(&dir, &start_mock(Arc::clone(&recorder)));
        let file = write_file(&dir, "tags.yaml", &TAG_GROUP_FILE.replace("green", name));
        for flag in ["--dry-run", "--yes"] {
            let out = run_dsc(
                &["tag", "push", "mock", file.to_str().unwrap(), flag],
                &config,
            );
            assert!(!out.status.success(), "{out:?}");
            assert!(
                String::from_utf8_lossy(&out.stderr).contains("max_tag_length"),
                "{out:?}"
            );
            assert!(recorder.lock().unwrap().puts.is_empty());
        }
    }
}

#[test]
fn tag_push_verifies_group_members_before_success_or_prune() {
    for existing in [true, false] {
        let recorder = Arc::new(Mutex::new(Recorder {
            tag_groups_json: existing.then(|| SERVER_TAG_GROUPS_RECONCILE_JSON.to_string()),
            drop_group_writes: true,
            ..Recorder::default()
        }));
        let dir = TempDir::new().unwrap();
        let config = mock_config(&dir, &start_mock(Arc::clone(&recorder)));
        let file = write_file(
            &dir,
            "tags.yaml",
            "version: 1\ncomplete: true\ntag_groups:\n  - name: colours\n    tags: [red, éééééééééééééééééééé]\n",
        );
        let out = run_dsc(
            &[
                "tag",
                "push",
                "mock",
                file.to_str().unwrap(),
                "--prune",
                "--yes",
            ],
            &config,
        );
        assert!(!out.status.success(), "{out:?}");
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("verify tag group 'colours'"),
            "{out:?}"
        );
        assert!(out.stdout.is_empty(), "{out:?}");
        assert_eq!(recorder.lock().unwrap().puts.len(), 1);
    }
}

#[test]
fn tag_push_group_plan_matches_the_real_run_against_the_same_frozen_state() {
    let recorder = Arc::new(Mutex::new(Recorder {
        tag_groups_json: Some(SERVER_TAG_GROUPS_RECONCILE_JSON.to_string()),
        ..Recorder::default()
    }));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);
    let file = write_file(&dir, "tag-groups.yaml", TAG_GROUP_FILE);
    let file = file.to_str().expect("utf-8 temp path");

    assert_dry_run_plan_matches_real_run(
        &config_path,
        &recorder,
        &["--dry-run", "tag", "push", "mock", file],
        &["tag", "push", "mock", file],
        parse_tag_group_planned_changes,
        // `shapes` matches the server, so only the update and the create.
        &BTreeMap::from([
            ("colours".to_string(), "red, green".to_string()),
            ("sizes".to_string(), "small, large".to_string()),
        ]),
    );
}

/// Server tags for the creation-via-group test: `red`, `blue` and `circle`
/// already exist, so only the file tags absent from here (`green`, `small`,
/// `large`) can be planned as created.
const SERVER_TAGS_VIA_GROUP_JSON: &str = r#"{"tags":[
    {"id":1,"text":"red"},
    {"id":2,"text":"blue"},
    {"id":3,"text":"circle"}
]}"#;

#[test]
fn tag_push_creation_via_group_plan_matches_the_real_run_against_the_same_frozen_state() {
    let recorder = Arc::new(Mutex::new(Recorder {
        tags_json: Some(SERVER_TAGS_VIA_GROUP_JSON.to_string()),
        tag_groups_json: Some(SERVER_TAG_GROUPS_RECONCILE_JSON.to_string()),
        ..Recorder::default()
    }));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);
    let file = write_file(&dir, "tag-groups.yaml", TAG_GROUP_FILE);
    let file = file.to_str().expect("utf-8 temp path");

    let dry_run_output = run_dsc(&["--dry-run", "tag", "push", "mock", file], &config_path);
    assert!(
        dry_run_output.status.success(),
        "{}",
        String::from_utf8_lossy(&dry_run_output.stderr)
    );
    assert!(
        recorder.lock().expect("recorder lock").puts.is_empty(),
        "dry-run must issue zero requests"
    );
    let planned: BTreeSet<String> = String::from_utf8_lossy(&dry_run_output.stdout)
        .lines()
        .filter_map(|l| l.trim_start().strip_prefix("+ create tag: "))
        .filter_map(|rest| rest.split_once(" (via its tag group)"))
        .map(|(name, _)| name.to_string())
        .collect();
    assert_eq!(
        planned,
        ["green", "large", "small"].map(String::from).into(),
        "unexpected dry-run tag-creation plan"
    );

    let real_output = run_dsc(&["tag", "push", "mock", file], &config_path);
    assert!(
        real_output.status.success(),
        "{}",
        String::from_utf8_lossy(&real_output.stderr)
    );
    // The only way Discourse materialises a tag is a group payload naming
    // it, so the tags the real run creates are those in a POSTed/PUT group
    // that the frozen server did not already have.
    let existing: BTreeSet<&str> = ["red", "blue", "circle"].into();
    let created: BTreeSet<String> = recorder
        .lock()
        .expect("recorder lock")
        .puts
        .iter()
        .flat_map(|(_group, tags)| tags.split(", "))
        .filter(|t| !t.is_empty() && !existing.contains(t))
        .map(String::from)
        .collect();
    assert_eq!(
        planned, created,
        "the plan's `+ create tag` lines must exactly match the new tags \
         carried by the real run's tag group requests"
    );
}

/// Frozen server state for the `--prune` test: `tag_old` is in no desired
/// group and not in the file (planned tag delete); group `stale` (id 6) is
/// absent from the file (planned group delete); group `keep` matches.
const SERVER_TAGS_PRUNE_JSON: &str = r#"{"tags":[
    {"id":1,"text":"tag_a"},
    {"id":2,"text":"tag_old"}
]}"#;

const SERVER_TAG_GROUPS_PRUNE_JSON: &str = r#"{"tag_groups":[
    {"id":5,"name":"keep","tag_names":["tag_a"]},
    {"id":6,"name":"stale","tag_names":["tag_old"]}
]}"#;

const TAG_PRUNE_FILE: &str = r#"version: 1
complete: true
tag_groups:
  - name: keep
    tags: [tag_a]
"#;

/// Parse `dsc tag push --prune`'s `- delete tag:` / `- delete group:` plan
/// lines into `delete tag <name>` / `delete group <name>` keys with empty
/// values, matching what the mock records for the DELETE requests.
fn parse_tag_prune_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    let mut changes = BTreeMap::new();
    for line in stdout.lines() {
        let line = line.trim_start();
        if let Some(name) = line.strip_prefix("- delete tag: ") {
            changes.insert(format!("delete tag {name}"), String::new());
        } else if let Some(name) = line.strip_prefix("- delete group: ") {
            changes.insert(format!("delete group {name}"), String::new());
        }
    }
    changes
}

#[test]
fn tag_push_prune_plan_matches_the_real_run_against_the_same_frozen_state() {
    let recorder = Arc::new(Mutex::new(Recorder {
        tags_json: Some(SERVER_TAGS_PRUNE_JSON.to_string()),
        tag_groups_json: Some(SERVER_TAG_GROUPS_PRUNE_JSON.to_string()),
        ..Recorder::default()
    }));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);
    let file = write_file(&dir, "tag-prune.yaml", TAG_PRUNE_FILE);
    let file = file.to_str().expect("utf-8 temp path");

    assert_dry_run_plan_matches_real_run(
        &config_path,
        &recorder,
        &["--dry-run", "tag", "push", "mock", file, "--prune"],
        &["tag", "push", "mock", file, "--prune", "--yes"],
        parse_tag_prune_planned_changes,
        &BTreeMap::from([
            ("delete tag tag_old".to_string(), String::new()),
            ("delete group stale".to_string(), String::new()),
        ]),
    );
}

/// Parse `dsc category push`'s plan lines into `target -> byte length`:
/// `~ file → topic N (B bytes)` becomes `topic N -> B`, and
/// `+ file → new topic "T" (B bytes)` becomes `new "T" -> B`. `=` lines are
/// planned no-ops and are intentionally not collected.
fn parse_category_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    let mut changes = BTreeMap::new();
    for line in stdout.lines() {
        let line = line.trim_start();
        let Some((_file, rest)) = line
            .strip_prefix("~ ")
            .or_else(|| line.strip_prefix("+ "))
            .and_then(|r| r.split_once(" \u{2192} "))
        else {
            continue;
        };
        let Some((target, bytes)) = rest.rsplit_once(" (") else {
            continue;
        };
        let bytes = bytes.trim_end_matches(" bytes)");
        let target = match target.strip_prefix("new topic ") {
            Some(title) => format!("new {title}"),
            None => target.to_string(),
        };
        changes.insert(target, bytes.to_string());
    }
    changes
}

#[test]
fn category_push_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);
    let docs = dir.path().join("docs");
    std::fs::create_dir(&docs).expect("create docs dir");
    // alpha differs from the remote OP (update), beta matches it (no-op),
    // gamma has no remote topic (create, titled from its `# ` heading).
    std::fs::write(docs.join("alpha.md"), "new alpha body, caf\u{e9}\n").expect("write alpha");
    std::fs::write(docs.join("beta.md"), "same beta body\n").expect("write beta");
    std::fs::write(docs.join("gamma.md"), "# Gamma\n\nbrand new\n").expect("write gamma");
    let docs = docs.to_str().expect("utf-8 temp path");

    let alpha_len = "new alpha body, caf\u{e9}\n".len().to_string();
    let gamma_len = "# Gamma\n\nbrand new\n".len().to_string();

    assert_dry_run_plan_matches_real_run(
        &config_path,
        &recorder,
        &[
            "--dry-run",
            "category",
            "push",
            "mock",
            "7",
            docs,
            "--no-bump",
        ],
        &["category", "push", "mock", "7", docs, "--no-bump"],
        parse_category_planned_changes,
        &BTreeMap::from([
            ("topic 101".to_string(), alpha_len),
            ("new \"Gamma\"".to_string(), gamma_len),
        ]),
    );
    assert_supported_no_bump_form(&recorder);
}

/// Parse `dsc topic push`'s single plan line,
/// `[dry-run] mock: would replace OP of topic N (post id P) with B bytes from F`,
/// into `topic N -> B` - the same key the mock records for the real run's
/// `PUT /posts/1001.json` (post 1001 is topic 101's OP in the fixture).
fn parse_topic_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    let mut changes = BTreeMap::new();
    for line in stdout.lines() {
        let Some((_, rest)) = line.split_once("would replace OP of topic ") else {
            continue;
        };
        let Some((topic, rest)) = rest.split_once(" (post id ") else {
            continue;
        };
        let Some((_, rest)) = rest.split_once(") with ") else {
            continue;
        };
        let Some((bytes, _file)) = rest.split_once(" bytes from ") else {
            continue;
        };
        changes.insert(format!("topic {topic}"), bytes.to_string());
    }
    changes
}

#[test]
fn full_thread_archive_cannot_replace_a_post_or_be_overwritten_by_sync() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let dir = TempDir::new().unwrap();
    let config = mock_config(&dir, &start_mock(Arc::clone(&recorder)));
    let docs = dir.path().join("docs");
    std::fs::create_dir(&docs).unwrap();
    // An earlier pending change must not be applied before the archive is found.
    std::fs::write(docs.join("alpha.md"), "ordinary edit").unwrap();
    let archive = docs.join("thread.md");
    let text = "\u{feff}---\r\ntitle: Alpha\r\ntopic_id: 101\r\nurl: https://example.org/t/alpha/101\r\nposts_count: 1\r\npulled_at: 2026-04-01T12:00:00Z\r\n---\r\n\r\n## Post 1 · alice · 2026-04-01\r\n\r\nprivate content\r\n";
    std::fs::write(&archive, text).unwrap();
    let file = archive.to_str().unwrap();
    let folder = docs.to_str().unwrap();
    for args in [
        vec!["topic", "push", "mock", "101", file],
        vec!["post", "push", "mock", "2002", file],
        vec!["category", "push", "mock", "7", folder],
        vec!["topic", "sync", "mock", "101", file, "--yes"],
    ] {
        for preview in [false, true] {
            if preview && args[1] == "sync" {
                // Sync refuses dry-run at dispatch.
                continue;
            }
            let mut cmd = args.clone();
            if preview {
                cmd.insert(0, "--dry-run");
            }
            let out = run_dsc(&cmd, &config);
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(
                !out.status.success() && err.contains("full-thread archive"),
                "{cmd:?}: {out:?}"
            );
            assert!(!err.contains("private content"));
            assert!(recorder.lock().unwrap().puts.is_empty());
            assert_eq!(std::fs::read_to_string(&archive).unwrap(), text);
        }
    }
}

#[test]
fn topic_push_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);
    // Local-only front matter must be stripped before both the planned byte
    // count and the real PUT; the multi-byte body checks bytes, not chars.
    let body = "new alpha body, caf\u{e9}\n";
    let file = write_file(
        &dir,
        "alpha.md",
        &format!("---\ntitle: Alpha\ntopic_id: 101\n---\n{body}"),
    );
    let file = file.to_str().expect("utf-8 temp path");

    assert_dry_run_plan_matches_real_run(
        &config_path,
        &recorder,
        &[
            "--dry-run",
            "topic",
            "push",
            "mock",
            "101",
            file,
            "--no-bump",
        ],
        &["topic", "push", "mock", "101", file, "--no-bump"],
        parse_topic_planned_changes,
        &BTreeMap::from([("topic 101".to_string(), body.len().to_string())]),
    );
    assert_supported_no_bump_form(&recorder);
}

/// Parse `dsc post push`'s single plan line,
/// `[dry-run] mock: would replace post P with B bytes`, into `post P -> B` -
/// the same key the mock records for the real run's `PUT /posts/P.json`.
fn parse_post_push_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    let mut changes = BTreeMap::new();
    for line in stdout.lines() {
        let Some((_, rest)) = line.split_once("would replace post ") else {
            continue;
        };
        let Some((post, rest)) = rest.split_once(" with ") else {
            continue;
        };
        let Some(bytes) = rest.strip_suffix(" bytes") else {
            continue;
        };
        changes.insert(format!("post {post}"), bytes.to_string());
    }
    changes
}

#[test]
fn post_push_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);
    // Multi-byte body so the planned count must be bytes, not chars.
    let body = "edited reply, na\u{ef}ve r\u{e9}sum\u{e9}\n";
    let file = write_file(&dir, "reply.md", body);
    let file = file.to_str().expect("utf-8 temp path");

    assert_dry_run_plan_matches_real_run(
        &config_path,
        &recorder,
        &["--dry-run", "post", "push", "mock", "2002", file],
        &["post", "push", "mock", "2002", file],
        parse_post_push_planned_changes,
        &BTreeMap::from([("post 2002".to_string(), body.len().to_string())]),
    );
}

/// Parse `dsc post move`'s single plan line,
/// `[dry-run] mock: would move post P from topic S to topic D`, into
/// `move post P from topic S -> topic D` - the same key/value the mock
/// records from the real run's `POST /t/S/move-posts.json` form body.
fn parse_post_move_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    let mut changes = BTreeMap::new();
    for line in stdout.lines() {
        let Some((_, rest)) = line.split_once("would move post ") else {
            continue;
        };
        let Some((from, dest)) = rest.rsplit_once(" to topic ") else {
            continue;
        };
        changes.insert(format!("move post {from}"), format!("topic {dest}"));
    }
    changes
}

#[test]
fn post_move_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);

    assert_dry_run_plan_matches_real_run(
        &config_path,
        &recorder,
        &[
            "--dry-run",
            "post",
            "move",
            "mock",
            "3003",
            "--to-topic",
            "555",
        ],
        &["post", "move", "mock", "3003", "--to-topic", "555"],
        parse_post_move_planned_changes,
        &BTreeMap::from([(
            "move post 3003 from topic 101".to_string(),
            "topic 555".to_string(),
        )]),
    );
}

/// Parse `dsc category def push`'s plan for its `+ create: <name>` and
/// `~ update: <name> (<fields>)` lines, returning `create <name> -> ""` and
/// `update <name> -> sorted fields`. `= unchanged:` lines are deliberately
/// not collected, so an unchanged category that the real run still PUTs
/// would surface as an extra entry on the real side.
fn parse_category_def_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    let mut changes = BTreeMap::new();
    for line in stdout.lines() {
        let line = line.trim_start();
        if let Some(name) = line.strip_prefix("+ create: ") {
            changes.insert(format!("create {name}"), String::new());
        } else if let Some(rest) = line.strip_prefix("~ update: ")
            && let Some((name, fields)) = rest.split_once(" (")
        {
            let mut fields: Vec<&str> = fields.trim_end_matches(')').split(", ").collect();
            fields.sort_unstable();
            changes.insert(format!("update {name}"), fields.join(", "));
        }
    }
    changes
}

#[test]
fn category_def_push_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);
    let file = write_file(&dir, "categories.yaml", CATEGORY_DEFS_FILE);
    let file = file.to_str().expect("UTF-8 path");

    assert_dry_run_plan_matches_real_run(
        &config_path,
        &recorder,
        &["--dry-run", "category", "def", "push", "mock", file],
        &["category", "def", "push", "mock", file],
        parse_category_def_planned_changes,
        &BTreeMap::from([
            ("create Fresh".to_string(), String::new()),
            ("update General".to_string(), "color, position".to_string()),
        ]),
    );
}

/// Parse `dsc theme field push`'s `[dry-run] <forum>: would <verb> theme <id>
/// field <spec> (<old> -> <new> bytes)` line into
/// `<verb> theme <id> field <spec> -> <new>`.
fn parse_theme_field_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    let mut changes = BTreeMap::new();
    for line in stdout.lines() {
        let Some((_, rest)) = line.split_once(": would ") else {
            continue;
        };
        let Some((target, sizes)) = rest.split_once(" (") else {
            continue;
        };
        let Some(new_bytes) = sizes
            .strip_suffix(" bytes)")
            .and_then(|s| s.split_once(" -> "))
            .map(|(_, new)| new)
        else {
            continue;
        };
        changes.insert(target.to_string(), new_bytes.to_string());
    }
    changes
}

#[test]
fn theme_field_push_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    // Each run pushes one field, so cover the update, create and unchanged
    // paths as separate frozen-state comparisons. The update body is
    // multi-byte, so the planned size must be bytes, not chars.
    /// `(field spec, pushed file content, expected plan entries)`.
    type Case<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);
    let cases: &[Case] = &[
        (
            "common/scss",
            "a { content: \"\u{e9}\u{2014}\u{1f600}\"; }\n",
            &[("update theme 43 field common/scss", "28")],
        ),
        (
            "common/header",
            "<div class=\"banner\">hi</div>\n",
            &[("create theme 43 field common/header", "29")],
        ),
        ("desktop/scss", "same", &[]),
    ];
    for (spec, content, expected) in cases {
        let recorder = Arc::new(Mutex::new(Recorder::default()));
        let url = start_mock(Arc::clone(&recorder));
        let dir = TempDir::new().expect("tempdir");
        let config_path = mock_config(&dir, &url);
        let file = write_file(&dir, "field.txt", content);
        let file = file.to_str().expect("UTF-8 path");

        assert_dry_run_plan_matches_real_run(
            &config_path,
            &recorder,
            &[
                "--dry-run",
                "theme",
                "field",
                "push",
                "mock",
                "43",
                spec,
                file,
            ],
            &["theme", "field", "push", "mock", "43", spec, file, "--yes"],
            parse_theme_field_planned_changes,
            &expected
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        );
    }
}

/// Parse `dsc user-field push`'s plan - a `+ create: "<name>"` line followed
/// by indented `  <key>: <value>` lines and an optional `  options:` list of
/// `    - "<option>"` lines - into `<name> <key> -> value`, with JSON-quoted
/// strings decoded and the option list rendered as a JSON array, matching
/// how the mock records the real run's POST body.
fn parse_user_field_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    fn decode(s: &str) -> String {
        serde_json::from_str::<String>(s).unwrap_or_else(|_| s.to_string())
    }
    fn flush(
        current: Option<&String>,
        options: &mut Option<Vec<String>>,
        changes: &mut BTreeMap<String, String>,
    ) {
        if let (Some(name), Some(list)) = (current, options.take()) {
            changes.insert(
                format!("{name} options"),
                serde_json::to_string(&list).expect("options JSON"),
            );
        }
    }
    let mut changes = BTreeMap::new();
    let mut current: Option<String> = None;
    let mut options: Option<Vec<String>> = None;
    for line in stdout.lines() {
        if let Some(name) = line.strip_prefix("+ create: ") {
            flush(current.as_ref(), &mut options, &mut changes);
            let name = decode(name);
            changes.insert(format!("{name} name"), name.clone());
            current = Some(name);
        } else if let Some(option) = line.strip_prefix("    - ") {
            if let Some(list) = options.as_mut() {
                list.push(decode(option));
            }
        } else if let (Some(rest), Some(name)) = (line.strip_prefix("  "), current.as_ref()) {
            if rest == "options:" {
                options = Some(Vec::new());
            } else if let Some((key, value)) = rest.split_once(": ") {
                let value = if key == "description" {
                    decode(value)
                } else {
                    value.to_string()
                };
                changes.insert(format!("{name} {key}"), value);
            }
        } else {
            flush(current.as_ref(), &mut options, &mut changes);
            current = None;
        }
    }
    flush(current.as_ref(), &mut options, &mut changes);
    changes
}

#[test]
fn user_field_push_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);
    let file = write_file(
        &dir,
        "user-fields.yaml",
        &USER_FIELDS_FILE.replace("{source}", &url),
    );
    let file = file.to_str().expect("UTF-8 path");

    let options =
        serde_json::to_string(&["Zebra", "Alpha", "Café \"quoted\""]).expect("options JSON");
    let expected: BTreeMap<String, String> = [
        ("Movements name", "Movements"),
        (
            "Movements description",
            "Which \"movements\" é— do you work with?",
        ),
        ("Movements field_type", "multiselect"),
        ("Movements editable", "true"),
        ("Movements requirement", "on_signup"),
        ("Movements show_on_profile", "false"),
        ("Movements show_on_signup", "true"),
        ("Movements show_on_user_card", "false"),
        ("Movements searchable", "true"),
        ("Movements options", options.as_str()),
        ("Pronouns name", "Pronouns"),
        ("Pronouns description", "How should we refer to you?"),
        ("Pronouns field_type", "text"),
        ("Pronouns editable", "false"),
        ("Pronouns requirement", "optional"),
        ("Pronouns show_on_profile", "true"),
        ("Pronouns show_on_signup", "false"),
        ("Pronouns show_on_user_card", "true"),
        ("Pronouns searchable", "false"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();

    assert_dry_run_plan_matches_real_run(
        &config_path,
        &recorder,
        &["--dry-run", "user-field", "push", "mock", file],
        &["user-field", "push", "mock", file],
        parse_user_field_planned_changes,
        &expected,
    );
}

/// Parse `dsc theme push`'s plan: an indented `  <METHOD> <path>` request
/// line followed by `    <key>: <value>` lines, into `<request> <key> ->
/// value`, matching how the mock records each real request body.
fn parse_theme_push_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    let mut changes = BTreeMap::new();
    let mut request: Option<&str> = None;
    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix("    ") {
            if let (Some(request), Some((key, value))) = (request, rest.split_once(": ")) {
                changes.insert(format!("{request} {key}"), value.to_string());
            }
        } else if let Some(rest) = line.strip_prefix("  ") {
            request = Some(rest);
        } else {
            request = None;
        }
    }
    changes
}

#[test]
fn theme_push_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    /// `(file content, theme ID argument, expected plan entries)`.
    type Case<'a> = (&'a str, Option<&'a str>, &'a [(&'a str, &'a str)]);
    let cases: &[Case] = &[
        (
            THEME_PUSH_UPDATE_FILE,
            Some("44"),
            &[
                ("PUT /admin/themes/44.json name", "\"Renamed é theme\""),
                ("PUT /admin/themes/44.json enabled", "false"),
                ("PUT /admin/themes/44.json user_selectable", "true"),
                ("PUT /admin/themes/44.json component", "false"),
                ("PUT /admin/themes/44.json color_scheme_id", "3"),
                ("PUT /admin/themes/44.json dark_color_scheme_id", "null"),
                (
                    "PUT /admin/themes/44.json theme_field common/scss",
                    "23 bytes",
                ),
                (
                    "PUT /admin/themes/44.json theme_field common/logo",
                    "no value",
                ),
            ],
        ),
        (
            THEME_PUSH_CREATE_FILE,
            None,
            &[
                ("POST /admin/themes.json name", "\"Fresh theme\""),
                ("POST /admin/themes.json component", "false"),
                ("POST /admin/themes.json color_scheme_id", "3"),
                ("POST /admin/themes.json dark_color_scheme_id", "5"),
                (
                    "POST /admin/themes.json theme_field desktop/header",
                    "9 bytes",
                ),
                (
                    "then PUT /admin/themes/<new id>.json dark_color_scheme_id",
                    "5",
                ),
            ],
        ),
    ];
    for (content, theme_id, expected) in cases {
        let recorder = Arc::new(Mutex::new(Recorder::default()));
        let url = start_mock(Arc::clone(&recorder));
        let dir = TempDir::new().expect("tempdir");
        let config_path = mock_config(&dir, &url);
        let file = write_file(&dir, "theme.json", content);
        let file = file.to_str().expect("UTF-8 path");

        let mut dry_run_args = vec!["--dry-run", "theme", "push", "mock", file];
        let mut real_args = vec!["theme", "push", "mock", file];
        if let Some(id) = theme_id {
            dry_run_args.push(id);
            real_args.extend([*id, "--yes"]);
        }
        assert_dry_run_plan_matches_real_run(
            &config_path,
            &recorder,
            &dry_run_args,
            &real_args,
            parse_theme_push_planned_changes,
            &expected
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect(),
        );
    }
}

/// Parse `dsc emoji delete`'s `[dry-run] <forum>: would delete emoji <name>
/// (...)` lines into `DELETE emoji <name> -> deleted`, matching how the mock
/// records each real `DELETE /admin/config/emoji/:name.json`.
fn parse_emoji_delete_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    stdout
        .lines()
        .filter_map(|line| line.split_once(": would delete emoji "))
        .filter_map(|(_, rest)| rest.split_whitespace().next())
        .map(|name| (format!("DELETE emoji {name}"), "deleted".to_string()))
        .collect()
}

#[test]
fn emoji_delete_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);

    // Requested in the operator's own casing, with `shipit` named twice: the
    // plan must resolve each to the server's spelling exactly once, and
    // `keep_me` (not requested) must be neither planned nor deleted.
    let names = ["partytime", "shipit", "SHIPIT"];
    let mut dry_run_args = vec!["--dry-run", "emoji", "delete", "mock"];
    dry_run_args.extend(names);
    let mut real_args = vec!["emoji", "delete", "mock"];
    real_args.extend(names);

    assert_dry_run_plan_matches_real_run(
        &config_path,
        &recorder,
        &dry_run_args,
        &real_args,
        parse_emoji_delete_planned_changes,
        &[
            ("DELETE emoji PartyTime".to_string(), "deleted".to_string()),
            ("DELETE emoji shipit".to_string(), "deleted".to_string()),
        ]
        .into_iter()
        .collect(),
    );
    // The shared comparison collects into a map, which would hide a repeated
    // DELETE of the same emoji; the real run must send exactly one per
    // planned line.
    assert_eq!(
        recorder.lock().expect("recorder lock").puts.len(),
        2,
        "the real run must send exactly one DELETE per planned emoji"
    );
}

/// Parse `dsc group destroy`'s `[dry-run] <forum>: would delete group <id>
/// ("<name>") via <METHOD> <path>` line into `<METHOD> <path> -> <name>`,
/// matching how the mock records each real `DELETE /admin/groups/:id.json`.
fn parse_group_destroy_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    stdout
        .lines()
        .filter_map(|line| line.split_once(": would delete group "))
        .filter_map(|(_, rest)| {
            let (_, quoted) = rest.split_once(" (\"")?;
            let (name, via) = quoted.split_once("\") via ")?;
            Some((via.trim().to_string(), name.to_string()))
        })
        .collect()
}

#[test]
fn group_destroy_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);

    // Group 77's numeric detail route 404s, so both phases must take the
    // admin-list + by-name fallback; the plan must still name the group and
    // request a real run then sends.
    assert_dry_run_plan_matches_real_run(
        &config_path,
        &recorder,
        &["--dry-run", "group", "destroy", "mock", "77"],
        &["group", "destroy", "mock", "77"],
        parse_group_destroy_planned_changes,
        &[(
            "DELETE /admin/groups/77.json".to_string(),
            "volunteers".to_string(),
        )]
        .into_iter()
        .collect(),
    );
    assert_eq!(
        recorder.lock().expect("recorder lock").puts.len(),
        1,
        "the real run must send exactly one DELETE for the planned group"
    );
}

#[test]
fn group_destroy_automatic_group_is_refused_identically_by_plan_and_real_run() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);

    // An automatic group must never appear as a planned delete: the dry-run
    // refuses rather than printing a plan a real run would not carry out,
    // and the real run refuses for the same reason without sending anything.
    for args in [
        &["--dry-run", "group", "destroy", "mock", "3"][..],
        &["group", "destroy", "mock", "3"][..],
    ] {
        let output = run_dsc(args, &config_path);
        assert!(!output.status.success(), "{args:?} must refuse");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            parse_group_destroy_planned_changes(&stdout).is_empty(),
            "{args:?} must not print a delete plan: {stdout}"
        );
        assert!(
            stderr.contains("automatic group"),
            "{args:?} must name the refusal reason: {stderr}"
        );
    }
    assert!(
        recorder.lock().expect("recorder lock").puts.is_empty(),
        "an automatic group must never be deleted"
    );
}

/// Parse `dsc topic move`'s `[dry-run] <forum>: would move topic <id> "<title>"
/// from <from> to <to> (PUT <path> <form>)` line into `PUT <path> -> <form>`,
/// matching how the mock records the real run's `PUT /t/:id.json`. The
/// from/to labels are returned separately so the test can check them too.
fn parse_topic_move_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    stdout
        .lines()
        .filter(|line| line.contains(": would move topic "))
        .filter_map(|line| {
            let (_, request) = line.trim_end().rsplit_once(" (PUT ")?;
            let request = request.strip_suffix(')')?;
            let (path, form) = request.split_once(' ')?;
            Some((format!("PUT {path}"), form.to_string()))
        })
        .collect()
}

#[test]
fn topic_move_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);

    // The destination is named by slug, so both phases must resolve `meta`
    // to category 5 from the same listing; the plan's stated request must be
    // exactly the one PUT the real run sends, with no other form field.
    let dry_run = run_dsc(
        &["--dry-run", "topic", "move", "mock", "606", "meta"],
        &config_path,
    );
    let dry_stdout = String::from_utf8_lossy(&dry_run.stdout);
    assert!(
        dry_stdout.contains(r#"from "General" (4) to "Meta" (5)"#),
        "the plan must name the frozen source and resolved destination: {dry_stdout}"
    );
    recorder.lock().expect("recorder lock").puts.clear();

    assert_dry_run_plan_matches_real_run(
        &config_path,
        &recorder,
        &["--dry-run", "topic", "move", "mock", "606", "meta"],
        &["topic", "move", "mock", "606", "meta"],
        parse_topic_move_planned_changes,
        &BTreeMap::from([("PUT /t/606.json".to_string(), "category_id=5".to_string())]),
    );
    assert_eq!(
        recorder.lock().expect("recorder lock").puts.len(),
        1,
        "the real run must send exactly one PUT for the planned move"
    );
}

#[test]
fn topic_move_to_current_category_plans_and_sends_nothing() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);

    // A move to the topic's current category is a no-op in both phases: no
    // planned request line, and the real run sends no PUT.
    for args in [
        &["--dry-run", "topic", "move", "mock", "606", "general"][..],
        &["topic", "move", "mock", "606", "general"][..],
    ] {
        let output = run_dsc(args, &config_path);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            parse_topic_move_planned_changes(&stdout).is_empty(),
            "{args:?} must not plan a move: {stdout}"
        );
        assert!(stdout.contains("no change"), "{args:?}: {stdout}");
    }
    assert!(
        recorder.lock().expect("recorder lock").puts.is_empty(),
        "a move to the current category must send no request"
    );
}

/// Parse `dsc topic close|reopen`'s `[dry-run] <forum>: would <verb> topic
/// <id> "<title>" (PUT <path> <k=v> <k=v>; archived: ...)` line into
/// `PUT <path> -> <k=v&k=v, sorted>`, matching how the mock records the real
/// run's `PUT /t/:id/status.json` form body.
fn parse_topic_status_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    stdout
        .lines()
        .filter(|line| {
            line.contains(": would close topic ") || line.contains(": would reopen topic ")
        })
        .filter_map(|line| {
            let (_, request) = line.trim_end().rsplit_once(" (PUT ")?;
            let (request, _) = request.split_once(';')?;
            let mut parts = request.split_whitespace();
            let path = parts.next()?;
            let mut fields: Vec<&str> = parts.collect();
            fields.sort_unstable();
            Some((format!("PUT {path}"), fields.join("&")))
        })
        .collect()
}

#[test]
fn topic_close_and_reopen_dry_run_plans_match_the_real_runs_against_the_same_frozen_state() {
    for (verb, topic_id, enabled) in [("close", "707", "true"), ("reopen", "708", "false")] {
        let recorder = Arc::new(Mutex::new(Recorder::default()));
        let url = start_mock(Arc::clone(&recorder));
        let dir = TempDir::new().expect("tempdir");
        let config_path = mock_config(&dir, &url);

        // The plan's stated request must be exactly the one PUT the real run
        // sends: the `closed` status only, never `archived` or a timer.
        assert_dry_run_plan_matches_real_run(
            &config_path,
            &recorder,
            &["--dry-run", "topic", verb, "mock", topic_id],
            &["topic", verb, "mock", topic_id],
            parse_topic_status_planned_changes,
            &BTreeMap::from([(
                format!("PUT /t/{topic_id}/status.json"),
                format!("enabled={enabled}&status=closed"),
            )]),
        );
        assert_eq!(
            recorder.lock().expect("recorder lock").puts.len(),
            1,
            "the real `topic {verb}` run must send exactly one PUT"
        );
    }
}

#[test]
fn topic_close_and_reopen_already_in_target_state_plan_and_send_nothing() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);

    // Closing the already-closed topic and reopening the already-open one are
    // no-ops in both phases: no planned request line, and no PUT.
    for args in [
        &["--dry-run", "topic", "close", "mock", "708"][..],
        &["topic", "close", "mock", "708"][..],
        &["--dry-run", "topic", "reopen", "mock", "707"][..],
        &["topic", "reopen", "mock", "707"][..],
    ] {
        let output = run_dsc(args, &config_path);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            parse_topic_status_planned_changes(&stdout).is_empty(),
            "{args:?} must not plan a status change: {stdout}"
        );
        assert!(stdout.contains("no change"), "{args:?}: {stdout}");
    }
    assert!(
        recorder.lock().expect("recorder lock").puts.is_empty(),
        "a topic already in the target state must receive no request"
    );
}

/// Parse `dsc topic tags`'s `[dry-run] <forum>: would set tags on topic <id>:
/// [<from>] → [<to>] (PUT <path> <k=v> <k=v>)` line into
/// `PUT <path> -> <k=v&k=v, in printed order>`, matching how the mock records
/// the real run's `PUT /t/:id.json` form body.
fn parse_topic_tags_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    stdout
        .lines()
        .filter(|line| line.contains(": would set tags on topic "))
        .filter_map(|line| {
            let (_, request) = line.trim_end().rsplit_once(" (PUT ")?;
            let request = request.strip_suffix(')')?;
            let mut parts = request.split(' ');
            let path = parts.next()?;
            let fields: Vec<&str> = parts.collect();
            Some((format!("PUT {path}"), fields.join("&")))
        })
        .collect()
}

#[test]
fn topic_tags_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    // Replacing the list, and clearing it: the clear case sends one empty
    // `tags[]` field rather than no field, which the plan must state too.
    for (tags, expected_form, expected_to) in [
        (
            &["ops", "urgent"][..],
            "tags[]=ops&tags[]=urgent",
            "[ops, urgent]",
        ),
        (&[][..], "tags[]=", "[]"),
    ] {
        let recorder = Arc::new(Mutex::new(Recorder::default()));
        let url = start_mock(Arc::clone(&recorder));
        let dir = TempDir::new().expect("tempdir");
        let config_path = mock_config(&dir, &url);

        let mut dry_args = vec!["--dry-run", "topic", "tags", "mock", "909"];
        dry_args.extend_from_slice(tags);
        let mut real_args = vec!["topic", "tags", "mock", "909"];
        real_args.extend_from_slice(tags);

        let dry_run = run_dsc(&dry_args, &config_path);
        let dry_stdout = String::from_utf8_lossy(&dry_run.stdout);
        assert!(
            dry_stdout.contains(&format!("[bug, ops] → {expected_to}")),
            "the plan must name the frozen current list and the target list: {dry_stdout}"
        );

        assert_dry_run_plan_matches_real_run(
            &config_path,
            &recorder,
            &dry_args,
            &real_args,
            parse_topic_tags_planned_changes,
            &BTreeMap::from([("PUT /t/909.json".to_string(), expected_form.to_string())]),
        );
        assert_eq!(
            recorder.lock().expect("recorder lock").puts.len(),
            1,
            "the real `topic tags {tags:?}` run must send exactly one PUT"
        );
    }
}

/// Parse `dsc topic title`'s `[dry-run] <forum>: would rename topic <id>:
/// "<old>" → "<new>" (PUT <path> title=<new>)` line into
/// `PUT <path> -> title=<new>`, matching how the mock records the real run's
/// decoded `PUT /t/:id.json` form body. The value may hold spaces, so only the
/// path is split off; a second planned field would appear in the remainder
/// separated by a space and fail the comparison.
fn parse_topic_title_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    stdout
        .lines()
        .filter(|line| line.contains(": would rename topic "))
        .filter_map(|line| {
            let (_, request) = line.trim_end().rsplit_once(" (PUT ")?;
            let request = request.strip_suffix(')')?;
            let (path, fields) = request.split_once(' ')?;
            Some((format!("PUT {path}"), fields.to_string()))
        })
        .collect()
}

#[test]
fn topic_title_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    // Spaces, including a leading and a trailing one that neither phase may
    // trim, form-reserved characters (`&`, `=`, `+`, `%`), quotes and a
    // multi-byte character must all reach the wire exactly as planned.
    let title = r#" Café & "ops" = 100% + more "#;
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);

    let dry_args = ["--dry-run", "topic", "title", "mock", "919", title];
    let real_args = ["topic", "title", "mock", "919", title];

    let dry_run = run_dsc(&dry_args, &config_path);
    let dry_stdout = String::from_utf8_lossy(&dry_run.stdout);
    assert!(
        dry_stdout.contains(&format!(
            r#"would rename topic 919: "Old title" → "{title}""#
        )),
        "the plan must name the frozen current title and the target title: {dry_stdout}"
    );
    assert!(
        dry_stdout.contains("would change from /t/old-title/919 to /t/cafe-ops-100-more/919"),
        "the plan must disclose the URL change: {dry_stdout}"
    );

    assert_dry_run_plan_matches_real_run(
        &config_path,
        &recorder,
        &dry_args,
        &real_args,
        parse_topic_title_planned_changes,
        &BTreeMap::from([("PUT /t/919.json".to_string(), format!("title={title}"))]),
    );
    assert_eq!(
        recorder.lock().expect("recorder lock").puts.len(),
        1,
        "the real `topic title` run must send exactly one PUT"
    );
}

#[test]
fn topic_title_to_the_exact_current_title_plans_and_sends_nothing() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);

    // Topic 919 is already titled `Old title`, so renaming it to that title is
    // a no-op in both phases: no planned request line, and no PUT.
    for args in [
        &["--dry-run", "topic", "title", "mock", "919", "Old title"][..],
        &["topic", "title", "mock", "919", "Old title"][..],
    ] {
        let output = run_dsc(args, &config_path);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            parse_topic_title_planned_changes(&stdout).is_empty(),
            "{args:?} must not plan a rename: {stdout}"
        );
        assert!(
            stdout.contains(r#"topic 919 is already titled "Old title"; no change"#),
            "{args:?}: {stdout}"
        );
    }
    assert!(
        recorder.lock().expect("recorder lock").puts.is_empty(),
        "a topic that already has the title must receive no request"
    );

    // Only an exact match is a no-op: changing just the case is a real rename.
    let output = run_dsc(
        &["topic", "title", "mock", "919", "Old Title"],
        &config_path,
    );
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        recorder.lock().expect("recorder lock").puts,
        [("PUT /t/919.json".to_string(), "title=Old Title".to_string())],
        "a case-only rename must still be sent"
    );
}

/// Parse `dsc tag rename`'s `[dry-run] would rename tag '<old>' -> '<new>' on
/// '<forum>' (PUT <path> <json>)` line into `PUT <path> -> <json>`, matching
/// how the mock records the real run's `PUT /tag/:old.json` body.
fn parse_tag_rename_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    stdout
        .lines()
        .filter(|line| line.starts_with("[dry-run] would rename tag "))
        .filter_map(|line| {
            let (_, request) = line.trim_end().split_once(" (PUT ")?;
            let request = request.strip_suffix(')')?;
            let (path, body) = request.split_once(' ')?;
            let body: serde_json::Value = serde_json::from_str(body).ok()?;
            Some((format!("PUT {path}"), body.to_string()))
        })
        .collect()
}

#[test]
fn tag_rename_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);

    // The rename must target the OLD tag's own URL and name only the new
    // slug: the plan's stated request must be exactly the one PUT sent.
    assert_dry_run_plan_matches_real_run(
        &config_path,
        &recorder,
        &["--dry-run", "tag", "rename", "mock", "tag_a", "tag_renamed"],
        &["tag", "rename", "mock", "tag_a", "tag_renamed"],
        parse_tag_rename_planned_changes,
        &BTreeMap::from([(
            "PUT /tag/tag_a.json".to_string(),
            r#"{"tag":{"id":"tag_renamed"}}"#.to_string(),
        )]),
    );
    assert_eq!(
        recorder.lock().expect("recorder lock").puts.len(),
        1,
        "the real `tag rename` run must send exactly one PUT"
    );
}

#[test]
fn tag_rename_onto_an_existing_tag_is_refused_identically_by_plan_and_real_run() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);

    // `tag_b` already exists in the frozen listing, so a rename onto it
    // would merge: both phases must refuse before planning or sending.
    for args in [
        &["--dry-run", "tag", "rename", "mock", "tag_a", "tag_b"][..],
        &["tag", "rename", "mock", "tag_a", "tag_b"][..],
    ] {
        let output = run_dsc(args, &config_path);
        assert!(!output.status.success(), "{args:?} must refuse a merge");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("already exists"), "{args:?}: {stderr}");
        assert!(
            parse_tag_rename_planned_changes(&String::from_utf8_lossy(&output.stdout)).is_empty(),
            "{args:?} must not plan a rename"
        );
    }
    assert!(
        recorder.lock().expect("recorder lock").puts.is_empty(),
        "a rename onto an existing tag must send no request"
    );
}

/// Parse `dsc permalink create|update`'s `[dry-run] <forum>: would
/// create|update permalink ... (<METHOD> <path> <k=v> <k=v> ...)` line into
/// `<METHOD> <path> -> <k=v&k=v, in printed order>`, matching how the mock
/// records the real run's decoded form body.
fn parse_permalink_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    stdout
        .lines()
        .filter(|line| {
            line.contains(": would create permalink ")
                || line.contains(": would update permalink id:")
        })
        .filter_map(|line| {
            let line = line.trim_end().strip_suffix(')')?;
            let (method, request) = [" (POST ", " (PUT "]
                .iter()
                .find_map(|marker| line.rsplit_once(marker).map(|(_, r)| (marker, r)))?;
            let method = method.trim_start_matches(" (").trim_end();
            let mut parts = request.split(' ');
            let path = parts.next()?;
            let fields: Vec<&str> = parts.collect();
            Some((format!("{method} {path}"), fields.join("&")))
        })
        .collect()
}

/// The dry-run and real invocations of `dsc permalink <args>`, in that order.
fn permalink_invocations<'a>(args: &[&'a str]) -> [Vec<&'a str>; 2] {
    let mut dry_run = vec!["--dry-run", "permalink"];
    dry_run.extend_from_slice(args);
    let mut real = vec!["permalink"];
    real.extend_from_slice(args);
    [dry_run, real]
}

#[test]
fn permalink_update_and_create_dry_run_plans_match_the_real_runs_against_the_same_frozen_state() {
    // Update sends the whole row, so the omitted half (target or path) must
    // be filled from the frozen permalink 12 identically in both phases.
    // `tag_a` exists in the frozen tag listing both phases check.
    for (args, request, expected_form) in [
        (
            &["update", "mock", "12", "--to-category", "4"][..],
            "PUT /admin/permalinks/12.json",
            "permalink[url]=t/old-topic/34&permalink[permalink_type]=category&permalink[permalink_type_value]=4",
        ),
        (
            &["update", "mock", "12", "--url", "/t/moved/34"][..],
            "PUT /admin/permalinks/12.json",
            "permalink[url]=t/moved/34&permalink[permalink_type]=external_url&permalink[permalink_type_value]=https://example.test/blog/old-topic/",
        ),
        (
            &[
                "update",
                "mock",
                "12",
                "--url",
                "t/moved/34",
                "--to-tag",
                "tag_a",
            ][..],
            "PUT /admin/permalinks/12.json",
            "permalink[url]=t/moved/34&permalink[permalink_type]=tag&permalink[permalink_type_value]=tag_a",
        ),
        (
            &["create", "mock", "/t/retired/9", "--to-topic", "80"][..],
            "POST /admin/permalinks.json",
            "permalink[url]=t/retired/9&permalink[permalink_type]=topic&permalink[permalink_type_value]=80",
        ),
    ] {
        let recorder = Arc::new(Mutex::new(Recorder::default()));
        let url = start_mock(Arc::clone(&recorder));
        let dir = TempDir::new().expect("tempdir");
        let config_path = mock_config(&dir, &url);

        let [dry_args, real_args] = permalink_invocations(args);
        assert_dry_run_plan_matches_real_run(
            &config_path,
            &recorder,
            &dry_args,
            &real_args,
            parse_permalink_planned_changes,
            &BTreeMap::from([(request.to_string(), expected_form.to_string())]),
        );
        assert_eq!(
            recorder.lock().expect("recorder lock").puts.len(),
            1,
            "the real `permalink {args:?}` run must send exactly one request"
        );
    }
}

#[test]
fn permalink_no_ops_and_conflicts_plan_and_send_nothing() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);

    // Already in the requested state: both phases report it and send nothing.
    for args in [
        &["update", "mock", "12", "--url", "/t/old-topic/34"][..],
        &[
            "create",
            "mock",
            "t/old-topic/34",
            "--to-external-url",
            "https://example.test/blog/old-topic/",
        ][..],
    ] {
        for (full, expected) in permalink_invocations(args)
            .into_iter()
            .zip(["nothing to do", "Unchanged"])
        {
            let output = run_dsc(&full, &config_path);
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success(),
                "{full:?}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                parse_permalink_planned_changes(&stdout).is_empty(),
                "{full:?} must plan no request: {stdout}"
            );
            assert!(stdout.contains(expected), "{full:?}: {stdout}");
        }
    }

    // Moving onto permalink 11's path, or re-pointing permalink 12's path
    // through `create`, is refused before planning or sending by both phases.
    for args in [
        &["update", "mock", "12", "--url", "t/kept/35"][..],
        &["create", "mock", "t/old-topic/34", "--to-topic", "80"][..],
    ] {
        for full in permalink_invocations(args) {
            let output = run_dsc(&full, &config_path);
            assert!(!output.status.success(), "{full:?} must refuse");
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(stderr.contains("already exists"), "{full:?}: {stderr}");
            assert!(
                parse_permalink_planned_changes(&String::from_utf8_lossy(&output.stdout))
                    .is_empty(),
                "{full:?} must not plan a request"
            );
        }
    }
    assert!(
        recorder.lock().expect("recorder lock").puts.is_empty(),
        "no-ops and conflicts must send no mutating request"
    );
}

#[test]
fn permalink_delete_previews_and_reports_the_requested_redirect() {
    for (id, redirect) in [
        ("11", "t/kept/35 -> topic:80 (Kept topic)"),
        (
            "12",
            "t/old-topic/34 -> external_url:https://example.test/blog/old-topic/",
        ),
    ] {
        let permalink = format!("permalink id:{id} {redirect}");
        let output = assert_single_request(
            &["permalink", "delete", "mock", id],
            &format!("delete {permalink}"),
            &format!("DELETE /admin/permalinks/{id}.json"),
            "",
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim_end(),
            format!("Deleted {permalink}")
        );
    }
}

#[test]
fn permalink_delete_and_update_refuse_unknown_ids_in_both_modes() {
    for args in [
        &["permalink", "delete", "mock", "99"][..],
        &["permalink", "update", "mock", "99", "--to-category", "4"],
    ] {
        assert_refused_before_write(args, "permalink not found: 99");
    }
}

/// Parse `dsc upcoming-change enable|disable`'s `[dry-run] <forum>: would
/// <enable|disable> <setting> (value:<v> -> <t>, enabled_for:<scope>) via PUT
/// <path> <k=v> <k=v>` line into `PUT <path> -> <k=v&k=v, in printed order>`,
/// matching how the mock records the real run's toggle form body.
fn parse_upcoming_change_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    stdout
        .lines()
        .filter(|line| line.contains(": would enable ") || line.contains(": would disable "))
        .filter_map(|line| {
            let (_, request) = line.trim_end().rsplit_once(" via PUT ")?;
            let mut parts = request.split(' ');
            let path = parts.next()?;
            let fields: Vec<&str> = parts.collect();
            Some((format!("PUT {path}"), fields.join("&")))
        })
        .collect()
}

#[test]
fn upcoming_change_enable_and_disable_dry_run_plans_match_the_real_runs_against_the_same_frozen_state()
 {
    for (verb, setting, from, to) in [
        ("enable", "enable_generated_llms_txt", "false", "true"),
        (
            "disable",
            "enable_simplified_category_creation",
            "true",
            "false",
        ),
    ] {
        let recorder = Arc::new(Mutex::new(Recorder::default()));
        let url = start_mock(Arc::clone(&recorder));
        let dir = TempDir::new().expect("tempdir");
        let config_path = mock_config(&dir, &url);

        let dry_run = run_dsc(
            &["--dry-run", "upcoming-change", verb, "mock", setting],
            &config_path,
        );
        let dry_stdout = String::from_utf8_lossy(&dry_run.stdout);
        assert!(
            dry_stdout.contains(&format!("(value:{from} -> {to}, enabled_for:everyone)")),
            "the plan must name the frozen current value and the target: {dry_stdout}"
        );

        // The plan's stated request must be exactly the one PUT the real run
        // sends: the setting name and the explicit target state, in wire
        // order, with no relative toggle and no extra field.
        assert_dry_run_plan_matches_real_run(
            &config_path,
            &recorder,
            &["--dry-run", "upcoming-change", verb, "mock", setting],
            &["upcoming-change", verb, "mock", setting],
            parse_upcoming_change_planned_changes,
            &BTreeMap::from([(
                "PUT /admin/config/upcoming-changes/toggle.json".to_string(),
                format!("setting_name={setting}&enabled={to}"),
            )]),
        );
        assert_eq!(
            recorder.lock().expect("recorder lock").puts.len(),
            1,
            "the real `upcoming-change {verb}` run must send exactly one PUT"
        );
    }
}

#[test]
fn upcoming_change_no_op_and_unmet_dependency_refusal_plan_and_send_nothing() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);

    // Already in the target state: a no-op in both phases, with no planned
    // request line and no PUT.
    for args in [
        &[
            "--dry-run",
            "upcoming-change",
            "disable",
            "mock",
            "enable_generated_llms_txt",
        ][..],
        &[
            "upcoming-change",
            "disable",
            "mock",
            "enable_generated_llms_txt",
        ][..],
        &[
            "--dry-run",
            "upcoming-change",
            "enable",
            "mock",
            "enable_simplified_category_creation",
        ][..],
        &[
            "upcoming-change",
            "enable",
            "mock",
            "enable_simplified_category_creation",
        ][..],
    ] {
        let output = run_dsc(args, &config_path);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            parse_upcoming_change_planned_changes(&stdout).is_empty(),
            "{args:?} must not plan a toggle: {stdout}"
        );
        assert!(stdout.contains("no change"), "{args:?}: {stdout}");
    }

    // Unmet dependencies: refused by the dry-run and the real run alike, so a
    // reviewed plan never promises a request the real run would not send.
    for args in [
        &[
            "--dry-run",
            "upcoming-change",
            "enable",
            "mock",
            "enable_experimental_dependent_widget",
        ][..],
        &[
            "upcoming-change",
            "enable",
            "mock",
            "enable_experimental_dependent_widget",
        ][..],
    ] {
        let output = run_dsc(args, &config_path);
        assert!(!output.status.success(), "{args:?} must be refused");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("dependencies are not met"),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            parse_upcoming_change_planned_changes(&String::from_utf8_lossy(&output.stdout))
                .is_empty(),
            "{args:?} must not plan a toggle"
        );
    }
    assert!(
        recorder.lock().expect("recorder lock").puts.is_empty(),
        "a no-op or refused toggle must receive no request"
    );
}

/// Parse `dsc webhook create`'s plan line, `would create webhook for <url>
/// (k:v, k:v, ...)`, into `payload_url -> <url>` plus one entry per
/// parenthesised `k:v` field.
fn parse_webhook_create_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    let mut changes = BTreeMap::new();
    for line in stdout.lines() {
        let Some((_, rest)) = line.split_once("would create webhook for ") else {
            continue;
        };
        let Some((url, fields)) = rest.split_once(" (") else {
            continue;
        };
        changes.insert("payload_url".to_string(), url.to_string());
        for field in fields.trim_end_matches(')').split(", ") {
            if let Some((key, value)) = field.split_once(':') {
                changes.insert(key.to_string(), value.to_string());
            }
        }
    }
    changes
}

#[test]
fn webhook_create_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    // (extra flags, stdin, expected content type, active, verify, secret)
    for (flags, stdin, content_type, active, verify, secret) in [
        (&[][..], None, "json", "true", "true", "omitted"),
        (
            &[
                "--content-type",
                "form",
                "--inactive",
                "--no-verify-certificate",
                "--secret-stdin",
            ][..],
            Some("a-long-signing-secret\r\n"),
            "form",
            "false",
            "false",
            "provided",
        ),
    ] {
        let recorder = Arc::new(Mutex::new(Recorder::default()));
        let url = start_mock(Arc::clone(&recorder));
        let dir = TempDir::new().expect("tempdir");
        let config_path = mock_config(&dir, &url);

        let payload_url = "https://hooks.example.test/discourse/in";
        let mut real_args = vec!["webhook", "create", "mock", payload_url];
        real_args.extend_from_slice(flags);
        let mut dry_run_args = vec!["--dry-run"];
        dry_run_args.extend_from_slice(&real_args);

        // The plan's every stated field - including the event types it
        // derived from the frozen defaults - must be exactly what the one
        // real POST sends, with no unplanned form field.
        let expected = BTreeMap::from([
            ("payload_url".to_string(), payload_url.to_string()),
            ("content_type".to_string(), content_type.to_string()),
            ("wildcard".to_string(), "true".to_string()),
            ("event_types".to_string(), "1,3,5".to_string()),
            ("active".to_string(), active.to_string()),
            ("verify_certificate".to_string(), verify.to_string()),
            ("secret".to_string(), secret.to_string()),
        ]);
        assert_dry_run_plan_matches_real_run_with_stdin(
            &config_path,
            &recorder,
            &dry_run_args,
            &real_args,
            stdin,
            parse_webhook_create_planned_changes,
            &expected,
        );

        let recorder = recorder.lock().expect("recorder lock");
        assert_eq!(
            recorder.puts.len(),
            expected.len(),
            "each planned field must be sent exactly once: {:?}",
            recorder.puts
        );
        // The plan only says a secret is provided; the real run must send
        // the stdin value without its line ending, and none when omitted.
        assert_eq!(
            recorder.webhook_secrets,
            vec![stdin.map(|_| "a-long-signing-secret".to_string())],
            "the real `webhook create` run must send exactly one POST"
        );
    }
}

#[test]
fn webhook_delete_and_ping_preview_and_report_the_requested_webhook() {
    for (id, origin) in [
        ("7", "https://hooks.example.test:8443"),
        ("130", "https://other.example.test"),
    ] {
        let webhook = format!("webhook id:{id} {origin}");
        let output = assert_single_request(
            &["webhook", "delete", "mock", id],
            &format!("delete {webhook}"),
            &format!("DELETE /admin/api/web_hooks/{id}.json"),
            "",
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim_end(),
            format!("Deleted {webhook}")
        );

        let output = assert_single_request(
            &["webhook", "ping", "mock", id],
            &format!("ping {webhook}"),
            &format!("POST /admin/api/web_hooks/{id}/ping.json"),
            "",
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim_end(),
            format!("Pinged {webhook} (test delivery enqueued)")
        );
    }
}

#[test]
fn webhook_delete_and_ping_refuse_unverified_targets_in_both_modes() {
    for (id, reason) in [
        ("99", "webhook not found: 99"),
        ("9", "requested webhook 9, got 7"),
        ("10", "webhook payload URL"),
        ("11", "invalid webhook ID"),
        ("12", "403 Forbidden"),
        ("14", "invalid webhook ID"),
        ("15", "invalid webhook ID"),
        ("16", "webhook payload URL"),
        ("17", "parsing webhook lookup response"),
        ("19", "reading webhook lookup response"),
    ] {
        for verb in ["delete", "ping"] {
            assert_refused_before_write(&["webhook", verb, "mock", id], reason);
        }
    }
}

#[test]
fn webhook_delete_and_ping_never_claim_success_or_show_secrets_on_failure() {
    for (id, reason) in [("13", "403 Forbidden"), ("18", "could not confirm webhook")] {
        for (verb, request) in [
            ("delete", format!("DELETE /admin/api/web_hooks/{id}.json")),
            ("ping", format!("POST /admin/api/web_hooks/{id}/ping.json")),
        ] {
            let recorder = Arc::new(Mutex::new(Recorder::default()));
            let dir = TempDir::new().unwrap();
            let config = mock_config(&dir, &start_mock(Arc::clone(&recorder)));
            let output = run_dsc(&["webhook", verb, "mock", id], &config);
            assert!(
                !output.status.success() && output.stdout.is_empty(),
                "{verb} {id}: {output:?}"
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains(reason) && !stderr.contains("-canary"),
                "{stderr}"
            );
            assert_eq!(recorder.lock().unwrap().puts, [(request, String::new())]);
        }
    }
}

#[test]
fn api_key_create_rejects_a_blank_username_before_it_can_create_a_global_key() {
    for user in ["", " ", "\t", "bob\nname-canary"] {
        assert_refused_before_write(
            &["api-key", "create", "mock", "bot", "--username", user],
            "username",
        );
    }
}

#[test]
fn api_key_revoke_preview_matches_the_real_run() {
    for (id, key, format) in [
        (
            "42",
            r#"api key id:42 "ops (bot)\nsecond line" for alice"#,
            "text",
        ),
        ("43", r#"api key id:43 "fleet" for (all-users)"#, "json"),
    ] {
        let output = assert_single_request(
            &["api-key", "revoke", "mock", id, "--format", format],
            &format!("revoke {key}"),
            &format!("POST /admin/api/keys/{id}/revoke.json"),
            "",
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        if format == "text" {
            assert_eq!(stdout.trim_end(), format!("Revoked {key}"));
        } else {
            let result: serde_json::Value = serde_json::from_str(&stdout).expect("json result");
            assert_eq!(result, serde_json::json!({"id": 43, "action": "revoked"}));
        }
    }
}

#[test]
fn api_key_revoke_of_a_revoked_key_is_a_no_op_in_both_modes() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let dir = TempDir::new().expect("tempdir");
    let config = mock_config(&dir, &start_mock(Arc::clone(&recorder)));
    let key = r#"mock: api key id:44 "old" for system is already revoked; no change"#;
    for (args, expected) in [
        (
            &["--dry-run", "api-key", "revoke", "mock", "44"][..],
            format!("[dry-run] {key}"),
        ),
        (&["api-key", "revoke", "mock", "44"][..], key.to_string()),
    ] {
        let output = run_dsc(args, &config);
        assert!(output.status.success(), "{args:?}: {output:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim_end(), expected);
    }
    for format in ["json", "yaml"] {
        let args = ["api-key", "revoke", "mock", "44", "--format", format];
        let output = run_dsc(&args, &config);
        assert!(output.status.success(), "{args:?}: {output:?}");
        let result: serde_json::Value = match format {
            "json" => serde_json::from_slice(&output.stdout).expect("JSON"),
            _ => serde_yaml::from_slice(&output.stdout).expect("YAML"),
        };
        assert_eq!(result, serde_json::json!({"id":44, "action":"unchanged"}));
    }
    assert!(recorder.lock().expect("recorder lock").puts.is_empty());
}

#[test]
fn api_key_revoke_refuses_unverified_keys_in_both_modes() {
    for (id, reason) in [
        ("99", "api key not found: 99"),
        ("45", "requested api key 45, got 46"),
        ("47", "403 Forbidden"),
        ("49", "parsing api key lookup response"),
        ("50", "revoked_at"),
        ("51", "revoked_at"),
        ("52", "api key"),
        ("53", "username"),
    ] {
        assert_refused_before_write(&["api-key", "revoke", "mock", id], reason);
    }
}

#[test]
fn api_key_revoke_never_claims_an_unrecorded_revocation() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let dir = TempDir::new().expect("tempdir");
    let config = mock_config(&dir, &start_mock(Arc::clone(&recorder)));
    let output = run_dsc(&["api-key", "revoke", "mock", "48"], &config);
    assert!(
        !output.status.success() && output.stdout.is_empty(),
        "{output:?}"
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("api key id:48 is not revoked"),
        "{output:?}"
    );
    assert_eq!(
        recorder.lock().expect("recorder lock").puts,
        [(
            "POST /admin/api/keys/48/revoke.json".to_string(),
            String::new()
        )]
    );
}

/// Parse `dsc group add`'s plan into the shape the mock records the real
/// `PUT /groups/:id/members.json` in: `group` and every form field from the
/// plan's `~ PUT` line, and `count`, the accounts to add plus the addresses
/// to invite from its first line, which must equal the number of addresses
/// Discourse reads from `emails`.
fn parse_group_add_planned_changes(stdout: &str) -> BTreeMap<String, String> {
    let mut changes = BTreeMap::new();
    for line in stdout.lines() {
        if let Some((_, counts)) = line.split_once(": add ") {
            let number = |text: &str| -> usize {
                text.split_whitespace()
                    .next()
                    .and_then(|n| n.parse().ok())
                    .unwrap_or(0)
            };
            let adding = number(counts);
            let inviting = counts
                .split_once(", invite ")
                .map_or(0, |(_, rest)| number(rest));
            changes.insert("count".to_string(), (adding + inviting).to_string());
        }
        let Some(request) = line.strip_prefix("~ PUT /groups/") else {
            continue;
        };
        let Some((group, fields)) = request.split_once("/members.json ") else {
            continue;
        };
        changes.insert("group".to_string(), group.to_string());
        for field in fields.split(' ') {
            if let Some((key, value)) = field.split_once('=') {
                changes.insert(key.to_string(), value.to_string());
            }
        }
    }
    changes
}

#[test]
fn group_add_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    // Comments, blank lines, a non-address line, CRLF endings, mixed case, a
    // case-only duplicate and a multi-byte local part: the plan must list
    // exactly the normalised, deduplicated addresses the real run sends, in
    // the same order, with the same count and notify flag.
    const EMAILS_FILE: &str = "# volunteers to add\r\n\
        Alice@Example.test\r\n\
        \r\n\
        bob@example.test  # from the sign-up sheet\r\n\
        not an address\r\n\
        ALICE@example.TEST\r\n\
        Jürgen@Example.test\r\n";

    // `notify_users` is sent only with --notify: Discourse reads an explicit
    // false as "send no invitation email" too.
    for (flags, notify) in [(&[][..], None), (&["--notify"][..], Some("true"))] {
        let recorder = Arc::new(Mutex::new(Recorder::default()));
        let url = start_mock(Arc::clone(&recorder));
        let dir = TempDir::new().expect("tempdir");
        let config_path = mock_config(&dir, &url);
        let file = write_file(&dir, "emails.txt", EMAILS_FILE);
        let file = file.to_str().expect("utf-8 temp path");

        let mut real_args = vec!["group", "add", "mock", "41", file];
        real_args.extend_from_slice(flags);
        let mut dry_run_args = vec!["--dry-run"];
        dry_run_args.extend_from_slice(&real_args);

        let mut expected = BTreeMap::from([
            ("group".to_string(), "41".to_string()),
            ("count".to_string(), "3".to_string()),
            (
                "emails".to_string(),
                "alice@example.test,bob@example.test,jürgen@example.test".to_string(),
            ),
        ]);
        if let Some(notify) = notify {
            expected.insert("notify_users".to_string(), notify.to_string());
        }
        // Discourse invites an address that has no account, so the plan must
        // say which addresses it will invite rather than add. Checked before
        // the real run, after which the mock reports bob as a member.
        let plan =
            String::from_utf8_lossy(&run_dsc(&dry_run_args, &config_path).stdout).into_owned();
        assert!(
            plan.contains("add to the group:\n  bob@example.test (bob)")
                && plan.contains(
                    "invite by email (no account):\n  alice@example.test\n  jürgen@example.test"
                ),
            "the plan must say who is added and who is invited: {plan}"
        );
        assert_dry_run_plan_matches_real_run(
            &config_path,
            &recorder,
            &dry_run_args,
            &real_args,
            parse_group_add_planned_changes,
            &expected,
        );
        // One request: the group key is recorded once per PUT.
        let recorder = recorder.lock().expect("recorder lock");
        assert_eq!(
            recorder
                .puts
                .iter()
                .filter(|(key, _)| key == "group")
                .count(),
            1,
            "the real `group add` run must send exactly one PUT: {:?}",
            recorder.puts
        );
    }
}

#[test]
fn group_add_and_invite_bulk_refuse_a_line_holding_more_than_one_address() {
    // Discourse splits a group's `emails` value at commas, so a line such as
    // `bob@example.test, carol@example.test` would be planned as one address
    // and added as two. Both commands that read an address list refuse it,
    // under --dry-run and for real, before any request.
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let url = start_mock(Arc::clone(&recorder));
    let dir = TempDir::new().expect("tempdir");
    let config_path = mock_config(&dir, &url);
    let file = write_file(
        &dir,
        "emails.txt",
        "alice@example.test\nbob@example.test, carol@example.test\n",
    );
    let file = file.to_str().expect("utf-8 temp path");

    for args in [
        &["--dry-run", "group", "add", "mock", "41", file][..],
        &["group", "add", "mock", "41", file][..],
        &["--dry-run", "invite", "bulk", "mock", file][..],
        &["invite", "bulk", "mock", file][..],
    ] {
        let output = run_dsc(args, &config_path);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{args:?} must refuse");
        assert!(
            stderr.contains("line 2 holds a comma"),
            "{args:?}: {stderr}"
        );
    }
    assert!(
        recorder.lock().expect("recorder lock").puts.is_empty(),
        "a refused address list must send nothing"
    );
}

#[test]
fn change_owner_previews_match_the_canonical_owner_and_exact_ordered_post_ids() {
    for (args, expected) in [
        (
            &["topic", "change-owner", "mock", "701", "TroubleMaker"][..],
            "post_ids[]=7007",
        ),
        (
            &[
                "topic",
                "change-owner",
                "mock",
                "701",
                "TroubleMaker",
                "--post",
                "7009",
                "--post",
                "7008",
            ],
            "post_ids[]=7009&post_ids[]=7008",
        ),
        (
            &["post", "change-owner", "mock", "7009", "TroubleMaker"],
            "post_ids[]=7009",
        ),
    ] {
        let recorder = Arc::new(Mutex::new(Recorder::default()));
        let dir = TempDir::new().unwrap();
        let config = mock_config(&dir, &start_mock(Arc::clone(&recorder)));
        let dry = [&["-n"][..], args].concat();
        assert_dry_run_plan_matches_real_run(
            &config,
            &recorder,
            &dry,
            args,
            |stdout| {
                let mut request = None;
                let mut ids = Vec::new();
                for line in stdout.lines() {
                    let line = line
                        .strip_prefix("[dry-run] mock: would reassign post ")
                        .expect("ownership preview");
                    let (post, rest) = line.split_once(" in topic ").unwrap();
                    let (topic, authors) = rest.split_once(": ").unwrap();
                    let (previous, owner) = authors.split_once(" → ").unwrap();
                    assert_eq!(
                        previous,
                        match post {
                            "7007" => "author",
                            "7008" => "other",
                            "7009" => "third",
                            _ => panic!("unexpected post {post}"),
                        }
                    );
                    assert_eq!(*request.get_or_insert((topic, owner)), (topic, owner));
                    ids.push(format!("post_ids[]={post}"));
                }
                let (topic, owner) = request.expect("at least one post");
                BTreeMap::from([(
                    format!("POST /t/{topic}/change-owner.json"),
                    format!("topic_id={topic}&username={owner}&{}", ids.join("&")),
                )])
            },
            &BTreeMap::from([(
                "POST /t/701/change-owner.json".to_owned(),
                format!("topic_id=701&username=troublemaker&{expected}"),
            )]),
        );
        assert_eq!(recorder.lock().unwrap().puts.len(), 1);
    }
}

#[test]
fn change_owner_refuses_ambiguous_or_missing_targets_in_both_phases() {
    let recorder = Arc::new(Mutex::new(Recorder::default()));
    let dir = TempDir::new().unwrap();
    let config = mock_config(&dir, &start_mock(Arc::clone(&recorder)));
    for (args, reason) in [
        (
            &["701", "troublemaker", "--post", "7008", "--post", "7008"][..],
            "more than once",
        ),
        (
            &["701", "troublemaker", "--post", "9000"],
            "does not belong",
        ),
        (&["701", "unknown"], "target user"),
        (&["702", "troublemaker"], "opening post"),
    ] {
        for dry in [true, false] {
            let mut command = vec!["topic", "change-owner", "mock"];
            command.extend_from_slice(args);
            if dry {
                command.push("-n");
            }
            let out = run_dsc(&command, &config);
            assert!(!out.status.success(), "{command:?} must fail");
            assert!(
                String::from_utf8_lossy(&out.stderr).contains(reason),
                "{out:?}"
            );
            assert!(out.stdout.is_empty());
            assert!(recorder.lock().unwrap().puts.is_empty());
        }
    }
}

/// The input casing differs from the account Discourse returns.
fn assert_user_request(
    command: &[&str],
    args: &[&str],
    description: &str,
    request: &str,
    body: &str,
) -> Output {
    let args = [&["user"][..], command, &["mock", "TroubleMaker"], args].concat();
    assert_single_request(&args, description, request, body)
}

fn assert_unknown_user_refused(command: &[&str], args: &[&str]) {
    let args = [&["user"][..], command, &["mock", "nobody"], args].concat();
    assert_refused_before_write(&args, "user detail request");
}

#[test]
fn user_suspend_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    // The reason can itself contain the request delimiter, spaces and form punctuation.
    let reason = " Spam & abuse = 100% + more, café (PUT /example) ";
    let until = "2026-12-31T00:00:00Z";
    let flags = ["--until", until, "--reason", reason];
    for (flags, until, reason) in [(&flags[..], until, reason), (&[][..], "forever", "")] {
        let note = if reason.is_empty() { "<none>" } else { reason };
        assert_user_request(
            &["suspend"],
            flags,
            &format!("suspend troublemaker (id:4242) until {until} (reason: {note})"),
            "PUT /admin/users/4242/suspend.json",
            &format!("suspend_until={until} reason={reason}"),
        );
    }
}

#[test]
fn user_suspend_of_an_unknown_user_is_refused_identically_by_plan_and_real_run() {
    assert_unknown_user_refused(&["suspend"], &[]);
}

fn assert_bodyless_user_action(command: &str, flags: &[&str], description: &str, action: &str) {
    assert_user_request(
        &[command],
        flags,
        &format!("{description} troublemaker (id:4242)"),
        &format!("PUT /admin/users/4242/{action}.json"),
        "",
    );
}

#[test]
fn user_unsuspend_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    assert_bodyless_user_action("unsuspend", &[], "unsuspend", "unsuspend");
}

#[test]
fn user_unsuspend_of_an_unknown_user_is_refused_identically_by_plan_and_real_run() {
    assert_unknown_user_refused(&["unsuspend"], &[]);
}

#[test]
fn user_silence_previews_only_the_fields_sent_to_the_resolved_account() {
    let until = "2026-12-31T12:00:00+01:00";
    let reason = " Spam & abuse = 100% + café (PUT /example) ";
    for (flags, fields) in [
        (vec![], String::new()),
        (vec!["--until", until], format!("silenced_till={until}")),
        (vec!["--reason", reason], format!("reason={reason}")),
        (
            vec!["--until", until, "--reason", reason],
            format!("silenced_till={until} reason={reason}"),
        ),
    ] {
        assert_user_request(
            &["silence"],
            &flags,
            "silence troublemaker (id:4242)",
            "PUT /admin/users/4242/silence.json",
            &fields,
        );
    }
}

#[test]
fn user_silence_of_an_unknown_user_is_refused_identically_by_plan_and_real_run() {
    assert_unknown_user_refused(&["silence"], &[]);
}

#[test]
fn user_unsilence_dry_run_plan_matches_the_real_run_against_the_same_frozen_state() {
    assert_bodyless_user_action("unsilence", &[], "unsilence", "unsilence");
}

#[test]
fn user_unsilence_of_an_unknown_user_is_refused_identically_by_plan_and_real_run() {
    assert_unknown_user_refused(&["unsilence"], &[]);
}

#[test]
fn user_promote_and_demote_preview_the_exact_role_request() {
    for (role, grant, revoke) in [
        ("admin", "grant_admin", "revoke_admin"),
        ("moderator", "grant_moderation", "revoke_moderation"),
    ] {
        let flags = ["--role", role];
        assert_bodyless_user_action("promote", &flags, &format!("grant {role} to"), grant);
        assert_bodyless_user_action("demote", &flags, &format!("revoke {role} from"), revoke);
    }
}

#[test]
fn user_promote_and_demote_refuse_unknown_accounts_in_both_modes() {
    for role in ["admin", "moderator"] {
        assert_unknown_user_refused(&["promote"], &["--role", role]);
        assert_unknown_user_refused(&["demote"], &["--role", role]);
    }
}

#[test]
fn user_groups_add_previews_the_exact_membership_request() {
    // Discourse reads `notify_users` on every username add, so both values
    // are previewed and sent explicitly.
    for (args, notify) in [(&["41"][..], "false"), (&["41", "--notify"][..], "true")] {
        assert_user_request(
            &["groups", "add"],
            args,
            "add troublemaker (id:4242) to group 41",
            "PUT /groups/41/members.json",
            &format!("usernames=troublemaker notify_users={notify}"),
        );
    }
}

#[test]
fn user_groups_remove_previews_the_exact_membership_request() {
    assert_user_request(
        &["groups", "remove"],
        &["41"],
        "remove troublemaker (id:4242) from group 41",
        "DELETE /groups/41/members.json?usernames=troublemaker",
        "",
    );
}

#[test]
fn user_groups_add_and_remove_refuse_unknown_accounts_in_both_modes() {
    assert_unknown_user_refused(&["groups", "add"], &["41"]);
    assert_unknown_user_refused(&["groups", "add"], &["41", "--notify"]);
    assert_unknown_user_refused(&["groups", "remove"], &["41"]);
}

#[test]
fn user_email_set_previews_the_exact_request_for_the_resolved_account() {
    let email = "trouble+maker&team=x@example.test";
    let output = assert_user_request(
        &["email-set"],
        &[email],
        "request a primary email change for troublemaker (id:4242)",
        "PUT /u/troublemaker/preferences/email.json",
        &format!("email={email}"),
    );
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        format!("Requested {email} as the primary email for troublemaker (id:4242)\n")
    );
}

#[test]
fn user_email_set_of_an_unknown_user_is_refused_identically_by_plan_and_real_run() {
    assert_unknown_user_refused(&["email-set"], &["new@example.test"]);
}

#[test]
fn invite_send_previews_the_exact_invite_request() {
    // A second apparent plan and terminal controls must stay inside one
    // quoted field. The server must receive the original, unescaped text.
    let message = " Café ☕ & 100% = \"hi\"\\n\n[dry-run] mock: (POST /example)\r\x1b[2K ";
    let all_flags = ["-g", "41", "-g", "17", "-t", "1525", "-m", message];
    for (flags, fields) in [
        (&[][..], ""),
        (&["-m", "Welcome!"][..], r#" custom_message="Welcome!""#),
        (
            &all_flags[..],
            r#" group_ids=41,17 topic_id=1525 custom_message=" Café ☕ & 100% = \"hi\"\\n\n[dry-run] mock: (POST /example)\r\u{1b}[2K ""#,
        ),
        (&["-t", "1525", "-m", " \t\n "][..], " topic_id=1525"),
    ] {
        let args = [
            &["invite", "send", "mock", " alice@example.test "][..],
            flags,
        ]
        .concat();
        let output = assert_single_request(
            &args,
            "invite alice@example.test",
            "POST /invites.json",
            &format!("email=alice@example.test{fields}"),
        );
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "Invited alice@example.test (id:515) — https://forum.example.test/invites/abc\n"
        );
    }
}

#[test]
fn invite_send_refuses_an_invalid_address_in_both_modes() {
    for address in [
        "not-an-address",
        "@example.test",
        "alice@",
        "a@@example.test",
        "a@example.test,b@example.test",
        "a@example.test group_ids=10",
        "a@example.test\n[dry-run]",
        "a\x1b[2K@example.test",
    ] {
        assert_refused_before_write(&["invite", "send", "mock", address], "invalid email");
    }
}

#[test]
fn other_email_writes_also_refuse_malformed_addresses_in_both_modes() {
    let invalid = "alice@@example.test";
    for args in [
        ["user", "create", "mock", invalid, "alice"],
        ["user", "email-set", "mock", "alice", invalid],
    ] {
        assert_refused_before_write(&args, "invalid email");
    }
    let dir = TempDir::new().expect("tempdir");
    let list = write_file(
        &dir,
        "emails.txt",
        "bob@example.test\nalice@@example.test\n",
    );
    assert_refused_before_write(
        &["group", "add", "mock", "41", list.to_str().unwrap()],
        "invalid email on line 2",
    );
}
