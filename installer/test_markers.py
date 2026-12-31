"""Runs the installer's own file code on text markers in a temporary folder.

Needs Windows and the Inno compiler: FACET_ISCC=<ISCC.exe> python installer/test_markers.py
It builds a small program from [Code] whose InitializeSetup always returns False. It installs
nothing and has no uninstall entry. A stop means no file operation works from that point on,
as after a kill.
"""

import _winapi
import contextlib
import ctypes
import os
import re
import struct
import subprocess
import tempfile
import unittest
import zlib
from ctypes import wintypes
from pathlib import Path


SCRIPT = Path(__file__).with_name("snip.iss").read_text(encoding="utf-8")
# Without the redirection guard, which refuses most links by itself, the script's own checks have to.
SETUP = """[Setup]
RedirectionGuard=no
AppName=Facet marker test
AppVersion=1
PrivilegesRequired=lowest
CreateAppDir=no
Uninstallable=no
CreateUninstallRegKey=no
UsePreviousAppDir=no
UsePreviousGroup=no
UsePreviousLanguage=no
CloseApplications=no
OutputDir=.
OutputBaseFilename=markers
[Code]
"""
# Every operation that changes a file goes through Step.
WRAPPERS = r"""
var
  Root, Temporary, Selected, Restored: String;
  Steps, StopAt, FailAt, BadWrites, Writes, Warnings, Waits, Waited, Lingers: Integer;
  Lingering: THandle;
  Dead: Boolean;
  Lines: TStringList;
function Step(): Boolean;
begin
  if not Dead then
    if (StopAt >= 0) and (Steps >= StopAt) then Dead := True else Steps := Steps + 1;
  Result := not Dead;
end;
function TestMove(const Source, Dest: String; Flags: DWORD): BOOL;
begin Result := False; if Step() then Result := MoveFileEx(Source, Dest, Flags); end;
function TestDelete(const Name: String): Boolean;
begin Result := FileExists(Name) and Step() and DeleteFile(Name); end;
function TestRemoveDir(const Name: String): Boolean;
begin Result := DirExists(Name) and Step() and RemoveDir(Name); end;
function TestCreateDir(const Name: String): Boolean;
begin Result := Step() and CreateDir(Name); end;
function TestCopy(const Source, Dest: String; Fail: Boolean): Boolean;
begin Result := Step() and CopyFile(Source, Dest, Fail); end;
procedure TestExtract(const Name: String);
var I: Integer;
begin
  { Another program puts other files in the folder while Setup unpacks. }
  if (Restored <> '') and (Name = Payload[8]) then
    for I := 0 to 8 do
    begin
      DeleteFile(Root + Payload[I]);
      if Restored[I + 1] <> '-' then SaveStringToFile(Root + Payload[I], AnsiString(Restored[I + 1]), False);
      { The originals of another update that stopped, when their letters follow. }
      if Length(Restored) > 9 then SaveStringToFile(Root + StageFolder + '\' + Payload[I] + '.old', AnsiString(Restored[I + 10]), False);
    end;
  if (FailAt >= 0) and (Name = Payload[FailAt]) then RaiseException('Simulated full disk');
  SaveStringToFile(Temporary + Name, 'B', False);
end;
{ Core has ended, but its program stays in use for this many waits. }
procedure TestSleep(Milliseconds: Integer);
begin
  Waits := Waits + 1; Waited := Waited + Milliseconds;
  if (Waits = Lingers) and (Lingering <> 0) then
  begin
    CloseHandle(Lingering); Lingering := 0;
  end;
end;
"""
# 1 stores only 400 bytes, 2 also stores nothing on the way back, 3 stores a wrong byte and reports success.
BAD_WRITE = r"""
function TestWrite(Handle: THandle; var Data: TLogHeader; Size: DWORD; var Count: DWORD; Overlapped: DWORD): BOOL;
var Stored: TLogHeader;
begin
  Writes := Writes + 1;
  Result := False;
  if (Writes = 2) and (BadWrites = 2) then Exit;
  Stored := Data;
  if (Writes = 1) and (BadWrites = 3) then Stored[400] := Stored[400] xor 1
  else if (Writes = 1) and (BadWrites > 0) then Size := 400;
  Result := WriteLog(Handle, Stored, Size, Count, Overlapped);
end;
"""
# In the cases made of letters every program is a letter instead of a real one.
LETTER_PROGRAM = r"""
function TestFacet(const Name: String): Boolean;
var Text: AnsiString;
begin
  Result := IsFacet(Name);
  if not Result and LoadStringFromFile(Name, Text) then Result := (Text = 'A') or (Text = 'B');
end;
"""
DRIVER = r"""
function Letters(const Folder, Suffix: String): String;
var I: Integer; Text: AnsiString;
begin
  Result := '';
  for I := 0 to 8 do
    if LoadStringFromFile(Folder + Payload[I] + Suffix, Text) then Result := Result + String(Text) else Result := Result + '-';
end;
function StageDir(const Number: String): String;
begin
  if Number = '0' then Result := Root + StageFolder + '\' else Result := Root + SavedPrefix + Number + '\';
end;
procedure Report(const Action: String; Good: Boolean; const Message: String);
var I: Integer; Folder, State: String;
begin
  State := Letters(Root, '');
  for I := 0 to 3 do
  begin
    Folder := StageDir(IntToStr(I));
    if DirExists(Folder) then State := State + ' ' + IntToStr(I) + ':' + Letters(Folder, '.old') + ':' + Letters(Folder, '.new');
  end;
  if not DirExists(Root) then State := 'gone';
  if Good then Folder := 'ok' else Folder := 'failed';
  if NeedsRepair then Folder := Folder + ' repair';
  Lines.Add(Action + '|' + IntToStr(Steps) + '|' + Folder + '|' + State + '|' + Message);
end;
procedure RemoveFiles();
var I: Integer;
begin
@REMOVAL@
end;
procedure LetGo();
begin
  if Followed then CloseHandle(FolderHandle);
  Followed := False; FolderHandle := 0;
end;
{ R<stop> recovers, S<stop> runs Setup, X uninstalls. F<file> fails an extraction. T<files> replaces the
  files while the next Setup unpacks. G<file><waits> keeps a program in use, Q tells how long Setup waited. I<line> chooses the folder
  for the copy registered in that line of folders.txt, or in the case's own folder. The rest makes markers. }
procedure Act(const Kind, Arg: String);
var Good: Boolean; Message, Folder: String; I: Integer; Registered: TArrayOfString;
begin
  Dead := False; Steps := 0; StopAt := -1; Good := False; Message := '';
  case Kind of
    'F': FailAt := StrToInt(Arg);
    'T': Restored := Arg;
    'G': begin
        { As Windows does for a running program: others can read and rename it, not write. }
        Lingers := StrToInt(Copy(Arg, 2, 9));
        Lingering := OpenPayload(Root + Payload[StrToInt(Copy(Arg, 1, 1))], $80000000, 5, 0, 3, 0, 0);
        if Lingering = $FFFFFFFF then RaiseException('linger');
      end;
    'Q': Lines.Add('Q|0|ok|' + IntToStr(Waited) + '|');
    'L': for I := 0 to 8 do
        if Arg[I + 1] <> '-' then SaveStringToFile(Root + Payload[I], AnsiString(Arg[I + 1]), False);
    'P': begin
        Folder := StageDir(Copy(Arg, 1, 1)); CreateDir(RemoveBackslashUnlessRoot(Folder));
        for I := 0 to 8 do
        begin
          if Arg[I + 3] <> '-' then SaveStringToFile(Folder + Payload[I] + '.old', AnsiString(Arg[I + 3]), False);
          if Arg[I + 13] <> '-' then SaveStringToFile(Folder + Payload[I] + '.new', AnsiString(Arg[I + 13]), False);
        end;
      end;
    'W': begin
        { A restore tool can bring the folder back in other letters. }
        Folder := RemoveBackslashUnlessRoot(StageDir(Arg));
        if not RenameFile(Folder, Lowercase(Folder)) then RaiseException('rename');
      end;
    'D': if not CopyFile(Temporary + 'facet.dat', Root + 'unins000.dat', True) then RaiseException('log');
    { Other lengths need another folder. Moves the case there. }
    'N': begin
        Root := Root + StringOfChar('x', StrToInt(Arg) - Length(Root)) + '\';
        CreateDir(Root);
      end;
    'M': begin
        Folder := RemoveBackslashUnlessRoot(Root);
        if not RenameFile(Folder, Folder + '-moved') then Message := 'held'
        else if RenameFile(Folder + '-moved', Folder) then Message := 'free';
        Lines.Add('M|0|ok|' + Message + '|');
      end;
    'I': begin
        PreviousDir := Root;
        if Arg <> '' then
        begin
          LoadStringsFromFile(Temporary + 'folders.txt', Registered);
          PreviousDir := Registered[StrToInt(Arg)];
        end;
        { As InitializeSetup does. }
        PreviousDir := RemoveBackslashUnlessRoot(PreviousDir);
        LetGo();
        Folder := InstallDir('');
        if Followed and (Folder = PreviousDir) then Message := 'followed'
        else if not Followed and (Folder = Temporary + 'usual') then Message := 'usual';
        Lines.Add('I|0|ok|' + Message + '|');
      end;
    'H': begin
        BadWrites := StrToInt(Copy(Arg, 1, 1)); Writes := 0; Warnings := 0;
        Selected := Temporary + Copy(Arg, 2, 20) + '\unins007.exe';
        PreparePerUserUninstall();
        Lines.Add('H|0|ok|' + IntToStr(Warnings) + '|');
      end;
  else begin
    StopAt := StrToIntDef(Arg, -1);
    try
      Good := RecoverPayload();
      Message := RecoveryMessage;
      if Good and (Kind = 'S') then
      begin
        Good := False; ReplacePayload(); Good := True;
      end;
      if Good and (Kind = 'X') and not NeedsRepair then RemoveFiles();
    except
      Good := False; Message := GetExceptionMessage();
    end;
    StringChangeEx(Message, #13#10, ' ', True);
    Report(Kind, Good, Message);
    end;
  end;
end;
function InitializeSetup(): Boolean;
var Cases: TArrayOfString; I, Space: Integer; Rest, Base: String;
begin
  Result := False;
  Base := ExpandConstant('{param:base}') + '\'; Temporary := Base + 'temp\';
  Lines := TStringList.Create;
  LoadStringsFromFile(Base + 'cases.txt', Cases);
  for I := 0 to GetArrayLength(Cases) - 1 do
  begin
    Root := Base + IntToStr(I) + '\'; CreateDir(Base + IntToStr(I));
    FailAt := -1; StopAt := -1; Dead := False; Restored := ''; Waits := 0; Waited := 0;
    LetGo();
    RecoverPayload();
    Lines.Add('case');
    Rest := Cases[I] + ' ';
    while Rest <> '' do
    begin
      Space := Pos(' ', Rest);
      Act(Copy(Rest, 1, 1), Copy(Rest, 2, Space - 2));
      Delete(Rest, 1, Space);
    end;
    CloseHandle(PayloadMutex); PayloadMutex := 0;
    if Lingering <> 0 then CloseHandle(Lingering);
    Lingering := 0;
  end;
  Lines.Add('complete');
  Lines.SaveToFile(Base + 'result.txt');
end;
"""


def between(start, end):
    return start + SCRIPT.split(start, 1)[1].split(end, 1)[0]


def program():
    code = SCRIPT.split("[Code]\n", 1)[1]
    declarations, rest = code.split("{ An inaccessible path", 1)
    files = "{ An inaccessible path" + rest.split("{ True when Setup or the uninstaller was started", 1)[0]
    header = between("{ Inno 6.7.4, Setup.Install", "{ A failed silent upgrade can leave")
    removal = between("{ A repair without the old uninstall log", "{ At every uninstall")
    changes = [("ExpandConstant('{app}\\')", "Root"), ("ExpandConstant('{app}')", "RemoveBackslashUnlessRoot(Root)"),
               ("ExpandConstant('{tmp}\\')", "Temporary"), ("'Global\\Facet-'", "'Local\\Facet-marker-test-'"),
               ("ExtractTemporaryFile(", "TestExtract("), ("MoveFileEx(", "TestMove("), ("CopyFile(", "TestCopy("),
               ("ExpandConstant('{uninstallexe}')", "Selected"),
               ("ExpandConstant('{autopf}\\Facet')", "Temporary + 'usual'"),
               ("WizardSilent()", "False"),
               ("MsgBox(UninstallWarning, mbInformation, MB_OK)", "Warnings := Warnings + 1")]
    parts = []
    for part in (files, header, removal):
        for old, new in changes:
            part = part.replace(old, new)
        for name in ("DeleteFile", "RemoveDir", "CreateDir"):
            part = re.sub(rf"\b{name}\(", f"Test{name.replace('DeleteFile', 'Delete')}(", part)
        parts.append(part)
    files, header, removal = parts
    files = files.replace("Sleep(", "TestSleep(")
    before, write = header.split("procedure WriteLogHeader(", 1)
    header = before + BAD_WRITE + "procedure WriteLogHeader(" + write.replace("WriteLog(Handle", "TestWrite(Handle", 1)
    mark = "{ True when Dir still holds"
    header = header.replace(mark, LETTER_PROGRAM + mark, 1).replace("not IsFacet(", "not TestFacet(")
    built = SETUP + declarations + WRAPPERS + files + header + DRIVER.replace("@REMOVAL@", removal)
    for unsafe in ("Exec(", "RegWrite", "MsgBox(", "DelTree("):
        assert unsafe not in built, unsafe
    return built


def uninstall_log(app=b"{B442F59C-7CA6-4B9E-86FF-1ABAFE01D65C}", flags=0x2020, records=b"undo record / " * 80, end=None):
    data = struct.pack("<64s128s128sIIII108s", b"Inno Setup Uninstall Log (b) 64-bit", app, b"Facet", 1054, 1,
                       448 + len(records) if end is None else end, flags, bytes(range(108)))
    return data + struct.pack("<I", zlib.crc32(data)) + records


def version_info(product):
    def block(key, value=b"", text=False, children=()):
        data = key.encode("utf-16-le") + b"\0\0"
        data += bytes(-(6 + len(data)) % 4) + value
        for child in children:
            data += bytes(-(6 + len(data)) % 4) + child
        return struct.pack("<HHH", 6 + len(data), len(value) // 2 if text else len(value), text) + data
    names = {"FileDescription": "Facet", "ProductName": product, "ProductVersion": "0.9.0"}
    texts = [block(name, (value + "\0").encode("utf-16-le"), True) for name, value in names.items()]
    return block("VS_VERSION_INFO", struct.pack("<13I", 0xFEEF04BD, 0x10000, *(0,) * 11),
                 children=[block("StringFileInfo", children=[block("040904B0", children=texts)])])


def make_program(source, target, product):
    """A real program that says it belongs to this product."""
    target.write_bytes(source.read_bytes())
    api = ctypes.WinDLL("kernel32", use_last_error=True)
    api.BeginUpdateResourceW.restype = wintypes.HANDLE
    api.UpdateResourceW.argtypes = [wintypes.HANDLE, ctypes.c_void_p, ctypes.c_void_p, wintypes.WORD, ctypes.c_char_p, wintypes.DWORD]
    api.EndUpdateResourceW.argtypes = [wintypes.HANDLE, wintypes.BOOL]
    data = version_info(product)
    handle = api.BeginUpdateResourceW(str(target), True)
    if not (handle and api.UpdateResourceW(handle, 16, 1, 0x409, data, len(data)) and api.EndUpdateResourceW(handle, False)):
        raise ctypes.WinError(ctypes.get_last_error())


@contextlib.contextmanager
def held(path):
    """Nobody else can open this file."""
    api = ctypes.WinDLL("kernel32", use_last_error=True)
    api.CreateFileW.restype = wintypes.HANDLE
    handle = api.CreateFileW(str(path), 0x80000000, 0, None, 3, 0, None)
    if handle == wintypes.HANDLE(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        yield
    finally:
        api.CloseHandle(wintypes.HANDLE(handle))


NAMES = re.findall(r"'([^']+)'", SCRIPT.split("Payload := [", 1)[1].split("];", 1)[0])
STAGE = ".facet-update-B442F59C"


class MarkerTests(unittest.TestCase):
    """Letters stand for the nine files, Core first. A is the old release, B the new one."""

    @classmethod
    def setUpClass(cls):
        cls.folder = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.folder.cleanup)
        cls.base = Path(cls.folder.name).resolve()
        (cls.base / "temp").mkdir()
        (cls.base / "markers.iss").write_text(program(), encoding="utf-8-sig")
        subprocess.run([os.environ["FACET_ISCC"], "/Q", str(cls.base / "markers.iss")], check=True, timeout=60)
        for name, product in (("facet", "Facet"), ("other", "Facet Studio")):
            make_program(cls.base / "markers.exe", cls.base / "temp" / name, product)
        (cls.base / "temp" / "facet.dat").write_bytes(uninstall_log())

    def run_cases(self, *cases):
        (self.base / "cases.txt").write_text("\n".join(cases) + "\n")
        (self.base / "result.txt").unlink(missing_ok=True)
        for old in self.base.iterdir():
            if old.name.isdigit():
                for path in sorted(old.rglob("*"), reverse=True):
                    path.rmdir() if path.is_dir() else path.unlink()
                old.rmdir()
        subprocess.run([str(self.base / "markers.exe"), "/VERYSILENT", "/SUPPRESSMSGBOXES", "/SP-", "/NORESTART",
                        f"/base={self.base}"], timeout=90)
        lines = (self.base / "result.txt").read_text(encoding="utf-8-sig").splitlines()
        self.assertEqual(lines.pop(), "complete")
        results = []
        for line in lines:
            if line == "case":
                results.append([])
            else:
                results[-1].append(line.split("|", 4)[1:])
        self.assertEqual(len(results), len(cases))
        return results

    def test_every_stop_ends_in_all_old_or_all_new_files(self):
        for old in ("AA-A--AAA", "AAAAAAAAA"):
            steps = int(self.run_cases(f"L{old} S")[0][0][0])
            self.assertGreater(steps, 30)
            for stop, (first, after, again) in enumerate(self.run_cases(*(f"L{old} S{n} R S" for n in range(steps)))):
                with self.subTest(old=old, stop=stop):
                    self.assertFalse({"A", "B"} <= set(first[2].split()[0]))
                    self.assertEqual(after[1], "ok")
                    self.assertIn(after[2], (old, "BBBBBBBBB"))
                    self.assertEqual(again[1:3], ["ok", "BBBBBBBBB"])

    def test_a_program_that_is_still_ending_is_waited_for(self):
        programs = [i for i, name in enumerate(NAMES) if name.endswith(".exe")]
        self.assertEqual(len(programs), 4)
        for file, (swap, waited) in zip(programs, self.run_cases(*(f"LAAAAAAAAA G{i}30 S Q" for i in programs))):
            with self.subTest(ending=NAMES[file]):
                self.assertEqual(swap[1:3], ["ok", "BBBBBBBBB"])
                self.assertEqual(waited[2], "3000")
        # One that never ends leaves the old release as it was.
        for file, (swap, waited) in zip(programs, self.run_cases(*(f"LAAAAAAAAA G{i}99999 S Q" for i in programs))):
            with self.subTest(running=NAMES[file]):
                self.assertEqual(swap[1:3], ["failed", "AAAAAAAAA"])
                self.assertTrue(swap[3].startswith(f"{NAMES[file]}: File in use."), swap[3])
                self.assertEqual(waited[2], "15000")

    def test_nothing_else_is_waited_for(self):
        """Neither free programs, nor missing ones, nor a data file in use."""
        data = NAMES.index("LICENSE-MIT")
        missing = "".join("-" if name.endswith(".exe") and i else "A" for i, name in enumerate(NAMES))
        for case, result in (("LAAAAAAAAA", "ok"), (f"L{missing}", "ok"), (f"LAAAAAAAAA G{data}99999", "failed")):
            with self.subTest(case):
                swap, waited = self.run_cases(f"{case} S Q")[0]
                self.assertEqual((swap[1], waited[2]), (result, "0"))

    def test_failed_repairs_give_the_reason_and_leave_one_partial_copy(self):
        damaged = "L----BBBBB P0:AA-AA-AAA:BBBB-----"
        *failed, repaired = self.run_cases(f"{damaged} F8 S S S F-1 S")[0]
        for result in failed:
            self.assertEqual(result[2], "-----B--- 0:---------:BBBBBBBB- 1:AA-AA-AAA:BBBBB-BBB")
            self.assertTrue(result[3].startswith("Simulated full disk"), result[3])
            self.assertIn("before opening Facet", result[3])
        self.assertEqual(repaired[1:3], ["ok", "BBBBBBBBB"])

    def test_a_file_put_back_or_removed_by_hand_can_be_repaired(self):
        for live, new in (("-A-------", "BBBBBBBBB"), ("A--------", "BBBBBBBBB"), ("B-BBBBBBB", "---------")):
            with self.subTest(live=live):
                failed, repaired = self.run_cases(f"L{live} P0:AAAAAAAAA:{new} F1 S F-1 S")[0]
                self.assertIn(f" 1:AAAAAAAAA:{new}", failed[2])
                self.assertEqual(repaired[1:3], ["ok", "BBBBBBBBB"])

    def test_core_alone_from_an_older_setup_does_not_delete_the_saved_files(self):
        saved = " 1:-A-------:BBBBBBBBB"
        found, failed, repaired = self.run_cases("LA-AAAAAAA P1:-A-------:BBBBBBBBB R F1 S F-1 S")[0]
        self.assertEqual(found[1:3], ["ok", "A-AAAAAAA" + saved])
        self.assertEqual(failed[2], "A-AAAAAAA" + saved)
        self.assertEqual(repaired[1:3], ["ok", "BBBBBBBBB"])

    def test_saved_originals_wait_for_each_of_the_six_shared_files(self):
        saved = " 1:AAAAAAAAA:---------"
        complete = "BB-B--BBB"
        layouts = [complete] + [complete[:n] + "-" + complete[n + 1:] for n in (0, 1, 3, 6, 7, 8)]
        results = self.run_cases(*(f"L{live} P1:AAAAAAAAA:--------- R" for live in layouts))
        self.assertEqual(results[0][0][2], complete)
        for live, (result,) in zip(layouts[1:], results[1:]):
            with self.subTest(live=live):
                self.assertEqual(result[2], live + saved)

    def test_uninstall_removes_the_saved_files_too(self):
        for case in ("LB-BBBBBBB P0:AAAAAAAAA:--------- P2:A--------:--------B X",
                     "LBBBBBBBBB P0:AAAAAAAAA:--------- P2:A--------:--------B W0 W2 X"):
            with self.subTest(case):
                self.assertEqual(self.run_cases(case)[0][0][2], "gone")

    def place(self, name, files):
        """Bytes are a file's contents, True is Facet's program, False another one, None a folder."""
        root = self.base / "folders" / name
        root.mkdir(parents=True)
        for file, data in files.items():
            path = root / file
            path.parent.mkdir(parents=True, exist_ok=True)
            if data is None:
                path.mkdir()
            elif isinstance(data, bool):
                os.link(self.base / "temp" / ("facet" if data else "other"), path)
            else:
                path.write_bytes(data)
        return root

    def choose(self, folders):
        """What Setup does when each of these folders is the registered one. It may change nothing there."""
        def state():
            return sorted((str(path), path.lstat().st_size, path.lstat().st_mtime_ns) for path in (self.base / "folders").rglob("*"))
        (self.base / "temp" / "folders.txt").write_text("\n".join(map(str, folders)) + "\n", encoding="utf-8-sig")
        before = state()
        results = self.run_cases(*(f"I{number}" for number in range(len(folders))))
        self.assertEqual(state(), before)
        return [result[0][2] for result in results]

    # The three programs with version information are Facet's own. The updater has none.
    WHOLE = {name: name[-4:] != ".exe" and b"text" or name != "facet-update.exe" or b"updater" for name in NAMES}
    INSTALLED = {**WHOLE, "unins000.dat": uninstall_log()}
    # Every original set aside, nothing published yet.
    STOPPED = {**{f"{STAGE}/{name}.old": data for name, data in WHOLE.items()},
               **{f"{STAGE}/{name}.new": data for name, data in WHOLE.items()}, "unins000.dat": uninstall_log()}
    PROJECT = {"LICENSE-MIT": b"my licence", "report.txt": b"my report"}

    def test_a_proven_custom_folder_is_followed(self):
        six = {name: data for name, data in self.INSTALLED.items() if name not in ("facet-update.exe", "text-find.onnx", "text-read.onnx")}
        installed, log = self.INSTALLED, uninstall_log()
        other = uninstall_log(b"{00000000-7CA6-4B9E-86FF-1ABAFE01D65C}")
        cases = {
            "nine files": installed,
            "six files": six,
            "with {app} braces": installed,
            "\u622a\u56fe \u5de5\u5177": installed,
            "administrator": {**installed, "unins000.dat": uninstall_log(flags=0x2061)},
            "second log": {**self.WHOLE, "unins000.dat": other, "unins001.dat": log},
            "last log": {**self.WHOLE, "unins999.dat": log},
            # Inno ignores what an interrupted Setup wrote behind the last complete record.
            "longer log": {**self.WHOLE, "unins000.dat": log + b"half a record"},
            "own files too": {**installed, "report.txt": b"my report"},
            "stopped before the first move": {**installed, STAGE + "/facet.exe.new": True, STAGE + "/text-find.onnx.absent": None},
            "stopped while cleaning up": {**installed, STAGE + "/LICENSE-APACHE.old": b"text"},
        }
        folders = [self.place(name, files) for name, files in cases.items()]
        folders += [f"{folders[0]}\\", str(folders[0]).upper()]
        for folder, choice in zip(folders, self.choose(folders)):
            with self.subTest(folder):
                self.assertEqual(choice, "followed")

    def test_any_doubt_leaves_the_folder_alone(self):
        whole, installed, stopped, project, log = self.WHOLE, self.INSTALLED, self.STOPPED, self.PROJECT, uninstall_log()
        other = uninstall_log(b"{00000000-7CA6-4B9E-86FF-1ABAFE01D65C}")
        saved, logged = STAGE + ".saved-1", {**project, "unins000.dat": log}
        def without(files, *names):
            return {name: data for name, data in files.items() if name not in names}
        cases = {
            # Both rounds of the review of the earlier rules.
            "empty": {},
            "reused": project,
            "log only": {**logged, "unins000.exe": b"old"},
            "stage only": {**project, STAGE + "/notes.txt": b"notes"},
            "empty stage": {**logged, STAGE: None},
            "notes in stage": {**logged, STAGE + "/notes.txt": b"notes"},
            "empty saved stage": {**logged, saved: None},
            "file like a stage": {**logged, STAGE + ".txt": b"my notes"},
            "file as a stage": {**logged, STAGE: b"my notes"},
            "leftover in stage": {**logged, STAGE + "/LICENSE-APACHE.old": b"text"},
            "one old program": {**logged, "facet-ui.exe": True},
            "other log": {**whole, "unins000.dat": other},
            "id in the tail": {**whole, "unins000.dat": other + b"{B442F59C-7CA6-4B9E-86FF-1ABAFE01D65C}"},
            "letters in log name": {**whole, "uninsABC.dat": log},
            "cut header": {**whole, "unins000.dat": log[:104]},
            "cut log": {**whole, "unins000.dat": log[:-1]},
            "bad checksum": {**whole, "unins000.dat": log[:444] + b"0000" + log[448:]},
            "no log": whole,
            # More of our own.
            "own facet.exe": {**logged, "facet.exe": b"my program"},
            "own programs": {**installed, "facet.exe": False, "facet-ui.exe": False, "facet-video.exe": False},
            "own window program": {**installed, "facet-ui.exe": False},
            "own video program": {**installed, "facet-video.exe": False},
            "copied window program": {**project, "facet-ui.exe": True},
            "programs copied without a log": {name: True for name in ("facet.exe", "facet-ui.exe", "facet-video.exe")},
            "folders as programs": {**logged, "facet.exe": None, "facet-ui.exe": None, "facet-video.exe": None},
            "folder as log": {**whole, "unins000.dat": None},
            "Core missing": without(installed, "facet.exe"),
            "Core and window missing": without(installed, "facet.exe", "facet-ui.exe"),
            "stopped": stopped,
            # Both licences were already in place. Then a project came back into the folder.
            "own licence restored after a stop": {**without(stopped, f"{STAGE}/LICENSE-MIT.new", f"{STAGE}/LICENSE-APACHE.new"),
                                                  **project, "LICENSE-APACHE": b"text"},
            "originals in a saved stage": {name.replace(STAGE, saved): data for name, data in stopped.items()},
            "sign in log name": {**whole, "unins+01.dat": log},
            "space in log name": {**whole, "unins 01.dat": log},
            "hexadecimal log name": {**whole, "unins$01.dat": log},
            "log that ends in its header": {**whole, "unins000.dat": uninstall_log(end=447)},
            "snip": installed,
            "usual target": installed,
        }
        folders = {name: self.place(name, files) for name, files in cases.items()}
        junction = _winapi.CreateJunction
        junction(str(folders["usual target"]), str(self.base / "folders" / "link"))
        folders["link"] = self.base / "folders" / "link"
        target = self.place("link target", {"Facet/" + name: data for name, data in installed.items()})
        junction(str(target), str(self.base / "folders" / "linked parent"))
        folders["linked parent"] = self.base / "folders" / "linked parent" / "Facet"
        # Making a symbolic link can need a right.
        with contextlib.suppress(OSError):
            link = self.base / "folders" / "symbolic link"
            os.symlink(folders["link"].resolve(), link, True)
            folders["symbolic link"] = link
        folders["gone"] = self.base / "folders" / "gone"
        free = next(letter for letter in "QRSTUVWXYZ" if not os.path.exists(f"{letter}:\\"))
        folders["missing drive"] = f"{free}:\\Facet"
        folders["relative"] = "Facet"
        folders["file"] = folders["reused"] / "report.txt"
        del folders["usual target"]
        for name, choice in zip(folders, self.choose(list(folders.values()))):
            with self.subTest(name):
                self.assertEqual(choice, "usual")

    def test_a_log_is_read_only_as_far_as_its_header(self):
        locked, denied = self.place("locked", self.INSTALLED), self.place("denied", self.INSTALLED)
        large, junk = self.place("large", self.INSTALLED), self.place("junk", {**self.WHOLE, "unins000.dat": b""})
        for root in (large, junk):
            with open(root / "unins000.dat", "r+b") as log:
                log.truncate(1 << 30)
        user = subprocess.run(["whoami"], capture_output=True, text=True, check=True).stdout.strip()
        subprocess.run(["icacls", str(denied / "unins000.dat"), "/deny", f"{user}:(RD)"], check=True, capture_output=True)
        try:
            with held(locked / "unins000.dat"):
                self.assertEqual(self.choose([locked, denied, large, junk]), ["usual", "usual", "followed", "usual"])
        finally:
            subprocess.run(["icacls", str(denied / "unins000.dat"), "/remove:d", user], check=True, capture_output=True)
            for root in (large, junk):
                os.truncate(root / "unins000.dat", 0)

    def test_a_stopped_update_is_followed_only_with_every_program_in_place(self):
        for old in ("AA-A--AAA", "AAAAAAAAA"):
            steps = int(self.run_cases(f"D L{old} S")[0][0][0])
            results = self.run_cases(*(f"D L{old} S{stop} I S" for stop in range(steps + 1)))
            choices = []
            for stop, (stopped, choice, finished) in enumerate(results):
                with self.subTest(old=old, stop=stop):
                    live = stopped[2].split()[0]
                    whole = "-" not in (live[0], live[1], live[3])
                    self.assertEqual(choice[2], "followed" if whole else "usual")
                    self.assertIn(live, (old, "BBBBBBBBB") if whole else (live,))
                    if whole:
                        self.assertEqual(finished[1:3], ["ok", "BBBBBBBBB"])
                    choices.append((choice[2], live))
            # Before the first move, in between, and during the clean-up.
            self.assertLessEqual({("followed", old), ("usual", "---------"), ("followed", "BBBBBBBBB")}, set(choices))

    def test_a_followed_folder_stays_and_is_proven_again_before_the_swap(self):
        kept, replaced, free = self.run_cases("D LAAAAAAAAA I M S", "D LAAAAAAAAA I LZ------M- S", "D LZAAAAAAAA I M")
        self.assertEqual([kept[0][2], kept[1][2], kept[2][2]], ["followed", "held", "BBBBBBBBB"])
        self.assertEqual(replaced[0][2], "followed")
        self.assertEqual(replaced[1][1:3], ["failed", "ZAAAAAAMA"])
        self.assertIn("has changed", replaced[1][3])
        self.assertEqual([free[0][2], free[1][2]], ["usual", "free"])

    def test_a_folder_replaced_while_setup_unpacks_is_left_alone(self):
        for restored in ("-------Z-", "Z------Z-", "ZAAAAAAZA"):
            with self.subTest(restored):
                _, stopped, later = self.run_cases(f"D LAAAAAAAAA I T{restored} S I")[0]
                # Nothing of Setup's own stays either.
                self.assertEqual(stopped[1:3], ["failed", restored])
                self.assertIn("has changed", stopped[3])
                self.assertNotIn("could not restore", stopped[3])
                self.assertEqual(later[2], "usual")
        # With the stage of another stopped update the recovery would have work to do. A name taken
        # in that stage fails the unpacking itself, before the last check.
        for failure in ("", "F8 "):
            with self.subTest(failure):
                _, stopped, later = self.run_cases(f"D LAAAAAAAAA I {failure}T-------Z-AAAAAAAAA S I")[0]
                self.assertEqual(stopped[2].split()[0], "-------Z-")
                self.assertIn(":AAAAAAAAA:---------", stopped[2])
                self.assertIn("full disk" if failure else "has changed", stopped[3])
                self.assertNotIn("could not restore", stopped[3])
                self.assertEqual(later[2], "usual")

    def test_a_folder_too_deep_for_the_swap_is_not_followed(self):
        # A new folder can have 247 characters. A saved stage makes the longest one.
        limit = 247 - len(f"\\{STAGE}.saved-99\\{max(NAMES, key=len)}.absent")
        saved = "P0:AAAAAAAAA:---------"
        for old in ("AA-A--AAA", "AAAAAAAAA", f"AA-A--A-A {saved}"):
            with self.subTest(old):
                deep, deeper = self.run_cases(f"N{limit} D L{old} I S", f"N{limit + 1} D L{old} I")
                self.assertEqual([deep[0][2], deep[1][1:3]], ["followed", ["ok", "BBBBBBBBB"]])
                self.assertEqual(deeper[0][2], "usual")

    def test_log_repair_changes_only_the_mark_and_restores_a_failed_write(self):
        def header(flags):
            data = struct.pack("<64s128s128sIIII108s", b"Inno Setup Uninstall Log (b) 64-bit",
                               b"{B442F59C-7CA6-4B9E-86FF-1ABAFE01D65C}", b"Facet", 1054, 1, 448 + len(records), flags, bytes(range(108)))
            return data + struct.pack("<I", zlib.crc32(data))
        records = b"undo record / " * 80
        marked, clear = header(0x2021), header(0x2020)
        # Byte 332 holds the mark and 444 to 447 the checksum. Bad writes, warnings, header afterwards.
        for name, before, bad, warnings, after in (
                ("clear", clear, 0, 0, clear), ("marked", marked, 0, 0, clear), ("restored", marked, 1, 1, marked),
                ("wrong-byte", marked, 3, 1, marked), ("both-fail", marked, 2, 1, clear[:400] + marked[400:])):
            with self.subTest(name):
                folder = self.base / "temp" / name
                folder.mkdir()
                (folder / "unins000.dat").write_bytes(marked + records)
                (folder / "unins007.dat").write_bytes(before + records)
                result = self.run_cases(f"H{bad}{name}")[0][0]
                self.assertEqual(result[2], str(warnings))
                self.assertEqual((folder / "unins007.dat").read_bytes(), after + records)
                self.assertEqual((folder / "unins000.dat").read_bytes(), marked + records)


if __name__ == "__main__":
    unittest.main()
