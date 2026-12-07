#!/bin/sh
set -eu

workspace_dir=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)

cargo build --release --manifest-path "$workspace_dir/Cargo.toml"
install -Dm755 "$workspace_dir/target/release/t501-driver" "$HOME/.local/bin/t501-driver"
install -Dm644 "$workspace_dir/packaging/t501-driver.service" \
    "$HOME/.config/systemd/user/t501-driver.service"
systemctl --user daemon-reload

printf 'Run this once to install and reload the udev rule:\n'
printf '%s\n' "sudo sh -c 'install -m 644 \"$workspace_dir/packaging/60-t501.rules\" /etc/udev/rules.d/60-t501.rules && udevadm control --reload-rules && udevadm trigger'"
