#!/usr/bin/env bash
set -euo pipefail

AUTOSTART=0
if [[ "${1:-}" == "--autostart" ]]; then
  AUTOSTART=1
fi

echo "Building release binary..."
cargo build --release

mkdir -p "${HOME}/.local/bin" \
         "${HOME}/.local/share/applications" \
         "${HOME}/.local/share/icons/hicolor/scalable/apps"

install -m 0755 "target/release/h5075-monitor" "${HOME}/.local/bin/h5075-monitor"
install -m 0644 "assets/io.github.h5075.Monitor.svg" "${HOME}/.local/share/icons/hicolor/scalable/apps/io.github.h5075.Monitor.svg"
sed "s|^Exec=.*|Exec=${HOME}/.local/bin/h5075-monitor|" \
  "assets/io.github.h5075.Monitor.desktop" \
  > "${HOME}/.local/share/applications/io.github.h5075.Monitor.desktop"

if [[ "${AUTOSTART}" -eq 1 ]]; then
  mkdir -p "${HOME}/.config/autostart"
  sed "s|^Exec=.*|Exec=${HOME}/.local/bin/h5075-monitor --minimized|" \
    "assets/io.github.h5075.Monitor.desktop" \
    > "${HOME}/.config/autostart/io.github.h5075.Monitor.desktop"
  echo "Enabled autostart (minimized to tray)."
fi

echo "Installed h5075-monitor to ~/.local/bin/h5075-monitor"
