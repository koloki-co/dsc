// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

mod ai;
mod api_keys;
mod backup;
mod boards;
mod categories;
mod client;
mod emoji;
mod error;
mod explorer;
mod groups;
mod invites;
mod models;
mod notifications;
mod palettes;
mod permalinks;
mod plugins;
mod post_revisions;
mod rate_limit;
mod reports;
mod search;
mod settings;
mod staff_action_logs;
mod tags;
mod themes;
mod topics;
mod upcoming_changes;
mod uploads;
mod user_actions;
mod user_fields;
mod users;
mod webhooks;

pub(crate) use ai::{AI_LLMS_PATH, AI_SECRETS_PATH, AI_SPAM_PATH, ai_agent_path, ai_llm_path};
pub use ai::{
    AiAgentRef, AiChatbotAgent, AiFeature, AiGroupRef, AiLlmCatalogue, AiLlmModelPreset,
    AiLlmProviderPreset, AiLlmRef, AiLlmSummary, AiModule, AiModuleStatus, AiSecretSummary,
    AiSpamConfig, AiToggle,
};
pub(crate) use api_keys::api_key_revoke_path;
pub use api_keys::{ApiKeySummary, CreatedApiKey};
pub(crate) use boards::{
    BOARDS_PATH, board_archive_path, board_column_create_payload, board_column_path,
    board_columns_path, board_constraint_preview_payload, board_create_payload,
    board_move_column_path, board_move_column_payload, board_path, board_unarchive_path,
};
pub use boards::{
    Board, BoardAssignee, BoardCard, BoardCardTag, BoardCardTopic, BoardColumn, BoardDetail,
    BoardOwner, BoardUpdate, BoardUserRef,
};
pub(crate) use client::ResponseBody;
pub use client::{DiscourseClient, VersionInfo};
pub use explorer::{
    ExplorerParamInfo, ExplorerQueryCatalogue, ExplorerQueryDetails, ExplorerQuerySummary,
    ExplorerRunResult,
};
pub use groups::AddMembersOutcome;
pub(crate) use groups::{
    group_add_by_email_payload, group_add_by_username_payload, group_members_path,
    group_remove_by_username_path,
};
pub use invites::InviteResult;
pub(crate) use invites::{INVITE_PATH, invite_payload};
pub use models::*;
pub use notifications::{Notification, NotificationFilter, NotificationPage};
pub(crate) use palettes::color_schemes;
pub use permalinks::{
    PERMALINK_LIST_LIMIT, Permalink, PermalinkTarget, normalize_permalink_url, permalink_payload,
};
pub(crate) use permalinks::{PERMALINKS_PATH, permalink_path};
pub use post_revisions::{PostRevision, REVISION_VISIBILITY_LIMIT, revert_path};
pub use reports::{AdminReport, ReportPoint};
pub use search::SearchHit;
pub use settings::SiteSettingDetail;
pub(crate) use settings::{SITE_SETTINGS_PATH, site_setting_path};
pub use staff_action_logs::{StaffActionLog, StaffActionLogFilter, StaffLogLinkage, StaffLogUser};
pub use tags::TagGroupInfo;
pub use tags::{TagInfo, TagListTopic, TopicListTag};
pub use tags::{rename_tag_payload, topic_tags_payload};
pub use topics::{
    DeletedTopicSummary, PmTopicSummary, PostEditOptions, PostInfo, topic_title_payload,
};
pub use upcoming_changes::{
    UPCOMING_CHANGES_TOGGLE_PATH, UpcomingChange, UpcomingChangeDetail,
    upcoming_change_toggle_payload,
};
pub use uploads::UploadInfo;
pub(crate) use uploads::{UPLOAD_PATH, UploadFile, setting_upload_fields};
pub use user_actions::UserAction;
pub(crate) use users::{
    GRANT_ADMIN, GRANT_MODERATION, REVOKE_ADMIN, REVOKE_MODERATION, admin_user_action_path,
    silence_user_payload, suspend_user_payload, user_email_path, user_email_payload,
    validate_single_username,
};
pub use users::{UserDetail, UserSummary};
pub use webhooks::WebhookSummary;
pub(crate) use webhooks::{parse_webhook_url, redact_webhook_url, webhook_path, webhook_ping_path};
