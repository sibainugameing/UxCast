#!/bin/sh
# 実機ミラーリング開始: ./start.sh [表示名]  (Debian/Ubuntu)
set -e
cd "$(dirname "$0")"
PKGS="cargo uxplay avahi-daemon avahi-utils gstreamer1.0-tools gstreamer1.0-plugins-base gstreamer1.0-plugins-good gstreamer1.0-plugins-bad gstreamer1.0-libav"
if ! dpkg -s $PKGS >/dev/null 2>&1; then
    sudo apt-get update
    sudo apt-get install -y $PKGS
fi
sudo systemctl start avahi-daemon
cargo build --release
if command -v ufw >/dev/null && sudo ufw status | grep -q "Status: active"; then
    echo "ファイアウォール有効。つながらない場合は次を実行:"
    echo "  sudo ufw allow 5353/udp; sudo ufw allow 7000,7001,7100/tcp; sudo ufw allow 6000,6001,7011/udp"
fi
exec ./target/release/airplay-rs uxplay "${1:-MyPC}"
