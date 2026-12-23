// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

mod common;
use common::*;
use std::fs;
use std::process::Command;
use tempfile::TempDir;

#[test]
fn fish_scopes_nested_options_to_the_full_command_path() {
    use clap::CommandFactory;

    fn check(cmd: &clap::Command, path: &str, rules: &[&str]) {
        if path.split_whitespace().count() >= 3 {
            let guard = format!("-n \"__fish_dsc_using_path {path}\"");
            for option in cmd.get_arguments().filter_map(|arg| arg.get_long()) {
                let flag = format!(" -l {option} ");
                assert!(
                    rules
                        .iter()
                        .any(|line| line.contains(&guard) && line.contains(&flag)),
                    "Fish did not offer --{option} for dsc {path}"
                );
            }
        }
        for sub in cmd.get_subcommands().filter(|sub| sub.get_name() != "help") {
            for name in sub.get_name_and_visible_aliases() {
                check(sub, format!("{path} {name}").trim_start(), rules);
            }
        }
    }

    let dir = TempDir::new().unwrap();
    let config = write_temp_config(&dir, "");
    let output = run_dsc(&["completions", "fish"], &config);
    assert!(output.status.success());
    let script = String::from_utf8(output.stdout).unwrap();
    let installed = run_dsc(
        &[
            "completions",
            "install",
            "--shell",
            "fish",
            "--dir",
            dir.path().to_str().unwrap(),
        ],
        &config,
    );
    assert!(installed.status.success());
    assert!(
        fs::read_to_string(dir.path().join("dsc.fish")).unwrap() == script,
        "installed Fish script differs from stdout"
    );

    let rules: Vec<_> = script
        .lines()
        .filter(|line| line.contains("__fish_dsc_using_path "))
        .collect();
    let mut cli = dsc::cli::Cli::command();
    cli.build();
    check(&cli, "", &rules);
    // `board edit` must not match the last word of `board column edit`.
    assert!(script.contains("__fish_dsc_using_path board edit\""));
    assert!(
        !script
            .contains("__fish_dsc_using_subcommand board; and __fish_seen_subcommand_from edit\"")
    );
}

#[test]
fn completions_generate() {
    vprintln("e2e_completions: generate completions");
    let dir = TempDir::new().expect("tempdir");
    let config_path = write_temp_config(&dir, "");
    let out_dir = dir.path().join("completions");
    let out_dir_str = out_dir.to_str().expect("out dir");

    let output = run_dsc(&["completions", "bash", "--dir", out_dir_str], &config_path);
    assert!(output.status.success(), "bash completions failed");
    assert!(out_dir.join("dsc").exists(), "missing dsc");

    let output = run_dsc(&["completions", "zsh", "--dir", out_dir_str], &config_path);
    assert!(output.status.success(), "zsh completions failed");
    assert!(out_dir.join("_dsc").exists(), "missing _dsc");

    let output = run_dsc(&["completions", "fish", "--dir", out_dir_str], &config_path);
    assert!(output.status.success(), "fish completions failed");
    assert!(out_dir.join("dsc.fish").exists(), "missing dsc.fish");

    // `powershell` must be accepted verbatim (the value enum derives to
    // `power-shell`, so the canonical spelling the docs use is a named alias).
    let output = run_dsc(
        &["completions", "powershell", "--dir", out_dir_str],
        &config_path,
    );
    assert!(output.status.success(), "powershell completions failed");
    assert!(out_dir.join("dsc.ps1").exists(), "missing dsc.ps1");

    let output = run_dsc(
        &[
            "completions",
            "install",
            "--shell",
            "zsh",
            "--dir",
            out_dir_str,
        ],
        &config_path,
    );
    assert!(output.status.success(), "zsh install completions failed");
    assert!(out_dir.join("_dsc").exists(), "missing installed _dsc");

    let entries: Vec<_> = fs::read_dir(&out_dir)
        .expect("read completions dir")
        .filter_map(|entry| entry.ok())
        .collect();
    assert!(entries.len() >= 3, "unexpected completions count");

    // Completions are generated from the clap CLI, so newly-added commands
    // appear automatically - guard that a representative sample is present
    // (catches a command silently dropping out of the surface).
    let zsh = fs::read_to_string(out_dir.join("_dsc")).expect("read _dsc");
    for cmd in ["setup-s3", "sar", "audit", "version", "title"] {
        assert!(zsh.contains(cmd), "zsh completions missing `{cmd}`");
    }

    // The zsh post-processing rewrites every required or optional `<discourse>`
    // positional to the dynamic `_dsc_discourse_names` completer. That injection
    // is a fragile string match against clap_complete's output format, so assert
    // that no discourse argument falls through to `:_default`.
    assert!(
        zsh.contains("_dsc_discourse_names"),
        "dynamic discourse-name completion was not injected"
    );
    let mut discourse_args = 0;
    for argument_prefix in ["':discourse", "'::discourse"] {
        let mut idx = 0;
        while let Some(p) = zsh[idx..].find(argument_prefix) {
            let start = idx + p;
            let rest = &zsh[start..];
            let dynamic = rest.find(":_dsc_discourse_names'");
            let default = rest.find(":_default'");
            match (dynamic, default) {
                (Some(dy), Some(de)) => assert!(
                    dy < de,
                    "a `{argument_prefix}` arg still falls through to :_default"
                ),
                (None, Some(_)) => {
                    panic!("a `{argument_prefix}` arg still uses :_default")
                }
                _ => {}
            }
            discourse_args += 1;
            idx = start + argument_prefix.len();
        }
    }
    assert!(
        discourse_args > 5,
        "expected many `:discourse` positionals, found {discourse_args}"
    );

    let (_, update_args) = zsh
        .split_once("(update)\n_arguments")
        .expect("top-level update completion branch");
    let update_args = update_args
        .split_once("\n;;")
        .expect("top-level update completion branch terminator")
        .0;
    assert!(
        update_args.contains(":_dsc_discourse_names'"),
        "update discourse argument does not use the dynamic discourse completer"
    );
}

#[test]
fn install_never_writes_into_the_working_directory_for_an_empty_or_relative_xdg_data_home() {
    for xdg_data_home in ["", "relative-data"] {
        let sandbox = TempDir::new().expect("tempdir");
        let home = sandbox.path().join("home");
        let cwd = sandbox.path().join("cwd");
        fs::create_dir_all(&home).expect("mkdir home");
        fs::create_dir_all(&cwd).expect("mkdir cwd");

        let output = Command::new(env!("CARGO_BIN_EXE_dsc"))
            .args(["completions", "install", "--shell", "bash"])
            .current_dir(&cwd)
            .env("HOME", &home)
            .env("XDG_DATA_HOME", xdg_data_home)
            .output()
            .expect("run dsc");

        assert!(
            output.status.success(),
            "XDG_DATA_HOME={xdg_data_home:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            home.join(".local/share/bash-completion/completions/dsc")
                .is_file(),
            "XDG_DATA_HOME={xdg_data_home:?}: the completions belong under HOME"
        );
        assert_eq!(
            fs::read_dir(&cwd).expect("read cwd").count(),
            0,
            "XDG_DATA_HOME={xdg_data_home:?}: nothing may be written in the working directory"
        );
    }
}
