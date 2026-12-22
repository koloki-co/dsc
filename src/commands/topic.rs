// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use crate::api::CategoryInfo;
use crate::api::DiscourseClient;
use crate::api::PostEditOptions;
use crate::api::TopicResponse;
use crate::cli::ListFormat;
use crate::commands::common::{
    emit_result, emit_with, ensure_api_credentials, not_found, read_path_or_stdin,
    render_form_fields, select_discourse,
};
use crate::config::Config;
use crate::utils::{
    current_utc_iso8601, read_markdown, resolve_topic_path, slugify, strip_frontmatter,
    write_markdown, write_markdown_output, yaml_scalar,
};
use anyhow::{Context, Result, anyhow};
use serde::Serialize;
use serde_json::json;
use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::Path;

pub fn topic_pull(
    config: &Config,
    discourse_name: &str,
    topic_id: u64,
    local_path: Option<&Path>,
    full: bool,
    force: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    if full {
        let topic = client.fetch_topic_all_posts(topic_id)?;
        let title = topic_display_title(&topic, topic_id);
        let body = render_full_thread(&topic, topic_id, &discourse.baseurl);
        let target = resolve_topic_path(local_path, &title, &std::env::current_dir()?)?;
        write_markdown_output(&target, &body, force)?;
        println!(
            "Topic pulled (full thread, {} posts) to: {}",
            topic.post_stream.posts.len(),
            target.display()
        );
        return Ok(());
    }

    let topic = client.fetch_topic(topic_id, true)?;
    let raw = topic
        .opening_post(topic_id)?
        .raw
        .clone()
        .ok_or_else(|| anyhow!("topic has no raw content"))?;
    let title = topic_display_title(&topic, topic_id);
    let target = resolve_topic_path(local_path, &title, &std::env::current_dir()?)?;
    write_markdown_output(&target, &raw, force)?;
    println!("Topic pulled to: {}", target.display());
    Ok(())
}

/// Pick a stable display string for the topic - title, then slug, then a
/// `topic-N` fallback. Used for both filename derivation and Markdown
/// frontmatter.
fn topic_display_title(topic: &TopicResponse, topic_id: u64) -> String {
    topic
        .title
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .map(|t| t.to_string())
        .or_else(|| {
            topic
                .slug
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| format!("topic-{}", topic_id))
}

/// Render every post in `topic` as a single Markdown document with YAML
/// frontmatter (title / topic_id / url / posts_count / pulled_at) and
/// per-post `## Post N · username · date` headings separated by `---`
/// horizontal rules.
fn render_full_thread(topic: &TopicResponse, topic_id: u64, baseurl: &str) -> String {
    let title = topic_display_title(topic, topic_id);
    let slug = topic
        .slug
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("topic");
    let base_trimmed = baseurl.trim_end_matches('/');
    let url = format!("{}/t/{}/{}", base_trimmed, slug, topic_id);
    let posts_count = topic.post_stream.posts.len();
    let pulled_at = current_utc_iso8601();

    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("title: {}\n", yaml_scalar(&title)));
    out.push_str(&format!("topic_id: {}\n", topic_id));
    out.push_str(&format!("url: {}\n", url));
    out.push_str(&format!("posts_count: {}\n", posts_count));
    out.push_str(&format!("pulled_at: {}\n", pulled_at));
    out.push_str("---\n\n");

    for (idx, post) in topic.post_stream.posts.iter().enumerate() {
        if idx > 0 {
            out.push_str("\n---\n\n");
        }
        let post_number = post.post_number.unwrap_or((idx + 1) as u64);
        let username = post.username.as_deref().unwrap_or("(unknown)");
        let date = post
            .created_at
            .as_deref()
            .map(format_date_only)
            .unwrap_or_else(|| "(no date)".to_string());
        out.push_str(&format!(
            "## Post {} · {} · {}\n\n",
            post_number, username, date
        ));
        if let Some(raw) = post.raw.as_deref() {
            out.push_str(raw.trim_end());
            out.push('\n');
        } else {
            out.push_str("_(raw content unavailable)_\n");
        }
    }
    out
}

/// Trim an ISO-8601 timestamp like `2026-03-24T11:07:00.123Z` down to the
/// date portion. Leaves anything that doesn't parse cleanly as-is.
fn format_date_only(ts: &str) -> String {
    match ts.find('T') {
        Some(idx) => ts[..idx].to_string(),
        None => ts.to_string(),
    }
}

/// Split editable Markdown while rejecting the existing `topic pull --full`
/// format. Category exports share the topic metadata but lack `posts_count`.
pub(super) fn editable_post_parts(raw: &str) -> Result<(HashMap<String, String>, String)> {
    let (front, body) = strip_frontmatter(raw);
    let first_heading = body.trim_start().lines().next().unwrap_or_default();
    let post_heading = first_heading.starts_with("## Post ") && first_heading.contains(" · ");
    if let Some(count) = front.get("posts_count")
        && front.contains_key("topic_id")
        && front.contains_key("pulled_at")
        && (post_heading || (count == "0" && first_heading.is_empty()))
    {
        return Err(anyhow!(
            "refusing a full-thread archive: use `dsc topic pull` without `--full` to edit the opening post in a separate file"
        ));
    }
    Ok((front, body))
}

pub fn topic_push(
    config: &Config,
    discourse_name: &str,
    topic_id: u64,
    local_path: &Path,
    dry_run: bool,
    edit_opts: PostEditOptions,
    render: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let topic = client.fetch_topic(topic_id, true)?;
    let post = topic.opening_post(topic_id)?;
    let raw = read_markdown(local_path)?;
    let raw = if render {
        crate::commands::render::render_content(config, discourse, &raw)?
    } else {
        raw
    };
    // Strip any YAML front matter so a manually-annotated file (or one carried
    // over from a `category pull`) pushes a clean body — the `---` block is
    // local-only metadata and must never reach the published post.
    let (_front, body) = editable_post_parts(&raw)?;
    if dry_run {
        println!(
            "[dry-run] {}: would replace OP of topic {} (post id {}) with {} bytes from {}",
            discourse.name,
            topic_id,
            post.id,
            body.len(),
            local_path.display()
        );
        return Ok(());
    }
    client.update_post(post.id, &body, edit_opts)?;
    Ok(())
}

pub fn topic_sync(
    config: &Config,
    discourse_name: &str,
    topic_id: u64,
    local_path: &Path,
    assume_yes: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let topic = client.fetch_topic(topic_id, true)?;
    let post = topic.opening_post(topic_id)?;
    let local_meta =
        fs::metadata(local_path).with_context(|| format!("reading {}", local_path.display()))?;
    let local_mtime = local_meta.modified()?;
    // Protect both directions: a newer remote post could erase the archive.
    let local = read_markdown(local_path)?;
    editable_post_parts(&local)?;

    let remote_ts = post
        .updated_at
        .as_deref()
        .or(post.created_at.as_deref())
        .ok_or_else(|| anyhow!("missing remote timestamps"))?;
    let remote_time = chrono::DateTime::parse_from_rfc3339(remote_ts)
        .context("parsing remote timestamp")?
        .with_timezone(&chrono::Utc);

    println!(
        "Local file:  {}",
        chrono::DateTime::<chrono::Utc>::from(local_mtime)
    );
    println!("Remote post: {}", remote_time);

    let pull = remote_time > chrono::DateTime::<chrono::Utc>::from(local_mtime);
    if !assume_yes && !confirm_sync(pull)? {
        return Ok(());
    }

    if pull {
        let raw = post
            .raw
            .clone()
            .ok_or_else(|| anyhow!("missing raw content"))?;
        write_markdown(local_path, &raw)?;
    } else {
        client.update_post(post.id, &local, PostEditOptions::default())?;
    }

    Ok(())
}

pub fn topic_reply(
    config: &Config,
    discourse_name: &str,
    topic_id: u64,
    local_path: Option<&Path>,
    dry_run: bool,
    format: ListFormat,
    render: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let raw = read_reply_input(local_path)?;
    let raw = if render {
        crate::commands::render::render_content(config, discourse, &raw)?
    } else {
        raw
    };
    if raw.trim().is_empty() {
        return Err(anyhow!("reply body is empty"));
    }

    if dry_run {
        return emit_result(
            format,
            &json!({ "dry_run": true, "topic_id": topic_id, "bytes": raw.len() }),
            &format!(
                "[dry-run] {}: would reply to topic {} with {} bytes",
                discourse.name,
                topic_id,
                raw.len()
            ),
        );
    }

    let post_id = client.create_post(topic_id, &raw)?;
    emit_result(
        format,
        &json!({ "topic_id": topic_id, "post_id": post_id }),
        &format!("Replied to topic {} (post id {})", topic_id, post_id),
    )
}

pub fn topic_delete(
    config: &Config,
    discourse_name: &str,
    topic_ids: &[u64],
    dry_run: bool,
    purge: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    if topic_ids.is_empty() {
        return Err(anyhow!("at least one topic ID is required"));
    }
    let client = DiscourseClient::new(discourse)?;

    for topic_id in topic_ids {
        // Fetch topic metadata only for dry-run display; live deletion
        // reports the ID without an extra GET request per topic.
        let brief = if dry_run {
            fetch_topic_brief(&client, *topic_id, true)?
        } else {
            None
        };
        let action = if purge {
            "permanently delete"
        } else {
            "delete"
        };
        if dry_run {
            println!(
                "[dry-run] {}: would {} topic {}{}",
                discourse.name,
                action,
                topic_id,
                brief
                    .as_ref()
                    .map(|b| format!(" — {}", b))
                    .unwrap_or_default()
            );
            continue;
        }
        client.delete_topic(*topic_id, purge)?;
        println!(
            "Topic {} {}{}",
            topic_id,
            if purge {
                "permanently deleted"
            } else {
                "deleted"
            },
            brief
                .as_ref()
                .map(|b| format!(" — {}", b))
                .unwrap_or_default()
        );
    }
    Ok(())
}

pub fn topic_restore(
    config: &Config,
    discourse_name: &str,
    topic_id: u64,
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let brief = fetch_topic_brief(&client, topic_id, false).ok().flatten();

    if dry_run {
        println!(
            "[dry-run] {}: would restore topic {}{}",
            discourse.name,
            topic_id,
            brief
                .as_ref()
                .map(|b| format!(" — {}", b))
                .unwrap_or_default()
        );
        return Ok(());
    }

    client.recover_topic(topic_id)?;
    println!(
        "Topic {} restored{}",
        topic_id,
        brief
            .as_ref()
            .map(|b| format!(" — {}", b))
            .unwrap_or_default()
    );
    Ok(())
}

/// Close (`closed = true`) or reopen (`closed = false`) one topic.
///
/// Reads fresh state first and treats an already-matching state as a no-op
/// with no write. Refuses soft-deleted topics (closing is not deletion, and
/// the operator should restore first). Only the `closed` status is sent, and
/// the post-write re-fetch verifies `closed` changed while `archived` did not.
pub fn topic_set_closed(
    config: &Config,
    discourse_name: &str,
    topic_id: u64,
    closed: bool,
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let (verb, done, state) = if closed {
        ("close", "closed", "closed")
    } else {
        ("reopen", "reopened", "open")
    };

    let before = client.fetch_topic(topic_id, false)?;
    let title = topic_display_title(&before, topic_id);
    if before.deleted_at.is_some() {
        return Err(anyhow!(
            "topic {} \"{}\" is deleted; restore it with `dsc topic restore {} {}` before trying to {} it",
            topic_id,
            title,
            discourse.name,
            topic_id,
            verb
        ));
    }
    if before.closed == closed {
        println!(
            "{}{}: topic {} \"{}\" is already {}; no change",
            if dry_run { "[dry-run] " } else { "" },
            discourse.name,
            topic_id,
            title,
            state
        );
        return Ok(());
    }

    let note = if closed {
        "note: Discourse adds a small-action \"closed\" post without bumping the topic, and cancels any pending close timer"
    } else {
        "note: Discourse adds a small-action \"opened\" post that bumps the topic, and re-applies the category's auto-close rule if one is set"
    };
    let archived = if before.archived { "yes" } else { "no" };

    if dry_run {
        println!(
            "[dry-run] {}: would {} topic {} \"{}\" (PUT /t/{}/status.json status=closed enabled={}; archived: {}, unchanged)",
            discourse.name, verb, topic_id, title, topic_id, closed, archived
        );
        println!("{}", note);
        return Ok(());
    }

    client.set_topic_closed(topic_id, closed)?;

    let after = client
        .fetch_topic(topic_id, false)
        .with_context(|| format!("re-reading topic {} to verify it was {}", topic_id, done))?;
    if after.closed != closed {
        return Err(anyhow!(
            "Discourse accepted the {} request but topic {} is still {}",
            verb,
            topic_id,
            if after.closed { "closed" } else { "open" }
        ));
    }
    if after.archived != before.archived {
        return Err(anyhow!(
            "topic {} was {} but its archived status changed unexpectedly ({} → {})",
            topic_id,
            done,
            before.archived,
            after.archived
        ));
    }
    println!(
        "{} topic {} \"{}\" (archived: {}, unchanged)",
        done, topic_id, title, archived
    );
    println!("{}", note);
    Ok(())
}

/// One side of a topic move: the category ID and its display name.
#[derive(Debug, Serialize)]
struct MoveCategory {
    id: Option<u64>,
    name: Option<String>,
}

/// Structured result of `dsc topic move`.
#[derive(Debug, Serialize)]
struct TopicMoveResult {
    discourse: String,
    topic_id: u64,
    title: String,
    /// `moved`, `unchanged` (already in the destination) or `planned` (dry run).
    status: &'static str,
    from: MoveCategory,
    to: MoveCategory,
    posts_count: Option<u64>,
}

/// Every category from the listing, including nested subcategories, once each.
fn all_categories(categories: Vec<CategoryInfo>) -> Vec<CategoryInfo> {
    fn walk(cat: CategoryInfo, out: &mut Vec<CategoryInfo>) {
        let mut cat = cat;
        let subs = std::mem::take(&mut cat.subcategory_list);
        out.push(cat);
        for sub in subs {
            walk(sub, out);
        }
    }
    let mut flat = Vec::new();
    for cat in categories {
        walk(cat, &mut flat);
    }
    let mut seen = std::collections::HashSet::new();
    flat.retain(|cat| cat.id.is_none_or(|id| seen.insert(id)));
    flat
}

/// Resolve a destination category by numeric ID or slug against the listing.
/// A numeric ID must exist; a slug must match exactly one category (child
/// slugs are only unique per parent, so an ambiguous slug is refused).
fn resolve_move_destination<'a>(
    categories: &'a [CategoryInfo],
    selector: &str,
) -> Result<&'a CategoryInfo> {
    let selector = selector.trim();
    if selector.is_empty() {
        return Err(anyhow!("missing destination category"));
    }
    if let Ok(id) = selector.parse::<u64>() {
        return categories
            .iter()
            .find(|cat| cat.id == Some(id))
            .ok_or_else(|| not_found("category", id));
    }
    let matches: Vec<&CategoryInfo> = categories
        .iter()
        .filter(|cat| cat.slug == selector && cat.id.is_some())
        .collect();
    match matches.as_slice() {
        [] => Err(not_found("category", selector)),
        [one] => Ok(one),
        many => Err(anyhow!(
            "category slug \"{}\" is ambiguous (IDs {}); pass the numeric category ID instead",
            selector,
            many.iter()
                .filter_map(|cat| cat.id)
                .map(|id| id.to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

fn category_label(cat: &MoveCategory) -> String {
    match (cat.id, cat.name.as_deref()) {
        (Some(id), Some(name)) => format!("\"{}\" ({})", name, id),
        (Some(id), None) => format!("category {}", id),
        (None, _) => "no category".to_string(),
    }
}

/// Move one topic to another category in place (R87).
///
/// Reads the topic and the category listing first, refuses deleted topics,
/// and treats a move to the current category as a no-op with no write. The
/// only write is `PUT /t/{id}.json` with `category_id=`; Discourse enforces
/// category permissions and rules, and its validation error is surfaced as-is.
/// The post-write re-fetch verifies the topic kept its ID and post count and
/// now reports the destination category.
pub fn topic_move(
    config: &Config,
    discourse_name: &str,
    topic_id: u64,
    category: &str,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let before = client.fetch_topic(topic_id, false)?;
    let title = topic_display_title(&before, topic_id);
    if before.deleted_at.is_some() {
        return Err(anyhow!(
            "topic {} \"{}\" is deleted; restore it with `dsc topic restore {} {}` before moving it",
            topic_id,
            title,
            discourse.name,
            topic_id
        ));
    }

    let categories = all_categories(client.fetch_categories()?);
    let dest = resolve_move_destination(&categories, category)?;
    let dest_id = dest.id.expect("resolved categories carry an id");
    let name_of = |id: Option<u64>| {
        id.and_then(|id| categories.iter().find(|cat| cat.id == Some(id)))
            .map(|cat| cat.name.clone())
    };
    let from = MoveCategory {
        id: before.category_id,
        name: name_of(before.category_id),
    };
    let to = MoveCategory {
        id: Some(dest_id),
        name: Some(dest.name.clone()),
    };
    let prefix = if dry_run { "[dry-run] " } else { "" };
    let mut result = TopicMoveResult {
        discourse: discourse.name.clone(),
        topic_id,
        title: title.clone(),
        status: "unchanged",
        from,
        to,
        posts_count: before.posts_count,
    };

    if before.category_id == Some(dest_id) {
        let text = format!(
            "{}{}: topic {} \"{}\" is already in {}; no change",
            prefix,
            discourse.name,
            topic_id,
            title,
            category_label(&result.to)
        );
        return emit_result(format, &result, &text);
    }

    if dry_run {
        result.status = "planned";
        let text = format!(
            "[dry-run] {}: would move topic {} \"{}\" from {} to {} (PUT /t/{}.json category_id={})",
            discourse.name,
            topic_id,
            title,
            category_label(&result.from),
            category_label(&result.to),
            topic_id,
            dest_id
        );
        return emit_result(format, &result, &text);
    }

    client.set_topic_category(topic_id, dest_id)?;

    let after = client
        .fetch_topic(topic_id, false)
        .with_context(|| format!("re-reading topic {} to verify the move", topic_id))?;
    if after.id.is_some_and(|id| id != topic_id) {
        return Err(anyhow!(
            "Discourse accepted the move but re-reading topic {} returned topic {}",
            topic_id,
            after.id.unwrap_or_default()
        ));
    }
    if after.category_id != Some(dest_id) {
        return Err(anyhow!(
            "Discourse accepted the move but topic {} is in {} rather than {}",
            topic_id,
            category_label(&MoveCategory {
                id: after.category_id,
                name: name_of(after.category_id),
            }),
            category_label(&result.to)
        ));
    }
    if after.posts_count != before.posts_count {
        return Err(anyhow!(
            "topic {} moved but its post count changed unexpectedly ({:?} → {:?})",
            topic_id,
            before.posts_count,
            after.posts_count
        ));
    }

    result.status = "moved";
    let text = format!(
        "moved topic {} \"{}\" from {} to {}",
        topic_id,
        title,
        category_label(&result.from),
        category_label(&result.to)
    );
    emit_result(format, &result, &text)
}

pub fn topic_list(
    config: &Config,
    discourse_name: &str,
    deleted: bool,
    query: Option<&str>,
    format: ListFormat,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    if !deleted {
        return Err(anyhow!(
            "topic list currently supports only --deleted; for general topic search use `dsc search {}`",
            discourse.name
        ));
    }
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let topics = client.list_deleted_topics(query)?;

    emit_with(format, &topics, || {
        if topics.is_empty() {
            println!("No deleted topics found.");
            return Ok(());
        }
        let id_width = topics
            .iter()
            .map(|t| t.id.to_string().len())
            .max()
            .unwrap_or(2);
        for topic in &topics {
            let title = if topic.title.trim().is_empty() {
                topic.slug.as_str()
            } else {
                topic.title.as_str()
            };
            println!(
                "{:>width$}  {:>4} posts  {}",
                topic.id,
                topic.posts_count,
                title,
                width = id_width
            );
        }
        Ok(())
    })
}

fn fetch_topic_brief(
    client: &DiscourseClient,
    topic_id: u64,
    required: bool,
) -> Result<Option<String>> {
    match client.fetch_topic(topic_id, false) {
        Ok(topic) => {
            let title = topic_display_title(&topic, topic_id);
            let count = topic.posts_count.unwrap_or({
                if !topic.post_stream.stream.is_empty() {
                    topic.post_stream.stream.len() as u64
                } else {
                    topic.post_stream.posts.len() as u64
                }
            });
            Ok(Some(format!("\"{}\" ({} posts)", title, count)))
        }
        Err(err) if required => Err(err),
        Err(_) => Ok(None),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn topic_new(
    config: &Config,
    discourse_name: &str,
    category_id: u64,
    title: &str,
    local_path: Option<&Path>,
    dry_run: bool,
    format: ListFormat,
    render: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    if title.trim().is_empty() {
        return Err(anyhow!("topic title is empty"));
    }
    let raw = read_reply_input(local_path)?;
    let raw = if render {
        crate::commands::render::render_content(config, discourse, &raw)?
    } else {
        raw
    };
    if raw.trim().is_empty() {
        return Err(anyhow!("topic body is empty"));
    }

    if dry_run {
        return emit_result(
            format,
            &json!({ "dry_run": true, "category_id": category_id, "title": title }),
            &format!(
                "[dry-run] {}: would create topic in category {} titled \"{}\" ({} bytes of body)",
                discourse.name,
                category_id,
                title,
                raw.len()
            ),
        );
    }

    let topic_id = client.create_topic(category_id, title, &raw)?;
    emit_result(
        format,
        &json!({ "topic_id": topic_id, "category_id": category_id }),
        &format!("Created topic {} in category {}", topic_id, category_id),
    )
}

/// Rename a topic's title (`PUT /t/{id}.json` with `title=`). Renaming
/// changes the slug, so the topic URL changes too - the user is warned. A
/// topic that already has exactly this title is a no-op with no write.
pub fn topic_title(
    config: &Config,
    discourse_name: &str,
    topic_id: u64,
    title: &str,
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    if title.trim().is_empty() {
        return Err(anyhow!("new title is empty"));
    }
    let topic = client.fetch_topic(topic_id, false)?;
    if topic.title.as_deref() == Some(title) {
        println!(
            "{}{}: topic {} is already titled \"{}\"; no change",
            if dry_run { "[dry-run] " } else { "" },
            discourse.name,
            topic_id,
            title
        );
        return Ok(());
    }
    let old_title = topic.title.as_deref().unwrap_or("(unknown)");
    let old_slug = topic.slug.as_deref().unwrap_or("topic");
    let new_slug = slugify(title);
    let url_note = if old_slug != new_slug {
        format!(
            "note: topic URL {} change from /t/{}/{} to /t/{}/{}",
            if dry_run { "would" } else { "changed" },
            old_slug,
            topic_id,
            new_slug,
            topic_id
        )
    } else {
        String::new()
    };

    if dry_run {
        println!(
            "[dry-run] {}: would rename topic {}: \"{}\" → \"{}\" (PUT /t/{}.json {})",
            discourse.name,
            topic_id,
            old_title,
            title,
            topic_id,
            render_form_fields(&crate::api::topic_title_payload(title))
        );
        if !url_note.is_empty() {
            println!("{}", url_note);
        }
        return Ok(());
    }

    client.set_topic_title(topic_id, title)?;
    println!(
        "renamed topic {}: \"{}\" → \"{}\"",
        topic_id, old_title, title
    );
    if !url_note.is_empty() {
        println!("{}", url_note);
    }
    Ok(())
}

/// Replace a topic's full tag list (`PUT /t/{id}.json` with `tags[]=`).
/// Passing zero tags clears all tags. Unlike `topic tag`/`untag` (which add
/// or remove one tag), this sets the list atomically.
pub fn topic_tags(
    config: &Config,
    discourse_name: &str,
    topic_id: u64,
    tags: &[String],
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;
    let current = client.fetch_topic_tags(topic_id)?;

    if dry_run {
        println!(
            "[dry-run] {}: would set tags on topic {}: [{}] → [{}] (PUT /t/{}.json {})",
            discourse.name,
            topic_id,
            current.join(", "),
            tags.join(", "),
            topic_id,
            render_form_fields(&crate::api::topic_tags_payload(tags))
        );
        return Ok(());
    }

    let after = client.set_topic_tags(topic_id, tags)?;
    println!(
        "tags set on topic {}: [{}] → [{}]",
        topic_id,
        current.join(", "),
        after.join(", ")
    );
    Ok(())
}

/// Reassign the visible author of a topic's post(s). With no `post_ids`,
/// targets the topic's first post (the OP), matching what most people mean
/// by "change the topic's owner".
pub fn topic_change_owner(
    config: &Config,
    discourse_name: &str,
    topic_id: u64,
    username: &str,
    post_ids: &[u64],
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    let client = DiscourseClient::new(discourse)?;

    let target_user = client.fetch_user_detail(username).with_context(|| {
        format!(
            "target user \"{}\" not found on {}",
            username, discourse.name
        )
    })?;
    let canonical_username = target_user.username;

    let topic = if post_ids.is_empty() {
        client.fetch_topic(topic_id, false)?
    } else {
        // Explicit post IDs may fall beyond the first page of a long topic.
        client.fetch_topic_all_posts(topic_id)?
    };
    let targets = change_owner_targets(&topic, post_ids, topic_id)?;
    let target_ids: Vec<u64> = targets.iter().map(|(id, _)| *id).collect();

    if dry_run {
        for (post_id, old_author) in &targets {
            let old_author = if old_author.is_empty() {
                "(unknown)"
            } else {
                old_author.as_str()
            };
            println!(
                "[dry-run] {}: would reassign post {} in topic {}: {} → {}",
                discourse.name, post_id, topic_id, old_author, canonical_username
            );
        }
        return Ok(());
    }

    client.change_topic_owner(topic_id, &canonical_username, &target_ids)?;
    for (post_id, old_author) in &targets {
        let old_author = if old_author.is_empty() {
            "(unknown)"
        } else {
            old_author.as_str()
        };
        println!(
            "post {} in topic {} reassigned: {} → {}",
            post_id, topic_id, old_author, canonical_username
        );
    }
    Ok(())
}

fn change_owner_targets(
    topic: &TopicResponse,
    post_ids: &[u64],
    topic_id: u64,
) -> Result<Vec<(u64, String)>> {
    if post_ids.is_empty() {
        let op = topic.opening_post(topic_id)?;
        return Ok(vec![(op.id, op.username.clone().unwrap_or_default())]);
    }

    // `stream` is the topic's complete list of post IDs, so it is the
    // authoritative membership check - and unlike the loaded posts it still
    // lists posts the detail fetch declines to return (soft-deleted posts,
    // which `dsc post info` deliberately surfaces). Validating against what
    // we happened to fetch would reject those as "not in this topic", which
    // is both false and confusing. Fall back to the loaded posts only when a
    // response carries no stream.
    let members: std::collections::HashSet<u64> = if topic.post_stream.stream.is_empty() {
        topic.post_stream.posts.iter().map(|post| post.id).collect()
    } else {
        topic.post_stream.stream.iter().copied().collect()
    };

    let mut seen = std::collections::HashSet::new();
    post_ids
        .iter()
        .map(|&post_id| {
            if !seen.insert(post_id) {
                return Err(anyhow!("post {} was specified more than once", post_id));
            }
            if !members.contains(&post_id) {
                return Err(anyhow!(
                    "post {} does not belong to topic {}",
                    post_id,
                    topic_id
                ));
            }
            // Author display is best-effort: a post that is in the topic but
            // absent from the fetched detail prints as "(unknown)" rather
            // than failing the whole reassignment.
            let author = topic
                .post_stream
                .posts
                .iter()
                .find(|post| post.id == post_id)
                .and_then(|post| post.username.clone())
                .unwrap_or_default();
            Ok((post_id, author))
        })
        .collect()
}

fn read_reply_input(local_path: Option<&Path>) -> Result<String> {
    read_path_or_stdin(local_path, "reply")
}

#[cfg(test)]
mod tests {
    use super::{
        change_owner_targets, format_date_only, read_reply_input, render_full_thread,
        topic_display_title,
    };
    use crate::api::{Post, PostStream, TopicResponse};
    use crate::utils::yaml_scalar;
    use std::io::Write;
    use tempfile::NamedTempFile;

    fn make_topic(title: Option<&str>, posts: Vec<Post>, stream: Vec<u64>) -> TopicResponse {
        TopicResponse {
            id: None,
            title: title.map(|s| s.to_string()),
            slug: Some("hello-world".to_string()),
            posts_count: None,
            category_id: None,
            deleted_at: None,
            closed: false,
            archived: false,
            post_stream: PostStream { posts, stream },
        }
    }

    fn make_post(
        id: u64,
        post_number: Option<u64>,
        username: Option<&str>,
        raw: Option<&str>,
        created_at: Option<&str>,
    ) -> Post {
        Post {
            id,
            post_number,
            username: username.map(|s| s.to_string()),
            raw: raw.map(|s| s.to_string()),
            updated_at: None,
            created_at: created_at.map(|s| s.to_string()),
            deleted_at: None,
        }
    }

    #[test]
    fn read_reply_input_reads_from_file() {
        let mut f = NamedTempFile::new().unwrap();
        writeln!(f, "hello from file").unwrap();
        let got = read_reply_input(Some(f.path())).unwrap();
        assert_eq!(got.trim(), "hello from file");
    }

    #[test]
    fn change_owner_defaults_to_the_op() {
        let topic = make_topic(
            None,
            vec![
                make_post(2, Some(2), Some("reply"), None, None),
                make_post(1, Some(1), Some("op"), None, None),
            ],
            vec![1, 2],
        );

        assert_eq!(
            change_owner_targets(&topic, &[], 42).unwrap(),
            vec![(1, "op".to_string())]
        );
    }

    #[test]
    fn change_owner_rejects_posts_outside_the_topic() {
        let topic = make_topic(
            None,
            vec![make_post(1, Some(1), Some("op"), None, None)],
            vec![1],
        );

        let err = change_owner_targets(&topic, &[2], 42).unwrap_err();
        assert_eq!(err.to_string(), "post 2 does not belong to topic 42");
    }

    #[test]
    fn change_owner_accepts_stream_members_the_detail_fetch_omitted() {
        // A soft-deleted post is listed in the stream but not returned among
        // the fetched posts. It is still in the topic, so reassigning it must
        // work; the author simply prints as unknown.
        let topic = make_topic(
            None,
            vec![make_post(1, Some(1), Some("op"), None, None)],
            vec![1, 2],
        );

        assert_eq!(
            change_owner_targets(&topic, &[2], 42).unwrap(),
            vec![(2, String::new())]
        );
    }

    #[test]
    fn change_owner_falls_back_to_loaded_posts_without_a_stream() {
        let topic = make_topic(
            None,
            vec![make_post(1, Some(1), Some("op"), None, None)],
            vec![],
        );

        assert_eq!(
            change_owner_targets(&topic, &[1], 42).unwrap(),
            vec![(1, "op".to_string())]
        );
        let err = change_owner_targets(&topic, &[2], 42).unwrap_err();
        assert_eq!(err.to_string(), "post 2 does not belong to topic 42");
    }

    #[test]
    fn change_owner_rejects_duplicate_posts() {
        let topic = make_topic(
            None,
            vec![make_post(1, Some(1), Some("op"), None, None)],
            vec![1],
        );

        let err = change_owner_targets(&topic, &[1, 1], 42).unwrap_err();
        assert_eq!(err.to_string(), "post 1 was specified more than once");
    }

    #[test]
    fn read_reply_input_missing_file_surfaces_path_in_error() {
        let bogus = std::path::Path::new("/definitely/does/not/exist.md");
        let err = read_reply_input(Some(bogus)).unwrap_err();
        let msg = format!("{:#}", err);
        assert!(msg.contains("/definitely/does/not/exist.md"));
    }

    #[test]
    fn display_title_prefers_title_then_slug_then_fallback() {
        let t1 = make_topic(Some("My Title"), vec![], vec![]);
        assert_eq!(topic_display_title(&t1, 42), "My Title");

        let t2 = TopicResponse {
            id: None,
            title: Some("  ".to_string()),
            slug: Some("my-slug".to_string()),
            posts_count: None,
            category_id: None,
            deleted_at: None,
            closed: false,
            archived: false,
            post_stream: PostStream::default(),
        };
        assert_eq!(topic_display_title(&t2, 42), "my-slug");

        let t3 = TopicResponse {
            id: None,
            title: None,
            slug: None,
            posts_count: None,
            category_id: None,
            deleted_at: None,
            closed: false,
            archived: false,
            post_stream: PostStream::default(),
        };
        assert_eq!(topic_display_title(&t3, 42), "topic-42");
    }

    #[test]
    fn format_date_only_trims_at_t() {
        assert_eq!(format_date_only("2026-03-24T11:07:00Z"), "2026-03-24");
        assert_eq!(format_date_only("2026-03-24"), "2026-03-24");
        assert_eq!(format_date_only(""), "");
    }

    #[test]
    fn yaml_scalar_quotes_when_ambiguous() {
        assert_eq!(yaml_scalar("simple title"), "simple title");
        // Colon triggers quoting.
        assert_eq!(yaml_scalar("a: b"), "\"a: b\"");
        // Leading hash would otherwise read as a comment.
        assert_eq!(yaml_scalar("#hash"), "\"#hash\"");
        // Leading quote forces quoting + escapes inner quotes.
        assert_eq!(yaml_scalar("\"q"), "\"\\\"q\"");
        // Embedded quotes mid-string are fine in plain YAML scalars.
        assert_eq!(yaml_scalar("she said hi"), "she said hi");
    }

    #[test]
    fn render_full_thread_emits_frontmatter_and_per_post_headings() {
        let posts = vec![
            make_post(
                101,
                Some(1),
                Some("alice"),
                Some("hello"),
                Some("2026-03-24T11:00:00Z"),
            ),
            make_post(
                102,
                Some(2),
                Some("bob"),
                Some("hi back"),
                Some("2026-03-25T09:00:00Z"),
            ),
        ];
        let topic = make_topic(Some("Hello World"), posts, vec![101, 102]);
        let out = render_full_thread(&topic, 42, "https://forum.example.com/");
        assert!(super::editable_post_parts(&out).is_err());

        assert!(out.starts_with("---\n"));
        assert!(out.contains("title: Hello World\n"));
        assert!(out.contains("topic_id: 42\n"));
        assert!(out.contains("url: https://forum.example.com/t/hello-world/42\n"));
        assert!(out.contains("posts_count: 2\n"));
        assert!(out.contains("## Post 1 · alice · 2026-03-24\n"));
        assert!(out.contains("## Post 2 · bob · 2026-03-25\n"));
        assert!(out.contains("hello"));
        assert!(out.contains("hi back"));
        assert!(out.contains("\n---\n"), "horizontal rule between posts");
    }

    #[test]
    fn archive_check_distinguishes_category_exports_and_ordinary_post_headings() {
        let body = "## Post 1 · alice · 2026-03-24\n\nHello\n";
        let header = "---\ntopic_id: 42\npulled_at: 2026-03-24\n";
        let category = format!("{header}---\n\n{body}");
        assert_eq!(super::editable_post_parts(&category).unwrap().1, body);
        assert!(super::editable_post_parts(&format!("{header}posts_count: 0\n---\n")).is_err());
        assert!(super::editable_post_parts(&format!("{header}posts_count: 1\n---\nHello")).is_ok());
    }

    #[test]
    fn render_full_thread_handles_missing_raw_and_user() {
        let posts = vec![make_post(7, Some(1), None, None, None)];
        let topic = make_topic(None, posts, vec![7]);
        let out = render_full_thread(&topic, 7, "https://x.test");
        assert!(out.contains("(unknown)"));
        assert!(out.contains("(no date)"));
        assert!(out.contains("_(raw content unavailable)_"));
    }

    #[test]
    fn render_full_thread_falls_back_to_index_when_post_number_missing() {
        let posts = vec![make_post(7, None, Some("alice"), Some("body"), None)];
        let topic = make_topic(Some("t"), posts, vec![7]);
        let out = render_full_thread(&topic, 7, "https://x.test");
        // Single post with no post_number → numbered 1 from index.
        assert!(out.contains("## Post 1 · alice"));
    }
}

fn confirm_sync(pull: bool) -> Result<bool> {
    let action = if pull {
        "pull from Discourse"
    } else {
        "push to Discourse"
    };
    print!("Proceed to {}? [y/N]: ", action);
    io::stdout().flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    Ok(matches!(input.trim(), "y" | "Y" | "yes" | "YES"))
}
