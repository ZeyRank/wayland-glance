#!/usr/bin/env bash
set -euo pipefail

project_dir=$(cd -- "$(dirname -- "$0")" && pwd)
binary="${1:-$project_dir/target/debug/wayland-glance}"
bridge="${2:-$project_dir/build/kwin/waylandglance-v6.so}"
config_dir="${XDG_CONFIG_HOME:-$HOME/.config}"
data_dir="${XDG_DATA_HOME:-$HOME/.local/share}"
plugin_dir="$HOME/.local/lib/wayland-glance/qt6-plugins/kwin/effects/plugins"
drop_in="$config_dir/systemd/user/plasma-kwin_wayland.service.d"
installed_binary="$HOME/.local/bin/wayland-glance"

[[ -x "$binary" && -f "$bridge" ]] || {
    printf '%s\n' 'Спочатку збери застосунок Rust і ефект KWin.' >&2
    exit 1
}

install -d "$plugin_dir" "$drop_in" "$data_dir/applications" "$HOME/.local/bin"
install -m 755 "$binary" "$installed_binary"
install -m 755 "$bridge" "$plugin_dir/waylandglance-v6.so"
cat > "$drop_in/wayland-glance.conf" <<'UNIT'
[Service]
Environment="QT_PLUGIN_PATH=%h/.local/lib/wayland-glance/qt6-plugins"
UNIT
cat > "$data_dir/applications/org.zeyrank.WaylandGlance.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Wayland Glance
Comment=Перемикання моніторів поглядом
Exec="$installed_binary"
Icon=camera-web
Terminal=false
Categories=Utility;Accessibility;
DESKTOP

systemctl --user daemon-reload
printf '%s\n' 'Wayland Glance з’явиться в меню програм. Після першого встановлення увійди в Plasma повторно.'
