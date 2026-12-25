> [!IMPORTANT]
> Remove this line to confirm you've reviewed this PR before submitting.

# DeepSeek Focus

An independent, agent-first fork of [Zed](https://github.com/zed-industries/zed) for Windows, built with Rust and GPUI. The Agent opens in the center. Select a file to review it on the right without leaving the conversation.

Download [DeepSeek Focus 1.0.3 for Windows x64](https://github.com/NotName1999/DeepSeek-Focus/releases/download/v1.0.3/Setup.exe). If you have the earlier 1.35.0 build, close the app and run Setup once to switch to the 1.0 series. Keep the existing installation directory to retain your settings.

![DeepSeek Focus home screen](assets/readme/focus-home.png)

## Get started

1. For a published build, download `Setup.exe` from its release page. The installer has a detached updater signature and no Windows Authenticode certificate. Compare its SHA-256 with the checksum file attached to the release before running it.
2. Install for your Windows user and open a project. Only trust folders you have reviewed.
3. Sign in with VNCheater to sync the available models, or open **Settings → AI → LLM Providers → Add Provider** to configure an OpenAI-compatible or Anthropic-compatible API. Your provider determines where your prompts go.

The Windows release uses its own profile in `%APPDATA%\DeepSeek Focus` and `%LOCALAPPDATA%\DeepSeek Focus`. It keeps the `.zed` project directory for compatibility.

## Windows updates

With **Auto Update** enabled, installed builds check the public VNCheater client-info endpoint at startup, hourly and when VNCheater requires a newer IDE. The check sends the IDE version and client ID without an account token. You can also use **Check for Updates**.

When a newer stable version and its matching GitHub release link are available, the app shows download and signature verification progress. Choose **Restart Later** to postpone installation. The normal restart flow handles unsaved files. After the app exits, a helper verifies Setup again, shows installation progress and reopens the app.

## Workspace

- **Agent and editor** — Successful commands and file reads collapse to one row. Click the row to expand it and scroll inside the command or output. Files open alongside the conversation.
- **Appearance** — Use the image button to pick a still image or video and adjust opacity. Click during the intro or press Escape to skip it. Reduced motion disables automatic playback.
- **Discord Rich Presence** — Enabled by default. For eligible local projects it shares the project name, active file name and elapsed time. Private files and restricted workspaces are filtered. To turn sharing off, open **Settings → General → Privacy → Discord Rich Presence** before opening a project.
- **Permissions** — Open **Permissions** in a trusted native conversation to enable **Full Access**. It approves pending and future requests for enabled tools, including commands outside the sandbox. Explicit deny rules still apply. Access resets on profile change or reload and does not transfer to subagents.
- **VNCheater sign-in** — If a chat or title request returns HTTP 401, the app checks your account before clearing your sign-in. If your session is active, the app can retry a rejected request once before streaming begins. If verification is unavailable, use **Settings > AI > LLM Providers > VNCheater > Refresh**.
- **Switching models** — When a model such as Beam requires missing reasoning from earlier replies, Agents can send affected exchanges as quoted history. Completed tool calls stay paired with their results. This leaves your saved chat unchanged.
- **Math in Agents** — Inline `$...$` and `\(...\)` formulas and display `$$...$$` and `\[...\]` equations render locally. Click a formula to copy its LaTeX. Unsupported expressions remain readable as source.
- **Model limits** — The model picker shows VNCheater input and output limits separately. When the server offers two context sizes, choose **Default** or **Max** in the conversation. The app remembers your choice for each model.
- **Thinking Effort** — Agents shows the levels VNCheater publishes for the selected model. Hover over a level to see its description. Selecting a level enables Thinking. Turning Thinking off keeps the selector visible and omits the effort from requests. Use **Settings > AI > LLM Providers > VNCheater > Refresh** to load changed levels and defaults.
- **Quota** — With a VNCheater model selected, click **Quota** beside the model picker to check account and model limits.
- **Images** — Paste, drop or attach an image. If the model cannot read it, select one with image support and send the draft. If the provider rejects an image after submission, select a compatible model and click **Retry**.
- **System rules** — Open **Settings > System > Agent System Rules**. **Save Rules** replaces the native agent's default instructions for subsequent requests. **Restore Defaults** removes the override. Project rules, skills, tools and runtime context remain available.
- **Web search** — The `web_search` tool sends search terms to Exa's public service. Use public search terms only. No separate key is required. Free searches may be rate-limited.

## Build on Windows

Clone this repository and follow the [Windows toolchain guide](docs/src/development/windows.md) for Rust, Visual Studio, the x64 Spectre-mitigated libraries and Windows SDK. Install FFmpeg and ffprobe on your PATH for video playback in a development build.

```powershell
cargo build --locked -p zed -p cli
cargo run --locked -p zed --bin deepseek
```

Launch `target\debug\deepseek.exe` directly for everyday development. On Windows it uses the `DeepSeek` profile. The installed release and previews started with `--user-data-dir` use separate settings and credentials.

To check an existing debug build without running Cargo, use the following command. It verifies the version, the action registry and the first rendered workspace frame in an isolated profile. Logs are saved under `target/smoke-focus`.

```powershell
./script/smoke-focus.ps1
```

If the matching Rust test executables are already built, add `-WithTests` to replay the focused Agents and provider tests. Use `-LiveSearch` to send one public test query to Exa. These switches run the existing binaries and do not compile changes.

To package a Windows x64 release, install Inno Setup 6 and cargo-about 0.8.2. The packaging script expects a Windows FFmpeg distribution with `bin/ffmpeg.exe`, `bin/ffprobe.exe`, `LICENSE` and `README.txt`. Run this from the repository root in PowerShell 7.

```powershell
./script/bundle-focus.ps1
```

The script writes the desktop executable to `target/deepseek-artifacts/release/deepseek.exe` and the installer to `target/deepseek-artifacts/Setup.exe`.

For automatic updates, build on a Windows account with the matching **DeepSeek Focus Release Signing v1** CNG key. Preserve that private key outside the repository. A build without it is for manual installation only. The detached signature is separate from Windows Authenticode.

Publish `Setup.exe`, `Setup.exe.sig` and `Setup.exe.sha256` together under tag `vX.Y.Z`. After verifying the download, set the server's `client_version.latest_version` to `X.Y.Z` and `download_url` to `https://github.com/NotName1999/DeepSeek-Focus/releases/download/vX.Y.Z/Setup.exe`. Include the new version in the server's allowed versions. Use increasing versions and keep published assets immutable.

## Credits and licenses

This is a community project maintained independently of DeepSeek and Zed Industries. The source snapshot is based on [Zed at f8d55a03a6](https://github.com/zed-industries/zed/tree/f8d55a03a6e2e625a8e26b69aee45035e07a6e0f). The original Windows build reports that upstream revision in its version metadata.

Zed source is primarily [GPL-3.0-or-later](LICENSE-GPL), with [Apache-2.0](LICENSE-APACHE) components where marked. The video skin draws on [dsh-video-skin](https://github.com/Something11235/dsh-video-skin) by Something11235. See its [license](assets/video_skin/LICENSE) and the bundled `licenses` directory for third-party notices.
