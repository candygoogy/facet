; Facet's installer, for Inno Setup 6.7.4. Built by build.ps1, which passes:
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
#if Ver != EncodeVer(6, 7, 4)
  #error Check RepairUninstallHeader against this Inno version before changing the compiler pin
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
; Per user even if started as administrator. {autopf} is {userpf}.
PrivilegesRequired=lowest
; Programs\Facet, or the folder of the copy installed before once InstallDir has proven that it
; still holds Facet. Never on Inno's own word: the folder can belong to something else by now,
; and an upgrade of snip moves from Programs\snip, which [InstallDelete] empties.
DefaultDirName={code:InstallDir}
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
; The swap finishes at the start of the installation. A Cancel after it would leave the new files
; with the old Apps entry.
AllowCancelDuringInstall=no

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
; On a fresh install let Setup install and log the files as usual. On an update
; ReplacePayload has already published the complete set. Never overwrite it in parts.
Source: "{#FilesDir}\facet.exe"; DestDir: "{app}"; Flags: ignoreversion onlyifdoesntexist
Source: "{#FilesDir}\facet-ui.exe"; DestDir: "{app}"; Flags: ignoreversion onlyifdoesntexist
Source: "{#FilesDir}\facet-update.exe"; DestDir: "{app}"; Flags: ignoreversion onlyifdoesntexist
Source: "{#FilesDir}\facet-video.exe"; DestDir: "{app}"; Flags: ignoreversion onlyifdoesntexist
Source: "{#FilesDir}\text-find.onnx"; DestDir: "{app}"; Flags: ignoreversion onlyifdoesntexist
Source: "{#FilesDir}\text-read.onnx"; DestDir: "{app}"; Flags: ignoreversion onlyifdoesntexist
Source: "{#FilesDir}\THIRD-PARTY.txt"; DestDir: "{app}"; Flags: ignoreversion onlyifdoesntexist
; Facet's own licence, beside the third-party notices (paths relative to this script).
Source: "..\LICENSE-MIT"; DestDir: "{app}"; Flags: ignoreversion onlyifdoesntexist
Source: "..\LICENSE-APACHE"; DestDir: "{app}"; Flags: ignoreversion onlyifdoesntexist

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
  StageFolder = '.facet-update-B442F59C';
  SavedPrefix = StageFolder + '.saved-';
  RepairMessage = 'Setup could not restore Facet, so run Setup again before opening Facet.';
  CloseMessage = 'Close Facet and any open clips, then try again.';
  ChangedMessage = 'The folder Facet was installed in has changed. Run Facet Setup again.';

var
  DeleteSettings: Boolean;
  Relaunch, RestartOnFailure, ReopenWindow: Boolean;
  { Setup chose the folder of the copy installed before (InstallDir) and keeps it open. }
  Followed: Boolean;
  FolderHandle: THandle;
  { The folder of the copy installed before this Setup ran, from its uninstall entry, without
    a trailing backslash; empty when there is none. }
  PreviousDir: String;
  PayloadMutex: THandle;
  NeedsRepair: Boolean;
  RecoveryMessage: String;
  Payload: TArrayOfString;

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
function MoveFileEx(const Source, Dest: String; Flags: DWORD): BOOL;
external 'MoveFileExW@kernel32.dll stdcall';
function OpenPayload(const Name: String; Access, Share, Security, Disposition, Flags, Template: DWORD): THandle;
external 'CreateFileW@kernel32.dll stdcall';
function FlushFileBuffers(FileHandle: THandle): BOOL;
external 'FlushFileBuffers@kernel32.dll stdcall setuponly';
function NewMutex(Attributes, Owner: DWORD; const Name: String): THandle;
external 'CreateMutexW@kernel32.dll stdcall';

{ An inaccessible path is not a missing file. Never publish a directory or link. }
function Present(const Name: String): Boolean;
var
  Attr, Error: DWORD;
begin
  Attr := FileAttributes(Name);
  Error := DLLGetLastError;
  Result := Attr <> $FFFFFFFF;
  if (Result and ((Attr and $410) <> 0)) or (not Result and (Error <> 2)) then
    RaiseException('Could not inspect ' + Name);
end;

procedure MovePayload(const Source, Dest: String);
begin
  { Same volume, write through, no overwrite. }
  if not MoveFileEx(Source, Dest, 8) then
    RaiseException(Source + ': ' + SysErrorMessage(DLLGetLastError));
end;

function GuardFile(const Name: String): THandle;
begin
  { Share only DELETE for renames. A mapped image needs a write probe.
    DELETE suffices for data, including files marked read-only. }
  if SameText(ExtractFileExt(Name), '.dat') then Result := OpenPayload(Name, $C0000000, 0, 0, 3, $200000, 0)
  else if SameText(ExtractFileExt(Name), '.exe') then Result := OpenPayload(Name, $40000000, 4, 0, 3, $200000, 0)
  else Result := OpenPayload(Name, $10000, 4, 0, 3, $200000, 0);
  if Result = $FFFFFFFF then
  begin
    RecoveryMessage := ExtractFileName(Name) + ': File in use. Close the other program and run Facet Setup again.';
    RaiseException(RecoveryMessage);
  end;
end;

{ Only .old files can bring a previous copy back. They stay until the six files that
  every release has are live, so Core alone never proves a finished repair. A folder
  without them holds only incoming copies: each Setup carries its own and reads none back. }
function Disposable(const Dir, Work: String): Boolean;
var
  I: Integer;
  Shared: TArrayOfString;
begin
  Result := True;
  for I := 0 to GetArrayLength(Payload) - 1 do
    if FileAttributes(Work + Payload[I] + '.old') <> $FFFFFFFF then Result := False;
  if Result then Exit;
  Result := True;
  Shared := ['facet.exe', 'facet-ui.exe', 'facet-video.exe', 'THIRD-PARTY.txt', 'LICENSE-MIT', 'LICENSE-APACHE'];
  for I := 0 to GetArrayLength(Shared) - 1 do
    if not FileExists(Dir + Shared[I]) then Result := False;
end;

{ False when one of Setup's own names is still there. Unknown files stay and don't count. }
function EmptyStage(const Work: String): Boolean;
var
  I: Integer;
  Saved: String;
begin
  Result := True;
  for I := 0 to GetArrayLength(Payload) - 1 do
  begin
    Saved := Work + Payload[I];
    DeleteFile(Saved + '.new');
    DeleteFile(Saved + '.old');
    RemoveDir(Saved + '.absent');
    if (FileAttributes(Saved + '.new') <> $FFFFFFFF) or (FileAttributes(Saved + '.old') <> $FFFFFFFF)
      or (FileAttributes(Saved + '.absent') <> $FFFFFFFF) then Result := False;
  end;
end;

{ Removes each stage that is no longer needed, or every one after an uninstall.
  True when there was a numbered one. Without Core they all stay. }
function SweepStages(const Dir: String; Removed: Boolean): Boolean;
var
  I: Integer;
  Numbered: Boolean;
  Work: String;
  Entry: TFindRec;
begin
  Result := False;
  if not FindFirst(Dir + StageFolder + '*', Entry) then Exit;
  repeat
    I := StrToIntDef(Copy(Entry.Name, Length(SavedPrefix) + 1, Length(Entry.Name)), 0);
    Numbered := (I > 0) and SameText(Entry.Name, SavedPrefix + IntToStr(I));
    if (Numbered or SameText(Entry.Name, StageFolder)) and ((Entry.Attributes and $410) = $10) then
    begin
      Result := Result or Numbered;
      Work := AddBackslash(Dir + Entry.Name);
      if Removed or (FileExists(Dir + Payload[0]) and Disposable(Dir, Work)) then
      begin
        EmptyStage(Work);
        RemoveDir(Dir + Entry.Name);
      end;
    end;
  until not FindNext(Entry);
  FindClose(Entry);
end;

procedure NamePayload();
begin
  Payload := ['facet.exe', 'facet-ui.exe', 'facet-update.exe', 'facet-video.exe',
    'text-find.onnx', 'text-read.onnx', 'THIRD-PARTY.txt', 'LICENSE-MIT', 'LICENSE-APACHE'];
end;

function RecoverPayload(): Boolean;
var
  Dir, Work, Dest, Saved: String;
  Attr, Error: DWORD;
  I: Integer;
  Recorded: Boolean;
  Guard: THandle;
begin
  Result := False;
  NeedsRepair := False;
  RecoveryMessage := RepairMessage;
  NamePayload();
  Dir := ExpandConstant('{app}\');
  { SetupMutex covers one session. Hold this folder's mutex across sessions until exit. }
  if PayloadMutex = 0 then
  begin
    PayloadMutex := NewMutex(0, 0, 'Global\Facet-' + GetSHA256OfUnicodeString(Lowercase(Dir)));
    if (PayloadMutex = 0) or (DLLGetLastError = 183) then
    begin
      if PayloadMutex <> 0 then CloseHandle(PayloadMutex);
      PayloadMutex := 0;
      RecoveryMessage := 'Another Facet Setup is running.';
      Exit;
    end;
  end;
  Attr := FileAttributes(Dir + StageFolder);
  Error := DLLGetLastError;
  if (Attr = $FFFFFFFF) and (Error <> 2) and (Error <> 3) then Exit;
  if (Attr <> $FFFFFFFF) and ((Attr and $410) <> $10) then Exit;
  Work := AddBackslash(Dir + StageFolder);
  Guard := 0;
  try
    if (Attr <> $FFFFFFFF) and not Present(Dir + Payload[0]) then
    begin
      { Take every published program out of reach before restoring even
        one dependency. Either pass can itself be interrupted and replayed. }
      for I := 0 to GetArrayLength(Payload) - 1 do
      begin
        Dest := Dir + Payload[I];
        Saved := Work + Payload[I];
        { A working layout always had Core, even before the updater shipped. }
        Recorded := Present(Saved + '.old') or ((I <> 0) and DirExists(Saved + '.absent'));
        { Someone put this file back by hand. Keep both. A whole new set replaces them. }
        if Recorded and Present(Dest) and Present(Saved + '.new') then
          NeedsRepair := True
        else if Recorded and Present(Dest) then
        begin
          Guard := GuardFile(Dest);
          MovePayload(Dest, Saved + '.new');
          CloseHandle(Guard);
          Guard := 0;
        end;
        { A missing record is safe only while the original is still live. }
        if not Recorded and (not Present(Dest) or not Present(Saved + '.new')) then
          NeedsRepair := True;
      end;
      if not NeedsRepair then
        for I := GetArrayLength(Payload) - 1 downto 0 do
        begin
          Saved := Work + Payload[I] + '.old';
          if Present(Saved) then MovePayload(Saved, Dir + Payload[I]);
        end;
    end;
    Result := True;
    if NeedsRepair then Exit;
    { A repair can stop between moving the previous stage and creating a new one. }
    if SweepStages(Dir, False) and not FileExists(Dir + Payload[0]) then NeedsRepair := True;
  except
    if Guard <> 0 then CloseHandle(Guard);
    Log(GetExceptionMessage());
    if RecoveryMessage = RepairMessage then RecoveryMessage := GetExceptionMessage() + #13#10#13#10 + RepairMessage;
  end;
end;

{ Inno can read an existing log now but need exclusive read/write later,
  after replacing the Apps entry. Check every possible numbered log. }
procedure CheckUninstallLogs(const Dir: String);
var
  Entry: TFindRec;
begin
  if not FindFirst(Dir + 'unins???.dat', Entry) then Exit;
  try
    repeat
      if (Length(Entry.Name) = 12) and (StrToIntDef(Copy(Entry.Name, 6, 3), -1) >= 0) then
        CloseHandle(GuardFile(Dir + Entry.Name));
    until not FindNext(Entry);
  finally
    FindClose(Entry);
  end;
end;

function FlushStaged(const Name: String): Boolean;
var
  Handle: THandle;
begin
  { GENERIC_WRITE, FILE_SHARE_READ, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT }
  Handle := OpenPayload(Name, $40000000, 1, 0, 3, $200000, 0);
  Result := False;
  if Handle = $FFFFFFFF then Exit;
  Result := FlushFileBuffers(Handle);
  CloseHandle(Handle);
end;

function HoldsFacet(const Dir: String): Boolean; forward;

{ Asked before each step that changes the folder Setup followed. }
function FolderChanged(): Boolean;
begin
  Result := Followed and PathSame(PreviousDir, ExpandConstant('{app}')) and not HoldsFacet(PreviousDir);
end;

{ A program can hold its file for some seconds after it has let go of its mutex: Core up to
  0.9.0 can crash as it ends. Waits up to 15 s in all. GuardFile then takes the files, or
  says which one is in use. }
procedure WaitForPrograms(const Dir: String);
var
  I, Waited: Integer;
  Handle: THandle;
begin
  Waited := 0;
  for I := 0 to GetArrayLength(Payload) - 1 do
    while SameText(ExtractFileExt(Payload[I]), '.exe') do
    begin
      Handle := OpenPayload(Dir + Payload[I], $40000000, 4, 0, 3, $200000, 0);
      if Handle <> $FFFFFFFF then CloseHandle(Handle);
      { 32: in use. Waiting helps against nothing else. }
      if (Handle <> $FFFFFFFF) or (DLLGetLastError <> 32) or (Waited >= 15000) then Break;
      if Waited = 0 then Log('Waiting for ' + Payload[I] + ' to end');
      Sleep(100);
      Waited := Waited + 100;
    end;
end;

procedure ReplacePayload();
var
  Dir, Work, Temp, Staged, Failure: String;
  I: Integer;
  Free, Total, Size: Int64;
  Existing, Taken: Boolean;
  Guards: array of THandle;
begin
  { Setup can also have waited for other programs to close. }
  if FolderChanged() then RaiseException(ChangedMessage);
  Dir := ExpandConstant('{app}\');
  if not DirExists(Dir) then Exit;
  Taken := False;
  Existing := NeedsRepair;
  for I := 0 to GetArrayLength(Payload) - 1 do
    if Present(Dir + Payload[I]) then Existing := True;
  if not Existing then Exit;
  Work := AddBackslash(Dir + StageFolder);
  { Keep originals until the replacement is live. Reuse a folder without any, in place:
    failed repairs can't fill the disk, and without Core it still asks for a repair. }
  if DirExists(Dir + StageFolder) and (not Disposable(Dir, Work) or not EmptyStage(Work)) then
  begin
    I := 1;
    while FileAttributes(Dir + SavedPrefix + IntToStr(I)) <> $FFFFFFFF do I := I + 1;
    MovePayload(Dir + StageFolder, Dir + SavedPrefix + IntToStr(I));
  end;
  if not DirExists(Dir + StageFolder) and not CreateDir(Dir + StageFolder) then
    RaiseException('Setup could not prepare the Facet update folder.');
  try
    { Reserve space for the whole new set by writing it beside the old one.
      Keep room for the uninstall log before changing the first live name. }
    for I := 0 to GetArrayLength(Payload) - 1 do
    begin
      ExtractTemporaryFile(Payload[I]);
      Temp := ExpandConstant('{tmp}\') + Payload[I];
      Staged := Work + Payload[I] + '.new';
      if not FileSize64(Temp, Size) or not GetSpaceOnDisk64(Dir, Free, Total) then
        RaiseException('Setup could not check the space needed for ' + Payload[I] + '.');
      if Free < Size + 8 * 1024 * 1024 then
        RaiseException('Free some disk space and run Facet Setup again.');
      if not CopyFile(Temp, Staged, True) or not FlushStaged(Staged)
        or (GetSHA256OfFile(Staged) <> GetSHA256OfFile(Temp)) then
        RaiseException('Setup could not stage ' + Payload[I] + '.');
      if not DeleteFile(Temp) then Log('Temporary cleanup deferred for ' + Payload[I]);
    end;

    { Wait first: whatever is checked before it can change meanwhile. }
    WaitForPrograms(Dir);
    CheckUninstallLogs(Dir);
    { Unpacking takes a moment. Other files can have come into the folder meanwhile. }
    if FolderChanged() then RaiseException(ChangedMessage);
    SetArrayLength(Guards, GetArrayLength(Payload));
    try
      for I := 0 to GetArrayLength(Payload) - 1 do
        if Present(Dir + Payload[I]) then
          Guards[I] := GuardFile(Dir + Payload[I])
        else if not CreateDir(Work + Payload[I] + '.absent') then
          RaiseException('Setup could not record missing file ' + Payload[I]);
      Taken := True;
      { Retire Core and the Start menu target first. Publish them last. }
      for I := 0 to GetArrayLength(Payload) - 1 do
        if Guards[I] <> 0 then MovePayload(Dir + Payload[I], Work + Payload[I] + '.old');
    finally
      for I := 0 to GetArrayLength(Guards) - 1 do
        if (Guards[I] <> 0) and (Guards[I] <> $FFFFFFFF) then CloseHandle(Guards[I]);
    end;
    for I := GetArrayLength(Payload) - 1 downto 0 do
      MovePayload(Work + Payload[I] + '.new', Dir + Payload[I]);
  except
    Failure := GetExceptionMessage();
    if Failure = '' then Failure := 'Setup could not replace Facet.';
    Log(Failure);
  end;
  { Nothing installed was taken yet, and what is there now isn't ours to recover. Take back
    only the new files. }
  if (Failure <> '') and not Taken and FolderChanged() then
  begin
    for I := 0 to GetArrayLength(Payload) - 1 do DeleteFile(Work + Payload[I] + '.new');
    RemoveDir(Dir + StageFolder);
    RaiseException(Failure);
  end;
  if not RecoverPayload() or NeedsRepair then
  begin
    RestartOnFailure := False;
    if (Failure <> '') and (RecoveryMessage = RepairMessage) then
      RecoveryMessage := Failure + #13#10#13#10 + RepairMessage;
    RaiseException(RecoveryMessage);
  end;
  if Failure <> '' then RaiseException(Failure);
  if DirExists(Dir + StageFolder) then Log('Facet update cleanup deferred.');
end;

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

{ A stale helper must never downgrade a newer installation. }
function NewerThanInstalled(): Boolean;
var
  Before, After: Int64;
  Version: String;
begin
  Result := RegQueryStringValue(HKA, UninstallKey, 'DisplayVersion', Version)
    and StrToVersion(Version, Before) and StrToVersion('{#AppVersion}', After)
    and (ComparePackedVersion(After, Before) > 0);
end;

function InitializeSetup(): Boolean;
var
  I: Integer;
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
    Result := not IsAdmin() and (PreviousDir <> '') and NewerThanInstalled();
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
  A hand-elevated Setup starts neither and may require a manual close. }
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
  { Setup can wait at its last page for hours. }
  Result := ChangedMessage;
  if FolderChanged() then Exit;
  if not RecoverPayload() then
  begin
    Result := RecoveryMessage;
    Exit;
  end;
  Result := 'Facet could not close safely.';
  { Another Windows session can have updated Facet before this one got the folder's mutex. }
  if Relaunch and (not PathSame(PreviousDir, ExpandConstant('{app}')) or not NewerThanInstalled()) then Exit;
  if NeedsRepair then
  begin
    { Never ask an incomplete installation to prepare, close or restart. }
    RestartOnFailure := False;
    Result := CloseMessage;
    if not CheckForMutexes('{#CoreMutex},{#UpdateMutex},Local\snip-instance-snip-ui,Local\snip-instance-snip-video') then
      Result := '';
    Exit;
  end;
  if Relaunch then
  begin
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
  { Core's prepare does not end Home or Settings. The UI drains pending
    writes and stays open on failure, even when Core wasn't running. }
  if CheckForMutexes('Local\snip-instance-snip-ui') then
  begin
    Result := 'Save your changes, close Facet Home and Settings, then try again.';
    if HandElevated() or not Exec(ExpandConstant('{app}\facet-ui.exe'), 'uninstall', '', SW_HIDE,
      ewWaitUntilTerminated, Code) or (Code <> 0) then
      Exit;
    if not WaitForExit('Local\snip-instance-snip-ui') then
      Exit;
  end;
  Result := '';
end;

{ Inno 6.7.4, Setup.Install and Setup.UninstallLog: even with lowest, an
  administrator launch sets ufAdminInstalled. Appending keeps it forever.
  Setup.Uninstall would elevate the user-writable uninstaller before our
  InitializeUninstall could run. Facet has only per-user actions to undo.
  Keep every undo record and correct the header after Inno closes the log. }
type
  TLogHeader = array[0..447] of Byte;
  TLogFileInfo = record
    Attributes, CreatedLow, CreatedHigh, AccessLow, AccessHigh, WrittenLow, WrittenHigh,
      Volume, SizeHigh, SizeLow, Links, IndexHigh, IndexLow: DWORD;
  end;

function LogFileInfo(FileHandle: THandle; var Info: TLogFileInfo): BOOL;
external 'GetFileInformationByHandle@kernel32.dll stdcall setuponly';
function FinalLogPath(FileHandle: THandle; Path: String; Capacity, Flags: DWORD): DWORD;
external 'GetFinalPathNameByHandleW@kernel32.dll stdcall setuponly';

function ReadLog(Handle: THandle; var Data: TLogHeader; Size: DWORD; var Count: DWORD; Overlapped: DWORD): BOOL;
external 'ReadFile@kernel32.dll stdcall setuponly';
function WriteLog(Handle: THandle; var Data: TLogHeader; Size: DWORD; var Count: DWORD; Overlapped: DWORD): BOOL;
external 'WriteFile@kernel32.dll stdcall setuponly';
function SeekLog(Handle: THandle; Offset, HighPart, Origin: DWORD): DWORD;
external 'SetFilePointer@kernel32.dll stdcall setuponly';

function HeaderMatches(const Header: TLogHeader; Start: Integer; const Text: String): Boolean;
var
  I: Integer;
begin
  Result := False;
  for I := 1 to Length(Text) do
    if Header[Start + I - 1] <> Ord(Text[I]) then Exit;
  Result := Header[Start + Length(Text)] = 0;
end;

function HeaderDWord(const Header: TLogHeader; Start: Integer): DWORD;
var
  I: Integer;
begin
  Result := 0;
  for I := Start + 3 downto Start do
    Result := (Result shl 8) or Header[I];
end;

{ Inno's Compression.Base.GetCRC32 over all but the last four bytes. }
function HeaderCRC(const Header: TLogHeader): DWORD;
var
  I, Bit: Integer;
begin
  Result := $FFFFFFFF;
  for I := 0 to 443 do
  begin
    Result := Result xor Header[I];
    for Bit := 1 to 8 do
      if (Result and 1) <> 0 then Result := (Result shr 1) xor $EDB88320
      else Result := Result shr 1;
  end;
  Result := Result xor $FFFFFFFF;
end;

const
  LogID = 'Inno Setup Uninstall Log (b) 64-bit';
  FacetID = '{B442F59C-7CA6-4B9E-86FF-1ABAFE01D65C}';
  UninstallWarning = 'Facet was installed, but Setup could not finish preparing the uninstaller. If removing Facet fails later, run Facet Setup again without administrator rights, then try again.';

procedure ReadLogHeader(Handle: THandle; var Header: TLogHeader);
var
  Count: DWORD;
begin
  if SeekLog(Handle, 0, 0, 0) <> 0 then RaiseException('Uninstall log seek failed');
  if not ReadLog(Handle, Header, 448, Count, 0) then RaiseException('Uninstall log read failed');
  if Count <> 448 then RaiseException('Short uninstall log read');
end;

procedure WriteLogHeader(Handle: THandle; var Header: TLogHeader);
var
  Check: TLogHeader;
  Count: DWORD;
  I: Integer;
begin
  { Like Inno, write the entire sub-sector header in one operation. }
  if SeekLog(Handle, 0, 0, 0) <> 0 then RaiseException('Uninstall log seek failed');
  if not WriteLog(Handle, Header, 448, Count, 0) then RaiseException('Uninstall log write failed');
  if Count <> 448 then RaiseException('Short uninstall log write');
  if not FlushFileBuffers(Handle) then RaiseException('Uninstall log flush failed');
  ReadLogHeader(Handle, Check);
  for I := 0 to 447 do
    if Check[I] <> Header[I] then RaiseException('Uninstall log verification failed');
end;

procedure RepairUninstallHeader(Handle: THandle; const Name: String; var Marked: Boolean);
var
  Info: TLogFileInfo;
  Path, Failure: String;
  Header, Original: TLogHeader;
  Flags, CRC, Count: DWORD;
  I: Integer;
begin
  if not LogFileInfo(Handle, Info) then RaiseException('Cannot inspect uninstall log');
  if ((Info.Attributes and $410) <> 0) or (Info.SizeHigh <> 0) or (Info.SizeLow <= 448) then
    RaiseException('Unexpected uninstall log file');
  ReadLogHeader(Handle, Header);
  { Packed TUninstallLogHeader from Setup.UninstallLog.pas.
    Reject admin install mode, disabled record checks and an unknown format. }
  Flags := Header[332];
  if not HeaderMatches(Header, 0, LogID) or not HeaderMatches(Header, 64, FacetID)
    or (HeaderDWord(Header, 320) <> 1054) or (HeaderDWord(Header, 324) = 0)
    or (HeaderDWord(Header, 328) <> Info.SizeLow) or ((Flags and $80) <> 0)
    or ((Flags and $02) <> 0) or (HeaderDWord(Header, 444) <> HeaderCRC(Header)) then
    RaiseException('Unexpected uninstall log header');
  { ufAdminInstalled and ufPowerUserInstalled both request elevation. }
  Marked := (Flags and $41) <> 0;
  if not Marked then Exit;
  if Info.Links <> 1 then RaiseException('Unexpected uninstall log link count');
  { Refuse a redirected parent before writing. Never reopen by name. }
  SetLength(Path, 32768);
  Count := FinalLogPath(Handle, Path, Length(Path), 0);
  if (Count = 0) or (Count >= 32768) or not PathSame(Copy(Path, 1, Count), Name) then
    RaiseException('Unexpected uninstall log path');
  Original := Header;
  Header[332] := Flags and $BE;
  CRC := HeaderCRC(Header);
  for I := 444 to 447 do
  begin
    Header[I] := CRC and $FF;
    CRC := CRC shr 8;
  end;
  try
    WriteLogHeader(Handle, Header);
  except
    Failure := GetExceptionMessage();
    try
      WriteLogHeader(Handle, Original);
      Failure := Failure + '. Restored original uninstall header.';
    except
      Failure := Failure + '. Could not restore original uninstall header: ' + GetExceptionMessage();
    end;
    RaiseException(Failure);
  end;
  Log('Cleared uninstall privilege flags for per-user Facet.');
end;

procedure PreparePerUserUninstall();
var
  Name: String;
  Handle: THandle;
  I: Integer;
  Marked: Boolean;
begin
  { Inno has committed the installation. Failure here cannot undo it.
    The reason is recorded only when Setup was started with /LOG. }
  Marked := False;
  try
    Name := ChangeFileExt(ExpandConstant('{uninstallexe}'), '.dat');
    if Copy(Name, 1, 4) <> '\\?\' then
      if Copy(Name, 1, 2) = '\\' then Name := '\\?\UNC\' + Copy(Name, 3, Length(Name))
      else Name := '\\?\' + Name;
    for I := 1 to 20 do
    begin
      Handle := OpenPayload(Name, $C0000000, 0, 0, 3, $200000, 0);
      if Handle <> $FFFFFFFF then Break;
      if (DLLGetLastError <> 32) or (I = 20) then
        RaiseException('Cannot open uninstall log: ' + SysErrorMessage(DLLGetLastError));
      Sleep(100);
    end;
    try
      RepairUninstallHeader(Handle, Name, Marked);
    finally
      CloseHandle(Handle);
    end;
  except
    Log('Could not prepare per-user uninstall: ' + GetExceptionMessage());
    if Marked and not WizardSilent() then
      MsgBox(UninstallWarning, mbInformation, MB_OK);
  end;
end;

function VersionInfoSize(const Name: String; var Zero: DWORD): DWORD;
external 'GetFileVersionInfoSizeW@version.dll stdcall setuponly';
function ReadVersionInfo(const Name: String; Zero, Size: DWORD; Data: String): BOOL;
external 'GetFileVersionInfoW@version.dll stdcall setuponly';

{ True for a program whose version information names the product Facet. facet-update.exe has none.
  The name and its value are UTF-16 with a zero after each and one more to align the value. }
function IsFacet(const Name: String): Boolean;
var
  Size, Zero: DWORD;
  Data: String;
begin
  Result := False;
  { A missing name, a folder or a link. }
  if (FileAttributes(Name) and $410) <> 0 then Exit;
  Size := VersionInfoSize(Name, Zero);
  if (Size = 0) or (Size > 65536) then Exit;
  SetLength(Data, Size div 2 + 1);
  if ReadVersionInfo(Name, 0, Size, Data) then
    Result := Pos('ProductName'#0#0'Facet'#0, Data) > 0;
end;

{ True for a whole Inno uninstall log of Facet. Only the header is read, whatever the size. Inno
  ignores what follows EndOffset, the remains of an interrupted Setup. }
function IsFacetLog(const Name: String): Boolean;
var
  Handle: THandle;
  Info: TLogFileInfo;
  Header: TLogHeader;
begin
  Result := False;
  Handle := OpenPayload(Name, $80000000, 7, 0, 3, $200000, 0);
  if Handle = $FFFFFFFF then Exit;
  try
    ReadLogHeader(Handle, Header);
    if LogFileInfo(Handle, Info) then
      Result := ((Info.Attributes and $410) = 0) and (Info.SizeHigh = 0) and HeaderMatches(Header, 0, LogID)
        and HeaderMatches(Header, 64, FacetID) and (HeaderDWord(Header, 328) >= 448)
        and (HeaderDWord(Header, 328) <= Info.SizeLow) and (HeaderDWord(Header, 444) = HeaderCRC(Header));
  except
    { Unreadable or shorter than a header. }
  finally
    CloseHandle(Handle);
  end;
end;

{ True when Dir still holds an installed Facet: its uninstall log, and its three programs that
  carry version information. Names alone prove nothing. Changes nothing and follows no link.
  After an update that stopped halfway a program is missing, and what lies there is in doubt. }
function HoldsFacet(const Dir: String): Boolean;
var
  Path: String;
  I: Integer;
begin
  Result := False;
  { Nobody can move or replace the folder while it is open to list it, without sharing DELETE.
    Opened through any links. The real path then differs from the registered one. }
  if FolderHandle = 0 then FolderHandle := OpenPayload('\\?\' + Dir, 1, 3, 0, 3, $2000000, 0);
  SetLength(Path, 32768);
  SetLength(Path, FinalLogPath(FolderHandle, Path, Length(Path), 0));
  if not PathSame(Path, '\\?\' + Dir) then Exit;
  NamePayload();
  for I := 0 to GetArrayLength(Payload) - 1 do
  begin
    { The longest name the swap uses. Windows allows a new folder 247 characters. }
    if Length(AddBackslash(Dir) + SavedPrefix + '99\' + Payload[I] + '.absent') > 247 then Exit;
    if ((I < 2) or (I = 3)) and not IsFacet(AddBackslash(Dir) + Payload[I]) then Exit;
  end;

  for I := 0 to 999 do
    if not Result then Result := IsFacetLog(AddBackslash(Dir) + Format('unins%.3d.dat', [I]));
end;

{ DefaultDirName. A copy installed with /DIR stays the only one when a later Setup comes without
  it. In any doubt Facet goes to its usual folder and the other one stays as it is. }
function InstallDir(Param: String): String;
begin
  Result := ExpandConstant('{autopf}\Facet');
  if (PreviousDir = '') or PathSame(PreviousDir, Result)
    or SameText(ExtractFileName(PreviousDir), LegacyFolderName) then Exit;
  Followed := HoldsFacet(PreviousDir);
  if Followed then
    Result := PreviousDir
  else
  begin
    CloseHandle(FolderHandle);
    FolderHandle := 0;
    Log('No proof that Facet is still installed there. Using ' + Result);
  end;
end;

{ A failed silent upgrade can leave the old copy ready to retry. After a Setup the user
  started, a download has no more use: offline, nothing else would remove it. }
procedure CurStepChanged(CurStep: TSetupStep);
var
  Dir: String;
begin
  if CurStep = ssInstall then
    ReplacePayload();
  if CurStep = ssPostInstall then
    PreparePerUserUninstall();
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
  Code, I: Integer;
begin
  if not RestartOnFailure or CheckForMutexes('{#CoreMutex}') then Exit;
  { A folder that changed can hold somebody else's facet.exe. }
  if Followed and not IsFacet(ExpandConstant('{app}\facet.exe')) then Exit;
  for I := 0 to GetArrayLength(Payload) - 1 do
    if (FileAttributes(ExpandConstant('{app}\') + Payload[I]) and $410) <> 0 then Exit;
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
    MsgBox('Facet cannot restore your Windows settings when you uninstall as administrator. Nothing was changed.' + #13#10#13#10 + 'Use Installed apps or a terminal without administrator rights. If Windows still asks for permission, run Facet Setup again without administrator rights to repair the uninstaller.', mbError, MB_OK);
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
  if Code = 13 then
    Log('Some Open with entries or taskbar icons remain after the cleanup.');
  Result := (Code = 0) or (Code = 13);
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
  Code, I: Integer;
begin
  case CurUninstallStep of
    usAppMutexCheck:
      if not UninstallSilent() then
        DeleteSettings := AskDeleteSettings();
    usUninstall:
      if not RecoverPayload() or NeedsRepair then
      begin
        if not UninstallSilent() then
          MsgBox(RecoveryMessage, mbError, MB_OK);
        Abort;
      end
      else if not StopUpdater() then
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
        { A repair without the old uninstall log has no file records for
          the already present payload. Remove only those exact names. }
        for I := 0 to GetArrayLength(Payload) - 1 do
          DeleteFile(ExpandConstant('{app}\') + Payload[I]);
        SweepStages(ExpandConstant('{app}\'), True);
        RemoveDir(ExpandConstant('{app}'));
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
