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
SetupIconFile=..\OpsDeskDrive\Assets\OpsDeskDrive.ico
UninstallDisplayIcon={app}\OpsDeskDrive.ico
CloseApplications=yes
RestartApplications=no
VersionInfoVersion={#AppVersion}

[Languages]
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#SourceDir}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs
Source: "..\OpsDeskDrive\Assets\OpsDeskDrive.ico"; DestDir: "{app}"; Flags: ignoreversion

; Files of older versions that this one no longer has. Never the uninstaller or anything of the user's.
[InstallDelete]
Type: files; Name: "{app}\*.dll"
Type: files; Name: "{app}\*.pri"
Type: files; Name: "{app}\*.xbf"

[Icons]
Name: "{autoprograms}\OpsDesk Drive"; Filename: "{app}\OpsDeskDrive.exe"; IconFilename: "{app}\OpsDeskDrive.ico"
Name: "{autodesktop}\OpsDesk Drive"; Filename: "{app}\OpsDeskDrive.exe"; IconFilename: "{app}\OpsDeskDrive.ico"; Tasks: desktopicon

[Registry]
; The button on the page of an invitation
Root: HKCU; Subkey: "Software\Classes\opsdeskdrive"; ValueType: string; ValueData: "URL:OpsDesk Drive invitation"; Flags: uninsdeletekey
Root: HKCU; Subkey: "Software\Classes\opsdeskdrive"; ValueType: string; ValueName: "URL Protocol"; ValueData: ""
Root: HKCU; Subkey: "Software\Classes\opsdeskdrive\shell\open\command"; ValueType: string; ValueData: """{app}\OpsDeskDrive.exe"" ""%1"""

[Run]
Filename: "{app}\OpsDeskDriveSync.exe"; Parameters: "run"; Flags: nowait runasoriginaluser
Filename: "{app}\OpsDeskDrive.exe"; Description: "{cm:LaunchProgram,OpsDesk Drive}"; Flags: nowait postinstall skipifsilent runasoriginaluser
Filename: "{app}\OpsDeskDrive.exe"; Flags: nowait postinstall runasoriginaluser; Check: LaunchAfterSilentUpdate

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
  StopSucceeded: Boolean;
begin
  Result := '';
  if FileExists(ExpandConstant('{app}\OpsDeskDriveSync.exe')) then
  begin
    StopSucceeded := Exec(ExpandConstant('{app}\OpsDeskDriveSync.exe'), 'stop', '', SW_HIDE, ewWaitUntilTerminated, ResultCode);
    if (not StopSucceeded) or (ResultCode <> 0) then
      Result := 'OpsDesk Drive could not stop its File Explorer sync process. Close the app and sync tray process, then run the installer again.';
  end;
end;
