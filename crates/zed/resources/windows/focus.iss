[Setup]
AppId={{E0686680-E1EA-44FD-9B62-226CAE799830}
AppName=DeepSeek Focus
AppVersion={#Version}
AppPublisher=DeepSeek Focus contributors
AppMutex=DeepSeek-Editor-Stable-Instance-Mutex
DefaultDirName={localappdata}\Programs\DeepSeek Focus
DefaultGroupName=DeepSeek Focus
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
MinVersion=10.0.17763
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
SetupIconFile=deepseek.ico
UninstallDisplayIcon={app}\DeepSeek.exe
Uninstallable=RegisterInstallation
CreateUninstallRegKey=RegisterInstallation
VersionInfoVersion={#Version}
VersionInfoProductName=DeepSeek Focus
OutputDir={#OutputDir}
OutputBaseFilename=Setup
WizardStyle=modern
Compression=lzma2/fast
SolidCompression=yes
CloseApplications=no
RestartApplications=no

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#ReleaseDir}\deepseek.exe"; DestDir: "{app}"; DestName: "DeepSeek.exe"; Flags: ignoreversion
Source: "{#ReleaseDir}\bin\deepseek.exe"; DestDir: "{app}\bin"; Flags: ignoreversion
Source: "{#ReleaseDir}\bin\deepseek"; DestDir: "{app}\bin"; Flags: ignoreversion
Source: "{#ReleaseDir}\conpty.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#ReleaseDir}\x64\OpenConsole.exe"; DestDir: "{app}\x64"; Flags: ignoreversion
Source: "{#ReleaseDir}\arm64\OpenConsole.exe"; DestDir: "{app}\arm64"; Flags: ignoreversion
Source: "{#ReleaseDir}\tools\auto_update_helper.exe"; DestDir: "{app}\tools"; Flags: ignoreversion
Source: "{#ReleaseDir}\tools\focus-version.txt"; DestDir: "{app}\tools"; Flags: ignoreversion
Source: "{#ReleaseDir}\tools\ffmpeg.exe"; DestDir: "{app}\tools"; Flags: ignoreversion
Source: "{#ReleaseDir}\tools\ffprobe.exe"; DestDir: "{app}\tools"; Flags: ignoreversion
Source: "{#ReleaseDir}\licenses\GPL.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "{#ReleaseDir}\licenses\Apache.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "{#ReleaseDir}\licenses\Video-Skin.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "{#ReleaseDir}\licenses\Themes.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "{#ReleaseDir}\licenses\LaTeX-Rust.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "{#ReleaseDir}\licenses\Icons.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "{#ReleaseDir}\licenses\Inter.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "{#ReleaseDir}\licenses\IBM-Plex.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "{#ReleaseDir}\licenses\JetBrains-Mono.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "{#ReleaseDir}\licenses\Lilex.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "{#ReleaseDir}\licenses\FFmpeg.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "{#ReleaseDir}\licenses\FFmpeg-README.txt"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "{#ReleaseDir}\licenses\dependencies.md"; DestDir: "{app}\licenses"; Flags: ignoreversion

[Icons]
Name: "{group}\DeepSeek Focus"; Filename: "{app}\DeepSeek.exe"; AppUserModelID: "DeepSeek.Focus"; Check: RegisterInstallation
Name: "{autodesktop}\DeepSeek Focus"; Filename: "{app}\DeepSeek.exe"; AppUserModelID: "DeepSeek.Focus"; Tasks: desktopicon; Check: RegisterInstallation

[Run]
Filename: "{app}\DeepSeek.exe"; Description: "{cm:LaunchProgram,DeepSeek Focus}"; Flags: nowait postinstall skipifsilent

[Code]
function RegisterInstallation: Boolean;
begin
  { The updater uses the uninstaller to distinguish registered installs from isolated tests. }
  Result := not (WizardSilent and (ExpandConstant('{param:REGISTER|1}') = '0'));
end;
