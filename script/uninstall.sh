#!/usr/bin/env sh
set -eu

channel="${DEEPSEEK_CHANNEL:-${ZED_CHANNEL:-stable}}"
case "$channel" in
    stable) suffix=""; name="DeepSeek"; appid="local.deepseek.Focus" ;;
    preview) suffix="-preview"; name="DeepSeek Preview"; appid="local.deepseek.Focus-Preview" ;;
    nightly) suffix="-nightly"; name="DeepSeek Nightly"; appid="local.deepseek.Focus-Nightly" ;;
    dev) suffix="-dev"; name="DeepSeek Dev"; appid="local.deepseek.Focus-Dev" ;;
    *) echo "Unknown DeepSeek channel $channel" >&2; exit 1 ;;
esac

link="$HOME/.local/bin/deepseek"
desktop="$HOME/.local/share/applications/$appid.desktop"

case "$(uname -s)" in
    Linux)
        app="$HOME/.local/deepseek$suffix.app"
        cli="$app/bin/deepseek"
        if [ -f "$app/libexec/deepseek-editor" ] && [ ! -L "$app" ]; then
            rm -rf "$app"
        fi
        rm -f "$desktop"
        ;;
    Darwin)
        app="/Applications/$name.app"
        cli="$app/Contents/MacOS/cli"
        if [ -d "$app" ] && [ ! -L "$app" ]; then
            installed_id=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$app/Contents/Info.plist")
            if [ "$installed_id" != "$appid" ]; then
                echo "Another app owns $app" >&2
                exit 1
            fi
            rm -rf "$app"
        fi
        ;;
    *) echo "Unsupported platform" >&2; exit 1 ;;
esac

if [ -L "$link" ] && [ "$(readlink "$link")" = "$cli" ]; then
    rm "$link"
fi
echo "$name uninstalled. Preferences and conversations were kept."
