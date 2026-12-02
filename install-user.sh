#!/usr/bin/env bash
set -euo pipefail

project_dir=$(cd -- "$(dirname -- "$0")" && pwd)
binary="${1:-$project_dir/target/debug/wayland-glance}"
bridge="${2:-$project_dir/build/kwin/waylandglance-v9.so}"
config_dir="${XDG_CONFIG_HOME:-$HOME/.config}"
data_dir="${XDG_DATA_HOME:-$HOME/.local/share}"
plugin_dir="$HOME/.local/lib/wayland-glance/qt6-plugins/kwin/effects/plugins"
drop_in="$config_dir/systemd/user/plasma-kwin_wayland.service.d"
installed_binary="$HOME/.local/bin/wayland-glance"

message() {
    case "${LC_ALL:-${LC_MESSAGES:-${LANG:-}}}" in
        uk|uk[_\-.@]*) printf '%s\n' "$2" ;;
        *) printf '%s\n' "$1" ;;
    esac
}

[[ -x "$binary" && -f "$bridge" ]] || {
    message 'Build the Rust app and the KWin effect first.' \
        'Спочатку збери застосунок Rust і ефект KWin.' >&2
    exit 1
}

install -d "$plugin_dir" "$drop_in" "$data_dir/applications" "$HOME/.local/bin"
install -m 755 "$binary" "$installed_binary"
install -m 755 "$bridge" "$plugin_dir/waylandglance-v9.so"
cat > "$drop_in/wayland-glance.conf" <<'UNIT'
[Service]
Environment="QT_PLUGIN_PATH=%h/.local/lib/wayland-glance/qt6-plugins"
UNIT
cat > "$data_dir/applications/org.zeyrank.WaylandGlance.desktop" <<DESKTOP
[Desktop Entry]
Type=Application
Name=Wayland Glance
Comment=Switch monitors and windows with your gaze
Comment[uk]=Перемикання моніторів і вікон поглядом
Exec="$installed_binary"
Icon=camera-web
Terminal=false
Categories=Utility;Accessibility;
DESKTOP

systemctl --user daemon-reload
message 'Wayland Glance is now in the application launcher. After the first install, log out of Plasma and back in.' \
    'Wayland Glance з’явиться в меню програм. Після першого встановлення увійди в Plasma повторно.'
