// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! Exercise the CLI and its actual remote shell against disposable trees.
#![cfg(target_os = "linux")]

use serde_json::Value;
use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

/// Image ID the fixture's source Docker reports for the `app` container.
const SOURCE_IMAGE: &str =
    "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

struct Fixture {
    root: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let f = Self { root };
        for dir in ["bin", "source", "target", "local"] {
            fs::create_dir(f.path(dir)).unwrap();
        }
        fs::write(
            f.path("config.toml"),
            r#"
[[discourse]]
name = "Koloki Demo"
baseurl = "https://source.invalid"
ssh_host = "source"
ssh_user = "operator"
ssh_port = 2222
[[discourse]]
name = "newhost"
baseurl = "https://target.invalid"
ssh_host = "target"
"#,
        )
        .unwrap();
        f.script(
            "ssh",
            r#"
while [ "$1" != -- ]; do
    if [ "$1" = -p ]; then printf 'port %s\n' "$2" >> "$FIXTURE/calls"; fi
    shift
done
export FIXTURE_HOST=${2##*@}
printf 'ssh %s\n' "$FIXTURE_HOST" >> "$FIXTURE/calls"
exec sh -c "$3"
"#,
        );
        // Redirect the fixed production /var argument and its generated spool
        // back into this fixture. Run the unmodified remote script body.
        f.script(
            "sudo",
            r#"
[ "$1 $2 $3 $5 $6" = '-n sh -c dsc-snapshot /var' ]
script=$4
shift 6
action=$1
shift
parent=$FIXTURE/$FIXTURE_HOST
case "$action" in
    capture|install|cleanup)
        spool=$parent/${1##*/}
        shift
        set -- "$spool" "$@"
        ;;
esac
# DSC validates the spool path as if the isolated directory were /var.
case "$action" in
    source|target)
        result=$(sh -c "$script" dsc-snapshot "$parent" "$action" "$@")
        printf '/var/%s\n' "${result##*/}"
        ;;
    *) exec sh -c "$script" dsc-snapshot "$parent" "$action" "$@" ;;
esac
"#,
        );
        f.script(
            "docker",
            &format!(
                r#"
case " $* " in
    *' inspect '*)
        if [ -e "$FIXTURE/$FIXTURE_HOST/no-app" ]; then exit 1; fi
        printf '%s\n' '{SOURCE_IMAGE}'
        ;;
    *) if [ -f "$FIXTURE/$FIXTURE_HOST/running" ]; then printf '12345\n'; fi ;;
esac
"#
            ),
        );
        f.script("findmnt", "printf '/\\n'");
        f.script(
            "rsync",
            r#"
case " $* " in
    *' --secluded-args '*' --rsync-path=sudo -n rsync '*) ;;
    *) exit 87 ;;
esac
while [ "$1" != -- ]; do
    if [ "$1" = --copy-dest ]; then printf 'basis %s\n' "$2" >> "$FIXTURE/calls"; fi
    shift
done
shift
case "$1" in
    operator@source:/var/.dsc-snapshot.*/tree.tar)
        printf 'download\n' >> "$FIXTURE/calls"
        remote=${1#*:/var/}
        cp -- "$FIXTURE/source/$remote" "$2"
        ;;
    *)
        case "$2" in target:/var/.dsc-snapshot.*/tree.tar) ;; *) exit 88 ;; esac
        printf 'upload\n' >> "$FIXTURE/calls"
        remote=${2#*:/var/}
        cp -- "$1" "$FIXTURE/target/$remote"
        if [ -e "$FIXTURE/corrupt-upload" ]; then printf x >> "$FIXTURE/target/$remote"; fi
        ;;
esac
"#,
        );
        let tree = f.path("source/discourse");
        let db = tree.join("shared/standalone/postgres_data");
        for dir in [
            db.join("pg_wal"),
            db.join("pg_tblspc"),
            tree.join("containers"),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(db.join("PG_VERSION"), "16\n").unwrap();
        fs::write(tree.join("containers/app.yml"), "synthetic test data\n").unwrap();
        fs::write(tree.join("launcher"), "fixture launcher\n").unwrap();
        fs::set_permissions(tree.join("launcher"), fs::Permissions::from_mode(0o751)).unwrap();
        fs::hard_link(tree.join("launcher"), tree.join("hardlink")).unwrap();
        symlink("launcher", tree.join("link")).unwrap();
        for args in [
            &["init", "--quiet"][..],
            &[
                "-c",
                "commit.gpgsign=false",
                "-c",
                "user.name=Snapshot Test",
                "-c",
                "user.email=snapshot@example.invalid",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "fixture",
            ][..],
        ] {
            assert!(
                Command::new("git")
                    .args(args)
                    .current_dir(&tree)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        f
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn script(&self, name: &str, body: &str) {
        let path = self.path(&format!("bin/{name}"));
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn command(&self, args: &[&str]) -> Command {
        let path = std::env::join_paths(
            std::iter::once(self.path("bin"))
                .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
        )
        .unwrap();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_dsc"));
        cmd.current_dir(self.path("local"))
            .arg("--config")
            .arg(self.path("config.toml"))
            .args(args)
            .env("PATH", path)
            .env("FIXTURE", self.root.path())
            .env_remove("DSC_SSH_OPTIONS")
            .env("DSC_SNAPSHOT_DIR", self.path("local"));
        cmd
    }

    fn pull(&self) -> PathBuf {
        let pulled =
            json(self.run(&["snapshot", "pull", "Koloki Demo", "--offline", "-f", "json"]));
        PathBuf::from(pulled["path"].as_str().unwrap())
    }
}

#[test]
fn existing_manifest_timestamps_round_trip_through_verify_and_inventory() {
    let f = Fixture::new();
    let bundle = f.pull();
    let path = bundle.join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for (stored, expected) in [
        ("2026-07-01T12:34:56Z", "2026-07-01T12:34:56Z"),
        ("2026-07-01T12:34:56.120Z", "2026-07-01T12:34:56.120Z"),
        (
            "2026-07-01T13:34:56.123456700+01:00",
            "2026-07-01T12:34:56.123456700Z",
        ),
    ] {
        manifest["captured_at"] = stored.into();
        fs::write(&path, serde_json::to_vec(&manifest).unwrap()).unwrap();
        let verified = json(f.run(&["snapshot", "verify", bundle.to_str().unwrap(), "-f", "json"]));
        assert_eq!(verified["manifest"]["captured_at"], expected);
        let list = json(f.run(&["snapshot", "list", "-f", "json"]));
        assert_eq!(list[0]["captured_at"], expected);
    }
}

#[test]
fn snapshot_inventory_lists_locally_and_filters_by_manifest_source() {
    let f = Fixture::new();
    let bundle = f.pull();
    fs::create_dir_all(f.path("local/manual/discourse")).unwrap();
    symlink(&bundle, f.path("local/linked-bundle")).unwrap();
    let calls = fs::read(f.path("calls")).unwrap();
    let all = json(f.run(&["snapshots", "list", "-f", "json"]));
    assert_eq!(all.as_array().unwrap().len(), 2);
    assert_eq!(all[0]["path"], bundle.to_str().unwrap());
    assert_eq!(all[0]["source"], "Koloki Demo");
    assert_eq!(all[0]["mode"], "offline");
    assert_eq!(all[1]["mode"], "unmanaged");
    let filtered = json(f.run(&["snapshot", "list", "Koloki Demo", "-f", "json"]));
    assert_eq!(filtered, serde_json::json!([all[0]]));
    let empty = json(f.run(&["snapshot", "list", "retired-forum", "-f", "json"]));
    assert_eq!(empty, serde_json::json!([]));
    assert_eq!(fs::read(f.path("calls")).unwrap(), calls);
}

#[test]
fn snapshot_directory_precedence_is_shared_and_dry_run_does_not_create_it() {
    let f = Fixture::new();
    let config = f.path("config.toml");
    let mut content = fs::read_to_string(&config).unwrap();
    content.push_str("\n[snapshot]\ndirectory = 'configured'\n");
    fs::write(&config, &content).unwrap();
    let args = ["--dry-run", "snapshot", "pull", "Koloki Demo", "-f", "json"];
    let parent = |output| {
        PathBuf::from(json(output)["local"].as_str().unwrap())
            .parent()
            .unwrap()
            .to_owned()
    };
    assert_eq!(parent(f.run(&args)), f.path("local"));
    let explicit = f.path("override");
    let mut override_args = args.to_vec();
    override_args.extend(["--dir", explicit.to_str().unwrap()]);
    assert_eq!(parent(f.run(&override_args)), explicit);
    assert_eq!(
        parent(
            f.command(&args)
                .env_remove("DSC_SNAPSHOT_DIR")
                .output()
                .unwrap()
        ),
        f.path("configured")
    );
    fs::write(&config, content.split("\n[snapshot]").next().unwrap()).unwrap();
    assert_eq!(
        parent(
            f.command(&args)
                .env_remove("DSC_SNAPSHOT_DIR")
                .env("XDG_DATA_HOME", f.path("xdg"))
                .output()
                .unwrap()
        ),
        f.path("xdg/dsc/snapshots")
    );
    // An unset, empty or relative XDG_DATA_HOME falls back to HOME, and a
    // relative HOME is refused rather than resolved from the working
    // directory.
    for xdg_data_home in [None, Some(""), Some("relative-data")] {
        let mut command = f.command(&args);
        command
            .env_remove("DSC_SNAPSHOT_DIR")
            .env("HOME", f.path("home"));
        match xdg_data_home {
            Some(value) => command.env("XDG_DATA_HOME", value),
            None => command.env_remove("XDG_DATA_HOME"),
        };
        assert_eq!(
            parent(command.output().unwrap()),
            f.path("home/.local/share/dsc/snapshots"),
            "XDG_DATA_HOME={xdg_data_home:?}"
        );
    }
    fails(
        f.command(&args)
            .env_remove("DSC_SNAPSHOT_DIR")
            .env_remove("XDG_DATA_HOME")
            .env("HOME", "relative-home")
            .output()
            .unwrap(),
        "set HOME to an absolute path",
    );
    let empty = json(f.run(&[
        "snapshot",
        "list",
        "--dir",
        explicit.to_str().unwrap(),
        "-f",
        "json",
    ]));
    assert_eq!(empty, serde_json::json!([]));
    assert!(
        !explicit.exists()
            && !f.path("configured").exists()
            && !f.path("xdg").exists()
            && !f.path("home").exists()
            && !f.path("calls").exists()
    );
    json(f.run(&[
        "snapshot",
        "pull",
        "Koloki Demo",
        "--offline",
        "--dir",
        explicit.to_str().unwrap(),
        "-f",
        "json",
    ]));
    assert_eq!(fs::metadata(explicit).unwrap().mode() & 0o777, 0o700);
}

fn json(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

fn fails(output: Output, message: &str) {
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(message), "missing {message:?}: {stderr}");
}

fn spool_count(parent: &Path) -> usize {
    fs::read_dir(parent)
        .unwrap()
        .filter(|entry| {
            entry
                .as_ref()
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".dsc-snapshot.")
        })
        .count()
}

#[test]
fn pull_verify_and_fresh_install_preserve_the_tree_and_its_metadata() {
    let f = Fixture::new();
    let bundle = f.pull();
    let name = bundle.file_name().unwrap().to_str().unwrap();
    time::PlainDateTime::parse(
        name.strip_prefix("koloki-demo-").unwrap(),
        time::macros::format_description!(
            "[year][month][day]T[hour][minute][second].[subsecond digits:9]Z"
        ),
    )
    .unwrap();
    assert_eq!(bundle.parent().unwrap(), f.path("local"));
    assert_eq!(fs::metadata(&bundle).unwrap().mode() & 0o777, 0o700);
    assert_eq!(spool_count(&f.path("source")), 0);
    let local = bundle.to_str().unwrap();
    fs::rename(f.path("config.toml"), f.path("saved-config.toml")).unwrap();
    let verified = json(f.run(&["snapshot", "verify", local, "-f", "json"]));
    fs::rename(f.path("saved-config.toml"), f.path("config.toml")).unwrap();
    assert_eq!(verified["manifest"]["source"], "Koloki Demo");
    assert_eq!(verified["manifest"]["app_image"], SOURCE_IMAGE);
    let installed = json(f.run(&["snapshot", "push", "newhost", local, "--yes", "-f", "json"]));
    assert_eq!(installed["path"], "/var/discourse");
    assert_eq!(spool_count(&f.path("target")), 0);
    let launcher = fs::metadata(f.path("target/discourse/launcher")).unwrap();
    assert_eq!(launcher.mode() & 0o777, 0o751);
    assert_eq!(
        launcher.ino(),
        fs::metadata(f.path("target/discourse/hardlink"))
            .unwrap()
            .ino()
    );
    assert_eq!(
        fs::read_link(f.path("target/discourse/link")).unwrap(),
        Path::new("launcher")
    );
    assert_eq!(
        fs::read(f.path("target/discourse/containers/app.yml")).unwrap(),
        b"synthetic test data\n"
    );
    let calls = fs::read_to_string(f.path("calls")).unwrap();
    assert!(calls.contains("port 2222\nssh source"));
    assert_eq!(calls.matches("download\n").count(), 1);
    assert_eq!(calls.matches("upload\n").count(), 1);
}

#[test]
fn dry_run_is_local_and_existing_targets_are_refused_without_upload() {
    let f = Fixture::new();
    let preview = json(f.run(&["--dry-run", "snapshot", "pull", "Koloki Demo", "-f", "json"]));
    assert_eq!(preview["remote"], "/var/discourse");
    assert!(!f.path("calls").exists());
    assert_eq!(fs::read_dir(f.path("local")).unwrap().count(), 0);
    fails(
        f.run(&["snapshot", "pull", "Koloki Demo"]),
        "without --offline",
    );
    assert!(!f.path("calls").exists());
    let bundle = f.pull();
    let local = bundle.to_str().unwrap();
    let calls = fs::read(f.path("calls")).unwrap();
    assert!(
        f.run(&["--dry-run", "snapshot", "push", "newhost", local])
            .status
            .success()
    );
    fails(
        f.run(&["snapshot", "push", "newhost", local]),
        "without --yes",
    );
    assert_eq!(fs::read(f.path("calls")).unwrap(), calls);
    symlink("nonexistent", f.path("target/discourse")).unwrap();
    fails(
        f.run(&["snapshot", "push", "newhost", local, "--yes"]),
        "destination already exists",
    );
    assert_eq!(
        fs::read_link(f.path("target/discourse")).unwrap(),
        Path::new("nonexistent")
    );
    assert!(
        !fs::read_to_string(f.path("calls"))
            .unwrap()
            .contains("upload")
    );
    assert_eq!(spool_count(&f.path("target")), 0);
}

#[test]
fn rejects_live_sources_and_bad_or_racing_installs() {
    let f = Fixture::new();
    fs::write(f.path("source/running"), "").unwrap();
    fails(
        f.run(&["snapshot", "pull", "Koloki Demo", "--offline"]),
        "running containers",
    );
    assert_eq!(fs::read_dir(f.path("local")).unwrap().count(), 0);
    fs::remove_file(f.path("source/running")).unwrap();
    let bundle = f.pull();
    let local = bundle.to_str().unwrap();
    let archive = bundle.join("tree.tar");
    let original = fs::read(&archive).unwrap();
    let mut bad = original.clone();
    bad[0] ^= 1;
    fs::write(&archive, bad).unwrap();
    let calls = fs::read(f.path("calls")).unwrap();
    fails(f.run(&["snapshot", "verify", local]), "checksum mismatch");
    fails(
        f.run(&["snapshot", "push", "newhost", local, "--yes"]),
        "checksum mismatch",
    );
    assert_eq!(fs::read(f.path("calls")).unwrap(), calls);
    fs::write(archive, original).unwrap();
    fs::write(f.path("corrupt-upload"), "").unwrap();
    fails(
        f.run(&["snapshot", "push", "newhost", local, "--yes"]),
        "uploaded archive checksum mismatch",
    );
    assert!(!f.path("target/discourse").exists());
    fs::remove_file(f.path("corrupt-upload")).unwrap();
    f.script(
        "python3",
        r#"
# Create an empty target after the final shell preflight, immediately before
# running the actual no-replace syscall. A plain rename would replace it.
mkdir -- "$3"
PATH=${PATH#*:}
exec python3 "$@"
"#,
    );
    fails(
        f.run(&["snapshot", "push", "newhost", local, "--yes"]),
        "snapshot not installed: File exists",
    );
    assert_eq!(fs::read_dir(f.path("target/discourse")).unwrap().count(), 0);
}

#[test]
fn offline_pull_refuses_uninspectable_tablespaces_and_nested_mounts() {
    let f = Fixture::new();
    let args = ["snapshot", "pull", "Koloki Demo", "--offline"];
    f.script("find", "exit 1");
    fails(f.run(&args), "could not inspect PostgreSQL tablespaces");
    fs::remove_file(f.path("bin/find")).unwrap();
    let external = f.path("source/discourse/shared/standalone/postgres_data/pg_tblspc/external");
    symlink("/external", &external).unwrap();
    fails(
        f.run(&args),
        "external PostgreSQL tablespaces are unsupported",
    );
    fs::remove_file(external).unwrap();
    f.script(
        "findmnt",
        r#"printf '%s\n' "$FIXTURE/source/discourse/shared""#,
    );
    fails(f.run(&args), "nested mounts are unsupported");
    assert_eq!(fs::read_dir(f.path("local")).unwrap().count(), 0);
    assert!(
        !fs::read_to_string(f.path("calls"))
            .unwrap()
            .contains("download")
    );
}

#[test]
fn local_help_explains_its_purpose_and_the_recorded_image() {
    let output = Command::new(env!("CARGO_BIN_EXE_dsc"))
        .args(["snapshot", "local", "--help"])
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for hint in [
        "What this checks",
        "not a migration test",
        "./launcher rebuild app",
        "Capture records the image ID",
        "docker image save IMAGE_ID",
        "image load",
        "PostgreSQL",
        "tree.tar",
        "--image IMAGE_ID",
    ] {
        assert!(help.contains(hint), "missing {hint:?} from help:\n{help}");
    }
}

#[test]
fn capture_without_an_app_container_needs_an_explicit_local_image() {
    let f = Fixture::new();
    fs::write(f.path("source/no-app"), "").unwrap();
    let output = f.run(&["snapshot", "pull", "Koloki Demo", "--offline", "-f", "json"]);
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let pulled = json(output);
    assert!(
        stderr.contains("no app container image found on source"),
        "{stderr}"
    );
    assert!(pulled["manifest"].get("app_image").is_none());
    let local = pulled["path"].as_str().unwrap();
    fails(
        f.run(&["--dry-run", "snapshot", "local", local]),
        "does not record the source app image",
    );
    let plan = json(f.run(&[
        "--dry-run",
        "snapshot",
        "local",
        local,
        "--image",
        "fixture:local",
        "-f",
        "json",
    ]));
    assert_eq!(plan["image"], "fixture:local");
    assert_eq!(plan["image_origin"], "--image");
}

#[test]
fn local_rehearsal_is_config_free_and_cleans_up_only_its_own_container() {
    let f = Fixture::new();
    let bundle = f.pull();
    let local = bundle.to_str().unwrap();
    let before = fs::read(bundle.join("tree.tar")).unwrap();
    fs::remove_file(f.path("config.toml")).unwrap();
    f.script(
        "docker",
        r#"
test "$1 $2" = '--host unix:///var/run/docker.sock'
shift 2
printf '%s\n' "$*" >> "$FIXTURE/docker-calls"
case "$1" in
    image) test ! -e "$FIXTURE/missing-image" ;;
    info) test ! -e "$FIXTURE/no-daemon" ;;
    create)
        test ! -e "$FIXTURE/collision" || exit 1
        printf '%064d\n' 1
        ;;
    exec)
        if [ "$4" = -ec ] && [ "${6:-}" = check ]; then
            test ! -e "$FIXTURE/incompatible-image" || exit 1
        fi
        if [ "$2" = -i ]; then
            test ! -e "$FIXTURE/bad-import" || exit 1
            cat > "$FIXTURE/imported.tar"
        fi
        ;;
esac
"#,
    );
    let args = [
        "snapshot",
        "local",
        local,
        "--image",
        "fixture:local",
        "-f",
        "json",
    ];
    let mut dry = vec!["--dry-run"];
    dry.extend(args);
    let plan = json(f.run(&dry));
    assert_eq!(plan["ports_published"], false);
    assert_eq!(plan["browser_opened"], false);
    assert_eq!(plan["image_origin"], "--image");
    // Without --image, the rehearsal boots the app image recorded at capture.
    let recorded = json(f.run(&["--dry-run", "snapshot", "local", local, "-f", "json"]));
    assert_eq!(recorded["image"], SOURCE_IMAGE);
    assert_eq!(recorded["image_origin"], "recorded at capture");
    assert!(!f.path("docker-calls").exists());
    fs::create_dir(f.path("local/unmanaged")).unwrap();
    fails(
        f.run(&["snapshot", "local", "unmanaged", "--image", "fixture:local"]),
        "unmanaged rsync copies are not supported",
    );
    assert!(!f.path("docker-calls").exists());
    fs::write(f.path("missing-image"), "").unwrap();
    fails(
        f.run(&args),
        "image \"fixture:local\" was not found in local Docker",
    );
    // A missing recorded image names the forum and the exact copy command.
    let output = f.run(&["snapshot", "local", local]);
    fails(output.clone(), "recorded for \"Koloki Demo\" at capture");
    fails(
        output,
        &format!("ssh SOURCE_HOST 'sudo -n docker image save {SOURCE_IMAGE}'"),
    );
    fs::write(f.path("no-daemon"), "").unwrap();
    fails(f.run(&args), "cannot access local Docker");
    assert!(
        !fs::read_to_string(f.path("docker-calls"))
            .unwrap()
            .contains("create ")
    );
    fs::remove_file(f.path("missing-image")).unwrap();
    fs::remove_file(f.path("no-daemon")).unwrap();
    let outcome = json(f.run(&args));
    assert_eq!(
        outcome["container"],
        bundle.file_name().unwrap().to_str().unwrap()
    );
    assert_eq!(outcome["network"], "none");
    assert_eq!(fs::read(f.path("imported.tar")).unwrap(), before);
    assert_eq!(fs::read(bundle.join("tree.tar")).unwrap(), before);
    let log = fs::read_to_string(f.path("docker-calls")).unwrap();
    let create = log
        .lines()
        .find(|line| line.starts_with("create "))
        .unwrap();
    assert!(create.contains("--network=none") && create.contains("--pull=never"));
    assert!(!create.contains("--publish") && !create.contains("type=bind"));
    assert!(log.contains("http://127.0.0.1/srv/status") && !log.contains("rm -fv"));
    json(f.run(&["snapshot", "local", local, "-f", "json"]));
    let log = fs::read_to_string(f.path("docker-calls")).unwrap();
    assert!(log.contains(&format!("image inspect -- {SOURCE_IMAGE}")));
    let create = log
        .lines()
        .rfind(|line| line.starts_with("create "))
        .unwrap();
    assert!(create.contains(&format!("-- {SOURCE_IMAGE} -ec")));

    fs::write(f.path("collision"), "").unwrap();
    fails(f.run(&args), "container name collision");
    assert!(
        !fs::read_to_string(f.path("docker-calls"))
            .unwrap()
            .contains("rm -fv")
    );
    fs::remove_file(f.path("collision")).unwrap();
    fs::write(f.path("incompatible-image"), "").unwrap();
    fails(f.run(&args), "image compatibility check failed");
    fs::remove_file(f.path("incompatible-image")).unwrap();
    fs::write(f.path("bad-import"), "").unwrap();
    fails(f.run(&args), "could not import");
    assert!(
        fs::read_to_string(f.path("docker-calls"))
            .unwrap()
            .ends_with(&format!("rm -fv {:064}\n", 1))
    );
}

#[test]
fn live_capture_is_only_a_basis_for_a_new_offline_snapshot() {
    let f = Fixture::new();
    let pidfile = f.path("source/discourse/shared/standalone/postgres_data/postmaster.pid");
    fs::write(&pidfile, "123\n").unwrap();
    fs::write(f.path("source/running"), "").unwrap();
    // Simulate GNU tar completing the archive but reporting a changing file.
    f.script(
        "tar",
        r#"
PATH=${PATH#*:}
tar "$@"
if [ "$1" = --create ] && [ -e "$FIXTURE/source/running" ]; then exit 1; fi
"#,
    );
    let live = json(f.run(&["snapshot", "pull", "Koloki Demo", "--live", "-f", "json"]));
    let basis = live["path"].as_str().unwrap();
    assert_eq!(live["manifest"]["version"], 2);
    assert_eq!(live["manifest"]["capture_mode"], "live");
    let live_archive = Path::new(basis).join("tree.tar");
    let original = fs::read(&live_archive).unwrap();
    let calls = fs::read(f.path("calls")).unwrap();
    let verified = json(f.run(&["snapshot", "verify", basis, "-f", "json"]));
    assert_eq!(verified["manifest"]["capture_mode"], "live");
    fails(
        f.run(&["snapshot", "push", "newhost", basis, "--yes"]),
        "live snapshots cannot be restored",
    );
    fails(
        f.run(&["snapshot", "local", basis, "--image", "fixture:local"]),
        "live snapshots cannot be restored",
    );
    fails(
        f.run(&["snapshot", "pull", "Koloki Demo", "--live", "--offline"]),
        "cannot be used with",
    );
    assert_eq!(fs::read(f.path("calls")).unwrap(), calls);
    let args = [
        "snapshot",
        "pull",
        "Koloki Demo",
        "--offline",
        "--basis",
        basis,
        "-f",
        "json",
    ];
    let mut dry = vec!["--dry-run"];
    dry.extend(args);
    let plan = json(f.run(&dry));
    assert_eq!(plan["basis"], basis);
    assert_eq!(plan["capture_mode"], "offline");
    assert_eq!(fs::read(f.path("calls")).unwrap(), calls);
    fails(f.run(&args), "running containers");
    fs::remove_file(f.path("source/running")).unwrap();
    fs::remove_file(pidfile).unwrap();
    let offline = json(f.run(&args));
    assert_eq!(offline["manifest"]["version"], 1);
    assert_ne!(offline["path"], basis);
    assert_eq!(fs::read(live_archive).unwrap(), original);
    assert!(
        fs::read_to_string(f.path("calls"))
            .unwrap()
            .contains(&format!("basis {basis}\n"))
    );
    json(f.run(&[
        "snapshot",
        "verify",
        offline["path"].as_str().unwrap(),
        "-f",
        "json",
    ]));
}
