// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use crate::utils::{
    create_atomic_output, env_path, expand_tilde_or_original, expand_tilde_path, parse_hex_color,
    xdg_base_dir,
};
use anyhow::{Context, Result, anyhow};
use serde::de::Deserializer;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

mod edit;

/// Env var pointing at an explicit config file path. Wins over the discovered
/// search hierarchy; missing-file is an error, not a silent fall-through.
pub const ENV_CONFIG: &str = "DSC_CONFIG";

/// Env var pointing at the user config-home directory. Defaults to
/// `$XDG_CONFIG_HOME/dsc`, which itself defaults to `~/.config/dsc`.
/// `dsc` looks for `dsc.toml` inside this directory.
pub const ENV_CONFIG_HOME: &str = "DSC_CONFIG_HOME";

const RESERVED_TEMPLATE_VARIABLES: &[&str] = &["forum_baseurl", "forum_name", "forum_fullname"];

fn deserialize_opt_string_empty_as_none<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<String>::deserialize(deserializer)?;
    Ok(value.filter(|s| !s.is_empty()))
}

fn deserialize_opt_u64_zero_as_none<'de, D>(deserializer: D) -> Result<Option<u64>, D::Error>
where
    D: Deserializer<'de>,
{
    let value = Option::<u64>::deserialize(deserializer)?;
    Ok(value.filter(|v| *v != 0))
}

/// Top-level configuration for dsc. Every section refuses keys it does not
/// know, so a misspelt or unsupported setting stops the load instead of
/// being ignored.
#[derive(Debug, Serialize, Deserialize, Default, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub discourse: Vec<DiscourseConfig>,
    #[serde(default, skip_serializing_if = "HardenConfig::is_unset")]
    pub harden: HardenConfig,
    #[serde(default, skip_serializing_if = "TemplateConfig::is_empty")]
    pub template: TemplateConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<SnapshotConfig>,
}

/// Local installation snapshot settings in `[snapshot]`.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SnapshotConfig {
    pub directory: PathBuf,
}

/// `[template]` section of `dsc.toml`: global variables available to
/// `dsc render` across every forum, overridden by a matching
/// `[discourse.template]` key on the target forum. Flat string map only.
#[derive(Debug, Serialize, Deserialize, Default, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct TemplateConfig {
    #[serde(default)]
    pub vars: BTreeMap<String, String>,
}

impl TemplateConfig {
    fn is_empty(&self) -> bool {
        self.vars.is_empty()
    }
}

/// User overrides for `dsc harden` defaults. Every field is optional;
/// anything left unset falls back to the built-in defaults applied in
/// `commands::harden::resolve_options`. CLI flags override this block on
/// a per-run basis.
#[derive(Debug, Serialize, Deserialize, Default, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct HardenConfig {
    /// Username for the new sudo-enabled non-root account. Default: `discourse`.
    #[serde(default, deserialize_with = "deserialize_opt_string_empty_as_none")]
    pub new_user: Option<String>,
    /// SSH port to move the daemon to in stage 2. Default: 2227.
    #[serde(default, deserialize_with = "deserialize_opt_u64_zero_as_none")]
    pub ssh_port: Option<u64>,
    /// URL to fetch the Docker installer from. Default: `https://get.docker.com`.
    #[serde(default, deserialize_with = "deserialize_opt_string_empty_as_none")]
    pub docker_install_url: Option<String>,
    /// Whether to install Docker rootless. Default: true.
    #[serde(default)]
    pub docker_rootless: Option<bool>,
    /// Swap file size in GB. 0 to skip. Default: 2.
    #[serde(default)]
    pub swap_size_gb: Option<u32>,
    /// Cap on journald disk use. Default: `500M`.
    #[serde(default, deserialize_with = "deserialize_opt_string_empty_as_none")]
    pub journald_max_use: Option<String>,
    /// Timezone to set via `timedatectl`. Default: `UTC`.
    #[serde(default, deserialize_with = "deserialize_opt_string_empty_as_none")]
    pub timezone: Option<String>,
    /// Whether to enable unattended security upgrades. Default: true.
    #[serde(default)]
    pub unattended_security_upgrades: Option<bool>,
    /// Whether to install fail2ban. Default: true.
    #[serde(default)]
    pub fail2ban: Option<bool>,
    /// Whether to install mosh and open UDP 60000-61000. Default: false.
    #[serde(default)]
    pub mosh: Option<bool>,
    /// Override sshd `Ciphers` line. Defaults to dsc's policy overlay
    /// (drop legacy algorithms while preserving upstream defaults).
    #[serde(default, deserialize_with = "deserialize_opt_string_empty_as_none")]
    pub sshd_ciphers: Option<String>,
    /// Override sshd `KexAlgorithms` line. Defaults to dsc's policy overlay
    /// (prefer PQ-hybrid first, disable legacy SHA-1 DH groups).
    #[serde(default, deserialize_with = "deserialize_opt_string_empty_as_none")]
    pub sshd_kex: Option<String>,
    /// Override sshd `MACs` line. Defaults to dsc's policy overlay
    /// (disable legacy SHA-1/MD5 and short UMAC variants).
    #[serde(default, deserialize_with = "deserialize_opt_string_empty_as_none")]
    pub sshd_macs: Option<String>,
    /// Extra ufw `allow` rules applied after the standard set
    /// (e.g. `["3000/tcp", "192.168.1.0/24"]`).
    #[serde(default)]
    pub extra_ufw_allow: Option<Vec<String>>,
}

impl HardenConfig {
    /// True when every field is unset — no `[harden]` overrides at all.
    /// Used to omit an empty `[harden]` table from `save_config` output
    /// rather than writing back a header with nothing under it.
    fn is_unset(&self) -> bool {
        *self == HardenConfig::default()
    }
}

/// Configuration for a single Discourse install.
#[derive(Serialize, Deserialize, Default, Clone, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct DiscourseConfig {
    pub name: String,
    pub baseurl: String,
    #[serde(default, deserialize_with = "deserialize_opt_string_empty_as_none")]
    pub fullname: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string_empty_as_none")]
    pub apikey: Option<String>,
    #[serde(default, deserialize_with = "deserialize_opt_string_empty_as_none")]
    pub api_username: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_opt_u64_zero_as_none")]
    pub changelog_topic_id: Option<u64>,
    #[serde(default, deserialize_with = "deserialize_opt_string_empty_as_none")]
    pub ssh_host: Option<String>,
    /// SSH username for remote operations, when it differs from whatever
    /// `~/.ssh/config` would resolve for `ssh_host`. Written automatically
    /// by `dsc install` on a successful provisioning run; harmless to set
    /// by hand for a forum that was installed manually.
    #[serde(default, deserialize_with = "deserialize_opt_string_empty_as_none")]
    pub ssh_user: Option<String>,
    /// SSH port for remote operations, when it differs from 22 and isn't
    /// already resolved via `~/.ssh/config`. Written automatically by
    /// `dsc install` on a successful provisioning run.
    #[serde(default, deserialize_with = "deserialize_opt_u64_zero_as_none")]
    pub ssh_port: Option<u64>,
    /// Path to the Discourse Docker app configuration on the remote host.
    /// Defaults to `/var/discourse/containers/app.yml` when omitted.
    #[serde(default, deserialize_with = "deserialize_opt_string_empty_as_none")]
    pub app_yml_path: Option<String>,
    #[serde(default)]
    pub docker_rootless: Option<bool>,
    /// Discourse branch to compare against during `dsc update`. Most
    /// Discourse sites run `latest` (which tracks `main` closely); `stable`
    /// is used by sites that prefer less frequent updates. Default: `latest`.
    #[serde(default, deserialize_with = "deserialize_opt_string_empty_as_none")]
    pub discourse_branch: Option<String>,
    /// Cached theme-derived key colour for `dsc update` labels, as a strict
    /// `#RRGGBB` value. A cache of a user-selected colour, not an authority
    /// refreshed on every update; `dsc update` never writes this back. An
    /// unset or invalid value falls back to the deterministic hash colour.
    #[serde(default, deserialize_with = "deserialize_opt_string_empty_as_none")]
    pub update_colour: Option<String>,
    /// Per-forum template variables for `dsc render`, overriding
    /// `[template.vars]` globals of the same name and introducing new ones.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub template: BTreeMap<String, String>,
}

impl fmt::Debug for DiscourseConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DiscourseConfig")
            .field("name", &self.name)
            .field("baseurl", &self.baseurl)
            .field("fullname", &self.fullname)
            .field(
                "apikey",
                &self.apikey.as_ref().map(|_| "#####REDACTED#####"),
            )
            .field("api_username", &self.api_username)
            .field("tags", &self.tags)
            .field("changelog_topic_id", &self.changelog_topic_id)
            .field("ssh_host", &self.ssh_host)
            .field("ssh_user", &self.ssh_user)
            .field("ssh_port", &self.ssh_port)
            .field("app_yml_path", &self.app_yml_path)
            .field("docker_rootless", &self.docker_rootless)
            .field("discourse_branch", &self.discourse_branch)
            .field("update_colour", &self.update_colour)
            .field("template", &self.template)
            .finish()
    }
}

/// Load configuration from a TOML file.
pub fn load_config(path: &Path) -> Result<Config> {
    if !path.exists() {
        return Ok(Config::default());
    }
    let raw = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    let config = parse_config(path, &raw)?;
    warn_on_discourse_names(&config);
    warn_on_invalid_update_colour(&config);
    warn_on_reserved_template_vars(&config);
    Ok(config)
}

/// Parse `raw`, the contents of the config file at `path`. A failure names
/// the file, line and column and gives the parser's reason, but never
/// quotes the line: `toml`'s own error display repeats the source line,
/// which in `dsc.toml` can hold an API key. The error carries no source, so
/// printing its cause chain cannot bring that display back.
fn parse_config(path: &Path, raw: &str) -> Result<Config> {
    toml::from_str(raw).map_err(|error| {
        let reason = error.message().trim().replace('\n', "; ");
        match error.span() {
            Some(span) => {
                let (line, column) = line_and_column(raw, span.start);
                anyhow!(
                    "parsing config {} at line {line}, column {column}: {reason}",
                    path.display()
                )
            }
            None => anyhow!("parsing config {}: {reason}", path.display()),
        }
    })
}

/// The 1-based line and column of byte `offset` in `text`, counting the
/// column in characters.
fn line_and_column(text: &str, offset: usize) -> (usize, usize) {
    let mut line = 1;
    let mut column = 1;
    for (index, character) in text.char_indices() {
        if index >= offset {
            break;
        }
        if character == '\n' {
            line += 1;
            column = 1;
        } else {
            column += 1;
        }
    }
    (line, column)
}

/// User-defined template values can intentionally override built-ins, but
/// surface that choice because it changes the forum-derived render context.
fn warn_on_reserved_template_vars(config: &Config) {
    for key in config.template.vars.keys() {
        if RESERVED_TEMPLATE_VARIABLES.contains(&key.as_str()) {
            eprintln!(
                "warning: [template.vars].{} overrides reserved built-in template variable '{}'",
                key, key
            );
        }
    }
    for discourse in &config.discourse {
        for key in discourse.template.keys() {
            if RESERVED_TEMPLATE_VARIABLES.contains(&key.as_str()) {
                eprintln!(
                    "warning: [discourse.template].{} for '{}' overrides reserved built-in template variable '{}'",
                    key, discourse.name, key
                );
            }
        }
    }
}

/// Write a complete configuration. Commands editing loaded settings must
/// start a [`ConfigEdit`] before changing them so stale saves are refused.
///
/// If `path` is itself a symlink to an existing file — the common
/// dotfiles-management pattern, e.g. `~/.config/dsc/dsc.toml` symlinked
/// into a tracked dotfiles repo — writes are resolved to that real target
/// instead. The underlying atomic write (rename into place) would
/// otherwise silently replace the symlink itself with a plain file,
/// destroying the user's dotfiles link on the very first `dsc add`/
/// `import`/`install` that saves the config. A dangling symlink is left
/// alone; the write then fails with the existing, clearer "refusing to
/// write through symbolic link" error from `reject_symlink` rather than
/// this function inventing a new failure mode for that case.
///
/// An existing file is edited in place rather than replaced, so its
/// comments and layout survive (see the `edit` module).
pub fn save_config(path: &Path, config: &Config) -> Result<()> {
    let (edit, _) = ConfigEdit::read(path)?;
    edit.save(config)
}

/// One pending edit of a config file. Keep the exact input, including its
/// absence on first use. Never derive Debug: this text can contain secrets.
pub struct ConfigEdit<'a> {
    path: &'a Path,
    target: PathBuf,
    original: Option<String>,
}

impl<'a> ConfigEdit<'a> {
    fn read(path: &'a Path) -> Result<(Self, Config)> {
        let target = resolve_symlink_target(path);
        let original = read_existing(&target)?;
        let current = parse_config(path, original.as_deref().unwrap_or_default())?;
        Ok((
            Self {
                path,
                target,
                original,
            },
            current,
        ))
    }

    /// Start before prompts, site lookups or provisioning. Check for changes
    /// since dispatch loaded the config, without repeating load warnings.
    pub fn begin(path: &'a Path, loaded: &Config) -> Result<Self> {
        let (edit, current) = Self::read(path)?;
        if &current != loaded {
            return Err(edit.conflict());
        }
        Ok(edit)
    }

    fn conflict(&self) -> anyhow::Error {
        anyhow!(
            "{} changed while dsc was running; left it untouched. Review the latest file",
            self.path.display()
        )
    }

    /// Commit at most once, checking the target and its contents immediately
    /// before replacement. No lock is held while waiting for the user or site.
    pub fn save(self, config: &Config) -> Result<()> {
        let rewritten = toml::to_string_pretty(config).context("serializing config")?;
        let raw = match self.original.as_deref() {
            Some(current) if !current.trim().is_empty() => {
                edit_existing(&self.target, current, &rewritten)?
            }
            _ => rewritten,
        };
        let mut output = create_atomic_output(&self.target, true, true)?;
        output
            .file_mut()
            .write_all(raw.as_bytes())
            .with_context(|| format!("writing {}", self.path.display()))?;

        // Serialise cooperating Unix writers through the final read/rename.
        // Read by path after locking: a previous writer may have replaced
        // the inode between open and lock. Windows locks also block reads.
        #[cfg(unix)]
        let _lock = if self.original.is_some() {
            let file = match fs::File::open(&self.target) {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(self.conflict()),
                Err(e) => {
                    return Err(e).with_context(|| format!("opening {}", self.target.display()));
                }
            };
            file.try_lock()
                .with_context(|| format!("locking {} for save", self.path.display()))?;
            Some(file)
        } else {
            None
        };
        output.commit_checked(|| {
            if resolve_symlink_target(self.path) != self.target
                || read_existing(&self.target)? != self.original
            {
                return Err(self.conflict());
            }
            Ok(())
        })
    }
}

/// The text of the file at `path`, or `None` when there is no file yet.
fn read_existing(path: &Path) -> Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

/// `current`, the config file at `path`, edited to hold `rewritten`'s
/// settings while keeping its comments and layout.
fn edit_existing(path: &Path, current: &str, rewritten: &str) -> Result<String> {
    let edited = edit::edit_in_place(current, rewritten)?;
    ensure_same_settings(path, &edited, rewritten)?;
    Ok(edited)
}

/// Refuse an edited file that would not load exactly as a plain rewrite.
fn ensure_same_settings(path: &Path, edited: &str, rewritten: &str) -> Result<()> {
    let intended = parse_config(path, rewritten)?;
    if parse_config(path, edited).ok() != Some(intended) {
        return Err(anyhow!(
            "left {} unchanged: dsc could not keep its comments without also changing other settings. This is a bug in dsc; please report it",
            path.display()
        ));
    }
    Ok(())
}

fn resolve_symlink_target(path: &Path) -> PathBuf {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
        }
        _ => path.to_path_buf(),
    }
}

/// Find a discourse by name.
pub fn find_discourse<'a>(config: &'a Config, name: &str) -> Option<&'a DiscourseConfig> {
    config.discourse.iter().find(|d| d.name == name)
}

/// Find a discourse by name (mutable).
pub fn find_discourse_mut<'a>(
    config: &'a mut Config,
    name: &str,
) -> Option<&'a mut DiscourseConfig> {
    config.discourse.iter_mut().find(|d| d.name == name)
}

fn warn_on_discourse_names(config: &Config) {
    for discourse in &config.discourse {
        if discourse.name.chars().any(|ch| ch.is_whitespace()) {
            eprintln!(
                "Warning: discourse name '{}' contains whitespace. Prefer a short, slugified name without spaces; use 'fullname' for display.",
                discourse.name
            );
        }
    }
}

fn warn_on_invalid_update_colour(config: &Config) {
    for discourse in &config.discourse {
        if let Some(value) = discourse.update_colour.as_deref()
            && parse_hex_color(value).is_none()
        {
            eprintln!(
                "Warning: discourse '{}' has invalid update_colour '{}' (expected '#RRGGBB'); falling back to the default label colour.",
                discourse.name, value
            );
        }
    }
}

/// Where the active config came from. Used by `dsc config` to label the
/// active path so the user understands why a file outside the standard
/// hierarchy is in use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigSource {
    /// Explicit `--config`/`-c` flag.
    Flag(PathBuf),
    /// `$DSC_CONFIG` env var.
    EnvVar(PathBuf),
    /// First existing path from the search hierarchy.
    Discovered(PathBuf),
    /// No file found anywhere; fallback to `./dsc.toml` (created on first
    /// write command).
    Default(PathBuf),
}

impl ConfigSource {
    /// Resolved path, regardless of how it was selected.
    pub fn path(&self) -> &Path {
        match self {
            Self::Flag(p) | Self::EnvVar(p) | Self::Discovered(p) | Self::Default(p) => p,
        }
    }

    /// Short human label for the source, e.g. `via --config flag`.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Flag(_) => "via --config flag",
            Self::EnvVar(_) => "via $DSC_CONFIG",
            Self::Discovered(_) => "from search hierarchy",
            Self::Default(_) => "default (no config found)",
        }
    }
}

/// Resolve which config file to use, honouring the documented precedence:
///
/// 1. `--config <path>` / `-c` flag
/// 2. `$DSC_CONFIG` env var
/// 3. `./dsc.toml`
/// 4. `$DSC_CONFIG_HOME/dsc.toml` (default: `$XDG_CONFIG_HOME/dsc` -> `~/.config/dsc`)
/// 5. `$XDG_CONFIG_DIRS` entries (Unix only)
/// 6. `/etc/dsc/dsc.toml`, `/etc/dsc.toml`, `/usr/local/etc/dsc.toml` (Unix only)
///
/// Explicit selectors (1, 2) error if the named file does not exist; the
/// discovered hierarchy (3-6) silently skips missing entries. If nothing
/// matches, falls back to `./dsc.toml`.
pub fn resolve_config_source(flag: Option<PathBuf>) -> Result<ConfigSource> {
    resolve_config_source_with_env(flag, |k| std::env::var_os(k))
}

fn resolve_config_source_with_env<F>(flag: Option<PathBuf>, env: F) -> Result<ConfigSource>
where
    F: Fn(&str) -> Option<OsString> + Copy,
{
    if let Some(path) = flag {
        let path = expand_tilde_path(path).map_err(anyhow::Error::msg)?;
        if !path.exists() {
            return Err(anyhow!(
                "config file not found: {} (specified via --config)",
                path.display()
            ));
        }
        return Ok(ConfigSource::Flag(path));
    }

    if let Some(raw) = env(ENV_CONFIG) {
        let path = expand_tilde_path(PathBuf::from(raw)).map_err(anyhow::Error::msg)?;
        if !path.exists() {
            return Err(anyhow!(
                "config file not found: {} (specified via ${})",
                path.display(),
                ENV_CONFIG
            ));
        }
        return Ok(ConfigSource::EnvVar(path));
    }

    let candidates = config_search_paths_with_env(env);
    if let Some(found) = candidates.into_iter().find(|c| c.exists()) {
        return Ok(ConfigSource::Discovered(found));
    }

    Ok(ConfigSource::Default(PathBuf::from("dsc.toml")))
}

/// Returns the ordered list of candidate paths that `dsc` searches for a
/// config file when neither `--config` nor `$DSC_CONFIG` is set.
///
/// Order (first match wins):
/// 1. `./dsc.toml`
/// 2. `$DSC_CONFIG_HOME/dsc.toml` (default: `$XDG_CONFIG_HOME/dsc` -> `~/.config/dsc`)
/// 3. `$XDG_CONFIG_DIRS` entries as `<dir>/dsc/dsc.toml` (Unix only)
/// 4. `/etc/dsc/dsc.toml` (Unix only)
/// 5. `/etc/dsc.toml` (Unix only)
/// 6. `/usr/local/etc/dsc.toml` (Unix only)
///
/// Empty and relative `$HOME` and XDG values are skipped, so only step 1, or
/// a relative `$DSC_CONFIG_HOME`, resolves from the working directory.
pub fn config_search_paths() -> Vec<PathBuf> {
    config_search_paths_with_env(|k| std::env::var_os(k))
}

fn config_search_paths_with_env<F>(env: F) -> Vec<PathBuf>
where
    F: Fn(&str) -> Option<OsString>,
{
    let mut candidates = vec![PathBuf::from("dsc.toml")];

    // $DSC_CONFIG_HOME -> $XDG_CONFIG_HOME/dsc -> $HOME/.config/dsc. An empty
    // value counts as unset, and a relative $XDG_CONFIG_HOME or $HOME is
    // ignored, so neither can swap the home config for a working-directory
    // path. $DSC_CONFIG_HOME is dsc's own selector: like $DSC_CONFIG, a
    // relative value resolves from the working directory.
    let config_home = env_path(&env, ENV_CONFIG_HOME)
        .or_else(|| xdg_base_dir(&env, "XDG_CONFIG_HOME", ".config").map(|dir| dir.join("dsc")));
    if let Some(dir) = config_home {
        candidates.push(dir.join("dsc.toml"));
    }

    #[cfg(unix)]
    {
        // An empty $XDG_CONFIG_DIRS counts as unset; empty and relative
        // entries in it are skipped.
        match env("XDG_CONFIG_DIRS").filter(|dirs| !dirs.is_empty()) {
            Some(dirs) => candidates.extend(
                std::env::split_paths(&dirs)
                    .map(expand_tilde_or_original)
                    .filter(|dir| dir.is_absolute())
                    .map(|dir| dir.join("dsc").join("dsc.toml")),
            ),
            None => candidates.push(PathBuf::from("/etc/xdg/dsc/dsc.toml")),
        }
        candidates.push(PathBuf::from("/etc/dsc/dsc.toml"));
        candidates.push(PathBuf::from("/etc/dsc.toml"));
        candidates.push(PathBuf::from("/usr/local/etc/dsc.toml"));
    }

    candidates
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::ffi::{OsStr, OsString};
    use std::path::PathBuf;

    /// Build an env lookup closure over a fixed map. `None` for missing.
    fn env_from<'a>(
        pairs: &'a HashMap<&'static str, OsString>,
    ) -> impl Fn(&str) -> Option<OsString> + Copy + 'a {
        move |k: &str| pairs.get(k).cloned()
    }

    fn osstr<S: AsRef<OsStr>>(s: S) -> OsString {
        s.as_ref().to_os_string()
    }

    #[test]
    fn discourse_config_debug_redacts_api_key() {
        let discourse = DiscourseConfig {
            name: "private".to_string(),
            baseurl: "https://private.example".to_string(),
            apikey: Some("never-print-this-secret".to_string()),
            ..DiscourseConfig::default()
        };

        let debug = format!("{discourse:?}");
        assert!(debug.contains("#####REDACTED#####"));
        assert!(!debug.contains("never-print-this-secret"));
    }

    const SECRET: &str = "never-print-this-secret";

    fn refused(raw: &str) -> anyhow::Error {
        parse_config(Path::new("/configs/dsc.toml"), raw).expect_err("config should be refused")
    }

    /// `main` prints an error with `{:?}`, which includes every cause.
    fn assert_secret_not_printed(error: &anyhow::Error) {
        let printed = format!("{error:?}");
        assert!(!printed.contains(SECRET), "{printed}");
        assert_eq!(
            error.chain().count(),
            1,
            "no cause may carry toml's quoted line"
        );
    }

    #[test]
    fn malformed_config_error_names_the_file_and_position_without_quoting_the_line() {
        let error = refused(&format!(
            "[[discourse]]\nname = \"myforum\"\nbaseurl = \"https://forum.example.com\"\napikey = \"{SECRET}\n"
        ));
        let message = error.to_string();
        assert!(
            message.starts_with("parsing config /configs/dsc.toml at line 4, column "),
            "{message}"
        );
        assert_secret_not_printed(&error);
    }

    #[test]
    fn invalid_value_error_names_the_file_and_position() {
        let error = refused(
            "[[discourse]]\nname = \"myforum\"\nbaseurl = \"https://forum.example.com\"\nssh_port = \"twenty-two\"\n",
        );
        let message = error.to_string();
        assert!(
            message.starts_with("parsing config /configs/dsc.toml at line 4, column 12: "),
            "{message}"
        );
    }

    #[test]
    fn line_and_column_counts_characters_not_bytes() {
        let text = "a = \"ü\"\nbé = 1";
        let offset = text.find("= 1").expect("offset");
        assert_eq!(line_and_column(text, offset), (2, 4));
    }

    const FORUM: &str =
        "[[discourse]]\nname = \"myforum\"\nbaseurl = \"https://forum.example.com\"\n";

    #[test]
    fn every_section_refuses_a_key_it_does_not_know() {
        for (raw, field, line) in [
            (
                format!("update_logging = true\n{FORUM}"),
                "update_logging",
                1,
            ),
            (
                format!("{FORUM}[update_logging]\ndirectory = \"runs\"\n"),
                "update_logging",
                4,
            ),
            (format!("{FORUM}api_key = \"{SECRET}\"\n"), "api_key", 4),
            (format!("{FORUM}[harden]\nssh_prot = 2227\n"), "ssh_prot", 5),
            (
                format!("{FORUM}[template]\norganisation = \"Koloki\"\n"),
                "organisation",
                5,
            ),
            (
                format!("{FORUM}[snapshot]\ndirectory = \"snapshots\"\ndir = \"x\"\n"),
                "dir",
                6,
            ),
        ] {
            let error = refused(&raw);
            let message = error.to_string();
            assert!(
                message.starts_with(&format!(
                    "parsing config /configs/dsc.toml at line {line}, column "
                )),
                "{message}"
            );
            assert!(
                message.contains(&format!("unknown field `{field}`")),
                "{message}"
            );
            assert_secret_not_printed(&error);
        }
    }

    #[test]
    fn template_variable_tables_take_any_variable_name() {
        let raw = format!(
            "[template.vars]\norganisation = \"Koloki\"\nsupport_email = \"help@example.com\"\n\n{FORUM}\n[discourse.template]\ncommunity = \"My Forum\"\n"
        );
        let config = parse_config(Path::new("/configs/dsc.toml"), &raw).expect("free-form tables");
        assert_eq!(config.template.vars.len(), 2);
        assert_eq!(config.discourse[0].template.len(), 1);
    }

    #[test]
    fn the_example_config_loads() {
        let config = parse_config(
            Path::new("dsc.example.toml"),
            include_str!("../dsc.example.toml"),
        )
        .expect("dsc.example.toml must load");
        assert!(!config.discourse.is_empty());
    }

    #[test]
    fn the_field_reference_lists_exactly_the_discourse_keys_dsc_accepts() {
        // serde's unknown-field message lists every field the section takes.
        let message = refused(&format!("{FORUM}not_a_field = 1\n")).to_string();
        let accepted: std::collections::BTreeSet<&str> = message
            .split_once("expected one of ")
            .expect("serde lists the accepted fields")
            .1
            .split(", ")
            .map(|field| field.trim_matches('`'))
            .collect();
        let documented: std::collections::BTreeSet<&str> = include_str!("../docs/configuration.md")
            .split_once("## Field reference")
            .expect("field reference section")
            .1
            .split("\n## ")
            .next()
            .unwrap_or_default()
            .lines()
            .filter_map(|row| row.strip_prefix("| `")?.split_once('`'))
            .map(|(field, _)| field)
            .collect();
        assert_eq!(
            documented, accepted,
            "docs/configuration.md's field reference must list exactly the [[discourse]] keys dsc accepts"
        );
    }

    #[test]
    fn save_config_through_a_symlink_writes_the_target_and_preserves_the_link() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let dir = tempfile::tempdir().expect("tempdir");
            let real = dir.path().join("real-dsc.toml");
            fs::write(&real, "").unwrap();
            let link = dir.path().join("dsc.toml");
            symlink(&real, &link).unwrap();

            let config = Config {
                discourse: vec![DiscourseConfig {
                    name: "numun".to_string(),
                    baseurl: "https://communities.numun.fund".to_string(),
                    ..DiscourseConfig::default()
                }],
                ..Config::default()
            };
            save_config(&link, &config).expect("save through symlink must succeed");

            assert!(
                fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "the symlink at the config path must survive the write, not be replaced by a plain file"
            );
            let target_content = fs::read_to_string(&real).unwrap();
            assert!(target_content.contains("numun"));
            assert!(target_content.contains("communities.numun.fund"));

            // Reading back through the symlink (the normal `load_config`
            // path) sees the same content that was written.
            let reloaded = load_config(&link).unwrap();
            assert_eq!(reloaded.discourse[0].name, "numun");
        }
    }

    #[test]
    fn save_config_through_a_dangling_symlink_still_refuses_clearly() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;

            let dir = tempfile::tempdir().expect("tempdir");
            let missing_target = dir.path().join("does-not-exist.toml");
            let link = dir.path().join("dsc.toml");
            symlink(&missing_target, &link).unwrap();

            let err = save_config(&link, &Config::default()).unwrap_err();
            assert!(err.to_string().contains("symbolic link"));
        }
    }

    #[test]
    fn save_config_on_a_plain_path_is_unaffected() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dsc.toml");
        let config = Config {
            discourse: vec![DiscourseConfig {
                name: "plain".to_string(),
                baseurl: "https://plain.example".to_string(),
                ..DiscourseConfig::default()
            }],
            ..Config::default()
        };
        save_config(&path, &config).unwrap();
        assert!(
            !fs::symlink_metadata(&path)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(fs::read_to_string(&path).unwrap().contains("plain"));
    }

    #[test]
    fn save_config_omits_empty_harden_and_template_sections() {
        // Regression test: `toml::to_string_pretty` writes a bare `[section]`
        // header for a present-but-empty sub-table (unlike an `Option<T>`
        // field, which correctly disappears when `None`). Without
        // `skip_serializing_if`, every `save_config` call — including ones
        // triggered by `dsc add`/`import`/`install` — silently accumulated
        // `[harden]`, `[template.vars]`, and `[discourse.template]` noise
        // into a hand-written dsc.toml that never asked for any of them.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dsc.toml");
        let config = Config {
            discourse: vec![DiscourseConfig {
                name: "numun".to_string(),
                baseurl: "https://communities.numun.fund".to_string(),
                ..DiscourseConfig::default()
            }],
            ..Config::default()
        };
        save_config(&path, &config).unwrap();
        let written = fs::read_to_string(&path).unwrap();
        assert!(
            !written.contains("[harden]"),
            "empty [harden] must be omitted:\n{written}"
        );
        assert!(
            !written.contains("[template"),
            "empty [template.vars]/[discourse.template] must be omitted:\n{written}"
        );
    }

    #[test]
    fn save_config_keeps_harden_and_template_sections_when_set() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dsc.toml");
        let mut template_vars = BTreeMap::new();
        template_vars.insert("organisation".to_string(), "Koloki".to_string());
        let mut discourse_template = BTreeMap::new();
        discourse_template.insert("region".to_string(), "EU".to_string());
        let config = Config {
            discourse: vec![DiscourseConfig {
                name: "numun".to_string(),
                baseurl: "https://communities.numun.fund".to_string(),
                template: discourse_template,
                ..DiscourseConfig::default()
            }],
            harden: HardenConfig {
                new_user: Some("discourse".to_string()),
                ..HardenConfig::default()
            },
            template: TemplateConfig {
                vars: template_vars,
            },
            snapshot: Some(SnapshotConfig {
                directory: PathBuf::from("snapshots"),
            }),
        };
        save_config(&path, &config).unwrap();
        let written = fs::read_to_string(&path).unwrap();
        assert!(written.contains("[harden]"));
        assert!(written.contains(r#"new_user = "discourse""#));
        assert!(written.contains("[template.vars]"));
        assert!(written.contains(r#"organisation = "Koloki""#));
        assert!(written.contains("[discourse.template]"));
        assert!(written.contains(r#"region = "EU""#));
        assert!(written.contains("[snapshot]"));
        assert!(written.contains(r#"directory = "snapshots""#));
    }

    #[test]
    fn save_config_keeps_the_comments_in_an_existing_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dsc.toml");
        let original = format!(
            "# My forums\n{FORUM}apikey = \"key\"  # admin key\n\n# Paused\n# [[discourse]]\n# name = \"old\"\n"
        );
        fs::write(&path, &original).unwrap();
        let mut config = load_config(&path).unwrap();
        config.discourse.push(DiscourseConfig {
            name: "another".to_string(),
            baseurl: "https://another.example".to_string(),
            ..DiscourseConfig::default()
        });

        save_config(&path, &config).unwrap();

        let written = fs::read_to_string(&path).unwrap();
        assert_eq!(
            written,
            original.replace(
                "\n# Paused",
                "\n[[discourse]]\nname = \"another\"\nbaseurl = \"https://another.example\"\n\n# Paused"
            )
        );
        assert_eq!(load_config(&path).unwrap(), config);
    }

    #[test]
    fn save_config_refuses_a_file_that_changed_into_one_dsc_cannot_load() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("dsc.toml");
        let changed = format!("{FORUM}api_key = \"{SECRET}\"\n");
        fs::write(&path, &changed).unwrap();

        let error = save_config(&path, &Config::default()).unwrap_err();

        assert!(
            error.to_string().contains("unknown field `api_key`"),
            "{error}"
        );
        assert_secret_not_printed(&error);
        assert_eq!(fs::read_to_string(&path).unwrap(), changed);
    }

    #[test]
    fn config_edit_rejects_stale_input_and_never_leaves_staged_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dsc.toml");
        let raw = format!("{FORUM}apikey = \"{SECRET}\"\n");
        fs::write(&path, &raw).unwrap();
        let loaded = load_config(&path).unwrap();
        let edit = ConfigEdit::begin(&path, &loaded).unwrap();
        fs::write(&path, FORUM).unwrap();
        assert!(ConfigEdit::begin(&path, &loaded).is_err());
        let err = edit.save(&loaded).unwrap_err();
        assert!(err.to_string().contains("changed"));
        assert_secret_not_printed(&err);
        assert_eq!(fs::read_to_string(&path).unwrap(), FORUM);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn config_edit_distinguishes_missing_empty_and_comment_only_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dsc.toml");
        let config = Config::default();
        let missing = ConfigEdit::begin(&path, &config).unwrap();
        fs::write(&path, "").unwrap();
        assert!(missing.save(&config).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "");
        let empty = ConfigEdit::begin(&path, &config).unwrap();
        fs::write(&path, "# new comment\n").unwrap();
        assert!(empty.save(&config).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "# new comment\n");
        let present = ConfigEdit::begin(&path, &config).unwrap();
        fs::remove_file(&path).unwrap();
        assert!(present.save(&config).is_err());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn config_edit_refuses_a_competing_writer_and_releases_its_lock() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dsc.toml");
        fs::write(&path, FORUM).unwrap();
        let loaded = load_config(&path).unwrap();
        let first = ConfigEdit::begin(&path, &loaded).unwrap();
        let second = ConfigEdit::begin(&path, &loaded).unwrap();
        let writer = fs::File::open(&path).unwrap();
        writer.try_lock().unwrap();
        assert!(first.save(&Config::default()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), FORUM);
        // A parallel test can fork while the lock is held. Closing our copy
        // alone leaves the lock in place until the child closes its copy.
        writer.unlock().unwrap();
        second.save(&Config::default()).unwrap();
        assert_eq!(load_config(&path).unwrap(), Config::default());
    }

    #[cfg(unix)]
    #[test]
    fn config_edit_refuses_a_retargeted_symlink_even_with_identical_contents() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("dsc.toml");
        let first = dir.path().join("first");
        let second = dir.path().join("second");
        fs::write(&first, FORUM).unwrap();
        fs::write(&second, FORUM).unwrap();
        symlink(&first, &path).unwrap();
        let edit = ConfigEdit::begin(&path, &load_config(&path).unwrap()).unwrap();
        fs::remove_file(&path).unwrap();
        symlink(&second, &path).unwrap();
        assert!(edit.save(&Config::default()).is_err());
        assert_eq!(fs::read_link(&path).unwrap(), second);
        assert_eq!(fs::read_to_string(first).unwrap(), FORUM);
        assert_eq!(fs::read_to_string(second).unwrap(), FORUM);
    }

    #[test]
    fn an_edit_that_would_change_settings_is_refused() {
        let path = Path::new("/configs/dsc.toml");
        let rewritten = FORUM.to_string();
        ensure_same_settings(path, &rewritten, &rewritten).expect("same settings");
        let error = ensure_same_settings(path, &format!("{FORUM}ssh_port = 2222\n"), &rewritten)
            .unwrap_err();
        assert!(
            error
                .to_string()
                .starts_with("left /configs/dsc.toml unchanged"),
            "{error}"
        );
    }

    #[test]
    fn update_colour_parses_from_toml() {
        let config: Config = toml::from_str(
            r##"
            [[discourse]]
            name = "myforum"
            baseurl = "https://forum.example.com"
            update_colour = "#3f8f77"
            "##,
        )
        .unwrap();
        assert_eq!(
            config.discourse[0].update_colour.as_deref(),
            Some("#3f8f77")
        );
    }

    #[test]
    fn ssh_user_and_port_parse_from_toml() {
        let config: Config = toml::from_str(
            r#"
            [[discourse]]
            name = "myforum"
            baseurl = "https://forum.example.com"
            ssh_host = "myforum"
            ssh_user = "discourse"
            ssh_port = 2227
            "#,
        )
        .unwrap();
        assert_eq!(config.discourse[0].ssh_user.as_deref(), Some("discourse"));
        assert_eq!(config.discourse[0].ssh_port, Some(2227));
    }

    #[test]
    fn ssh_user_and_port_default_to_none() {
        let config: Config = toml::from_str(
            r#"
            [[discourse]]
            name = "myforum"
            baseurl = "https://forum.example.com"
            "#,
        )
        .unwrap();
        assert_eq!(config.discourse[0].ssh_user, None);
        assert_eq!(config.discourse[0].ssh_port, None);
    }

    #[test]
    fn update_colour_empty_string_is_none() {
        let config: Config = toml::from_str(
            r#"
            [[discourse]]
            name = "myforum"
            baseurl = "https://forum.example.com"
            update_colour = ""
            "#,
        )
        .unwrap();
        assert_eq!(config.discourse[0].update_colour, None);
    }

    #[test]
    fn warn_on_invalid_update_colour_does_not_panic_on_malformed_or_valid_values() {
        let config = Config {
            discourse: vec![
                DiscourseConfig {
                    name: "bad".to_string(),
                    baseurl: "https://bad.example".to_string(),
                    update_colour: Some("not-a-colour".to_string()),
                    ..DiscourseConfig::default()
                },
                DiscourseConfig {
                    name: "good".to_string(),
                    baseurl: "https://good.example".to_string(),
                    update_colour: Some("#3f8f77".to_string()),
                    ..DiscourseConfig::default()
                },
            ],
            ..Config::default()
        };
        warn_on_invalid_update_colour(&config);
    }

    #[test]
    fn flag_wins_over_env_and_discovery() {
        let dir = tempfile::tempdir().expect("tempdir");
        let flag_file = dir.path().join("flag.toml");
        let env_file = dir.path().join("env.toml");
        std::fs::write(&flag_file, "").unwrap();
        std::fs::write(&env_file, "").unwrap();

        let mut env = HashMap::new();
        env.insert(ENV_CONFIG, osstr(&env_file));
        let source =
            resolve_config_source_with_env(Some(flag_file.clone()), env_from(&env)).unwrap();
        assert!(matches!(source, ConfigSource::Flag(_)));
        assert_eq!(source.path(), flag_file);
    }

    #[test]
    fn missing_flag_path_errors() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("nope.toml");
        let env: HashMap<&'static str, OsString> = HashMap::new();
        let err = resolve_config_source_with_env(Some(missing), env_from(&env)).unwrap_err();
        assert!(err.to_string().contains("--config"));
    }

    #[test]
    fn dsc_config_env_wins_over_discovery() {
        let dir = tempfile::tempdir().expect("tempdir");
        let env_file = dir.path().join("env.toml");
        std::fs::write(&env_file, "").unwrap();
        let home_dir = dir.path().join("home");
        let dsc_dir = home_dir.join(".config").join("dsc");
        std::fs::create_dir_all(&dsc_dir).unwrap();
        std::fs::write(dsc_dir.join("dsc.toml"), "").unwrap();

        let mut env = HashMap::new();
        env.insert(ENV_CONFIG, osstr(&env_file));
        env.insert("HOME", osstr(&home_dir));
        let source = resolve_config_source_with_env(None, env_from(&env)).unwrap();
        assert!(matches!(source, ConfigSource::EnvVar(_)));
        assert_eq!(source.path(), env_file);
    }

    #[test]
    fn missing_dsc_config_env_path_errors() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("missing.toml");
        let mut env = HashMap::new();
        env.insert(ENV_CONFIG, osstr(&missing));
        let err = resolve_config_source_with_env(None, env_from(&env)).unwrap_err();
        assert!(err.to_string().contains("$DSC_CONFIG"));
    }

    #[test]
    fn dsc_config_home_redirects_step_4() {
        let dir = tempfile::tempdir().expect("tempdir");
        let custom_home = dir.path().join("custom");
        std::fs::create_dir_all(&custom_home).unwrap();
        std::fs::write(custom_home.join("dsc.toml"), "").unwrap();

        let mut env = HashMap::new();
        env.insert(ENV_CONFIG_HOME, osstr(&custom_home));
        let candidates = config_search_paths_with_env(env_from(&env));

        // Step 1: ./dsc.toml; step 2: $DSC_CONFIG_HOME/dsc.toml
        assert_eq!(candidates[0], PathBuf::from("dsc.toml"));
        assert_eq!(candidates[1], custom_home.join("dsc.toml"));
    }

    #[test]
    fn unset_config_home_reproduces_home_config_dsc() {
        // With nothing set except HOME, step 2 must resolve to
        // $HOME/.config/dsc/dsc.toml (today's behaviour).
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().to_path_buf();
        let mut env = HashMap::new();
        env.insert("HOME", osstr(&home));
        let candidates = config_search_paths_with_env(env_from(&env));
        assert_eq!(candidates[0], PathBuf::from("dsc.toml"));
        assert_eq!(
            candidates[1],
            home.join(".config").join("dsc").join("dsc.toml")
        );
    }

    #[test]
    fn xdg_config_home_default_used_when_dsc_config_home_unset() {
        // $XDG_CONFIG_HOME set, $DSC_CONFIG_HOME unset -> step 2 is
        // $XDG_CONFIG_HOME/dsc/dsc.toml.
        let dir = tempfile::tempdir().expect("tempdir");
        let xdg = dir.path().join("xdg");
        let mut env = HashMap::new();
        env.insert("XDG_CONFIG_HOME", osstr(&xdg));
        let candidates = config_search_paths_with_env(env_from(&env));
        assert_eq!(candidates[1], xdg.join("dsc").join("dsc.toml"));
    }

    #[test]
    fn dsc_config_home_overrides_xdg_config_home() {
        let dir = tempfile::tempdir().expect("tempdir");
        let xdg = dir.path().join("xdg");
        let dsc_home = dir.path().join("custom_dsc_home");
        let mut env = HashMap::new();
        env.insert("XDG_CONFIG_HOME", osstr(&xdg));
        env.insert(ENV_CONFIG_HOME, osstr(&dsc_home));
        let candidates = config_search_paths_with_env(env_from(&env));
        assert_eq!(candidates[1], dsc_home.join("dsc.toml"));
    }

    #[test]
    fn unset_everything_resolution_matches_legacy_order() {
        // Regression guard: with no env set, search order must be
        // exactly:
        //   1. ./dsc.toml
        //   (no step 2: no HOME -> no config-home candidate)
        //   3+. Unix system paths
        let env: HashMap<&'static str, OsString> = HashMap::new();
        let candidates = config_search_paths_with_env(env_from(&env));
        assert_eq!(candidates[0], PathBuf::from("dsc.toml"));
        #[cfg(unix)]
        {
            assert!(candidates.contains(&PathBuf::from("/etc/xdg/dsc/dsc.toml")));
            assert!(candidates.contains(&PathBuf::from("/etc/dsc/dsc.toml")));
            assert!(candidates.contains(&PathBuf::from("/etc/dsc.toml")));
            assert!(candidates.contains(&PathBuf::from("/usr/local/etc/dsc.toml")));
        }
    }

    #[test]
    fn no_config_anywhere_returns_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Point HOME at an empty dir so step 2 misses too. CWD-relative
        // `dsc.toml` may or may not exist depending on test runner pwd,
        // so we just assert the Default variant is reachable when nothing
        // is set.
        let mut env = HashMap::new();
        env.insert("HOME", osstr(dir.path()));
        // Only assert the source type when ./dsc.toml truly does not exist.
        if !PathBuf::from("dsc.toml").exists() {
            let source = resolve_config_source_with_env(None, env_from(&env)).unwrap();
            assert!(matches!(source, ConfigSource::Default(_)));
        }
    }

    #[test]
    fn empty_config_home_vars_count_as_unset() {
        // A set-but-empty $DSC_CONFIG_HOME or $XDG_CONFIG_HOME must not
        // turn step 2 into `dsc.toml` or `dsc/dsc.toml` in the working
        // directory; the home config stays the candidate.
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().to_path_buf();
        let home_config = home.join(".config").join("dsc").join("dsc.toml");
        // (set $DSC_CONFIG_HOME to "", set $XDG_CONFIG_HOME to "")
        for (empty_dsc_home, empty_xdg_home) in [(true, true), (true, false), (false, true)] {
            let mut env = HashMap::new();
            env.insert("HOME", osstr(&home));
            if empty_dsc_home {
                env.insert(ENV_CONFIG_HOME, osstr(""));
            }
            if empty_xdg_home {
                env.insert("XDG_CONFIG_HOME", osstr(""));
            }
            let candidates = config_search_paths_with_env(env_from(&env));
            assert_eq!(
                candidates[1], home_config,
                "empty DSC_CONFIG_HOME: {empty_dsc_home}, empty XDG_CONFIG_HOME: {empty_xdg_home}"
            );
        }
    }

    #[test]
    fn empty_dsc_config_home_falls_back_to_absolute_xdg_config_home() {
        let dir = tempfile::tempdir().expect("tempdir");
        let xdg = dir.path().join("xdg");
        let mut env = HashMap::new();
        env.insert(ENV_CONFIG_HOME, osstr(""));
        env.insert("XDG_CONFIG_HOME", osstr(&xdg));
        let candidates = config_search_paths_with_env(env_from(&env));
        assert_eq!(candidates[1], xdg.join("dsc").join("dsc.toml"));
    }

    #[test]
    fn relative_xdg_config_home_is_ignored() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().to_path_buf();
        let mut env = HashMap::new();
        env.insert("HOME", osstr(&home));
        env.insert("XDG_CONFIG_HOME", osstr("relative-xdg"));
        let candidates = config_search_paths_with_env(env_from(&env));
        assert_eq!(
            candidates[1],
            home.join(".config").join("dsc").join("dsc.toml")
        );
        assert!(
            candidates.iter().all(|c| !c.starts_with("relative-xdg")),
            "a relative $XDG_CONFIG_HOME must contribute no candidate: {candidates:?}"
        );
    }

    #[test]
    fn relative_dsc_config_home_still_resolves_against_working_directory() {
        // $DSC_CONFIG_HOME is dsc's own selector, not an XDG variable, so a
        // relative value is honoured like a relative $DSC_CONFIG.
        let mut env = HashMap::new();
        env.insert(ENV_CONFIG_HOME, osstr("conf"));
        let candidates = config_search_paths_with_env(env_from(&env));
        assert_eq!(candidates[1], PathBuf::from("conf").join("dsc.toml"));
    }

    /// The Unix candidates after the `$XDG_CONFIG_DIRS` ones, which never
    /// change.
    #[cfg(unix)]
    fn fixed_system_candidates() -> [PathBuf; 3] {
        [
            "/etc/dsc/dsc.toml",
            "/etc/dsc.toml",
            "/usr/local/etc/dsc.toml",
        ]
        .map(PathBuf::from)
    }

    #[cfg(unix)]
    #[test]
    fn empty_xdg_config_dirs_counts_as_unset() {
        let mut env = HashMap::new();
        env.insert("XDG_CONFIG_DIRS", osstr(""));
        let candidates = config_search_paths_with_env(env_from(&env));
        let mut expected = vec![
            PathBuf::from("dsc.toml"),
            PathBuf::from("/etc/xdg/dsc/dsc.toml"),
        ];
        expected.extend(fixed_system_candidates());
        assert_eq!(candidates, expected);
    }

    #[cfg(unix)]
    #[test]
    fn empty_and_relative_xdg_config_dirs_entries_are_ignored() {
        // Only the absolute entry contributes, and because the value is not
        // empty, the /etc/xdg default does not come back.
        let dir = tempfile::tempdir().expect("tempdir");
        let absolute = dir.path().join("sys");
        let mut env = HashMap::new();
        env.insert(
            "XDG_CONFIG_DIRS",
            osstr(format!(":relative::{}:", absolute.display())),
        );
        let candidates = config_search_paths_with_env(env_from(&env));
        let mut expected = vec![
            PathBuf::from("dsc.toml"),
            absolute.join("dsc").join("dsc.toml"),
        ];
        expected.extend(fixed_system_candidates());
        assert_eq!(candidates, expected);
    }

    #[test]
    fn hostile_home_and_xdg_values_add_no_working_directory_candidate() {
        // Whatever empty or relative values $HOME and the XDG variables
        // hold, only step 1 (`./dsc.toml`) may resolve from the working
        // directory.
        for home in ["", "relative-home"] {
            for xdg_config_home in ["", "relative-xdg"] {
                for xdg_config_dirs in ["", ":relative-sys:"] {
                    let env = HashMap::from([
                        ("HOME", osstr(home)),
                        ("XDG_CONFIG_HOME", osstr(xdg_config_home)),
                        ("XDG_CONFIG_DIRS", osstr(xdg_config_dirs)),
                    ]);
                    let candidates = config_search_paths_with_env(env_from(&env));
                    assert!(
                        candidates[1..].iter().all(|path| path.is_absolute()),
                        "HOME={home:?} XDG_CONFIG_HOME={xdg_config_home:?} \
                         XDG_CONFIG_DIRS={xdg_config_dirs:?}: {candidates:?}"
                    );
                }
            }
        }
    }
}
