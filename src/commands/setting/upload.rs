// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! Upload one file in the selected setting's validation context (R59).

use crate::api::{
    DiscourseClient, SITE_SETTINGS_PATH, UPLOAD_PATH, UploadFile, setting_upload_fields,
    site_setting_path,
};
use crate::cli::ListFormat;
use crate::commands::common::{
    emit_with, ensure_api_credentials, not_found, render_form_fields, select_discourse,
};
use crate::config::Config;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

/// Upload and bind a single site setting. The server validates the file on POST.
pub fn upload_site_setting(
    config: &Config,
    discourse_name: &str,
    setting: &str,
    path: &Path,
    format: ListFormat,
    dry_run: bool,
) -> Result<()> {
    let discourse = select_discourse(config, Some(discourse_name))?;
    ensure_api_credentials(discourse)?;
    ensure!(
        !setting.is_empty()
            && setting != "bulk_update"
            && setting
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "expected a single site setting name"
    );
    let file = UploadFile::open(path)?;
    ensure!(file.size > 0, "empty upload file: {}", path.display());
    let client = DiscourseClient::new(discourse)?;
    let previous = current_value(&client, setting)?;
    if dry_run {
        return preview(
            &discourse.name,
            setting,
            path,
            file.size,
            previous.as_deref(),
            format,
        );
    }

    let upload = client.upload_for_setting(&file, setting)?;
    ensure!(upload.id > 0, "invalid upload ID; no binding attempted");
    ensure!(
        is_asset_url(&upload.url),
        "upload {} returned an invalid or sensitive raw URL; no binding attempted",
        upload.id
    );

    let status = bind_and_verify(&client, setting, previous.as_deref(), &upload.url)
        .with_context(|| format!(
            "{}: upload {} exists at {}; setting {setting}, previous value: {}. Check the setting before retrying",
            discourse.name, upload.id, upload.url, display_value(previous.as_deref())
        ))?;
    let result = json!({
        "discourse": discourse.name,
        "setting": setting,
        "previous_value": previous,
        "upload_id": upload.id,
        "upload_url": upload.url,
        "value": upload.url,
        "status": status,
    });
    emit_with(format, &result, || {
        println!(
            "{}: {setting} {status}: {} (upload {}, previous: {})",
            discourse.name,
            upload.url,
            upload.id,
            display_value(previous.as_deref())
        );
        Ok(())
    })
}

fn preview(
    discourse: &str,
    setting: &str,
    path: &Path,
    size: u64,
    previous: Option<&str>,
    format: ListFormat,
) -> Result<()> {
    let fields = setting_upload_fields(setting);
    let bind = site_setting_path(setting);
    let plan = json!({
        "discourse": discourse, "setting": setting, "status": "planned",
        "file": path.display().to_string(), "size_bytes": size, "previous_value": previous,
        "upload": {"method": "POST", "path": UPLOAD_PATH, "fields": BTreeMap::from(fields)},
        "recheck": SITE_SETTINGS_PATH,
        "bind": {"method": "PUT", "path": bind, "field": setting, "source": "url", "if_unchanged": true},
        "verify": SITE_SETTINGS_PATH,
    });
    emit_with(format, &plan, || {
        println!(
            "[dry-run] {discourse}: {setting}, previous value: {}",
            display_value(previous)
        );
        println!(
            "[dry-run] POST {UPLOAD_PATH} file={} ({size} bytes) {}",
            path.display(),
            render_form_fields(&fields)
        );
        println!(
            "[dry-run] GET {SITE_SETTINGS_PATH} again; skip if already bound, refuse a concurrent change"
        );
        println!(
            "[dry-run] PUT {bind} {setting}=<returned raw URL>; verify with GET {SITE_SETTINGS_PATH}"
        );
        Ok(())
    })
}

fn display_value(value: Option<&str>) -> &str {
    value.filter(|s| !s.is_empty()).unwrap_or("<unset>")
}

fn current_value(client: &DiscourseClient, setting: &str) -> Result<Option<String>> {
    let catalogue = client.setting_upload_catalogue()?;
    let rows = catalogue["site_settings"]
        .as_array()
        .context("missing site_settings array")?;
    let mut matching = rows.iter().filter(|row| row["setting"] == setting);
    let row = matching
        .next()
        .ok_or_else(|| not_found("setting", setting))?;
    ensure!(matching.next().is_none(), "ambiguous setting: {setting}");
    ensure!(
        row["type"] == "upload",
        "setting {setting} is not an upload setting"
    );
    ensure!(
        row["secret"] != true && row["hidden"] != true && row["configurable"] != false,
        "setting {setting} is secret, hidden or not configurable"
    );
    ensure!(
        row["hard_deprecated"] != true
            && row["deprecated"]["override"] != false
            && !(row["deprecated"] == true && row["override"] != true),
        "setting {setting} is deprecated"
    );
    match row.get("value") {
        Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() || is_asset_url(s) => Ok(Some(s.clone())),
        _ => bail!("missing, invalid or sensitive upload value for {setting}"),
    }
}

// Discourse returns the raw storage URL in both places. Never follow it,
// strip the storage host, or print signed links or embedded credentials.
fn is_asset_url(raw: &str) -> bool {
    if raw.contains(['?', '#', '\\']) || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    // URL parsers can repair malformed input (e.g. https:/host/file).
    // Discourse receives the original string, so require an explicit authority.
    let location = if let Some(rest) = raw.strip_prefix("//") {
        rest
    } else if raw.starts_with('/') {
        return raw.len() > 1 && !raw.ends_with('/');
    } else if let Some((scheme, rest)) = raw.split_once("://")
        && (scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http"))
    {
        rest
    } else {
        return false;
    };
    let Some((host, _)) = location.split_once('/') else {
        return false;
    };
    !host.is_empty()
        && !host.contains('@')
        && reqwest::Url::parse(&format!("https://{location}"))
            .is_ok_and(|url| url.has_host() && !url.path().ends_with('/'))
}

fn bind_and_verify(
    client: &DiscourseClient,
    setting: &str,
    previous: Option<&str>,
    requested: &str,
) -> Result<&'static str> {
    // Uploads can take time. Avoid overwriting a change made during the POST.
    let current = current_value(client, setting)
        .context("could not recheck the setting; no binding attempted")?;
    if current.as_deref() == Some(requested) {
        return Ok("unchanged");
    }
    ensure!(
        current.as_deref() == previous,
        "setting changed during upload to {}; no binding attempted",
        display_value(current.as_deref())
    );

    // Even a failed PUT can leave the new value in place (e.g. a lost reply).
    let binding = client.bind_setting_upload(setting, requested);
    let observed = current_value(client, setting);
    if let Err(error) = binding {
        let state = match &observed {
            Ok(value) => format!("observed value: {}", display_value(value.as_deref())),
            Err(_) => "current value unknown".to_owned(),
        };
        return Err(error.context(format!("binding failed; {state}")));
    }
    let observed = observed.context("binding accepted but current value unknown")?;
    ensure!(
        observed.as_deref() == Some(requested),
        "verification failed: requested {requested}, observed {}",
        display_value(observed.as_deref())
    );
    Ok("updated")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_accepts_raw_asset_urls_safe_to_display() {
        for url in [
            "/uploads/logo.png",
            "//storage.example/logo.png",
            "http://storage.example:8080/logo.png",
            "https://cdn.example/logo.png",
        ] {
            assert!(is_asset_url(url), "{url}");
        }
        for url in [
            "",
            " ",
            "/",
            "///host/path",
            "https:/host/path",
            "https://host/",
            "upload://short",
            "data:text/plain,body",
            "https://user:pass@host/path",
            "//user@host/path",
            "/uploads/logo?signature=secret",
            "/uploads/logo#token",
            "/logo\n",
        ] {
            assert!(!is_asset_url(url), "{url}");
        }
    }
}
