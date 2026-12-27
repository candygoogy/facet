"""Safety checks on the installer source. Never launch Setup or the uninstaller."""

import ctypes
import os
import re
import tempfile
import unittest
from ctypes import wintypes
from pathlib import Path


SCRIPT = Path(__file__).with_name("snip.iss").read_text(encoding="utf-8")


class InstallerTests(unittest.TestCase):
    def test_setup_and_uninstall_both_require_the_same_exclusive_handle(self):
        for entry in ("InitializeSetup", "InitializeUninstall"):
            body = SCRIPT.split(f"function {entry}()", 1)[1].split("\nend;", 1)[0]
            self.assertIn("AcquireInstallGuard()", body)
        guard = SCRIPT.split("function AcquireInstallGuard()", 1)[1].split("\nend;", 1)[0]
        self.assertIn("CreateFile", guard)
        self.assertIn("OPEN_ALWAYS", guard)
        self.assertIn("FILE_FLAG_OPEN_REPARSE_POINT", guard)
        self.assertIn("INVALID_HANDLE_VALUE", guard)
        self.assertIn("already", guard)
        self.assertIn("$C0000000, 0, 0, OPEN_ALWAYS, FILE_FLAG_OPEN_REPARSE_POINT or FILE_FLAG_DELETE_ON_CLOSE, 0", guard)
        self.assertNotIn("CloseHandle(InstallGuard)", SCRIPT)

    @unittest.skipUnless(os.name == "nt", "Windows sharing semantics")
    def test_an_existing_guard_denies_both_launch_orders_until_exit(self):
        kernel = ctypes.WinDLL("kernel32", use_last_error=True)
        create = kernel.CreateFileW
        create.argtypes = [wintypes.LPCWSTR, wintypes.DWORD, wintypes.DWORD, wintypes.LPVOID,
                           wintypes.DWORD, wintypes.DWORD, wintypes.HANDLE]
        create.restype = wintypes.HANDLE
        close = kernel.CloseHandle
        close.argtypes = [wintypes.HANDLE]
        invalid = wintypes.HANDLE(-1).value
        root = Path(os.environ.get("CARGO_TARGET_DIR", Path(__file__).resolve().parents[1] / "target")) / "tmp"
        root.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=root) as folder:
            path = Path(folder) / "Facet.install.lock"

            def acquire():
                return create(str(path), 0xC0000000, 0, None, 4, 0x04200000, None)

            for _ in range(2):
                first = acquire()
                self.assertNotEqual(first, invalid)
                try:
                    self.assertEqual(acquire(), invalid)
                    self.assertIn(ctypes.get_last_error(), (5, 32))
                finally:
                    self.assertTrue(close(first))
                self.assertFalse(path.exists())

    def test_silent_update_must_preserve_files_and_get_a_safe_quit(self):
        setup = SCRIPT.split("function InitializeSetup()", 1)[1].split("\nend;", 1)[0]
        self.assertIn("not IsAdmin()", setup)
        self.assertIn("ComparePackedVersion(After, Before) > 0", setup)
        prepare = SCRIPT.split("function PrepareToInstall(", 1)[1].split("\nend;", 1)[0]
        update, manual = prepare.split("\n  else\n", 1)
        self.assertLess(update.index("not KeepOriginals()"), update.index("RunUpdater('prepare')"))
        self.assertIn("Prepared := RunUpdater('prepare');", update)
        self.assertLess(update.index("RunUpdater('prepare')"), update.index("while CheckForMutexes"))
        self.assertLess(update.index("while CheckForMutexes"), update.index("if not Prepared"))
        self.assertRegex(update, r"if not Prepared then\s+Exit;")
        self.assertRegex(update, r"if CheckForMutexes\('\{#CoreMutex\}'\) then\s+Exit;")
        self.assertNotIn("QuitCore()", update)
        self.assertIn("QuitCore()", manual)

    def test_offline_uninstall_does_not_launch_updater_and_cleans_only_known_files(self):
        stop = SCRIPT.split("function StopUpdater()", 1)[1].split("\nend;", 1)[0]
        self.assertRegex(stop, r"not CheckForMutexes\('\{#UpdateMutex\}'\);\s+if Result then\s+Exit;")
        steps = SCRIPT.split("usUninstall:", 1)[1]
        self.assertLess(steps.index("StopUpdater()"), steps.index("RunCleanup(Code)"))
        self.assertLess(steps.index("DeleteUpdates()"), steps.index("if DeleteSettings then"))
        cleanup = SCRIPT.split("procedure DeleteUpdates()", 1)[1].split("\nend;", 1)[0]
        self.assertNotIn("DelTree", cleanup)
        for name in ("setup.exe", "facet-update-package.exe", "offer.json", "state.json", "checked", "pending", "state.tmp", "update.lock"):
            self.assertIn(f"DeleteFile(Dir + '\\{name}')", cleanup)

    def test_text_models_are_installed_and_restored_but_never_block_an_update(self):
        for name in ("text-find.onnx", "text-read.onnx"):
            self.assertIn(f'Source: "{{#FilesDir}}\\{name}"; DestDir: "{{app}}"', SCRIPT)
        names = re.findall(r"Payload\[(\d+)\] := '([^']+)';", SCRIPT)
        self.assertEqual([int(i) for i, _ in names], list(range(len(names))))
        self.assertIn(f"Payload: array[0..{len(names) - 1}] of String;", SCRIPT)
        optional = re.findall(r"\(Name = '([^']+)'\)", SCRIPT)
        self.assertEqual(optional, ["text-find.onnx", "text-read.onnx"])
        self.assertIn("and not FileExists(Old) then", SCRIPT)
        self.assertIn("SaveStringToFile(Base + '.absent'", SCRIPT)
        self.assertIn("if not LinkFile(Base + '.old', Old, 0) then", SCRIPT)
        payload = [name for _, name in names]
        self.assertEqual(payload[-1], "facet.exe")
        shipped = re.findall(r'Source: "(?:\{#FilesDir\}|\.\.)\\([^"]+)"; DestDir: "\{app\}"', SCRIPT)
        self.assertCountEqual(shipped, payload)
        recovery = (Path(__file__).resolve().parents[1] / "crates/snip-ipc/src/maintenance.rs").read_text(encoding="utf-8")
        listing = recovery.split("const FILES: &[&str] = &[", 1)[1].split("];", 1)[0]
        self.assertEqual(re.findall(r'"([^"]+)"', listing), payload)
        self.assertIn('format!("{name}.absent")', recovery)

    def test_payload_updates_leave_registration_and_shortcut_out_of_inno_rollback(self):
        self.assertIn("Uninstallable=OrdinaryInstall", SCRIPT)
        self.assertIn("CreateUninstallRegKey=OrdinaryInstall", SCRIPT)
        self.assertIn("function OrdinaryInstall(): Boolean;\nbegin\n  Result := not Updating;", SCRIPT)
        for line in SCRIPT.splitlines():
            if line.startswith(("Source:", 'Name: "{autoprograms}\\Facet"')):
                self.assertIn("Check: OrdinaryInstall", line)
        update = SCRIPT.split("function KeepOriginals()", 1)[1].split("function InitializeUninstall()", 1)[0]
        self.assertNotIn("unins000", update)
        self.assertIn("Flush(Base + '.new')", update)
        self.assertLess(update.index("MoveFileEx(Stage, Active, $8)"), update.index("MoveFileEx(Source, Dest, $9)"))
        self.assertNotIn("DelTree", update)

    def test_unattended_cleanup_and_quit_refusal_are_handled_before_removal(self):
        cleanup = SCRIPT.split("function RunCleanup(", 1)[1].split("\nend;", 1)[0]
        self.assertRegex(cleanup, r"if UninstallSilent\(\) then\s+Args := Args \+ ' --silent';")
        self.assertIn("Exec(Exe, Args,", cleanup)
        failure = SCRIPT.split("usUninstall:", 1)[1].split("usPostUninstall:", 1)[0]
        self.assertRegex(failure, r"if not UninstallSilent\(\) then\s+case Code of")
        self.assertIn("11: MsgBox(", failure)
        self.assertIn("12: MsgBox(", failure)
        self.assertNotIn("three minutes", failure)
        self.assertRegex(failure, r"end;\s+Abort;")

    def test_only_the_previous_installations_home_shortcut_is_removed(self):
        shortcut = r'{autoprograms}\snip.lnk'
        entries = [line for line in SCRIPT.splitlines() if line.startswith("Type:") and shortcut in line]
        self.assertEqual(entries, [f'Type: files; Name: "{shortcut}"; Check: IsLegacyShortcut'])
        check = SCRIPT.split("function IsLegacyShortcut(", 1)[1].split("\nend;", 1)[0]
        self.assertIn("if HandElevated() or not HasLegacyDir() then", check)
        self.assertIn(f"Link := Shell.CreateShortcut(ExpandConstant('{shortcut}'));", check)
        self.assertIn(r"PathSame(Link.TargetPath, AddBackslash(PreviousDir) + 'snip-ui.exe')", check)
        self.assertIn("SameText(Link.Arguments, 'home')", check)
        self.assertIn("except", check)
        self.assertNotIn("Result := True", check)

    def test_missing_core_cannot_authorize_deleting_the_journal(self):
        cleanup = SCRIPT.split("function RunCleanup(", 1)[1].split("\nend;", 1)[0]
        # A missing file, a failed launch and a nonzero exit must all stop removal,
        # even with DeleteSettings checked or with no user to see the message.
        self.assertRegex(cleanup, r"Result := False;\s+if not FileExists\(Exe\) then\s+Exit;")
        self.assertRegex(cleanup, r"if not Exec\(.*ewWaitUntilTerminated, Code\) then\s+begin")
        self.assertRegex(cleanup, r"Code := -1;\s+Exit;\s+end;\s+Result := Code = 0;$")
        steps = SCRIPT.split("usUninstall:", 1)[1]
        failure, after = steps.split("usPostUninstall:", 1)
        self.assertIn("if not RunCleanup(", failure)
        self.assertIn("JournalDir()", failure)
        self.assertRegex(failure, r"Abort;\s+end;\s*$")
        self.assertNotIn("DeleteSettingsFolders()", failure)
        self.assertNotIn("DeleteDataFolders()", failure)
        self.assertIn("DeleteDataFolders()", after)


if __name__ == "__main__":
    unittest.main()
