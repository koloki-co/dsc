# dsc snapshot

Move a stopped, standard rootful Discourse Docker installation to a fresh Linux host. Take a native `dsc backup` separately. The snapshot can contain private forum data and secrets: use a private parent directory on encrypted storage and keep it out of Git.

```sh
dsc --dry-run snapshot pull myforum ~/snapshots
dsc snapshot pull myforum ~/snapshots --offline
dsc snapshot verify ~/snapshots/myforum-20261129T105317.123456789Z
dsc --dry-run snapshot push newhost ~/snapshots/myforum-20261129T105317.123456789Z
dsc snapshot push newhost ~/snapshots/myforum-20261129T105317.123456789Z --yes
```

`pull` creates a new directory named from the configured forum name and UTC time. Its optional path is an existing **parent** directory and defaults to the current directory. Stop the source cleanly before passing `--offline`, and prevent jobs or services from writing to it throughout capture. Rsync transfers a tar archive over SSH so numeric ownership and filesystem metadata survive without needing root on the workstation. `verify` checks the archive against its manifest without contacting a host or loading DSC configuration. The checksum detects corruption, not tampering. Only push a bundle you trust as root-equivalent input.

`push` refuses an existing `/var/discourse`, even an empty directory or dangling symlink. It stages and verifies the archive on a dedicated target of the same architecture, then installs it without replacing anything. It leaves Discourse stopped. Before starting it manually, review the captured configuration and check that your Docker build, PostgreSQL major version, external services, and host configuration are compatible. A failed push may leave a private spool; inspect the reported path and destination before retrying.

Use a Unix workstation and modern rsync (3.2.6 or newer on both ends), with non-interactive SSH and sudo on dedicated Linux hosts. Hosts need rootful Docker, Git, GNU tar and coreutils, and util-linux; the target also needs Python 3 and a filesystem supporting atomic no-replace rename. Budget temporary disk space on both hosts for the archive plus the extracted tree on the target. External databases, object storage, Docker images and system services outside `/var/discourse` are not captured. Dry-run does not connect to either host. Each command supports `--format text|json|yaml`.
