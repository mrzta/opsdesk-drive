#ifndef AppVersion
  #define AppVersion "0.1.2"
#endif
#ifndef SourceDir
  #define SourceDir "..\..\dist\opsdesk-drive-windows-x64"
#endif
#ifndef OutputDir
  #define OutputDir "..\..\dist\release"
#endif
#ifndef OutputBaseFilename
  #define OutputBaseFilename "OpsDeskDrive-Setup-x64-v" + AppVersion
#endif

[Setup]
AppId={{7B6F9C32-4E81-4B5D-9E6A-2A8D1C4F90E1}
AppName=OpsDesk Drive
AppVersion={#AppVersion}
AppVerName=OpsDesk Drive {#AppVersion}
AppPublisher=OpsDesk
AppPublisherURL=https://github.com/mrzta/opsdesk-drive
AppSupportURL=https://github.com/mrzta/opsdesk-drive/issues
AppUpdatesURL=https://github.com/mrzta/opsdesk-drive/releases
DefaultDirName={autopf}\OpsDesk Drive
DefaultGroupName=OpsDesk Drive
DisableProgramGroupPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
OutputDir={#OutputDir}
OutputBaseFilename={#OutputBaseFilename}
LicenseFile=..\..\LICENSE
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
UninstallDisplayIcon={app}\OpsDeskDrive.exe
CloseApplications=yes
RestartApplications=yes
VersionInfoVersion={#AppVersion}

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\OpsDesk Drive"; Filename: "{app}\OpsDeskDrive.exe"
Name: "{autodesktop}\OpsDesk Drive"; Filename: "{app}\OpsDeskDrive.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\OpsDeskDriveSync.exe"; Parameters: "run"; Flags: nowait
Filename: "{app}\OpsDeskDrive.exe"; Description: "{cm:LaunchProgram,OpsDesk Drive}"; Flags: nowait postinstall skipifsilent
Filename: "{app}\OpsDeskDrive.exe"; Flags: nowait postinstall; Check: LaunchAfterSilentUpdate

[UninstallRun]
Filename: "{app}\OpsDeskDriveSync.exe"; Parameters: "uninstall"; RunOnceId: "RemoveExplorerFolder"

[Code]
function LaunchAfterSilentUpdate: Boolean;
begin
  Result := ExpandConstant('{param:LaunchAfterUpdate|0}') = '1';
end;

{ Files of a running program cannot be replaced. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  ResultCode: Integer;
begin
  Result := '';
  if FileExists(ExpandConstant('{app}\OpsDeskDriveSync.exe')) then
    Exec(ExpandConstant('{app}\OpsDeskDriveSync.exe'), 'stop', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
end;
