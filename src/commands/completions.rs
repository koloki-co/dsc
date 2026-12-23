// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

use crate::cli::{Cli, CompletionCommand, CompletionShell};
use crate::utils::{ensure_dir, env_base_dir};
use anyhow::{Context, Result, anyhow};
use clap::{Command, CommandFactory};
use clap_complete::{Shell, generate};
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub fn run(
    command: Option<CompletionCommand>,
    shell: Option<CompletionShell>,
    dir: Option<&Path>,
) -> Result<()> {
    match command {
        Some(CompletionCommand::Install { shell, dir }) => {
            let shell = shell.or_else(detect_shell).ok_or_else(|| {
                anyhow!("could not detect shell; pass --shell bash|zsh|fish|powershell")
            })?;
            let dir = dir
                .map(Ok)
                .unwrap_or_else(|| default_completion_dir(shell))?;
            write_completions(shell, Some(&dir))?;
            print_install_note(shell, &dir);
            Ok(())
        }
        None => {
            let shell =
                shell.ok_or_else(|| anyhow!("missing shell; try `dsc completions install`"))?;
            write_completions(shell, dir)
        }
    }
}

/// Render the same script for stdout, packaging and per-user installs.
pub fn write_completions(shell: CompletionShell, dir: Option<&Path>) -> Result<()> {
    let mut cmd = Cli::command();
    let name = cmd.get_name().to_string();
    let generator: Shell = shell.into();
    let mut buffer = Vec::new();
    generate(generator, &mut cmd, name, &mut buffer);
    let script = String::from_utf8(buffer).context("decoding completions")?;
    let script = match shell {
        CompletionShell::Zsh => {
            inject_zsh_dynamic_discourse_completion(inject_zsh_sort_style(script))
        }
        CompletionShell::Fish => complete_nested_fish_commands(&cmd, script)?,
        _ => script,
    };
    match dir {
        Some(dir) => {
            ensure_dir(dir)?;
            let path = dir.join(completion_filename(shell));
            fs::write(&path, script).with_context(|| format!("writing {}", path.display()))?;
            println!("Completion script written to: {}", path.display());
        }
        None => io::stdout().lock().write_all(script.as_bytes())?,
    }
    Ok(())
}

fn fish_subcommands(cmd: &Command) -> impl Iterator<Item = (&str, &Command)> {
    cmd.get_subcommands()
        .filter(|sub| sub.get_name() != "help")
        .flat_map(|sub| {
            sub.get_name_and_visible_aliases()
                .into_iter()
                .map(move |name| (name, sub))
        })
}

// clap_complete 4.6 stops after two subcommands. Generate each third-level
// command in isolation so clap still owns quoting, value hints and choices.
fn complete_nested_fish_commands(root: &Command, mut script: String) -> Result<String> {
    // Parse options only up to the next command. A config path or positional
    // named "edit" must not enable the options of `board edit`.
    script.push_str(
        r#"
function __fish_dsc_using_path
    set -l path $argv
    set -l cmd (commandline -opc)
    set -l specs (__fish_dsc_global_optspecs)
    for part in $path
        argparse -s $specs -- $cmd[2..] 2>/dev/null; or return 1
        test "$argv[1]" = "$part"; or return 1
        set cmd $argv
    end
    return 0
end

"#,
    );
    for (family, cmd) in fish_subcommands(root) {
        if !fish_subcommands(cmd).any(|(_, sub)| sub.has_subcommands()) {
            continue;
        }
        // A loose word match also offers `board edit` flags on `board column edit`.
        script = script.replace(
            &format!("__fish_dsc_using_subcommand {family}; and __fish_seen_subcommand_from "),
            &format!("__fish_dsc_using_path {family} "),
        );
        for (group, sub) in fish_subcommands(cmd).filter(|(_, sub)| sub.has_subcommands()) {
            let scope = format!("__fish_dsc_using_path {family} {group}");
            // The empty final word matches only until the user picks a verb.
            script = script.replace(&format!("{scope}\""), &format!("{scope} ''\""));
            for (verb, leaf) in fish_subcommands(sub) {
                let mut rules = Vec::new();
                generate(Shell::Fish, &mut leaf.clone(), "dsc", &mut rules);
                let rules = String::from_utf8(rules).context("decoding nested Fish completions")?;
                script.push_str(&rules.replace(
                    "complete -c dsc ",
                    &format!("complete -c dsc -n \"{scope} {verb}\" "),
                ));
            }
        }
    }
    Ok(script)
}

fn completion_filename(shell: CompletionShell) -> &'static str {
    match shell {
        CompletionShell::Bash => "dsc",
        CompletionShell::Zsh => "_dsc",
        CompletionShell::Fish => "dsc.fish",
        CompletionShell::PowerShell => "dsc.ps1",
    }
}

fn detect_shell() -> Option<CompletionShell> {
    let shell = env::var("SHELL").ok()?;
    let name = Path::new(&shell).file_name()?.to_string_lossy();
    match name.as_ref() {
        "bash" => Some(CompletionShell::Bash),
        "zsh" => Some(CompletionShell::Zsh),
        "fish" => Some(CompletionShell::Fish),
        _ => None,
    }
}

fn default_completion_dir(shell: CompletionShell) -> Result<PathBuf> {
    default_completion_dir_from(shell, |key| env::var_os(key))
}

/// The per-user completion directory for `shell`. Empty and relative home
/// and XDG values are ignored, so completions never land in the working
/// directory.
fn default_completion_dir_from(
    shell: CompletionShell,
    env: impl Fn(&str) -> Option<OsString>,
) -> Result<PathBuf> {
    let home = env_base_dir(&env, "HOME")
        .or_else(|| env_base_dir(&env, "USERPROFILE"))
        .ok_or_else(|| anyhow!("could not determine home directory; pass --dir"))?;
    let xdg_or_home = |var: &str, home_default: &str| {
        env_base_dir(&env, var).unwrap_or_else(|| home.join(home_default))
    };
    Ok(match shell {
        CompletionShell::Bash => {
            xdg_or_home("XDG_DATA_HOME", ".local/share").join("bash-completion/completions")
        }
        CompletionShell::Zsh => home.join(".zfunc"),
        CompletionShell::Fish => xdg_or_home("XDG_CONFIG_HOME", ".config").join("fish/completions"),
        CompletionShell::PowerShell => home.join(".config/powershell/completions"),
    })
}

fn print_install_note(shell: CompletionShell, dir: &Path) {
    match shell {
        CompletionShell::Zsh => {
            println!("Add this before `compinit` in ~/.zshrc if it is not already there:");
            println!("  fpath=({} $fpath)", dir.display());
            println!("Then restart zsh or run `autoload -Uz compinit && compinit`.");
        }
        CompletionShell::PowerShell => {
            println!("Add this to your PowerShell profile if it is not already there:");
            println!("  . {}/dsc.ps1", dir.display());
        }
        _ => println!("Restart your shell to load the updated completions."),
    }
}

fn inject_zsh_sort_style(mut content: String) -> String {
    let style = "zstyle ':completion:*:dsc:*' sort false";
    if content.contains(style) {
        return content;
    }
    let marker = "autoload -U is-at-least\n";
    if let Some(pos) = content.find(marker) {
        let insert_at = pos + marker.len();
        content.insert_str(insert_at, &format!("\n{}\n", style));
        return content;
    }
    format!("{}\n\n{}", style, content)
}

fn inject_zsh_dynamic_discourse_completion(mut content: String) -> String {
    if !content.contains("_dsc_discourse_names()") {
        let marker = "autoload -U is-at-least\n";
        let function = "\n_dsc_discourse_names() {\n\
    local config_path\n\
    local i\n\
    for i in {1..$#words}; do\n\
        if [[ ${words[$i]} == -c || ${words[$i]} == --config ]]; then\n\
            config_path=${words[$((i+1))]}\n\
        elif [[ ${words[$i]} == --config=* ]]; then\n\
            config_path=${words[$i]#--config=}\n\
        fi\n\
    done\n\
\n\
    local cmd=(dsc list --format plaintext)\n\
    if [[ -n ${config_path:-} ]]; then\n\
        cmd+=(-c \"$config_path\")\n\
    fi\n\
\n\
    local -a names\n\
    names=(${(f)\"$(command ${cmd[@]} 2>/dev/null | sed 's/ - .*//')\"})\n\
    _describe -t discourses 'discourses' names\n\
}\n";
        if let Some(pos) = content.find(marker) {
            let insert_at = pos + marker.len();
            content.insert_str(insert_at, function);
        } else {
            content = format!("{}{}", function.trim_start(), content);
        }
    }

    replace_discourse_arg_completion(content)
}

/// Replace `:_default` with `:_dsc_discourse_names` for all required and
/// optional `discourse` positional args across every subcommand.
fn replace_discourse_arg_completion(content: String) -> String {
    // Clap emits `:discourse` for required positionals and `::discourse` for
    // optional ones. Replacing the generated completion here keeps candidates
    // dynamic without hand-maintaining the command tree.
    let mut result = String::with_capacity(content.len());
    let mut remaining = content.as_str();

    while let Some(pos) = remaining.find("'") {
        result.push_str(&remaining[..pos]);
        let after = &remaining[pos..];
        let argument_prefix = if after.starts_with("':discourse") {
            "':discourse"
        } else if after.starts_with("'::discourse") {
            "'::discourse"
        } else {
            result.push('\'');
            remaining = &after[1..];
            continue;
        };

        if let Some(default_pos) = after.find(":_default'") {
            result.push_str(&after[..default_pos]);
            result.push_str(":_dsc_discourse_names'");
            remaining = &after[default_pos + ":_default'".len()..];
        } else {
            result.push_str(&after[..argument_prefix.len()]);
            remaining = &after[argument_prefix.len()..];
        }
    }
    result.push_str(remaining);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zsh_install_defaults_to_zfunc() {
        let dir = default_completion_dir(CompletionShell::Zsh)
            .expect("test environment has a home directory");

        assert!(dir.ends_with(".zfunc"));
    }

    #[test]
    fn install_dir_ignores_empty_and_relative_home_and_xdg_values() {
        let home = std::env::temp_dir().join("home");
        let home_value = home.to_str().expect("UTF-8 temp dir");
        let dir_for = |shell, pairs: &[(&str, &str)]| {
            default_completion_dir_from(shell, crate::utils::env_of(pairs))
        };
        for value in ["", "relative"] {
            assert_eq!(
                dir_for(
                    CompletionShell::Bash,
                    &[("XDG_DATA_HOME", value), ("HOME", home_value)]
                )
                .unwrap(),
                home.join(".local/share/bash-completion/completions"),
                "XDG_DATA_HOME={value:?}"
            );
            assert_eq!(
                dir_for(
                    CompletionShell::Fish,
                    &[("XDG_CONFIG_HOME", value), ("HOME", home_value)]
                )
                .unwrap(),
                home.join(".config/fish/completions"),
                "XDG_CONFIG_HOME={value:?}"
            );
            // An unusable HOME falls through to USERPROFILE, then refuses.
            assert_eq!(
                dir_for(
                    CompletionShell::Zsh,
                    &[("HOME", value), ("USERPROFILE", home_value)]
                )
                .unwrap(),
                home.join(".zfunc"),
                "HOME={value:?}"
            );
            assert!(
                dir_for(CompletionShell::Zsh, &[("HOME", value)]).is_err(),
                "HOME={value:?}"
            );
        }
    }
}
