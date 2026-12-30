"""Runs the installer's own file code on text markers in a temporary folder.

Needs Windows and the Inno compiler: FACET_ISCC=<ISCC.exe> python installer/test_markers.py
It builds a small program from [Code] whose InitializeSetup always returns False. It installs
nothing and has no uninstall entry. A stop means no file operation works from that point on,
as after a kill.
"""

import os
import re
import struct
import subprocess
import tempfile
import unittest
import zlib
from pathlib import Path


SCRIPT = Path(__file__).with_name("snip.iss").read_text(encoding="utf-8")
SETUP = """[Setup]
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
  Root, Temporary, Selected: String;
  Steps, StopAt, FailAt, BadWrites, Writes, Warnings: Integer;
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
begin
  if (FailAt >= 0) and (Name = Payload[FailAt]) then RaiseException('Simulated full disk');
  SaveStringToFile(Temporary + Name, 'B', False);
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
{ R<stop> recovers, S<stop> runs Setup, X uninstalls. F<file> fails an extraction. The rest makes markers. }
procedure Act(const Kind, Arg: String);
var Good: Boolean; Message, Folder: String; I: Integer;
begin
  Dead := False; Steps := 0; StopAt := -1; Good := False; Message := '';
  case Kind of
    'F': FailAt := StrToInt(Arg);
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
    'I': begin
        PreviousDir := Temporary + Arg;
        Lines.Add('I|0|ok|' + ExtractFileName(InstallDir('')) + '|');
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
    FailAt := -1; StopAt := -1; Dead := False;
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
    folder = between("{ True when the file Name holds Text. }", "{ A stale helper must never downgrade")
    changes = [("ExpandConstant('{app}\\')", "Root"), ("ExpandConstant('{app}')", "RemoveBackslashUnlessRoot(Root)"),
               ("ExpandConstant('{tmp}\\')", "Temporary"), ("'Global\\Facet-'", "'Local\\Facet-marker-test-'"),
               ("ExtractTemporaryFile(", "TestExtract("), ("MoveFileEx(", "TestMove("), ("CopyFile(", "TestCopy("),
               ("ExpandConstant('{uninstallexe}')", "Selected"), ("ExpandConstant('{autopf}\\Facet')", "'usual'"),
               ("WizardSilent()", "False"),
               ("MsgBox(UninstallWarning, mbInformation, MB_OK)", "Warnings := Warnings + 1")]
    parts = []
    for part in (files, header, removal, folder):
        for old, new in changes:
            part = part.replace(old, new)
        for name in ("DeleteFile", "RemoveDir", "CreateDir"):
            part = re.sub(rf"\b{name}\(", f"Test{name.replace('DeleteFile', 'Delete')}(", part)
        parts.append(part)
    files, header, removal, folder = parts
    before, write = header.split("procedure WriteLogHeader(", 1)
    header = before + BAD_WRITE + "procedure WriteLogHeader(" + write.replace("WriteLog(Handle", "TestWrite(Handle", 1)
    built = SETUP + declarations + WRAPPERS + files + folder + header + DRIVER.replace("@REMOVAL@", removal)
    for unsafe in ("Exec(", "RegWrite", "MsgBox(", "DelTree("):
        assert unsafe not in built, unsafe
    return built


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

    def test_only_a_folder_that_still_holds_facet_is_followed(self):
        ours = b"Inno Setup Uninstall Log (b) 64-bit".ljust(64, b"\0") + b"{B442F59C-7CA6-4B9E-86FF-1ABAFE01D65C}".ljust(128, b"\0")
        other = ours.replace(b"{B442F59C", b"{00000000")
        stage, program = ".facet-update-B442F59C/", b"program"
        cases = {
            "genuine": (True, {"unins000.dat": ours, "facet.exe": program, "LICENSE-MIT": b""}),
            "second-log": (True, {"unins000.dat": other, "unins001.dat": ours, "facet.exe": program}),
            "core-missing": (True, {"unins000.dat": ours, "facet-ui.exe": program, stage + "facet.exe.old": program}),
            "all-retired": (True, {"unins000.dat": ours, stage + "facet.exe.old": program}),
            "repair-parked": (True, {"unins000.dat": ours, stage[:-1] + ".saved-1/facet-ui.exe.old": program}),
            "reused": (False, {"LICENSE-MIT": b"my licence", "report.txt": b""}),
            "log-only": (False, {"unins000.dat": ours, "unins000.exe": program, "LICENSE-MIT": b"my licence"}),
            "other-program": (False, {"unins000.dat": other, "facet.exe": program, "LICENSE-MIT": b""}),
            "same-name": (False, {"facet.exe": program, "LICENSE-MIT": b""}),
            "snip": (False, {"unins000.dat": ours, "facet.exe": program}),
            "missing": (False, {}),
        }
        for name, (_, files) in cases.items():
            for file, data in files.items():
                path = self.base / "temp" / name / file
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(data)
        for (name, (followed, files)), (result,) in zip(cases.items(), self.run_cases(*(f"I{name}" for name in cases))):
            with self.subTest(name):
                self.assertEqual(result[2], name if followed else "usual")
                self.assertTrue(all((self.base / "temp" / name / file).read_bytes() == data for file, data in files.items()))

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
