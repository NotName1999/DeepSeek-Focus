[CmdletBinding()]
param(
    [string]$Executable,
    [switch]$WithTests,
    [switch]$WithIntro,
    [switch]$CleanProfile,
    [ValidateRange(1, 100)][int]$InteractionSeeds = 1,
    [switch]$LiveSearch,
    [ValidateRange(5, 180)][int]$TimeoutSeconds = 35
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -LiteralPath $PSScriptRoot
if (!$Executable) { $Executable = Join-Path $root 'target\debug\deepseek.exe' }
$Executable = (Resolve-Path -LiteralPath $Executable).Path
function Invoke-FocusTestBinary {
    param([string]$Component, [string[]]$Cases)

    $patterns = @(
        (Join-Path $root "target\debug\build\$Component\*\out\$Component-*.exe")
        (Join-Path $root "target\debug\deps\$Component-*.exe")
    )
    $binary = Get-ChildItem -Path $patterns -File -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if (!$binary) { throw "No compiled $Component test executable in target\debug." }
    $source = Get-ChildItem -LiteralPath (Join-Path $root "crates\$Component\src") -File -Recurse |
        Where-Object { $_.Extension -in '.rs', '.hbs' } |
        Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
    if ($source.LastWriteTimeUtc -gt $binary.LastWriteTimeUtc) { throw "Stale $Component tests. Rebuild before smoke testing." }
    $report = & $binary.FullName @Cases --test-threads=3 2>&1
    $summary = $report | Select-String '^test result: ok\. [1-9][0-9]* passed'
    if ($LASTEXITCODE -ne 0 -or !$summary) {
        $report | Write-Output
        throw "$Component tests failed or no matching tests ran."
    }
    Write-Output "PASS  $Component ($($binary.LastWriteTime)) $summary"
}

if ($WithTests) {
    Invoke-FocusTestBinary agent @('vnc_', 'test_system_prompt', 'web_search_tool::tests', 'built_in_tool_schemas_are_normalized', 'fetch_and_terminal_are_forbidden_in_restricted_mode')
    Invoke-FocusTestBinary agent_ui @('vnc_', 'focus_', 'history_summary_is_a_single_unicode_safe_line', 'test_paste_raw_image', 'test_paste_image_into_queued_message', 'test_display_terminal_does_not_move')
    Invoke-FocusTestBinary language_models @('vnc_', 'quota_scopes_and_model_overrides')
    Invoke-FocusTestBinary markdown @('focus_agent_table', 'test_wide_table_scrolls', 'test_wrapped_table_link', 'test_table_column_selection')
    Invoke-FocusTestBinary settings_ui @('focus_system_rules')
    Invoke-FocusTestBinary workspace @('video_skin::tests', 'video_skin::media::tests', 'test_window_title_format_path_variables')
    Invoke-FocusTestBinary editor @('inline_diff', 'diff_hunk', 'gutter', 'line_number', 'deleted_line', 'scrollbar', 'focus_agent', 'focus_scroll_bursts', 'focus_wheel')
    Invoke-FocusTestBinary terminal_view @('focus_embedded_output', 'focus_wheel', 'test_inline_terminal', 'test_short_standalone_terminal', 'test_full_standalone_terminal')
    if ($InteractionSeeds -gt 1) {
        $previousIterations = $env:ITERATIONS
        $previousSeed = $env:SEED
        try {
            $env:SEED = '0'
            $env:ITERATIONS = "$InteractionSeeds"
            Invoke-FocusTestBinary agent_ui @('focus_read_scroll', 'focus_changes_render', 'focus_tools_expand', 'focus_file_and_terminal', 'focus_live_tools')
            Invoke-FocusTestBinary terminal_view @('focus_embedded_output', 'focus_wheel')
            Invoke-FocusTestBinary editor @('focus_scroll_bursts', 'focus_wheel')
            Write-Output "PASS  Interaction tests across $InteractionSeeds GPUI scheduler seeds"
        } finally {
            $env:ITERATIONS = $previousIterations
            $env:SEED = $previousSeed
        }
    }
}
if ($LiveSearch) {
    Invoke-FocusTestBinary agent @('--ignored', 'web_search_tool::tests::live_public_search')
}

$package = Get-Content -LiteralPath (Join-Path $root 'crates\zed\Cargo.toml') -Raw
if ($package -notmatch '(?m)^version\s*=\s*"([^"]+)"') { throw 'Missing application version.' }
$expected = $Matches[1]
# The Windows GUI subsystem returns immediately unless PowerShell pipes the output.
$version = (& $Executable --version | Out-String).Trim()
if ($LASTEXITCODE -ne 0 -or $version -ne "deepseek $expected") { throw "Unexpected version: $version" }
Write-Output "PASS  $version"

$actions = (& $Executable --dump-all-actions | Out-String | ConvertFrom-Json).actions.name
if ($LASTEXITCODE -ne 0) { throw 'Could not load the application action registry.' }
foreach ($action in 'agent::NewThread', 'agent::ToggleModelSelector', 'agent::Chat', 'zed::OpenSettings') {
    if ($action -notin $actions) { throw "Missing action: $action" }
}
Write-Output "PASS  Agents and Settings actions registered"

$directory = Join-Path $root "target\smoke-focus\$([guid]::NewGuid().ToString('N'))"
$config = New-Item -ItemType Directory -Path (Join-Path $directory 'config') -Force
$settings = @{
    agent = @{ system_rules = "Use plain English.`nPreserve the user's draft." }
    telemetry = @{ diagnostics = $false; metrics = $false }
    auto_update = $false
    discord_rich_presence = $false
}
if ($CleanProfile) { $settings.Remove('agent') }
$settings = $settings | ConvertTo-Json
[IO.File]::WriteAllText((Join-Path $config.FullName 'settings.json'), $settings)
$fixture = Join-Path $directory 'sample.txt'
[IO.File]::WriteAllText($fixture, "DeepSeek Focus $expected")
$previous = $env:ZED_STATELESS
$previousLog = $env:ZED_LOG
$logFile = Join-Path $directory 'logs\DeepSeek.log'
$process = $null
try {
    $env:ZED_STATELESS = '1'
    $env:ZED_LOG = 'info'
    $style = if ($WithIntro) { 'Normal' } else { 'Hidden' }
    $process = Start-Process -FilePath $Executable -WindowStyle $style -PassThru `
        -ArgumentList @('--foreground', '--user-data-dir', ('"{0}"' -f $directory), ('"{0}"' -f $fixture)) `
        -RedirectStandardOutput (Join-Path $directory 'stdout.txt') `
        -RedirectStandardError (Join-Path $directory 'stderr.txt')
    $deadline = [DateTime]::UtcNow.AddSeconds($TimeoutSeconds)
    do {
        Start-Sleep -Milliseconds 250
        $process.Refresh()
        if ($process.HasExited) { throw "Startup exited with code $($process.ExitCode). See $directory" }
        if ([DateTime]::UtcNow -gt $deadline) { throw "First frame timed out. See $directory" }
    } until ((Test-Path -LiteralPath $logFile) -and
        (Select-String -LiteralPath $logFile -SimpleMatch 'Rendered first frame' -Quiet))
    if ($WithIntro) {
        do {
            if ($process.WaitForExit(250)) { throw "Application closed during intro. See $directory" }
            $log = Get-Content -LiteralPath $logFile -Raw
            if ($log -match 'Video skin:|Focus intro: Skipped') { throw "Playback failed or was skipped. See $directory" }
            if ([DateTime]::UtcNow -gt $deadline) { throw "Startup sequence timed out. See $directory" }
        } until ($log -match '(?s)Focus intro: Splash.*Focus intro: Boot.*Focus intro: Reveal.*Focus intro: Workspace')
        Write-Output "PASS  Splash, Boot, Reveal and workspace transition"
    }
    if ($process.WaitForExit(1500)) { throw "Application closed unexpectedly. See $directory" }
    if (Select-String -LiteralPath $logFile -Pattern 'panicked at|thread .* panicked|GPU device lost' -Quiet) {
        throw "Detected a panic or GPU failure during startup. See $directory"
    }
    if (Select-String -LiteralPath $logFile -SimpleMatch 'Auto Update: checking for updates' -Quiet) {
        throw "The isolated profile disabled automatic checks but a poll started. See $directory"
    }
    Write-Output "PASS  Automatic update checks stayed disabled"
    Write-Output "PASS  Rendered the workspace with an isolated profile"
    Write-Output "Logs  $directory"
} finally {
    $env:ZED_STATELESS = $previous
    $env:ZED_LOG = $previousLog
    if ($process -and !$process.HasExited) {
        if (!$process.CloseMainWindow() -or !$process.WaitForExit(6000)) {
            $process.Kill()
            $process.WaitForExit()
        }
    }
}
