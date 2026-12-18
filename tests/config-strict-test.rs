// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! `dsc.toml` loads strictly (R101): a key or section `dsc` does not know
//! stops every command that reads the config. The error names the file, the
//! line and the key without repeating the line, and a command that writes
//! the config leaves the file as it was rather than dropping the key.

mod common;
use common::*;
use std::fs;
use tempfile::TempDir;

const SECRET: &str = "never-print-this-secret";
const FORUM: &str = "[[discourse]]\nname = \"myforum\"\nbaseurl = \"https://forum.example.com\"\n";

#[test]
fn an_unknown_key_or_section_stops_reads_and_writes_without_printing_the_line() {
    for (raw, line, field) in [
        // `api_key` for `apikey`: the refused line holds the API key.
        (format!("{FORUM}api_key = \"{SECRET}\"\n"), 4, "api_key"),
        // A section this version does not support, such as R100's proposal.
        (
            format!("{FORUM}\n[update_logging]\ndirectory = \"runs\"\n"),
            5,
            "update_logging",
        ),
    ] {
        let dir = TempDir::new().expect("tempdir");
        let config = write_temp_config(&dir, &raw);

        for args in [&["list"][..], &["add", "another"][..]] {
            let output = run_dsc(args, &config);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{args:?} must refuse: {raw}");
            assert!(
                stderr.contains(&format!(
                    "parsing config {} at line {line}, column ",
                    config.display()
                )) && stderr.contains(&format!("unknown field `{field}`")),
                "{args:?}: {stderr}"
            );
            assert!(
                !stderr.contains(SECRET),
                "{args:?} printed the API key: {stderr}"
            );
            assert!(
                output.stdout.is_empty(),
                "{args:?}: {}",
                String::from_utf8_lossy(&output.stdout)
            );
            assert_eq!(
                fs::read_to_string(&config).expect("read config"),
                raw,
                "{args:?} must leave the config as it was"
            );
        }
    }
}
