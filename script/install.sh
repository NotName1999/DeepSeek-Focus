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

bundle="${DEEPSEEK_BUNDLE_PATH:-${ZED_BUNDLE_PATH:-}}"
if [ ! -f "$bundle" ]; then
    echo "Set DEEPSEEK_BUNDLE_PATH to a local DeepSeek archive or disk image." >&2
    exit 1
fi
if [ -e "$link" ] && [ ! -L "$link" ]; then
    echo "A file already exists at $link" >&2
    exit 1
fi

mkdir -p "$HOME/.local/bin"
case "$(uname -s)" in
    Linux)
        app="$HOME/.local/deepseek$suffix.app"
        stage=$(mktemp -d "$HOME/.local/deepseek-stage.XXXXXX")
        trap 'rm -rf "$stage"' EXIT
        tar -xzf "$bundle" -C "$stage" "deepseek$suffix.app"
        source_app="$stage/deepseek$suffix.app"
        if [ ! -x "$source_app/libexec/deepseek-editor" ] || [ ! -x "$source_app/bin/deepseek" ] ||
           [ ! -f "$source_app/share/applications/$appid.desktop" ]; then
            echo "The archive does not contain $name" >&2
            exit 1
        fi
        if [ -e "$app" ] && [ ! -f "$app/libexec/deepseek-editor" ]; then
            echo "Another app owns $app" >&2
            exit 1
        fi
        if [ -L "$app" ]; then
            echo "Unexpected symlink at $app" >&2
            exit 1
        fi
        if [ -d "$app" ]; then
            mv "$app" "$stage/previous"
        fi
        if ! mv "$source_app" "$app"; then
            if [ -d "$stage/previous" ]; then mv "$stage/previous" "$app"; fi
            exit 1
        fi
        cli="$app/bin/deepseek"
        mkdir -p "$HOME/.local/share/applications"
        sed -e "s|^Icon=deepseek$|Icon=$app/share/icons/hicolor/1024x1024/apps/deepseek.png|" \
            -e "s|^Exec=deepseek |Exec=\"$cli\" |" -e "s|^TryExec=deepseek$|TryExec=$cli|" \
            "$app/share/applications/$appid.desktop" > "$desktop"
        ;;
    Darwin)
        mount=$(mktemp -d)
        hdiutil attach -quiet -readonly "$bundle" -mountpoint "$mount"
        trap 'hdiutil detach -quiet "$mount"' EXIT
        app="/Applications/$name.app"
        for candidate in "$mount/$name.app" "$app"; do
            if [ "$candidate" = "$app" ] && [ ! -e "$app" ]; then continue; fi
            identifier=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$candidate/Contents/Info.plist")
            if [ "$identifier" != "$appid" ] || [ -L "$candidate" ]; then
                echo "Unexpected bundle at $candidate" >&2
                exit 1
            fi
        done
        ditto "$mount/$name.app" "$app"
        cli="$app/Contents/MacOS/cli"
        ;;
    *) echo "Unsupported platform" >&2; exit 1 ;;
esac
ln -sf "$cli" "$link"
echo "Installed $name. Run $link to launch it."
