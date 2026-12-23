// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use super::client::{DiscourseClient, ResponseBody};
use super::error::http_error;
use anyhow::{Context, Result, anyhow, ensure};
use reqwest::blocking::{
    Response,
    multipart::{Form, Part},
};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;

pub(crate) const UPLOAD_PATH: &str = "/uploads.json";

/// Keep the checked file open across catalogue reads and any 429 retries.
pub(crate) struct UploadFile {
    file: File,
    name: String,
    pub(crate) size: u64,
}

impl UploadFile {
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("upload requires a UTF-8 filename")?;
        // Check before opening: opening a FIFO could block indefinitely.
        ensure!(path.is_file(), "not a regular file: {}", path.display());
        let file = File::open(path).with_context(|| format!("reading {}", path.display()))?;
        let metadata = file.metadata()?;
        ensure!(metadata.is_file(), "not a regular file: {}", path.display());
        Ok(Self {
            file,
            name: name.to_owned(),
            size: metadata.len(),
        })
    }

    fn form(&self, fields: &[(&str, &str)]) -> Result<Form> {
        let mut file = self.file.try_clone()?;
        ensure!(
            file.metadata()?.len() == self.size,
            "upload size changed; check the file before retrying"
        );
        // Clones share the file position. Restart from byte zero on every attempt.
        file.rewind()?;
        let part =
            Part::reader_with_length(file.take(self.size), self.size).file_name(self.name.clone());
        let mut form = Form::new().part("file", part);
        for &(key, value) in fields {
            form = form.text(key.to_owned(), value.to_owned());
        }
        Ok(form)
    }
}

/// Multipart fields shared by the preview and the setting upload request.
pub(crate) fn setting_upload_fields(setting: &str) -> [(&'static str, &str); 4] {
    [
        ("upload_type", "site_setting"),
        ("for_site_setting", "true"),
        ("site_setting_name", setting),
        ("synchronous", "true"),
    ]
}

#[derive(Deserialize)]
pub(crate) struct SettingUpload {
    pub(crate) id: u64,
    pub(crate) url: String,
}

// A failed request can include an authenticated URL or an echoed server
// message. Keep the HTTP status and standard hint, never that content.
pub(super) fn setting_upload_response(response: Result<Response>, action: &str) -> Result<String> {
    let response = response
        .map_err(|_| anyhow!("{action} was not confirmed; check the forum before retrying"))?;
    let status = response.status();
    if !status.is_success() {
        let hint = if status == reqwest::StatusCode::UNPROCESSABLE_ENTITY {
            "check the setting and its file type and size restrictions"
        } else {
            "response body omitted"
        };
        return Err(http_error(action, status, hint));
    }
    response
        .text_capped()
        .map_err(|_| anyhow!("could not read {action} response; check the forum before retrying"))
}

/// Distilled fields from `/uploads.json` — the response carries more (id,
/// width/height, dominant_color, etc.) but these are the ones every caller
/// will reach for.
#[derive(Debug, Deserialize, Serialize, Clone)]
pub struct UploadInfo {
    pub id: u64,
    pub url: String,
    #[serde(default)]
    pub short_url: Option<String>,
    #[serde(default)]
    pub short_path: Option<String>,
    pub original_filename: String,
    pub filesize: u64,
    #[serde(default)]
    pub width: Option<u64>,
    #[serde(default)]
    pub height: Option<u64>,
}

impl DiscourseClient {
    fn send_upload(&self, file: &UploadFile, fields: &[(&str, &str)]) -> Result<Response> {
        self.send_retrying(|| Ok(self.post(UPLOAD_PATH)?.multipart(file.form(fields)?)))
    }

    /// Ask Discourse to apply the named setting's upload rules. The response
    /// can echo file content on errors, so only expose the HTTP status and hint.
    pub(crate) fn upload_for_setting(
        &self,
        file: &UploadFile,
        setting: &str,
    ) -> Result<SettingUpload> {
        let text = setting_upload_response(
            self.send_upload(file, &setting_upload_fields(setting)),
            "setting upload",
        )?;
        serde_json::from_str(&text).map_err(|_| {
            anyhow!("invalid setting upload response: expected an upload ID and raw URL; no binding attempted")
        })
    }

    /// Upload a file. `upload_type` is Discourse's `upload_type` field - typical
    /// values: `composer` (default; for embedding in posts), `avatar`,
    /// `profile_background`, `card_background`, `custom_emoji`.
    pub fn upload_file(&self, file_path: &Path, upload_type: &str) -> Result<UploadInfo> {
        let file = UploadFile::open(file_path)?;
        let response = self.send_upload(
            &file,
            &[("upload_type", upload_type), ("synchronous", "true")],
        )?;
        let status = response.status();
        let text = response
            .text_capped()
            .context("reading upload response body")?;
        if !status.is_success() {
            return Err(http_error("upload request", status, &text));
        }
        let info: UploadInfo = serde_json::from_str(&text).context("parsing upload response")?;
        Ok(info)
    }
}
