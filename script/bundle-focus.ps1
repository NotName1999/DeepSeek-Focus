[CmdletBinding()]
param(
    [switch]$Install,
    [switch]$Offline,
    [ValidateSet('Debug','Release')][string]$BuildOnly
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true
$root = Split-Path -LiteralPath $PSScriptRoot
$target = Join-Path $root 'target'
$artifacts = Join-Path $target 'deepseek-artifacts'
$release = Join-Path $artifacts 'release'
$intermediate = Join-Path $target 'focus-release-build'
$resources = Join-Path $root 'crates\zed\resources\windows'
$buildTools = Join-Path $target 'focus-build-tools'
$previous = @{}
if ($BuildOnly -and $Install) { throw 'BuildOnly cannot be combined with Install.' }

Push-Location -LiteralPath $root
try {
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    $studio = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if (!$studio) { throw 'Install the Visual Studio x64 C++ toolchain.' }
    $version = (Get-Content -LiteralPath "$studio\VC\Auxiliary\Build\Microsoft.VCToolsVersion.default.txt" -Raw).Trim()
    $compiler = "$studio\VC\Tools\MSVC\$version"
    $tools = @($compiler, "$buildTools\Contents\VC\Tools\MSVC\$version", "$env:LOCALAPPDATA\ZedBuild\MSVC-$version") |
        Where-Object { Test-Path -LiteralPath "$_\lib\spectre\x64\libcmt.lib" } | Select-Object -First 1
    if (!$tools -and $BuildOnly -eq 'Debug') { $tools = $compiler }
    if (!$tools) {
        throw "Install the x64 Spectre-mitigated libraries for MSVC $version."
    }
    $kits = "${env:ProgramFiles(x86)}\Windows Kits\10"
    $sdks = Get-ChildItem -LiteralPath "$kits\Lib" -Directory |
        Where-Object { (Test-Path -LiteralPath "$($_.FullName)\um\x64\kernel32.lib") -and (Test-Path -LiteralPath "$kits\bin\$($_.Name)\x64\rc.exe") } |
        Sort-Object { [version]$_.Name } -Descending | Select-Object -ExpandProperty Name
    $sdk = $sdks | Select-Object -First 1
    if ($BuildOnly -and $sdks -contains '10.0.26100.0') { $sdk = '10.0.26100.0' }
    if (!$sdk) { throw 'Install a Windows SDK with the x64 libraries and rc.exe.' }
    $cmake = "$studio\Common7\IDE\CommonExtensions\Microsoft\CMake"
    $iscc = @("$buildTools\Inno\ISCC.exe", "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe", "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe") |
        Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    if (!$BuildOnly -and !$iscc) { $iscc = (Get-Command ISCC.exe).Source }
    $environment = @{
        PATH = "$tools\bin\Hostx64\x64;$compiler\bin\Hostx64\x64;$kits\bin\$sdk\x64;$cmake\CMake\bin;$cmake\Ninja;$buildTools;$buildTools\ffmpeg\bin;$env:PATH"
        LIB = "$tools\lib\spectre\x64;$compiler\lib\x64;$kits\Lib\$sdk\ucrt\x64;$kits\Lib\$sdk\um\x64"
        INCLUDE = "$compiler\include;$kits\Include\$sdk\ucrt;$kits\Include\$sdk\um;$kits\Include\$sdk\shared;$kits\Include\$sdk\winrt;$kits\Include\$sdk\cppwinrt"
        VCINSTALLDIR = "$studio\VC\"
        VSINSTALLDIR = "$studio\"
        VCToolsInstallDir = "$tools\"
        WindowsSdkDir = "$kits\"
        WindowsSDKVersion = "$sdk\"
        VSCMD_ARG_TGT_ARCH = 'x64'
        RELEASE_VERSION = (Select-String -LiteralPath "$root\crates\zed\Cargo.toml" -Pattern '^version = "([^"]+)"').Matches.Groups[1].Value
        RELEASE_CHANNEL = 'stable'
        ZED_RELEASE_CHANNEL = 'stable'
        CARGO_BUILD_JOBS = '6'
        CARGO_INCREMENTAL = '0'
        CARGO_TARGET_DIR = $artifacts
        CARGO_BUILD_BUILD_DIR = $intermediate
        CARGO_PROFILE_RELEASE_OPT_LEVEL = '2'
        CARGO_PROFILE_RELEASE_CODEGEN_UNITS = '16'
        CARGO_PROFILE_RELEASE_LTO = 'off'
        CARGO_PROFILE_RELEASE_DEBUG = '0'
    }
    if ($BuildOnly) {
        $environment.VCToolsInstallDir = "$compiler\"
        $environment.CARGO_BUILD_JOBS = '2'
        $environment.CARGO_PROFILE_DEV_DEBUG = '0'
        $environment.LIB = "$tools\lib\spectre\x64;$tools\lib\x64;$compiler\lib\x64;$kits\Lib\$sdk\ucrt\x64;$kits\Lib\$sdk\um\x64"
        if ($BuildOnly -eq 'Debug') {
            $environment.LIB = "$tools\lib\x64;$compiler\lib\x64;$kits\Lib\$sdk\ucrt\x64;$kits\Lib\$sdk\um\x64"
            foreach ($name in 'RELEASE_CHANNEL','ZED_RELEASE_CHANNEL','RELEASE_VERSION','CARGO_TARGET_DIR','CARGO_BUILD_BUILD_DIR') {
                $environment[$name] = $null
            }
        }
        Write-Host "Building DeepSeek Focus $BuildOnly x64 (MSVC $version, SDK $sdk)"
    }
    foreach ($name in $environment.Keys) {
        $previous[$name] = [Environment]::GetEnvironmentVariable($name)
        [Environment]::SetEnvironmentVariable($name, $environment[$name])
    }
    $cargoFlags = @('--locked')
    if ($Offline) { $cargoFlags += '--offline' }
    if ($BuildOnly -eq 'Debug') {
        & cargo build @cargoFlags -p zed -p cli
        if ($LASTEXITCODE) { throw "Cargo build failed with code $LASTEXITCODE" }
        $executable = Get-Item -LiteralPath "$target\debug\deepseek.exe"
        Write-Host "Debug ready: $($executable.FullName)"
        return
    }
    & cargo build --release @cargoFlags -p zed -p cli -p auto_update_helper
    if ($LASTEXITCODE) { throw "Cargo build failed with code $LASTEXITCODE" }
    $product = (Get-Item -LiteralPath "$release\deepseek.exe").VersionInfo
    if ($product.ProductName -ne 'DeepSeek Focus' -or $product.ProductVersion -notlike "$env:RELEASE_VERSION+stable*") {
        throw 'Expected a stable DeepSeek Focus executable.'
    }
    foreach ($directory in 'bin','tools','licenses','x64','arm64') {
        New-Item -ItemType Directory -Path "$release\$directory" -Force | Out-Null
    }
    foreach ($file in 'conpty.dll','x64\OpenConsole.exe','arm64\OpenConsole.exe') {
        Copy-Item -LiteralPath "$intermediate\release\$file" -Destination "$release\$file" -Force
    }
    Copy-Item -LiteralPath "$release\cli.exe" -Destination "$release\bin\deepseek.exe" -Force
    Copy-Item -LiteralPath "$resources\zed.sh" -Destination "$release\bin\deepseek" -Force
    Copy-Item -LiteralPath "$release\auto-update-helper.exe" -Destination "$release\tools\auto_update_helper.exe" -Force
    [IO.File]::WriteAllText("$release\tools\focus-version.txt", $env:RELEASE_VERSION)
    $ffmpeg = Get-Item -LiteralPath (Get-Command ffmpeg.exe -CommandType Application | Select-Object -First 1).Source
    $media = $ffmpeg.DirectoryName
    if ($ffmpeg.LinkType -eq 'SymbolicLink') {
        $media = Split-Path -LiteralPath ($ffmpeg.Target | Select-Object -First 1)
    }
    foreach ($tool in 'ffmpeg.exe','ffprobe.exe') {
        Copy-Item -LiteralPath "$media\$tool" -Destination "$release\tools\$tool" -Force
    }
    $licenses = @{
        'GPL' = 'LICENSE-GPL'
        'Apache' = 'LICENSE-APACHE'
        'Video-Skin' = 'assets\video_skin\LICENSE'
        'Themes' = 'assets\themes\LICENSES'
        'LaTeX-Rust' = 'crates\markdown\latex-notices.txt'
        'Icons' = 'assets\icons\LICENSES'
        'Inter' = 'assets\fonts\inter\LICENSE.txt'
        'IBM-Plex' = 'assets\fonts\ibm-plex-sans\license.txt'
        'JetBrains-Mono' = 'assets\fonts\jetbrains-mono\OFL.txt'
        'Lilex' = 'assets\fonts\lilex\OFL.txt'
        'FFmpeg' = "$media\..\LICENSE"
        'FFmpeg-README' = "$media\..\README.txt"
    }
    foreach ($entry in $licenses.GetEnumerator()) {
        if ($BuildOnly -and !(Test-Path -LiteralPath $entry.Value)) {
            Write-Warning "Missing notice: $($entry.Value)"
            continue
        }
        Copy-Item -LiteralPath $entry.Value -Destination "$release\licenses\$($entry.Key).txt" -Force
    }
    if ($BuildOnly) {
        Write-Host "Release ready: $release\deepseek.exe ($($product.ProductVersion))"
        return
    }
    & cargo about generate @cargoFlags --target x86_64-pc-windows-msvc --manifest-path crates/zed/Cargo.toml --config script/licenses/zed-licenses.toml script/licenses/template.md.hbs -o "$release\licenses\dependencies.md"
    if ($LASTEXITCODE) { throw 'Could not generate license notices. Install cargo-about 0.8.2.' }
    $notices = "$release\licenses\dependencies.md"
    [IO.File]::WriteAllText($notices, [Net.WebUtility]::HtmlDecode([IO.File]::ReadAllText($notices)))
    & $iscc "/DVersion=$env:RELEASE_VERSION" "/DReleaseDir=$release" "/DOutputDir=$artifacts" "$resources\focus.iss"
    if ($LASTEXITCODE) { throw "Installer compilation failed with code $LASTEXITCODE" }
    $installer = Join-Path $artifacts 'Setup.exe'
    $checksum = (Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash.ToLowerInvariant()
    [IO.File]::WriteAllText("$installer.sha256", "$checksum  Setup.exe`n")
    $keyName = 'DeepSeek Focus Release Signing v1'
    if (Test-Path -LiteralPath "$installer.sig") { Remove-Item -LiteralPath "$installer.sig" }
    if ([Security.Cryptography.CngKey]::Exists($keyName)) {
        $key = [Security.Cryptography.CngKey]::Open($keyName)
        $signer = [Security.Cryptography.ECDsaCng]::new($key)
        try {
            $point = $signer.ExportParameters($false).Q
            $publicKey = '04' + [Convert]::ToHexString($point.X) + [Convert]::ToHexString($point.Y)
            $verifier = Get-Content -LiteralPath "$root\crates\auto_update_helper\src\focus_update.rs" -Raw
            if (!$verifier.Contains($publicKey)) { throw 'Unexpected update signing key.' }
            $message = [Text.Encoding]::UTF8.GetBytes("DeepSeek Focus Windows x64`n$env:RELEASE_VERSION`n$checksum`n")
            $signature = $signer.SignData($message, [Security.Cryptography.HashAlgorithmName]::SHA256)
            if (!$signer.VerifyData($message, $signature, [Security.Cryptography.HashAlgorithmName]::SHA256)) {
                throw 'Could not verify the installer signature.'
            }
            [IO.File]::WriteAllBytes("$installer.sig", $signature)
        } finally {
            $signer.Dispose()
            $key.Dispose()
        }
    } else {
        Write-Warning 'Local-only build. The release signing key is unavailable. Do not publish this installer for automatic updates.'
    }
    Get-FileHash -LiteralPath "$release\deepseek.exe",$installer
    if ($Install) { Start-Process -FilePath $installer }
} finally {
    foreach ($name in $previous.Keys) {
        [Environment]::SetEnvironmentVariable($name, $previous[$name])
    }
    Pop-Location
}
