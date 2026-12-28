// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! Disk space for launcher and opt-in cleanup of tagged base images (R116).

use super::*;
use crate::commands::ssh::run_ssh_text;

// Measured consumption before the December 2026 rebuilds, including OS
// packages, reached 4.75 GiB. Never count potential cleanup as free space.
const DOWNLOAD_ALLOWANCE: u64 = 5 * GIBIBYTE;

/// The standard launcher fast-forwards its checkout and restarts before building.
pub(super) fn fetch_target_base_image() -> Option<String> {
    let base = github_base("https://raw.githubusercontent.com");
    let template = Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .ok()?
        .get(format!(
            "{base}/discourse/discourse_docker/main/templates/web.template.yml"
        ))
        .header("User-Agent", "dsc-cli")
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .text_capped()
        .ok()?;
    parse_base_image(&template)
}

fn valid_tag(value: &str) -> bool {
    let Some(tag) = value.strip_prefix("discourse/base:") else {
        return false;
    };
    !tag.is_empty()
        && tag.len() <= 128
        && !tag.starts_with(['.', '-'])
        && tag
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
}

fn parse_base_image(template: &str) -> Option<String> {
    let mut values = template
        .lines()
        .filter_map(|line| line.strip_prefix("base_image:"));
    let raw = values.next()?.trim();
    let value = raw
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
        .unwrap_or(raw);
    (values.next().is_none() && valid_tag(value)).then(|| value.to_string())
}

/// The app config can override the web template. Only return an exit status.
fn check_templates(rootless: bool) -> String {
    let sudo = if rootless { "" } else { "sudo -n " };
    let check = shell_quote(include_str!("check-templates.awk"));
    format!("(cd /var/discourse && {sudo}awk {check} containers/app.yml) >/dev/null 2>&1 || exit 1")
}

/// Emit the template source followed by the daemon's exact cached tags.
/// Launcher only updates main (or its old name, master). Never print a Git URL.
pub(super) fn cache_command(rootless: bool) -> String {
    let git = if rootless { "git" } else { "sudo -n git" };
    let docker = docker(rootless);
    let templates = check_templates(rootless);
    format!(
        r#"{templates}
cd /var/discourse || exit 1
branch=$({git} symbolic-ref --short HEAD 2>/dev/null) || exit 1
case "$branch" in
  main|master)
    origin=$({git} remote get-url origin 2>/dev/null) || exit 1
    case "${{origin%.git}}" in
      https://github.com/discourse/discourse_docker|git@github.com:discourse/discourse_docker) ;;
      *) exit 1 ;;
    esac
    if [ "$branch" = main ]; then
      [ "$({git} rev-parse --abbrev-ref '@{{u}}' 2>/dev/null)" = origin/main ] || exit 1
    fi
    {git} merge-base --is-ancestor HEAD origin/main 2>/dev/null || exit 1
    {git} diff-index --quiet HEAD -- templates/web.template.yml 2>/dev/null || exit 1
    echo upstream ;;
  *) sed -n '/^base_image:/p' templates/web.template.yml || exit 1 ;;
esac
{docker} image ls --format '{{{{.Repository}}}}:{{{{.Tag}}}}' discourse/base"#
    )
}

pub(super) struct Requirement {
    pub minimum: u64,
    pub detail: String,
    pub target: Option<String>,
}

impl Requirement {
    pub fn resolve(minimum: u64, rebuild: bool, upstream: Option<&str>, cache: &[&str]) -> Self {
        if !rebuild {
            return Self {
                minimum,
                detail: "no rebuild planned".into(),
                target: None,
            };
        }
        let target = match cache {
            [source, tags @ ..] if tags.iter().all(|s| valid_tag(s)) => {
                if *source == "upstream" {
                    upstream.map(str::to_owned)
                } else {
                    parse_base_image(source)
                }
            }
            _ => None,
        };
        let cached = target.as_deref().is_some_and(|name| cache.contains(&name));
        let detail = match target.as_deref() {
            Some(name) if cached => format!("{name} cached"),
            Some(name) => format!("allow 5 GiB for {name} download"),
            None => "base image unknown, allow 5 GiB for a possible download".into(),
        };
        let minimum = if cached {
            minimum
        } else {
            minimum.saturating_add(DOWNLOAD_ALLOWANCE)
        };
        Self {
            minimum,
            detail,
            target,
        }
    }

    pub fn can_plan_removal(&self, rebuild: bool, tip: Option<&str>) -> bool {
        tip.is_some() && (!rebuild || self.target.is_some())
    }

    pub fn live(host: &str, rootless: bool, rebuild: bool, custom: bool) -> Self {
        let mut cache = String::new();
        if rebuild && !custom {
            cache = run_ssh_text(host, &cache_command(rootless)).unwrap_or_default();
        }
        let lines: Vec<_> = cache.lines().map(str::trim).collect();
        let upstream = if lines.first() == Some(&"upstream") {
            fetch_target_base_image()
        } else {
            None
        };
        Self::resolve(minimum_free_bytes(), rebuild, upstream.as_deref(), &lines)
    }
}

const INSPECT: &str = include_str!("inspect-images.sh");

fn script(rootless: bool, body: &str) -> String {
    format!(
        "dock() {{ {} \"$@\"; }}\n{}\n{INSPECT}\n{body}",
        docker(rootless),
        check_templates(rootless)
    )
}

pub(super) fn inventory_command(rootless: bool) -> String {
    script(rootless, "inventory")
}

#[derive(PartialEq, Eq)]
struct Image {
    id: String,
    size: u64,
    tag: String,
}

impl Image {
    fn description(&self) -> String {
        format!("{} ({} bytes, {})", self.tag, self.size, self.id)
    }
}

/// Only one exact discourse/base tag may be removed. In particular, never
/// turn a repository-filtered `image ls` row into permission to remove aliases.
pub(super) struct Inventory {
    identity: String,
    daemon: String,
    current_tag: String,
    unused: Vec<Image>,
    retained: std::collections::BTreeMap<String, u64>,
}

fn digest(id: &str) -> bool {
    id.strip_prefix("sha256:")
        .is_some_and(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()))
}

impl Inventory {
    pub fn parse(lines: &[&str]) -> Option<Self> {
        let [identity, entries @ .., "END"] = lines else {
            return None;
        };
        let fields: Vec<_> = identity.split_whitespace().collect();
        let [daemon, container, app, tag, current] = fields.as_slice() else {
            return None;
        };
        if !daemon
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b":-".contains(&c))
            || container.len() != 64
            || !container.bytes().all(|c| c.is_ascii_hexdigit())
            || !digest(app)
            || !digest(current)
            || !valid_tag(tag)
        {
            return None;
        }
        let mut seen = HashSet::new();
        let mut unused = Vec::new();
        let mut retained = std::collections::BTreeMap::new();
        for line in entries {
            let mut parts = line.split_whitespace();
            let id = parts.next()?;
            let size = parts.next()?.parse().ok()?;
            if !digest(id) || !seen.insert(id) {
                return None;
            }
            if id == *app || id == *current {
                continue;
            }
            let Some(name) = parts.next() else { continue };
            if name == *tag || !valid_tag(name) || parts.next().is_some() {
                retained.insert(id.to_string(), size);
                continue;
            }
            unused.push(Image {
                id: id.to_string(),
                size,
                tag: name.to_string(),
            });
        }
        Some(Self {
            identity: identity.to_string(),
            daemon: daemon.to_string(),
            current_tag: tag.to_string(),
            unused,
            retained,
        })
    }

    /// Show the current candidates, never promising that they will still be
    /// unused after the OS update, reboot and possible rebuild.
    pub fn preview(&self, rootless: bool, target: Option<&str>) -> Vec<String> {
        self.unused
            .iter()
            .filter(|image| Some(image.tag.as_str()) != target)
            .map(|image| {
                format!(
                    "If still unused and unchanged: `{}` for {}",
                    removal_command(rootless, image),
                    image.description()
                )
            })
            .collect()
    }

    pub fn capture(host: &str, rootless: bool) -> Option<Self> {
        let out = run_ssh_text(host, &inventory_command(rootless)).ok()?;
        Self::parse(&out.lines().collect::<Vec<_>>())
    }

    /// Read this *before* routine cleanup, which may remove stopped containers
    /// and destroy the evidence that a tagged image was in use.
    pub fn inspect(host: &str, rootless: bool, label: &str) -> Option<Self> {
        let result = Self::capture(host, rootless);
        match &result {
            None => stage(
                label,
                "Cannot verify the running base image and container references. Skipping tagged image cleanup.",
            ),
            Some(list) => {
                if list.unused.is_empty() {
                    stage(label, "No unused single-tag discourse/base images");
                }
                for (id, size) in &list.retained {
                    stage(
                        label,
                        &format!("Keeping unused {id} ({size} bytes): multiple or uncertain tags"),
                    );
                }
                for image in &list.unused {
                    stage(
                        label,
                        &format!("Unused base image: {}", image.description()),
                    );
                }
            }
        }
        result
    }

    /// Compare the daemon, running app, local template, current image and
    /// candidate again within the same SSH command as the non-forced removal.
    fn remove(&self, host: &str, rootless: bool, image: &Image) -> Result<bool> {
        let body = format!(
            r#"who=$(identity)
if [ "$who" != {expected} ]; then echo SKIP; exit 0; fi
if pgrep -f '[l]auncher rebuild' >/dev/null 2>&1; then echo SKIP; exit 0; else [ "$?" = 1 ] || exit 1; fi
description=$(describe {id})
if [ "$description" != {description} ]; then echo SKIP; exit 0; fi
set -- $who
refs=$(references "$2")
case "$refs" in *" $3 "*) ;; *) exit 1 ;; esac
case "$refs" in *" {id} "*) echo SKIP; exit 0 ;; esac
{remove} >/dev/null
after=$(identity)
[ "$after" = "$who" ] || exit 1
remaining=$(dock image ls --all --quiet --no-trunc)
found=false
for other in $remaining; do
    check_digest "$other"
    [ "$other" != {id} ] || exit 1
    if [ "$other" = "$5" ]; then found=true; fi
done
[ "$found" = true ] || exit 1
echo REMOVED"#,
            expected = shell_quote(&self.identity),
            id = image.id,
            description = shell_quote(&format!("{} {} {}", image.id, image.size, image.tag)),
            remove = removal_command(rootless, image),
        );
        let out = run_ssh_text(host, &script(rootless, &body))?;
        match out.trim() {
            "REMOVED" => Ok(true),
            "SKIP" => Ok(false),
            _ => Err(anyhow!("unconfirmed base image removal")),
        }
    }

    pub fn prune(
        &self,
        host: &str,
        rootless: bool,
        label: &str,
        initial: &Self,
        expected: Option<&str>,
    ) -> Vec<String> {
        let mut report = Vec::new();
        let same_build = match expected {
            Some(tag) => tag == self.current_tag,
            None => initial.identity == self.identity,
        };
        if initial.daemon != self.daemon || !same_build {
            stage(
                label,
                "The Docker daemon or running base differs from the plan. Skipping tagged image cleanup.",
            );
            return report;
        }
        if self.unused.is_empty() {
            return report;
        }
        let Ok(before) = get_root_disk_available_bytes(host) else {
            stage(
                label,
                "Could not measure free space. Skipping tagged image cleanup.",
            );
            return report;
        };
        for image in &self.unused {
            if !initial.unused.contains(image) {
                stage(
                    label,
                    &format!(
                        "Keeping {}: it was not an unused image with this tag at preflight",
                        image.tag
                    ),
                );
                continue;
            }
            match self.remove(host, rootless, image) {
                Ok(true) => report.push(format!(
                    "- [x] Removed unused base image `{}` (`{}`)",
                    image.tag, image.id
                )),
                Ok(false) => stage(
                    label,
                    &format!(
                        "Skipped {}: image, host or container state changed",
                        image.tag
                    ),
                ),
                Err(_) => {
                    stage(
                        label,
                        &format!(
                            "Removal of {} unconfirmed. Inspect Docker before retrying. Stopping tagged image cleanup.",
                            image.id
                        ),
                    );
                    break;
                }
            }
        }
        let after = get_root_disk_available_bytes(host)
            .map(format_gib)
            .unwrap_or_else(|_| "unknown".into());
        let measured = format!(
            "Root space available during base image cleanup: {} -> {after}",
            format_gib(before)
        );
        if report.is_empty() {
            stage(label, &measured);
        } else {
            report.push(format!("- {measured}"));
        }
        report
    }
}

fn removal_command(rootless: bool, image: &Image) -> String {
    format!("{} image rm --no-prune {}", docker(rootless), image.id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn require_one_unambiguous_tag() {
        assert_eq!(
            parse_base_image("run:\nbase_image: \"discourse/base:2.0.1\"\n").as_deref(),
            Some("discourse/base:2.0.1")
        );
        for text in [
            "params:\n",
            "base_image: evil; rm",
            "base_image: discourse/base:",
            "base_image: discourse/base:a\nbase_image: discourse/base:b",
            "base_image: discourse/base:a; echo bad",
        ] {
            assert_eq!(parse_base_image(text), None);
        }
    }

    #[test]
    fn incomplete_or_ambiguous_inventory_cannot_authorise_removal() {
        let identity = format!(
            "host {:064} sha256:{:064} discourse/base:current sha256:{:064}",
            1, 2, 3
        );
        let row = format!("sha256:{:064} 100 discourse/base:old", 4);
        let list = Inventory::parse(&[&identity, &row, "END"]).unwrap();
        assert_eq!(list.unused.len(), 1);
        assert!(list.preview(false, Some("discourse/base:old")).is_empty());
        assert!(Inventory::parse(&[&identity, &row]).is_none());
        assert!(Inventory::parse(&[&identity, &row, "END", "?"]).is_none());
        assert!(Inventory::parse(&[&identity, &row, &row, "END"]).is_none());
        assert!(
            Inventory::parse(&[&identity, "sha256:dead 1 discourse/base:old", "END"]).is_none()
        );
        let aliases = format!("{row} example/retained:latest");
        assert!(Inventory::parse(&[&identity, &aliases, &row, "END"]).is_none());
    }
}
