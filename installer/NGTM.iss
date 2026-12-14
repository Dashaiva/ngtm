; NGTM installer — Inno Setup 6 script (3.3 distribution).
;
; Build (after installing Inno Setup 6 from https://jrsoftware.org/isinfo.php — or
; `winget install JRSoftware.InnoSetup`):
;     iscc installer\NGTM.iss
; Output: dist\NGTM-<version>-setup.exe
;
; The build is UNSIGNED until the owner supplies a code-signing certificate
; (blocker tracked in docs/distribution.md). An unsigned installer triggers
; SmartScreen on first run — expected until then.

#define MyAppName "NGTM"
#define MyAppVersion "1.0.0"
#define MyAppExeName "ngtm.exe"
#define MyAppPublisher "NGTM contributors"
#define MyAppURL "https://github.com/Dashaiva/ngtm"

[Setup]
; NOTE: AppId is stable across releases (Inno's upgrade/match key). Do not change it.
AppId={{6887D980-CE4E-4B7C-9598-BECFD053286D}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
DefaultDirName={localappdata}\Programs\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
UninstallDisplayName={#MyAppName}
UninstallDisplayIcon={app}\{#MyAppExeName}
; Per-user install: no admin rights needed (the app itself elevates only for the
; on-demand service-control retry, R7).
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename={#MyAppName}-{#MyAppVersion}-setup
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
; Single-instance app: warn before overwriting a running install's files.
CloseApplications=yes
CloseApplicationsFilter={#MyAppName}.exe

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"

[Files]
; The release binary (built by scripts\package.ps1 or `cargo build --release`).
Source: "..\target\release\ngtm.exe"; DestDir: "{app}"; Flags: ignoreversion
; Project docs + license ride along (MIT clean-room build).
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "..\THIRD_PARTY_LICENSES.md"; DestDir: "{app}"; Flags: ignoreversion skipifsourcedoesntexist
Source: "..\docs\*"; DestDir: "{app}\docs"; Flags: ignoreversion skipifsourcedoesntexist recursesubdirs

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{group}\Uninstall {#MyAppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall skipifsilent
