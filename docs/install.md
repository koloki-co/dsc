# dsc install

Provision a single-container Discourse site on a server with [rootless Docker already running](#prerequisites). `dsc harden` prepares SSH access. You still need to install Docker separately.

**Phase 1** — the default single-container `standalone.yml` stack at the default path, **targeting rootless Docker only** (see [Prerequisites](#prerequisites)). Not yet implemented: a rootful-Docker target, `--image` (base image override), and `--bootstrap-admin` (create the first admin account non-interactively). See [spec/commands/install.md](https://github.com/koloki-co/dsc/blob/main/spec/commands/install.md) for the full design and remaining phases.

## Usage

```text
dsc install <name> --host <host>
                    [--ssh-user discourse] [--ssh-port 2227]
                    --email admin@example.com[,other@example.com]
                    [--smtp-host <host>] [--smtp-port <port>] [--smtp-user <user>] [--smtp-pass-stdin]
                    [--branch <git-revision>]
```

`--ssh-user` and `--ssh-port` default to `discourse` and `2227`, matching `dsc harden`. For subsequent `update` and `file` commands, set `User` and `Port` for the host in `~/.ssh/config`. Those commands use [`ssh_host`](configuration.md#field-reference) without reading the separate username and port saved by `install`.

## What it does

1. **Preflight and reboot protection** - checks RAM (hard floor 1 GB, warns below 2 GB) and free disk on `/var` (hard floor 5 GB, warns below 30 GB). Installs a root-owned APT hook and a systemd check ordered before the SSH user's user manager. Both reapply only `cap_net_bind_service=ep` to the package-owned `/usr/bin/rootlesskit`. The installer refuses unexpected file ownership, mode, capabilities, or conflicting hook files. It does not restart Docker or change the host's unprivileged-port threshold.
2. **Clones `discourse_docker`** into `/var/discourse` or pulls changes into the existing checkout.
3. **Renders `containers/app.yml`** with Postgres, Redis, rate-limited web, ports 80 and 443, `docker_manager` and the SSL and Let's Encrypt templates. The first `--email` supplies `LETSENCRYPT_ACCOUNT_EMAIL`. `--smtp-host` adds mail settings and `--branch` sets `params.version`.
4. **Replaces `/var/discourse/containers/app.yml`** as the SSH user. On `main` after 0.29.1, `dsc` sends the configuration over SSH stdin, checks the received length and replaces the file atomically with mode `0600`. Earlier installs may still have mode `0644`. Check permissions on existing files and backups separately.
5. **Starts Discourse** as the SSH user on the rootless Docker socket. If `app` is already running, `install` runs `launcher rebuild app`, which interrupts service. Otherwise it runs `launcher bootstrap app && launcher start app`.
6. **Polls `http://<host>/about.json`** at five-second intervals for up to five minutes. A successful response alone does not establish that HTTPS works. Check DNS and the certificate before signing in or sending API credentials.
7. **Appends a `[[discourse]]` entry** to `dsc.toml` with the forum URL, SSH target and `docker_rootless = true`, so `dsc update` selects the same daemon. Add the API key and username separately.

## Flags

- `--host` (required) — hostname or IP the box is reachable at over SSH, **and** the value written to `DISCOURSE_HOSTNAME`. Use the real public hostname if you have it; a bare IP works for a first bootstrap but you'll need to re-render before going live with a real domain.
- `--email` (required) — one or more admin/developer emails for `DISCOURSE_DEVELOPER_EMAILS`. Comma-separated for more than one.
- `--smtp-host`, `--smtp-port`, `--smtp-user`, `--smtp-pass-stdin` configure email. Normal signup requires a confirmation email, including for the first admin. Omitting `--smtp-host` warns but allows installation. `--smtp-pass-stdin` requires `--smtp-host` and reads one line from stdin. In 0.29.1 the SSH command still carries the rendered configuration in reversible base64. On `main`, the configuration stays out of SSH arguments and the installer hides launcher output when a password was supplied.
- `--branch` — Discourse git revision to build. Omit to use `discourse_docker`'s own default (`tests-passed`); use `stable` for a slower-moving install.

## Dry run

`dsc install --dry-run …` previews the SSH steps, private upload, launcher alternatives, readiness poll and local config change. It makes no SSH connection, HTTP request or local config write.

## Errors and re-running

If the server is running and only the local save failed, leave the server alone. For example, `dsc` refuses to overwrite a `dsc.toml` edited during provisioning. Check the latest file for an existing entry. If needed, add `[[discourse]]` with `name`, `baseurl`, `ssh_host`, `ssh_user`, any non-default `ssh_port` and `docker_rootless = true`. Add the API credentials separately.

For a failure during provisioning, fix the underlying problem and run the same command again. An existing `/var/discourse` checkout is updated, `app.yml` is overwritten and the launcher repeats `bootstrap` and `start`.

## RootlessKit reboot protection

A Docker package upgrade replaces `/usr/bin/rootlesskit` and drops its `cap_net_bind_service` capability, so after the next reboot the rootless daemon cannot publish ports 80 and 443. Step 1 writes four root-owned files to prevent that. It writes each only when absent and refuses to overwrite a different existing file:

- `/usr/local/sbin/dsc-rootlesskit-ports` checks that `/usr/bin/rootlesskit` is the unmodified, package-owned binary, and sets `cap_net_bind_service=ep` only when it has no capabilities.
- `/etc/systemd/system/dsc-rootlesskit-ports.service` runs that check once at boot.
- `/etc/systemd/system/user@<uid>.service.d/90-dsc-rootlesskit-ports.conf` runs the check before the SSH user's systemd manager, and so before rootless Docker starts.
- `/etc/apt/apt.conf.d/80-dsc-rootlesskit-ports` runs the check after each package transaction, while the helper exists.

To remove the protection, delete the APT file first, then the other three, and run `sudo systemctl daemon-reload`. The capability already on the binary stays until the next upgrade replaces it.

## Prerequisites

`dsc install` assumes a `dsc harden`-prepared box: a non-root sudo user with NOPASSWD sudo, and **rootless Docker** already installed and working for that user. Stage 3 of `dsc harden` (which will install Docker as part of hardening) is not yet shipped — see [harden](harden.md) — so for now, install Docker yourself first:

1. Rootless install, per the [official guide](https://github.com/discourse/discourse_docker#user-content-installation-notes): `curl -fsSL https://get.docker.com | sh`, `sudo apt install -y uidmap`, then as the SSH user (not root): `dockerd-rootless-setuptool.sh install`.
2. Ensure the running RootlessKit process can bind 80/443. On a fresh host, run `sudo setcap cap_net_bind_service=ep /usr/bin/rootlesskit` followed by `systemctl --user restart docker`. `dsc install` protects future boots and package changes; repairing the file alone cannot change the privilege held by an already-running process.
3. `loginctl enable-linger <user>` — without this, the rootless daemon (and later, the Discourse container) dies the moment your SSH session ends.

`dsc install` needs `sudo` for the host-level RootlessKit safeguard and for creating `/var/discourse` and handing ownership to the SSH user. Git, writing `app.yml`, and `launcher bootstrap`/`start` run as the unprivileged user with `DOCKER_HOST` pointed at the rootless socket. Do not run `dsc install` to retrofit an existing forum; it also provisions Discourse. A rootful target is not supported.
