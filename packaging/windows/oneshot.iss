; oneshot installer (Inno Setup 6). Per-user install: no administrator
; rights needed, everything lands under %LOCALAPPDATA%\Programs\oneshot.
; Build it with packaging\windows\build.ps1 (or directly:
;   ISCC.exe /DMyAppVersion=0.3.0 packaging\windows\oneshot.iss ).
; The version must match Cargo.toml; CI passes it in automatically.

#define MyAppName "oneshot"
#ifndef MyAppVersion
  #define MyAppVersion "0.3.0"
#endif

[Setup]
AppId={{a2f086c8-6f16-45aa-b1cc-c58fa49db42b}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher=oneshot contributors
AppPublisherURL=https://github.com/accusitive/oneshot
AppSupportURL=https://github.com/accusitive/oneshot/issues
DefaultDirName={localappdata}\Programs\oneshot
DefaultGroupName=oneshot
DisableProgramGroupPage=yes
PrivilegesRequired=lowest
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
LicenseFile=..\..\LICENSE
OutputDir=..\..\target\installer
OutputBaseFilename=oneshot-setup
SetupIconFile=oneshot.ico
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
UninstallDisplayIcon={app}\oneshot.exe
UninstallDisplayName=oneshot
CloseApplications=yes
RestartApplications=no

[Tasks]
Name: "startup"; Description: "Start oneshot automatically when Windows starts"; GroupDescription: "Additional options:"
; NOTE: no `checkedonce` here - silent installs (the auto-update path)
; do not reliably select checkedonce tasks, which would silently drop
; the autostart Run value on upgrade.

[Files]
Source: "..\..\target\release\oneshot.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\target\release\oneshot-config.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\..\LICENSE"; DestDir: "{app}"; DestName: "LICENSE.txt"

[Registry]
; Autostart for the current user (removed again on uninstall).
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "oneshot"; ValueData: """{app}\oneshot.exe"""; Flags: uninsdeletevalue; Tasks: startup

[Icons]
Name: "{autoprograms}\oneshot"; Filename: "{app}\oneshot.exe"
Name: "{autoprograms}\Uninstall oneshot"; Filename: "{uninstallexe}"

[Run]
Filename: "{app}\oneshot.exe"; Description: "Launch oneshot"; Flags: nowait postinstall

[UninstallRun]
Filename: "{sys}\taskkill.exe"; Parameters: "/IM oneshot.exe /F"; Flags: runhidden waituntilterminated; RunOnceId: "KillOneshot"
Filename: "{sys}\taskkill.exe"; Parameters: "/IM oneshot-config.exe /F"; Flags: runhidden waituntilterminated; RunOnceId: "KillOneshotConfig"

[Code]
// The daemon holds its exe open, so it must be gone before files are
// replaced (upgrade / silent auto-update) or deleted (uninstall).
function KillRunningOneshot: Boolean;
var
  ResultCode: Integer;
begin
  Result := Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM oneshot.exe /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec(ExpandConstant('{sys}\taskkill.exe'), '/IM oneshot-config.exe /F', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(300);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  KillRunningOneshot;
  Result := '';
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usUninstall then
    KillRunningOneshot;
end;

procedure CurStepChanged(CurStep: TSetupStep);
begin
  // Upgrades that uncheck the startup task should drop the old Run value.
  if CurStep = ssPostInstall then
  begin
    if not WizardIsTaskSelected('startup') then
      RegDeleteValue(HKCU, 'Software\Microsoft\Windows\CurrentVersion\Run', 'oneshot');
  end;
end;
