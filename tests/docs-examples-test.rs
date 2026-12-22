// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! A reader copying a preview must never get the next command as well.

use std::fs;
use std::path::Path;

fn single_command(body: &str) -> bool {
    let joined = body.replace("\\\n", " ");
    let mut commands = joined
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'));
    let Some(command) = commands.next() else {
        return false;
    };
    let command = command.split(" #").next().unwrap();
    commands.next().is_none() && !command.contains([';', '&']) && !command.contains("||")
}

#[test]
fn copy_is_opt_in_and_shell_examples_copy_one_command() {
    assert!(!include_str!("../mkdocs.yml").contains("content.code.copy"));
    let docs = Path::new(env!("CARGO_MANIFEST_DIR")).join("docs");
    for entry in fs::read_dir(docs).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|ext| ext != "md") {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        let mut lines = text.lines().enumerate();
        while let Some((line, fence)) = lines.next() {
            let Some(info) = fence.trim().strip_prefix("```") else {
                continue;
            };
            let mut body = String::new();
            for (_, content) in lines.by_ref() {
                if content.trim() == "```" {
                    break;
                }
                body.push_str(content);
                body.push('\n');
            }
            if !info.split_whitespace().any(|token| token == ".copy") {
                continue;
            }
            let safe = match info.trim() {
                "{ .yaml .copy }" | "{ .toml .copy }" => true,
                "{ .bash .copy }" | "{ .sh .copy }" | "{ .powershell .copy }" => {
                    single_command(&body)
                }
                _ => false,
            };
            assert!(
                safe,
                "{}:{}: separate independent commands and leave syntax uncopyable:\n{body}",
                path.display(),
                line + 1
            );
        }
    }
}

#[test]
fn topic_edits_lead_with_a_preview_of_the_named_action() {
    let topic = include_str!("../docs/topic.md");
    for action in [
        "push",
        "reply",
        "new",
        "restore",
        "close",
        "move",
        "tag",
        "untag",
        "title",
        "tags",
        "change-owner",
    ] {
        let section = topic
            .split("\n## dsc topic ")
            .find(|section| section.split_whitespace().next() == Some(action))
            .unwrap();
        let (_, example) = section.split_once("``` { .bash .copy }\n").unwrap();
        let command = example.lines().find(|line| !line.starts_with('#')).unwrap();
        assert!(
            command.starts_with(&format!("dsc -n topic {action} ")),
            "topic {action} starts with {command}"
        );
    }
    assert!(!topic.contains("xargs -I{} dsc topic tag "));
}

#[test]
fn preview_and_write_cannot_share_a_button() {
    assert!(!single_command(
        "dsc -n topic delete demo 1\ndsc topic delete demo 1"
    ));
    assert!(!single_command(
        "dsc -n topic delete demo 1; dsc topic delete demo 1"
    ));
    assert!(single_command(
        "# Preview\ndsc -n file push all \\\n  file /tmp/file"
    ));
}
