#ifndef MyAppVersion
  #define MyAppVersion "0.2.20"
#endif
#ifndef MyAppTag
  #define MyAppTag "v0.2.20"
#endif

[Setup]
AppId={{8F3B9A2C-4E1D-4C6A-9B7E-2D5F1A8C3E90}
AppName=Gonavo
AppVersion={#MyAppVersion}
AppVerName=Gonavo {#MyAppVersion}
AppPublisher=Hoàng Việt Quang
AppCopyright=Copyright (C) 2026 Hoàng Việt Quang (qivarnq3g)
AppPublisherURL=https://github.com/qivarnq3g/gonavo
AppSupportURL=https://github.com/qivarnq3g/gonavo/issues
AppUpdatesURL=https://github.com/qivarnq3g/gonavo/releases
DefaultDirName={autopf}\Gonavo
DefaultGroupName=Gonavo
DisableProgramGroupPage=yes
LicenseFile=..\LICENSE
PrivilegesRequired=admin
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
OutputDir=..\dist
OutputBaseFilename=Gonavo-Setup-{#MyAppTag}-x64
SetupIconFile=gonavo.ico
UninstallDisplayIcon={app}\gonavo-launcher.exe
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
CloseApplications=yes

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "startup"; Description: "Launch Gonavo automatically when signing in to Windows"; GroupDescription: "Additional options:"

[InstallDelete]
Type: files; Name: "{userprograms}\Gonavo.lnk"

[Files]
Source: "..\target\release\gonavo.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\target\release\gonavo-launcher.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "gonavo.ico"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\README.md"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Gonavo"; Filename: "{app}\gonavo-launcher.exe"; IconFilename: "{app}\gonavo-launcher.exe"; Comment: "Instant Windows file and app launcher"

[Registry]
Root: HKCU; Subkey: "Software\Microsoft\Windows\CurrentVersion\Run"; ValueType: string; ValueName: "Gonavo"; ValueData: """{app}\gonavo-launcher.exe"" --background"; Flags: uninsdeletevalue; Tasks: startup

[Run]
Filename: "{app}\gonavo.exe"; Parameters: "install --service-only"; StatusMsg: "Starting Gonavo NTFS indexing service..."; Flags: runhidden waituntilterminated
Filename: "{app}\gonavo-launcher.exe"; Description: "Launch Gonavo"; Flags: nowait postinstall skipifsilent runasoriginaluser
Filename: "{app}\gonavo-launcher.exe"; Flags: nowait skipifnotsilent runasoriginaluser

[UninstallRun]
Filename: "{app}\gonavo.exe"; Parameters: "uninstall --service-only"; Flags: runhidden waituntilterminated; RunOnceId: "RemoveGonavoService"

[UninstallDelete]
Type: files; Name: "{userprograms}\Gonavo.lnk"

[Code]
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
begin
  Exec('sc.exe', 'stop Gonavo', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec('taskkill.exe', '/F /IM gonavo-launcher.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Exec('taskkill.exe', '/F /IM Gonavo.exe', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
  Sleep(600);
  Result := '';
end;
