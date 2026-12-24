> [!IMPORTANT]
> Remove this line to confirm you've reviewed this PR before submitting.

# DeepSeek Focus

An independent, agent-first fork of [Zed](https://github.com/zed-industries/zed) for Windows, built with Rust and GPUI. The Agent opens in the center. Select a file to review it on the right without leaving the conversation.

[Download Setup.exe for Windows x64](https://github.com/NotName1999/DeepSeek-Focus/releases/download/v1.35.0/Setup.exe) · [Release notes and checksums](https://github.com/NotName1999/DeepSeek-Focus/releases/tag/v1.35.0)

![DeepSeek Focus home screen](assets/readme/focus-home.png)

## Get started

1. Download `Setup.exe` from the release above. The installer is unsigned. Compare its SHA-256 with the checksum file attached to the release before running it.
2. Install for your Windows user and open a project. Only trust folders you have reviewed.
3. Sign in with VNCheater to sync the available models, or open **Settings → AI → LLM Providers → Add Provider** to configure an OpenAI-compatible or Anthropic-compatible API. Your provider determines where your prompts go.

The Windows release uses its own profile in `%APPDATA%\DeepSeek Focus` and `%LOCALAPPDATA%\DeepSeek Focus`. It keeps the `.zed` project directory for compatibility.

## Workspace

- **Agent and editor** — Preview tool results in the thread. Expand a card to see the full output. Files open alongside the conversation.
- **Appearance** — Use the image button to pick a still image or video and adjust opacity. Click during the intro or press Escape to skip it. Reduced motion disables automatic playback.
- **Discord Rich Presence** — Enabled by default. For eligible local projects it shares the project name, active file name and elapsed time. Private files and restricted workspaces are filtered. To turn sharing off, open **Settings → General → Privacy → Discord Rich Presence** before opening a project.
- **Permissions** — Full Access requires confirmation for the current conversation in a trusted workspace. Review tool permissions before enabling it.

## Build on Windows

Clone this repository and follow the [Windows toolchain guide](docs/src/development/windows.md) for Rust, Visual Studio, the x64 Spectre-mitigated libraries and Windows SDK. Install FFmpeg and ffprobe on your PATH for video playback in a development build.

```powershell
cargo build --locked -p zed -p cli
cargo run --locked -p zed --bin deepseek
```

To package a Windows x64 release, install Inno Setup 6 and cargo-about 0.8.2. The packaging script expects a Windows FFmpeg distribution with `bin/ffmpeg.exe`, `bin/ffprobe.exe`, `LICENSE` and `README.txt`. Run this from the repository root in PowerShell 7.

```powershell
./script/bundle-focus.ps1
```

The script writes the desktop executable to `target/deepseek-artifacts/release/deepseek.exe` and the installer to `target/deepseek-artifacts/Setup.exe`.

## Credits and licenses

This is a community project maintained independently of DeepSeek and Zed Industries. The source snapshot is based on [Zed at f8d55a03a6](https://github.com/zed-industries/zed/tree/f8d55a03a6e2e625a8e26b69aee45035e07a6e0f). The original Windows build reports that upstream revision in its version metadata.

Zed source is primarily [GPL-3.0-or-later](LICENSE-GPL), with [Apache-2.0](LICENSE-APACHE) components where marked. The video skin draws on [dsh-video-skin](https://github.com/Something11235/dsh-video-skin) by Something11235. See its [license](assets/video_skin/LICENSE) and the bundled `licenses` directory for third-party notices.
