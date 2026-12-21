// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! Commands that change `dsc.toml` edit it in place (R106): comments,
//! including a commented-out forum, survive `dsc add`, `import`, `list tidy` and
//! `dsc list rm`. `src/config/edit.rs` covers the layout rules in detail.

mod common;
use common::*;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::Path;
use tempfile::TempDir;

const CONFIG: &str = r#"# My forums

[[discourse]]
name = "zeta"
fullname = "Zeta"
baseurl = "https://zeta.example"  # production

# Paused until January
# [[discourse]]
# name = "beta"
# apikey = "beta-key"

# Staging
[[discourse]]
name = "alpha"
fullname = "Alpha"
baseurl = "https://alpha.example"
"#;

const PAUSED: &str =
    "# Paused until January\n# [[discourse]]\n# name = \"beta\"\n# apikey = \"beta-key\"\n";

fn run(args: &[&str], config: &Path) -> String {
    let output = run_dsc(args, config);
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::read_to_string(config).expect("read config")
}

fn listed(config: &Path) -> String {
    let output = run_dsc(&["list"], config);
    assert!(output.status.success(), "the edited config must load");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn tidy_and_import_refuse_to_undo_a_hand_edit_during_site_lookup() {
    // The request proves the child has loaded its config. Complete the hand
    // edit before returning the title, without a timing assumption.
    for tidy in [true, false] {
        let dir = TempDir::new().unwrap();
        let site = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", site.local_addr().unwrap());
        let original = format!(
            "[[discourse]]\nname = 'alpha'\nbaseurl = '{url}'\napikey = 'old-fixture-key'\n"
        );
        let config = write_temp_config(&dir, &original);
        let edited = original.replace("old-fixture-key", "new-fixture-key")
            + "\n[[discourse]]\nname = 'new'\nbaseurl = ''\n";
        let path = config.clone();
        let expected = edited.clone();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = site.accept().unwrap();
            let mut lines = BufReader::new(&stream).lines();
            assert!(
                lines
                    .next()
                    .unwrap()
                    .unwrap()
                    .starts_with("GET /site.json ")
            );
            while !lines.next().unwrap().unwrap().is_empty() {}
            fs::write(path, expected).unwrap();
            let body = r#"{"site":{"title":"Alpha"}}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        let result = if tidy {
            run_dsc(&["list", "tidy"], &config)
        } else {
            run_dsc_with_stdin(&["import"], &config, &format!("name,url\nbeta,{url}\n"))
        };
        assert!(!result.status.success(), "stale save succeeded");
        let err = String::from_utf8_lossy(&result.stderr);
        assert!(
            err.contains("changed") && err.contains(if tidy { "list tidy" } else { "import" }),
            "{err}"
        );
        assert!(!err.contains("fixture-key"));
        assert!(result.stdout.is_empty());
        server.join().unwrap();
        assert_eq!(fs::read_to_string(&config).unwrap(), edited);
    }
}

#[test]
fn positional_forums_are_refused_without_overwriting_the_file() {
    let dir = TempDir::new().unwrap();
    let original = "discourse = [['alpha', 'https://alpha.example']] # handwritten\n";
    let config = write_temp_config(&dir, original);
    let output = run_dsc(&["add", "beta"], &config);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("convert positional forum arrays"));
    assert_eq!(fs::read_to_string(&config).unwrap(), original);
}

#[test]
fn import_and_rm_keep_a_disabled_forum_touching_the_next_header() {
    let dir = TempDir::new().unwrap();
    let paused = "# [[discourse]]\n# name = 'paused'\n# baseurl = ''\n\n# apikey = 'fixture'\n";
    let original = format!("{paused}[[discourse]]\nname = 'alpha'\nbaseurl = ''\n");
    let config = write_temp_config(&dir, &original);
    let output = run_dsc_with_stdin(&["import"], &config, "name,url\nbeta,offline-test\n");
    assert!(output.status.success());
    assert!(fs::read_to_string(&config).unwrap().starts_with(&original));
    let text = run(&["list", "rm", "alpha", "--yes"], &config);
    assert!(text.starts_with(paused), "{text}");
    let names = listed(&config);
    assert!(names.contains("beta") && !names.contains("paused") && !names.contains("alpha"));
}

#[test]
fn add_tidy_and_rm_keep_the_comments_in_dsc_toml() {
    let dir = TempDir::new().expect("tempdir");
    let config = write_temp_config(&dir, CONFIG);

    let text = run(&["add", "gamma"], &config);
    assert!(
        text.starts_with(CONFIG),
        "add must append and change nothing else:\n{text}"
    );
    assert!(
        text[CONFIG.len()..].starts_with("\n[[discourse]]\nname = \"gamma\"\n"),
        "{text}"
    );

    let text = run(&["list", "tidy"], &config);
    let position = |needle: &str| {
        text.find(needle)
            .unwrap_or_else(|| panic!("{needle:?} missing after tidy:\n{text}"))
    };
    assert!(text.starts_with("# My forums\n\n# Staging\n[[discourse]]\nname = \"alpha\"\n"));
    assert!(position(PAUSED) < position("name = \"gamma\""));
    assert!(position("name = \"gamma\"") < position("name = \"zeta\""));
    assert!(text.contains("baseurl = \"https://zeta.example\"  # production\n"));

    let text = run(&["list", "rm", "alpha", "--yes"], &config);
    assert!(
        text.starts_with(&format!(
            "# My forums\n\n{PAUSED}\n[[discourse]]\nname = \"gamma\"\n"
        )),
        "rm must take alpha and the comment directly above it, and nothing else:\n{text}"
    );
    assert!(
        !text.contains("Staging") && !text.contains("alpha"),
        "{text}"
    );

    let names = listed(&config);
    assert!(names.contains("gamma") && names.contains("zeta") && !names.contains("alpha"));
}
