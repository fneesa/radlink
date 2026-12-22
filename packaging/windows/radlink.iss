; RADLINK installer (Inno Setup 6). Build from the repository root after `cargo build --release`:
;   iscc /DAppVersion=0.1.0 packaging\windows\radlink.iss
; The service work is done by `radlink-gateway --install-service`; see crates/radlink-gateway/src/service.rs.

#ifndef AppVersion
  #error Pass /DAppVersion=x.y.z
#endif
#define Root "..\.."
#ifndef Bin
  #define Bin Root + "\target\release"
#endif

[Setup]
AppId={{7D0B6C52-2D3C-4B0E-9C0B-6A1B2F4E8A31}
AppName=RADLINK
AppVersion={#AppVersion}
AppPublisher=fneesa and the RADLINK contributors
AppPublisherURL=https://github.com/fneesa/radlink
DefaultDirName={autopf}\RADLINK
DefaultGroupName=RADLINK
DisableProgramGroupPage=yes
LicenseFile={#Root}\LICENSE
SetupIconFile=radlink.ico
UninstallDisplayIcon={app}\radlink.ico
OutputDir={#Root}\dist
OutputBaseFilename=radlink-setup-x64
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
PrivilegesRequired=admin
WizardStyle=modern
Compression=lzma2
SolidCompression=yes

[Types]
Name: full; Description: "Programming and Gateway"
Name: programming; Description: "Programming only"
Name: gateway; Description: "Gateway only"
Name: custom; Description: "Custom"; Flags: iscustom

[Components]
Name: programming; Description: "Programming: detect USB programming cables"; Types: full programming
Name: gateway; Description: "Gateway: Windows service with a web dashboard (not tested with a real radio)"; Types: full gateway

[Tasks]
Name: startservice; Description: "Start the gateway now (only this computer can reach it)"; Components: gateway
Name: autoupdate; Description: "Install signed updates automatically when there is an internet connection"

[Files]
Source: "{#Bin}\radlink-updater.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Bin}\radlink-desktop.exe"; DestDir: "{app}"; Components: programming; Flags: ignoreversion
Source: "{#Bin}\radlink-web.exe"; DestDir: "{app}"; Components: programming; Flags: ignoreversion
Source: "{#Bin}\radlink-gateway.exe"; DestDir: "{app}"; Components: gateway; Flags: ignoreversion
Source: "{#Root}\configs\gateway.example.toml"; DestDir: "{app}"; Components: gateway; Flags: ignoreversion
Source: "{#Root}\configs\central.example.toml"; DestDir: "{app}"; Components: gateway; Flags: ignoreversion
Source: "{#Root}\packaging\postgres\schema.sql"; DestDir: "{app}"; Components: gateway; Flags: ignoreversion
Source: "{#Root}\LICENSE"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#Root}\NOTICE"; DestDir: "{app}"; Flags: ignoreversion
Source: "radlink.ico"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{group}\RADLINK Programming"; Filename: "{app}\radlink-desktop.exe"; IconFilename: "{app}\radlink.ico"; Components: programming
Name: "{group}\RADLINK Gateway dashboard"; Filename: "http://127.0.0.1:8100/"; IconFilename: "{app}\radlink.ico"; Components: gateway

[UninstallDelete]
Type: filesandordirs; Name: "{app}\update"
Type: files; Name: "{app}\version.txt"

[UninstallRun]
Filename: "{app}\radlink-updater.exe"; Parameters: "--remove-task"; Flags: runhidden waituntilterminated; RunOnceId: "RemoveUpdateTask"
Filename: "{app}\radlink-gateway.exe"; Parameters: "--uninstall-service"; Flags: runhidden waituntilterminated; RunOnceId: "RemoveGatewayService"; Check: FileExists(ExpandConstant('{app}\radlink-gateway.exe'))

[Code]
var
  ServiceFailed, WasInstalled, WasRunning: Boolean;

{ An update cannot replace the program while the service runs. Stopping it also releases PTT. }
function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code: Integer;
begin
  WasInstalled := RegKeyExists(HKLM, 'SYSTEM\CurrentControlSet\Services\RadlinkGateway');
  { net.exe reports an error if the service was not running. }
  WasRunning := Exec(ExpandConstant('{sys}\net.exe'), 'stop RadlinkGateway', '', SW_HIDE, ewWaitUntilTerminated, Code)
    and (Code = 0);
  Result := '';
end;

{ An unattended update leaves a gateway stopped that somebody has stopped on purpose. }
function MustStart: Boolean;
begin
  if WizardSilent and WasInstalled then
    Result := WasRunning
  else
    Result := WasRunning or WizardIsTaskSelected('startservice');
end;

procedure SetUpUpdates;
var
  Code: Integer;
  Action: String;
begin
  Action := '--remove-task';
  if WizardIsTaskSelected('autoupdate') then
    Action := '--install-task';
  if not Exec(ExpandConstant('{app}\radlink-updater.exe'), Action, '', SW_HIDE, ewWaitUntilTerminated, Code) or (Code <> 0) then
  begin
    Log('radlink-updater ' + Action + ' failed');
    SuppressibleMsgBox('Automatic updates could not be set up. RADLINK itself is installed.', mbError, MB_OK, IDOK);
  end;
end;

procedure CurStepChanged(CurStep: TSetupStep);
var
  Code: Integer;
  Params, Text: String;
  Output: TExecOutput;
begin
  if CurStep <> ssPostInstall then
    exit;
  { What the updater compares with. }
  SaveStringToFile(ExpandConstant('{app}\version.txt'), '{#AppVersion}', False);
  SetUpUpdates;
  if not WizardIsComponentSelected('gateway') then
    exit;
  Params := '--install-service';
  if MustStart then
    Params := Params + ' --start';
  if not ExecAndCaptureOutput(ExpandConstant('{app}\radlink-gateway.exe'), Params, '', SW_HIDE,
    ewWaitUntilTerminated, Code, Output) then
    Code := 1;
  if Code <> 0 then
  begin
    ServiceFailed := True;
    Text := StringJoin(#13#10, Output.StdErr);
    Log('Service installation failed: ' + Text);
    SuppressibleMsgBox('The files are installed, but the gateway service could not be set up.' + #13#10#13#10 + Text,
      mbError, MB_OK, IDOK);
  end;
end;

{ Lets a silent installation notice the problem too. }
function GetCustomSetupExitCode: Integer;
begin
  if ServiceFailed then
    Result := 10
  else
    Result := 0;
end;

procedure CurPageChanged(CurPageID: Integer);
begin
  if (CurPageID = wpFinished) and WizardIsComponentSelected('gateway') and not ServiceFailed then
    WizardForm.FinishedLabel.Caption := WizardForm.FinishedLabel.Caption + #13#10#13#10 +
      'Gateway tokens (administrators only): ' + ExpandConstant('{commonappdata}\RADLINK\FIRST-LOGIN.txt') + #13#10 +
      'Dashboard: http://127.0.0.1:8100/';
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if (CurUninstallStep = usPostUninstall) and DirExists(ExpandConstant('{commonappdata}\RADLINK')) then
    SuppressibleMsgBox('Configuration, tokens and audit logs were kept in ' +
      ExpandConstant('{commonappdata}\RADLINK') + '. Delete that folder if you no longer need them.',
      mbInformation, MB_OK, IDOK);
end;
