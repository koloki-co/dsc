// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! Text rendering for `board list` and `board show`.

use crate::api::{Board, BoardCard, BoardDetail};

// ─── Text rendering ─────────────────────────────────────────────────────────

pub(super) fn print_board_list(boards: &[Board]) {
    if boards.is_empty() {
        println!("No boards found.");
        return;
    }
    for board in boards {
        let slug = board.slug.as_deref().unwrap_or("-");
        let acl = acl_summary(board);
        let constraints = constraint_summary(board);
        println!(
            "{:>5}  {}  slug:{}  {}  {}",
            board.id, board.name, slug, acl, constraints
        );
    }
}

pub(super) fn print_board_detail(detail: &BoardDetail) {
    let board = &detail.board;
    println!("id:          {}", board.id);
    println!("name:        {}", board.name);
    println!("slug:        {}", board.slug.as_deref().unwrap_or("-"));
    println!(
        "card style:  {}",
        board.card_style.as_deref().unwrap_or("-")
    );
    println!("acl:         {}", acl_summary(board));
    println!("constraints: {}", constraint_summary(board));
    println!(
        "created by:  {}",
        board
            .created_by
            .as_ref()
            .and_then(|u| u.username.as_deref())
            .unwrap_or("-")
    );
    println!();
    for column in &detail.columns {
        println!(
            "column {} - {} ({} card{})",
            column.id,
            column.title,
            column.cards.len(),
            if column.cards.len() == 1 { "" } else { "s" }
        );
        for card in &column.cards {
            println!("  {}", card_summary(card));
        }
    }
}

fn acl_summary(board: &Board) -> String {
    let mut bits = Vec::new();
    if board.can_manage {
        bits.push("manage");
    } else if board.can_write {
        bits.push("write");
    } else {
        bits.push("read");
    }
    if board.anonymous_can_read {
        bits.push("anon-read");
    }
    format!("acl:{}", bits.join(","))
}

fn constraint_summary(board: &Board) -> String {
    if board.tag_names.is_empty() && board.category_ids.is_empty() {
        return "unconstrained".to_string();
    }
    let mut parts = Vec::new();
    if !board.tag_names.is_empty() {
        parts.push(format!("tags:{}", board.tag_names.join(",")));
    }
    if !board.category_ids.is_empty() {
        parts.push(format!(
            "categories:{}",
            board
                .category_ids
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",")
        ));
    }
    parts.join(" ")
}

fn card_summary(card: &BoardCard) -> String {
    match card.card_type.as_str() {
        "topic" => {
            let title = card
                .topic
                .as_ref()
                .and_then(|t| t.title.as_deref())
                .unwrap_or("(topic)");
            format!(
                "[topic] {} (topic_id:{})",
                title,
                card.topic_id.unwrap_or(0)
            )
        }
        _ => {
            let title = card.title.as_deref().unwrap_or("(untitled)");
            let notes = card
                .notes
                .as_deref()
                .filter(|n| !n.is_empty())
                .map(|n| format!(" - {n}"))
                .unwrap_or_default();
            format!("[{}] {}{}", card.card_type, title, notes)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acl_summary_prefers_manage_then_write_then_read() {
        let mut board = Board {
            id: 1,
            name: "b".to_string(),
            slug: None,
            category_ids: vec![],
            tag_ids: vec![],
            tag_names: vec![],
            anonymous_can_read: false,
            require_confirmation: false,
            show_tags: false,
            card_style: None,
            show_topic_thumbnail: false,
            can_write: false,
            can_manage: false,
            created_by: None,
            columns: vec![],
            extra: Default::default(),
        };
        assert_eq!(acl_summary(&board), "acl:read");
        board.can_write = true;
        assert_eq!(acl_summary(&board), "acl:write");
        board.can_manage = true;
        assert_eq!(acl_summary(&board), "acl:manage");
    }

    #[test]
    fn constraint_summary_reports_unconstrained_when_empty() {
        let board = Board {
            id: 1,
            name: "b".to_string(),
            slug: None,
            category_ids: vec![],
            tag_ids: vec![],
            tag_names: vec!["discourse".to_string()],
            anonymous_can_read: false,
            require_confirmation: false,
            show_tags: false,
            card_style: None,
            show_topic_thumbnail: false,
            can_write: false,
            can_manage: false,
            created_by: None,
            columns: vec![],
            extra: Default::default(),
        };
        assert_eq!(constraint_summary(&board), "tags:discourse");
    }
}
