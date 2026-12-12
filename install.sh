#!/usr/bin/env bash
set -euo pipefail

REPO="${RUSTSCP_REPO:-ajemviktor/RustSCP}"

if command -v apt-get >/dev/null 2>&1; then
    sudo apt-get update
    sudo apt-get install -y git curl build-essential pkg-config libssl-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev libfontconfig1-dev libwayland-dev
elif command -v dnf >/dev/null 2>&1; then
    sudo dnf install -y git curl gcc pkgconfig openssl-devel libxcb-devel libxkbcommon-devel fontconfig-devel wayland-devel
fi

if ! command -v cargo >/dev/null 2>&1; then
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
    source "$HOME/.cargo/env"
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

git clone --depth 1 "https://github.com/${REPO}.git" "$TMP_DIR/rustscp"
cd "$TMP_DIR/rustscp"
cargo build --release

mkdir -p "$HOME/.local/bin" "$HOME/.local/share/icons/hicolor/256x256/apps" "$HOME/.local/share/applications"
cp target/release/rustscp "$HOME/.local/bin/rustscp"
chmod +x "$HOME/.local/bin/rustscp"
cp assets/icon-orange.png "$HOME/.local/share/icons/hicolor/256x256/apps/rustscp.png"

cat > "$HOME/.local/share/applications/rustscp.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=RustSCP
Comment=Minimalist dark SFTP/SCP/FTP/FTPS client
Exec=$HOME/.local/bin/rustscp
Icon=$HOME/.local/share/icons/hicolor/256x256/apps/rustscp.png
Terminal=false
Categories=Network;FileTransfer;
StartupWMClass=rustscp
EOF

update-desktop-database "$HOME/.local/share/applications" 2>/dev/null || true
gtk-update-icon-cache -f -t "$HOME/.local/share/icons/hicolor" 2>/dev/null || true
echo "RustSCP installed to $HOME/.local/bin/rustscp"
