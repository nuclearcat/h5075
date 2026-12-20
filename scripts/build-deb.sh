#!/usr/bin/env bash
set -euo pipefail

APP="h5075-monitor"
VERSION="$(grep '^version = ' Cargo.toml | head -n1 | sed 's/version = "\(.*\)"/\1/')"
ARCH="$(dpkg --print-architecture)"
STAGE="target/debian/${APP}_${VERSION}_${ARCH}"
OUT="target/debian/${APP}_${VERSION}_${ARCH}.deb"

echo "Building release binary..."
cargo build --release

echo "Staging Debian package at ${STAGE}..."
rm -rf "${STAGE}"
mkdir -m 0755 -p \
  "${STAGE}/DEBIAN" \
  "${STAGE}/usr/bin" \
  "${STAGE}/usr/share/applications" \
  "${STAGE}/usr/share/icons/hicolor/scalable/apps"
chmod 0755 "${STAGE}" "${STAGE}/DEBIAN" "${STAGE}/usr" "${STAGE}/usr/bin" \
  "${STAGE}/usr/share" "${STAGE}/usr/share/applications" \
  "${STAGE}/usr/share/icons" "${STAGE}/usr/share/icons/hicolor" \
  "${STAGE}/usr/share/icons/hicolor/scalable" "${STAGE}/usr/share/icons/hicolor/scalable/apps"

install -m 0755 "target/release/${APP}" "${STAGE}/usr/bin/${APP}"
install -m 0644 "assets/io.github.h5075.Monitor.desktop" "${STAGE}/usr/share/applications/io.github.h5075.Monitor.desktop"
install -m 0644 "assets/io.github.h5075.Monitor.svg" "${STAGE}/usr/share/icons/hicolor/scalable/apps/io.github.h5075.Monitor.svg"

INSTALLED_SIZE="$(du -sk "${STAGE}/usr" | awk '{print $1}')"

cat > "${STAGE}/DEBIAN/control" <<EOF
Package: ${APP}
Version: ${VERSION}
Section: utils
Priority: optional
Architecture: ${ARCH}
Installed-Size: ${INSTALLED_SIZE}
Depends: libgtk-4-1, libadwaita-1-0, bluez
Homepage: https://github.com/nuclearcat/h5075
Maintainer: Denys Fedoryshchenko <nuclearcat@users.noreply.github.com>
Description: Elegant BLE tray monitor and history plotter for Govee H5075
 Reads Govee H5075 Bluetooth Low Energy advertisements passively over BlueZ,
 displays live temperature in the system tray (only while receiving fresh
 beacons), calculates psychrometric metrics (dew point, feels-like, wet-bulb,
 absolute humidity, VPD, comfort & mold risk), and downloads/plots up to 20 days
 of verified minute-by-minute sensor history with local timestamps.
EOF
chmod 0644 "${STAGE}/DEBIAN/control"

dpkg-deb --root-owner-group --build "${STAGE}" "${OUT}"
echo "Built ${OUT}"
