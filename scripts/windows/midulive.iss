; Instalador de Midulive para Windows (x64).
;
; Se compila con scripts/bundle-windows.ps1, que pasa la version de Cargo.toml:
;   ISCC.exe /DMyAppVersion=0.2.0 scripts\windows\midulive.iss
;
; Instalacion por usuario (PrivilegesRequired=lowest): no pide UAC y deja la
; app en %LOCALAPPDATA%\Programs\Midulive. Los datos del usuario
; (%LOCALAPPDATA%\Midulive: configuracion, logs, grabaciones) no se tocan al
; desinstalar.

#ifndef MyAppVersion
  #define MyAppVersion "0.0.0"
#endif

#define MyAppName "Midulive"
#define MyAppPublisher "mauspancho"
#define MyAppURL "https://github.com/mauspancho/midulive"
#define MyAppExeName "midulive.exe"
#define BuildDir "..\..\target\x86_64-pc-windows-gnu\release"

[Setup]
AppId={{3FA6E1F0-ECB7-40E1-BA78-58695A9C8079}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppVerName={#MyAppName} {#MyAppVersion}
AppPublisher={#MyAppPublisher}
AppPublisherURL={#MyAppURL}
AppSupportURL={#MyAppURL}
AppUpdatesURL={#MyAppURL}/releases
DefaultDirName={autopf}\{#MyAppName}
DefaultGroupName={#MyAppName}
DisableProgramGroupPage=yes
LicenseFile=..\..\LICENSE
InfoBeforeFile=..\..\NOTICE.md
OutputDir=..\..\dist
OutputBaseFilename=Midulive-{#MyAppVersion}-windows-x64-setup
SetupIconFile=..\..\resources\AppIcon.ico
UninstallDisplayIcon={app}\{#MyAppExeName}
UninstallDisplayName={#MyAppName}
Compression=lzma2/ultra64
SolidCompression=yes
WizardStyle=modern
PrivilegesRequired=lowest
MinVersion=10.0
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
CloseApplications=yes
RestartApplications=no
VersionInfoVersion={#MyAppVersion}
VersionInfoProductName={#MyAppName}
VersionInfoProductVersion={#MyAppVersion}
VersionInfoCompany={#MyAppPublisher}
VersionInfoDescription=Instalador de {#MyAppName} para Windows
VersionInfoCopyright=GPL-3.0-only. Based on Midulive by midudev.

[Languages]
Name: "spanish"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#BuildDir}\{#MyAppExeName}"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\crates\platform\webview2\WebView2Loader.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\README.md"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "..\..\NOTICE.md"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "..\..\TRADEMARKS.md"; DestDir: "{app}\licenses"; Flags: ignoreversion
Source: "..\..\THIRD_PARTY_LICENSES.md"; DestDir: "{app}\licenses"; Flags: ignoreversion

[Icons]
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"
Name: "{group}\Desinstalar {#MyAppName}"; Filename: "{uninstallexe}"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#MyAppName}}"; Flags: nowait postinstall skipifsilent
; Relanzar la app tras una actualización silenciosa desde el actualizador
; (se invoca con `AUTOSTART=1` en la línea de comandos del instalador).
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#MyAppName}}"; Check: ShouldAutoStart; Flags: nowait postinstall skipifsilent

[Code]
function ShouldAutoStart: Boolean;
begin
  Result := ExpandConstant('{param:AUTOSTART}') = '1';
end;
