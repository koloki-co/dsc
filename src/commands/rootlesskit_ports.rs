// SPDX-FileCopyrightText: 2026 Marcus Baw and Koloki Ltd
//
// SPDX-License-Identifier: GPL-2.0-or-later

//! RootlessKit privileged-port safeguard (R86). A Docker package upgrade
//! replaces `/usr/bin/rootlesskit` and drops `cap_net_bind_service`, so a
//! rootless forum cannot bind 80/443 after the next reboot. `dsc install`
//! fits a root-owned helper that restores only that capability, run by an
//! APT hook and by a boot check ordered before the user's systemd manager.

const INSTALL: &str = include_str!("rootlesskit-ports/install.sh");
const ENSURE: &str = include_str!("rootlesskit-ports/ensure.sh");

/// Install the ordered boot check and APT hook on the SSH user's host.
pub(crate) fn install_command() -> String {
    format!(
        "sudo -n /bin/sh -s -- \"$(id -u)\" <<'DSC_INSTALL_ROOTLESSKIT_PORTS'\n{}DSC_INSTALL_ROOTLESSKIT_PORTS",
        INSTALL.replace("__DSC_ROOTLESSKIT_HELPER__\n", ENSURE),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::process::{Command, Stdio};

    #[test]
    fn embedded_scripts_parse_and_use_the_same_helper() {
        let command = install_command();
        assert!(command.contains(ENSURE));
        assert!(!command.contains("__DSC_ROOTLESSKIT_HELPER__"));
        for script in [command.as_str(), ENSURE] {
            let mut child = Command::new("sh")
                .arg("-n")
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(script.as_bytes())
                .unwrap();
            assert!(child.wait().unwrap().success());
        }
        assert!(command.contains("After=dsc-rootlesskit-ports.service"));
        assert!(command.contains(
            r#"DPkg::Post-Invoke { "if [ -x /usr/local/sbin/dsc-rootlesskit-ports ]; then"#
        ));
        assert!(!command.contains("systemctl restart"));
    }
}
