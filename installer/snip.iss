; Facet's installer, for Inno Setup 6.7. Built by build.ps1, which passes:
;   /DAppVersion=<x.y.z>   the version shown in Windows' installed-apps list
;   /DFilesDir=<folder>    the four programs, the text recognition models and THIRD-PARTY.txt
;
; A per-user install into %LOCALAPPDATA%\Programs\Facet with no administrator prompt. The
; installer itself changes nothing in the registry but its own uninstall entry: every Windows
; setting Facet changes goes through Core and its journal, and `facet.exe uninstall-cleanup`
; puts each back before the files go (spec 9.7).
;
; Upgrading the copy installed under the working name snip (same AppId; the rename plan,
; section 3): Setup asks the old Core to quit, installs into the new folder, and removes the
; old program files, the old folder and the old Start menu entry. Facet itself moves the data
; folders (%APPDATA%\snip, %LOCALAPPDATA%\snip) and takes over the old journal when it starts,
; only when they hold its own files: another program may use the same name.

#ifndef AppVersion
  #error AppVersion is not defined: build with installer\build.ps1
#endif
#ifndef FilesDir
  #error FilesDir is not defined: build with installer\build.ps1
#endif

; The Start menu shortcut's app ID. Windows notifications are shown under it
; (snip-win's notification.rs, APP_ID). Never change it once the app is installed anywhere.
#define AppUserModelID "Facet.Capture"
; The CLSID of Core's notification activator, on the same shortcut: a click on a notification
; reaches Core through it (snip-win's notification.rs, ACTIVATOR_CLSID). Core registers the
; class's LocalServer32 itself, through its journal. Never change it.
#define ToastActivatorCLSID "03240D39-C68C-440E-973A-E2E941704E6B"
; Core's single instance for the default data folder (snip-win's instance.rs and legacy.rs,
; CORE_INSTANCE). Kept from the working name, so it names an old snip Core too.
#define CoreMutex "Local\snip-instance-snip"
#define UpdateMutex "Local\Facet-Update"

[Setup]
; Never change AppId: it names the uninstall entry, and a new one would install beside the old.
; The uninstall key it names is also read in [Code] (UninstallKey).
AppId={{B442F59C-7CA6-4B9E-86FF-1ABAFE01D65C}
AppName=Facet
SetupMutex=Local\Facet-Setup
AppVersion={#AppVersion}
AppVerName=Facet {#AppVersion}
; The Publisher of the Apps list entry (and of winget's manifest, which matches it).
AppPublisher=candygoogy
AppCopyright=Copyright (c) 2026 candygoogy
UninstallDisplayName=Facet
UninstallDisplayIcon={app}\facet.exe
; Setup's own icon: the app icon both exes carry (relative to this script).
SetupIconFile=..\assets\snip.ico
VersionInfoVersion={#AppVersion}
; Per user, never elevated: {autopf} is {userpf}, %LOCALAPPDATA%\Programs.
PrivilegesRequired=lowest
DefaultDirName={autopf}\Facet
; Not the folder of the copy installed before: an upgrade of snip moves from Programs\snip to
; Programs\Facet, and [InstallDelete] empties the old folder.
UsePreviousAppDir=no
DisableDirPage=yes
DisableProgramGroupPage=yes
; Windows 11 22H2 or later, x64.
MinVersion=10.0.22621
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; The program people start is 64-bit, like Facet (from Inno Setup 6.7.0). It only unpacks and
; starts Setup itself, which stays 32-bit, as does the uninstaller: [Code] runs as before.
UseSetupLdr=x64
WizardStyle=modern dynamic
Compression=lzma2
SolidCompression=yes
OutputBaseFilename=facet-setup-{#AppVersion}
; Manual upgrades use Restart Manager as usual. Facet passes /NOCLOSEAPPLICATIONS
; so the user's own work always gets the last word. [Run] starts Core in both cases.
CloseApplications=yes
RestartApplications=no

[InstallDelete]
; The copy installed under the working name snip: its Start menu entry; then, when its folder
; is not this install's (HasLegacyDir), exactly the files its setup put there and the folder
; itself once that left it empty.
Type: files; Name: "{autoprograms}\snip.lnk"; Check: IsLegacyShortcut
Type: files; Name: "{code:LegacyDir}\snip.exe"; Check: HasLegacyDir
Type: files; Name: "{code:LegacyDir}\snip-ui.exe"; Check: HasLegacyDir
Type: files; Name: "{code:LegacyDir}\THIRD-PARTY.txt"; Check: HasLegacyDir
Type: files; Name: "{code:LegacyDir}\unins000.exe"; Check: HasLegacyDir
Type: files; Name: "{code:LegacyDir}\unins000.dat"; Check: HasLegacyDir
Type: dirifempty; Name: "{code:LegacyDir}"; Check: HasLegacyDir

[Files]
; Keep the smaller helpers next to core so solid compression can reuse shared code.
Source: "{#FilesDir}\facet.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#FilesDir}\facet-video.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#FilesDir}\facet-update.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#FilesDir}\facet-ui.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#FilesDir}\text-find.onnx"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#FilesDir}\text-read.onnx"; DestDir: "{app}"; Flags: ignoreversion
Source: "{#FilesDir}\THIRD-PARTY.txt"; DestDir: "{app}"; Flags: ignoreversion
; Facet's own licence, beside the third-party notices (paths relative to this script).
Source: "..\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Facet"; Filename: "{app}\facet-ui.exe"; Parameters: "home"; WorkingDir: "{app}"; AppUserModelID: "{#AppUserModelID}"; AppUserModelToastActivatorCLSID: "{#ToastActivatorCLSID}"

[Run]
; Core starts at once, with the credentials of the user who started Setup. Never with more
; rights than the user's other programs: runasoriginaluser has no effect when Setup itself was
; started with "Run as administrator" (Inno Setup's [Run] documentation), so such a Setup
; leaves the start to the Start menu entry.
Filename: "{app}\facet.exe"; Parameters: "{code:StartParameters}"; Flags: nowait runasoriginaluser; Check: not HandElevated

[Code]
const
  { This install's uninstall entry (AppId plus "_is1"), under HKA: HKCU, as Setup never runs
    in administrative install mode. }
  UninstallKey = 'Software\Microsoft\Windows\CurrentVersion\Uninstall\{B442F59C-7CA6-4B9E-86FF-1ABAFE01D65C}_is1';
  { The program folder's name under the working name. }
  LegacyFolderName = 'snip';
  { Windows' GetTokenInformation: the right to ask, what is asked, and the answer for an
    account whose programs all run with the same rights. }
  TOKEN_QUERY = $0008;
  TokenElevationType = 18;
  TokenElevationTypeDefault = 1;

var
  DeleteSettings: Boolean;
  Relaunch, RestartOnFailure, ReopenWindow: Boolean;
  { The folder of the copy installed before this Setup ran, from its uninstall entry, without
    a trailing backslash; empty when there is none. }
  PreviousDir: String;

function GetCurrentProcess(): THandle;
external 'GetCurrentProcess@kernel32.dll stdcall';
function OpenProcessToken(Process: THandle; Access: DWORD; var Token: THandle): BOOL;
external 'OpenProcessToken@advapi32.dll stdcall';
function GetTokenInformation(Token: THandle; InfoClass: Integer; var Info: DWORD; Size: DWORD; var Needed: DWORD): BOOL;
external 'GetTokenInformation@advapi32.dll stdcall';
function CloseHandle(Handle: THandle): BOOL;
external 'CloseHandle@kernel32.dll stdcall';
function FileAttributes(const Name: String): DWORD;
external 'GetFileAttributesW@kernel32.dll stdcall';

{ True when Setup or the uninstaller was started with "Run as administrator" (or from an
  administrator terminal) by an account whose programs otherwise run with fewer rights.
  Nothing from the user's own folders is started then: it would run with the higher rights.
  False without administrator rights, and for an account that has no lower level (User
  Account Control off, the built-in Administrator, a build server), where everything goes on
  as usual. When Windows does not say which it is, administrator rights count as raised. }
function HandElevated(): Boolean;
var
  Token: THandle;
  Kind, Needed: DWORD;
begin
  Result := IsAdmin();
  if not Result then
    Exit;
  if not OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, Token) then
    Exit;
  Kind := 0;
  if GetTokenInformation(Token, TokenElevationType, Kind, 4, Needed) then
    Result := Kind <> TokenElevationTypeDefault;
  CloseHandle(Token);
end;

{ Only a successful Setup reaches ssDone. Until then an update can still
  roll back, so leave the previous version's shell entries alone. }
<event('CurStepChanged')>
procedure RegisterFacetShell(CurStep: TSetupStep);
var
  Code: Integer;
begin
  if (CurStep = ssDone) and not HandElevated() then
  begin
    if not Exec(ExpandConstant('{app}\facet.exe'), '--register-shell', '',
      SW_HIDE, ewWaitUntilTerminated, Code) or (Code <> 0) then
    begin
      Log('Facet shell registration failed (' + IntToStr(Code) + ').');
      if not WizardSilent() then
        MsgBox('Facet was installed, but Windows couldn''t add all its shortcuts. Run Setup again to retry.', mbError, MB_OK);
    end;
  end;
end;

function InitializeSetup(): Boolean;
var
  I: Integer;
  Before, After: Int64;
  Version: String;
begin
  if RegQueryStringValue(HKA, UninstallKey, 'Inno Setup: App Path', PreviousDir) then
    PreviousDir := RemoveBackslashUnlessRoot(PreviousDir)
  else
    PreviousDir := '';
  Log('Installed before in: ' + PreviousDir);
  if WizardSilent then
    for I := 1 to ParamCount do
      if SameText(ParamStr(I), '/RELAUNCH') then
        Relaunch := True;
  Result := True;
  if Relaunch then
  begin
    { A stale helper must never downgrade a newer installation. }
    Result := not IsAdmin() and (PreviousDir <> '')
      and RegQueryStringValue(HKA, UninstallKey, 'DisplayVersion', Version)
      and StrToVersion(Version, Before) and StrToVersion('{#AppVersion}', After)
      and (ComparePackedVersion(After, Before) > 0);
  end;
end;

{ True when the copy installed before lives in a folder named snip that is not this
  install's: the working name's folder, which [InstallDelete] empties and removes. }
function HasLegacyDir(): Boolean;
begin
  Result := (PreviousDir <> '') and SameText(ExtractFileName(PreviousDir), LegacyFolderName)
    and not PathSame(PreviousDir, ExpandConstant('{app}')) and DirExists(PreviousDir);
end;

{ The name alone is not ours. Read the link without saving it, and only at the
  user's normal privilege level. If it cannot be identified, leave it alone. }
function IsLegacyShortcut(): Boolean;
var
  Shell, Link: Variant;
begin
  Result := False;
  if HandElevated() or not HasLegacyDir() then
    Exit;
  if not FileExists(ExpandConstant('{autoprograms}\snip.lnk')) then
    Exit;
  try
    Shell := CreateOleObject('WScript.Shell');
    Link := Shell.CreateShortcut(ExpandConstant('{autoprograms}\snip.lnk'));
    Result := PathSame(Link.TargetPath, AddBackslash(PreviousDir) + 'snip-ui.exe')
      and SameText(Link.Arguments, 'home');
  except
    Log('Could not read snip.lnk. Keeping it.');
  end;
end;

{ The code constant LegacyDir of [InstallDelete]: the old folder when HasLegacyDir is true,
  otherwise a folder inside Setup's own temporary folder that does not exist, so that an entry
  never names anything else. }
function LegacyDir(Param: String): String;
begin
  if HasLegacyDir() then
    Result := PreviousDir
  else
    Result := ExpandConstant('{tmp}\no-legacy-folder');
end;

{ Asks a running Core to quit through Exe, when that file exists. }
procedure AskCoreToQuit(const Exe: String);
var
  Code: Integer;
begin
  if not FileExists(Exe) then
    Exit;
  Log('Asking Core to quit: ' + Exe);
  Exec(Exe, 'quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
end;

function WaitForExit(const Name: String): Boolean;
var
  Waited: Integer;
begin
  Waited := 0;
  while CheckForMutexes(Name) and (Waited < 5000) do
  begin
    Sleep(100);
    Waited := Waited + 100;
  end;
  Result := not CheckForMutexes(Name);
end;

{ Asks a running Core to quit, through the copy installed before (an old snip.exe) and this
  install's facet.exe, and waits up to 5 s for it to end, so its files can be replaced or
  deleted. Either exe reaches the same Core: the single instance kept its name.
  A hand-elevated Setup starts neither (HandElevated): Restart Manager closes Core then. }
procedure QuitCore();
begin
  if HandElevated() then
  begin
    Log('Started as administrator: a running Core is left to Restart Manager');
    Exit;
  end;
  if PreviousDir <> '' then
    AskCoreToQuit(AddBackslash(PreviousDir) + 'snip.exe');
  AskCoreToQuit(ExpandConstant('{app}\facet.exe'));
  if not WaitForExit('{#CoreMutex}') then
    Log('Core still runs after 5 s');
end;

{ The updater's exit code, or -1 when it did not run. Both commands are local only.
  Never run a user program elevated. }
function RunUpdater(const Command: String): Integer;
var
  Exe: String;
begin
  Exe := ExpandConstant('{app}\facet-update.exe');
  if HandElevated() or not FileExists(Exe)
    or not Exec(Exe, Command, '', SW_HIDE, ewWaitUntilTerminated, Result) then
    Result := -1;
end;

{ Never follow a junction in place of the data or updates folder. }
function UpdatesDir(): String;
begin
  Result := ExpandConstant('{localappdata}\Facet');
  if (FileAttributes(Result) and $400) = 0 then
  begin
    Result := Result + '\updates';
    if (FileAttributes(Result) and $400) = 0 then
      Exit;
  end;
  Result := '';
end;

function StopUpdater(): Boolean;
var
  Dir, Lock: String;
begin
  Result := False;
  if CheckForMutexes('{#UpdateMutex}') then
    if (RunUpdater('cancel') <> 0) or not WaitForExit('{#UpdateMutex}') then
      Exit;
  { A worker in a different Windows session cannot hear our cancel.
    It holds this cache file exclusively until its last write. }
  Dir := UpdatesDir();
  Result := Dir = '';
  if Result then
    Exit;
  Lock := Dir + '\update.lock';
  Result := not FileExists(Lock) or DeleteFile(Lock);
end;

{ Only older releases need ordinary Quit. The trial also reported 0.6.1
  but shipped the updater and text models. A missing updater alone proves nothing. }
function LegacyCore(): Boolean;
var
  Dir, Version: String;
  Installed, Last: Int64;
begin
  Dir := AddBackslash(PreviousDir);
  Result := (PreviousDir <> '')
    and RegQueryStringValue(HKA, UninstallKey, 'DisplayVersion', Version)
    and StrToVersion(Version, Installed) and StrToVersion('0.6.1', Last)
    and (ComparePackedVersion(Installed, Last) <= 0)
    and not FileExists(Dir + 'facet-update.exe')
    and not FileExists(Dir + 'text-find.onnx')
    and not FileExists(Dir + 'text-read.onnx');
end;

{ Only the successful [Run] entry gets this word. The failure restart below
  and a hand install still start just the background program. }
function StartParameters(Param: String): String;
begin
  Result := '';
  if Relaunch and ReopenWindow then
    Result := '--after-update={#AppVersion}';
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
var
  Code, WindowProcess: Integer;
  Prepared: Boolean;
begin
  Result := 'Facet could not close safely.';
  if Relaunch then
  begin
    if not PathSame(PreviousDir, ExpandConstant('{app}')) then
      Exit;
    { Recheck on Core's thread just before quitting. Never let Restart
      Manager override a refusal or a newly started recording. }
    RestartOnFailure := True;
    { A lost reply can also mean Core is already exiting. Reconcile
      that outcome before DeinitializeSetup decides whether to restart. }
    Prepared := RunUpdater('prepare') = 0;
    if not WaitForExit('{#CoreMutex}') or not Prepared
      or CheckForMutexes('Local\snip-instance-snip-video') then
      Exit;
    { The settings helper drains writes and stays open on a save failure.
      Never ask Restart Manager to end the viewer or override a refusal. }
    ReopenWindow := False;
    if CheckForMutexes('Local\snip-instance-snip-ui') then
    begin
      { An idle helper can outlive its last window. Check the original
        window's sign immediately before asking the helper to exit. }
      WindowProcess := StrToIntDef(GetEnv('FACET_INSTALL_UI'), 0);
      if WindowProcess > 0 then
        ReopenWindow := CheckForMutexes('Local\Facet-Install-Window-{#AppVersion}-'
          + IntToStr(WindowProcess));
      if not Exec(ExpandConstant('{app}\facet-ui.exe'), 'uninstall', '', SW_HIDE,
        ewWaitUntilTerminated, Code) or (Code <> 0) then
        Exit;
      if not WaitForExit('Local\snip-instance-snip-ui') then
        Exit;
    end;
  end
  else
  begin
    Result := 'Save your work, close Facet and any open clips, then try again.';
    if not HandElevated() and not StopUpdater() then
      Exit;
    if CheckForMutexes('{#CoreMutex}') then
    begin
      if LegacyCore() then
        QuitCore()
      else if (RunUpdater('prepare') <> 0) or not WaitForExit('{#CoreMutex}') then
        Exit;
    end;
    if CheckForMutexes('Local\snip-instance-snip-video') then
      Exit;
  end;
  Result := '';
end;

{ A failed silent upgrade can leave the old copy ready to retry. After a Setup the user
  started, a download has no more use: offline, nothing else would remove it. }
procedure CurStepChanged(CurStep: TSetupStep);
var
  Dir: String;
begin
  if (CurStep = ssPostInstall) and not Relaunch and not HandElevated() then
  begin
    Dir := UpdatesDir();
    if Dir <> '' then
    begin
      DeleteFile(Dir + '\facet-update-package.exe');
      DeleteFile(Dir + '\offer.json');
      DeleteFile(Dir + '\state.json');
    end;
  end;
  if CurStep = ssDone then
    RestartOnFailure := False;
end;

procedure DeinitializeSetup();
var
  Code: Integer;
begin
  if RestartOnFailure and not CheckForMutexes('{#CoreMutex}') then
    Exec(ExpandConstant('{app}\facet.exe'), '', '', SW_SHOW, ewNoWait, Code);
end;

{ A hand-elevated uninstaller stops before it changes anything: it may not run facet.exe
  (HandElevated), and only facet.exe puts the Windows settings back. Uninstall then ends with
  a non-zero exit code, which is all a silent one says. }
function InitializeUninstall(): Boolean;
begin
  Result := not HandElevated();
  if Result then
  begin
    CreateMutex('Local\Facet-Setup');
    Exit;
  end;
  Log('Started as administrator: nothing was changed');
  if not UninstallSilent() then
    MsgBox('Facet cannot be uninstalled with administrator rights, because it could not put back the Windows settings it changed. Nothing was changed.' + #13#10#13#10 + 'Uninstall it from Settings > Apps > Installed apps, or from a terminal that does not run as administrator.', mbError, MB_OK);
end;

{ The uninstaller's one question, after Windows' confirmation: whether the settings, the
  journal and the logs go too. Off unless ticked; closing the window keeps them. }
function AskDeleteSettings(): Boolean;
var
  Form: TSetupForm;
  Text: TNewStaticText;
  Box: TNewCheckBox;
  OkButton: TNewButton;
  W: Integer;
begin
  Result := False;
  Form := CreateCustomForm(ScaleX(380), ScaleY(124), False, False);
  try
    Form.Caption := 'Uninstall Facet';

    Text := TNewStaticText.Create(Form);
    Text.Parent := Form;
    Text.Left := ScaleX(12);
    Text.Top := ScaleY(12);
    Text.Width := Form.ClientWidth - ScaleX(24);
    Text.WordWrap := True;
    Text.Caption := 'Facet puts back every Windows setting it changed. Your Facet settings and logs stay on this PC unless you delete them too.';

    Box := TNewCheckBox.Create(Form);
    Box.Parent := Form;
    Box.Left := ScaleX(12);
    Box.Top := ScaleY(56);
    Box.Width := Form.ClientWidth - ScaleX(24);
    Box.Height := ScaleY(17);
    Box.Caption := 'Also delete my settings';
    Box.Checked := False;

    OkButton := TNewButton.Create(Form);
    OkButton.Parent := Form;
    OkButton.Caption := SetupMessage(msgButtonOK);
    W := Form.CalculateButtonWidth([OkButton.Caption]);
    OkButton.Width := W;
    OkButton.Height := ScaleY(23);
    OkButton.Left := Form.ClientWidth - ScaleX(12) - W;
    OkButton.Top := Form.ClientHeight - ScaleY(23 + 12);
    OkButton.ModalResult := mrOk;
    OkButton.Default := True;

    Form.ActiveControl := OkButton;
    if Form.ShowModal() = mrOk then
      Result := Box.Checked;
  finally
    Form.Free();
  end;
end;

{ Removal requires a successful cleanup. Both modes ask Core and Settings to quit
  and stop if either stays open.
  Not reached by a hand-elevated uninstaller (InitializeUninstall). }
function RunCleanup(var Code: Integer): Boolean;
var
  Exe, Args: String;
begin
  Exe := ExpandConstant('{app}\facet.exe');
  Code := -1;
  Result := False;
  if not FileExists(Exe) then
    Exit;
  Args := 'uninstall-cleanup';
  if UninstallSilent() then
    Args := Args + ' --silent';
  if not Exec(Exe, Args, '', SW_HIDE, ewWaitUntilTerminated, Code) then
  begin
    { A Windows launch error is not an exit code from Facet. }
    Code := -1;
    Exit;
  end;
  Result := Code = 0;
end;

{ True when the file Name holds Text. }
function FileHolds(const Name, Text: String): Boolean;
var
  Content: AnsiString;
begin
  Result := FileExists(Name) and LoadStringFromFile(Name, Content)
    and (Pos(Text, String(Content)) > 0);
end;

{ The folders of the working name, which other programs may use too: Facet's only with its
  own files in them, the settings file with a key of Facet's and the journal under its
  heading (snip-win's legacy.rs looks for the same before Facet takes a folder over). }
function OldSettingsDir(): String;
begin
  Result := ExpandConstant('{userappdata}\snip');
  if not FileHolds(Result + '\settings.toml', 'first_run_done') then
    Result := '';
end;

function OldDataDir(): String;
begin
  Result := ExpandConstant('{localappdata}\snip');
  if not FileHolds(Result + '\journal.toml', '# Windows settings snip has changed')
    and not FileHolds(Result + '\journal.toml', '# Windows settings Facet has changed') then
    Result := '';
end;

{ The folder that holds Core's record of the old values: Facet's, or the working name's when
  Facet has not moved that one yet. }
function JournalDir(): String;
begin
  Result := ExpandConstant('{localappdata}\Facet');
  if not FileExists(Result + '\journal.toml') and (OldDataDir() <> '') then
    Result := OldDataDir();
end;

{ The settings folders, under the app's name and under the working name: of the latter only
  Facet's file, and the folder once that left it empty. }
procedure DeleteSettingsFolders();
var
  Old: String;
begin
  DelTree(ExpandConstant('{userappdata}\Facet'), True, True, True);
  Old := OldSettingsDir();
  if Old <> '' then
  begin
    DeleteFile(Old + '\settings.toml');
    RemoveDir(Old);
  end;
end;

{ What Facet keeps for a while only and would have deleted itself: recordings not saved
  (snip-ipc's video.rs, TEMPORARY_RECORDINGS) and copied GIFs (snip-video's gif_panel.rs,
  COPY_FOLDER) in the data folder Dir. }
procedure DeleteTemporaryFiles(const Dir: String);
begin
  DelTree(Dir + '\Recordings (temporary)', True, True, True);
  DelTree(Dir + '\gif', True, True, True);
end;

{ The data folders, as DeleteSettingsFolders. }
procedure DeleteDataFolders();
var
  Old: String;
begin
  DelTree(ExpandConstant('{localappdata}\Facet'), True, True, True);
  Old := OldDataDir();
  if Old <> '' then
  begin
    DeleteTemporaryFiles(Old);
    DelTree(Old + '\logs', True, True, True);
    DelTree(Old + '\notifications', True, True, True);
    DeleteFile(Old + '\restarts.txt');
    DeleteFile(Old + '\recorder-size.txt');
    DeleteFile(Old + '\journal.toml');
    RemoveDir(Old);
  end;
end;

{ The cache uses fixed names. Keep unrelated files. }
procedure DeleteUpdates();
var
  Dir: String;
begin
  Dir := UpdatesDir();
  if Dir = '' then
    Exit;
  DeleteFile(Dir + '\setup.exe');
  DeleteFile(Dir + '\facet-update-package.exe');
  DeleteFile(Dir + '\offer.json');
  DeleteFile(Dir + '\state.json');
  DeleteFile(Dir + '\checked');
  DeleteFile(Dir + '\pending');
  DeleteFile(Dir + '\state.tmp');
  DeleteFile(Dir + '\update.lock');
  RemoveDir(Dir);
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Code: Integer;
begin
  case CurUninstallStep of
    usAppMutexCheck:
      if not UninstallSilent() then
        DeleteSettings := AskDeleteSettings();
    usUninstall:
      if not StopUpdater() then
      begin
        if not UninstallSilent() then
          MsgBox('Facet is still updating. Try again in a moment.', mbError, MB_OK);
        Abort;
      end
      else if not RunCleanup(Code) then
      begin
        Log('Cleanup failed (' + IntToStr(Code) + '). Uninstall stopped before removing any files.');
        { Abort here still stops Uninstall. By usPostUninstall the program is gone. }
        if not UninstallSilent() then
          case Code of
            11: MsgBox('Facet is still running. Save your work and close Facet, then try again.', mbError, MB_OK);
            12: MsgBox('Facet settings are still open. Check that your changes were saved, then try again.', mbError, MB_OK);
          else
            MsgBox('Facet could not restore all Windows settings. Uninstall stopped. The record stays in ' + JournalDir() + '. Install Facet again and retry the uninstall.', mbError, MB_OK);
          end;
        Abort;
      end;
    usPostUninstall:
      begin
        { At every uninstall, also with the settings kept. }
        DeleteTemporaryFiles(ExpandConstant('{localappdata}\Facet'));
        DeleteUpdates();
        if OldDataDir() <> '' then
          DeleteTemporaryFiles(OldDataDir());
        if DeleteSettings then
        begin
          DeleteSettingsFolders();
          DeleteDataFolders();
        end;
      end;
  end;
end;
