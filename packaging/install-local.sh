#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_DIR="${HOME}/.local/bin"
APP_DIR="${HOME}/.local/share/applications"
ICON_DIR="${HOME}/.local/share/icons/hicolor/scalable/apps"
SYSTEMD_USER_DIR="${XDG_CONFIG_HOME:-${HOME}/.config}/systemd/user"

if [[ "$(id -u)" -eq 0 ]]; then
  echo "error: Do NOT run install-local.sh as root (installs into your user XDG directories)." >&2
  exit 1
fi

for bin in lu lud luctl lu-privileged-helper; do
  if [[ ! -x "${REPO_ROOT}/target/release/${bin}" ]]; then
    echo "error: Missing ${REPO_ROOT}/target/release/${bin}. Run 'cargo build --workspace --release' first." >&2
    exit 1
  fi
done

mkdir -p "${BIN_DIR}" "${APP_DIR}" "${ICON_DIR}" "${SYSTEMD_USER_DIR}"

for bin in lu lud luctl lu-privileged-helper; do
  install -m 0755 "${REPO_ROOT}/target/release/${bin}" "${BIN_DIR}/${bin}"
done

sed "s|^Exec=lu$|Exec=${BIN_DIR}/lu|; s|luctl|${BIN_DIR}/luctl|g" \
  "${REPO_ROOT}/packaging/desktop/com.vytalion.lu.desktop" \
  > "${APP_DIR}/com.vytalion.lu.desktop"

install -m 0644 "${REPO_ROOT}/packaging/desktop/com.vytalion.lu.svg" \
  "${ICON_DIR}/com.vytalion.lu.svg"

sed "s|^ExecStart=.*$|ExecStart=${BIN_DIR}/lud --quiet|" \
  "${REPO_ROOT}/packaging/systemd/lud.service" \
  > "${SYSTEMD_USER_DIR}/lud.service"

systemctl --user daemon-reload
update-desktop-database "${APP_DIR}" >/dev/null 2>&1 || true

echo "Installed LU Studio (${BIN_DIR}/lu), daemon (${BIN_DIR}/lud), and CLI (${BIN_DIR}/luctl)."
echo "Desktop launcher added to KDE Application Menu / KRunner ('LU — Linux Utility')."
echo "Optional login autostart for lud: systemctl --user enable --now lud.service"
