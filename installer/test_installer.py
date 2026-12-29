"""Safety checks on the installer source. Never launch Setup or the uninstaller."""

import unittest
from pathlib import Path


SCRIPT = Path(__file__).with_name("snip.iss").read_text(encoding="utf-8")


class InstallerTests(unittest.TestCase):
    def test_relaunch_is_an_ordinary_silent_upgrade_after_a_safe_quit(self):
        for line in SCRIPT.splitlines():
            if line.startswith(("Source:", 'Name: "{autoprograms}\\Facet"')):
                self.assertNotIn("Check:", line)
        for name in ("facet-update.exe", "text-find.onnx", "text-read.onnx"):
            self.assertIn(f'Source: "{{#FilesDir}}\\{name}"; DestDir: "{{app}}"; Flags: ignoreversion', SCRIPT)
        self.assertIn('Filename: "{app}\\facet.exe"; Parameters: "{code:StartParameters}"; '
                      'Flags: nowait runasoriginaluser; Check: not HandElevated', SCRIPT.splitlines())
        self.assertIn("WizardSilent", SCRIPT)
        self.assertIn("'/RELAUNCH'", SCRIPT)
        setup = SCRIPT.split("function InitializeSetup()", 1)[1].split("\nend;", 1)[0]
        self.assertIn("not IsAdmin()", setup)
        self.assertIn("ComparePackedVersion(After, Before) > 0", setup)
        prepare = SCRIPT.split("function PrepareToInstall(", 1)[1].split("\nend;", 1)[0]
        update = prepare.split("\n  else\n", 1)[0]
        self.assertIn("Prepared := RunUpdater('prepare') = 0;", update)
        self.assertLess(update.index("RunUpdater('prepare')"), update.index("WaitForExit('{#CoreMutex}')"))
        self.assertIn("not Prepared", update)
        self.assertIn("snip-instance-snip-ui", update)
        self.assertIn("'uninstall'", update)
        self.assertNotIn("QuitCore()", update)
        self.assertIn("snip-instance-snip-video", update)

    def test_only_a_successful_update_with_the_original_window_open_reopens_home(self):
        parameters = SCRIPT.split("function StartParameters(", 1)[1].split("\nend;", 1)[0]
        self.assertRegex(parameters, r"Result := '';\s+if Relaunch and ReopenWindow then\s+"
                                     r"Result := '--after-update=\{#AppVersion\}';$")
        prepare = SCRIPT.split("function PrepareToInstall(", 1)[1].split("\nend;", 1)[0]
        update, manual = prepare.split("\n  else\n", 1)
        self.assertIn("ReopenWindow := False;", update)
        self.assertIn("WindowProcess := StrToIntDef(GetEnv('FACET_INSTALL_UI'), 0);", update)
        self.assertRegex(update, r"if WindowProcess > 0 then\s+"
                                 r"ReopenWindow := CheckForMutexes\('Local\\Facet-Install-Window-\{#AppVersion\}-'"
                                 r"\s+\+ IntToStr\(WindowProcess\)\);")
        self.assertLess(update.index("ReopenWindow := CheckForMutexes"), update.index("'uninstall'"))
        self.assertNotIn("ReopenWindow", manual)
        failed = SCRIPT.split("procedure DeinitializeSetup()", 1)[1].split("\nend;", 1)[0]
        self.assertIn("Exec(ExpandConstant('{app}\\facet.exe'), '', '', SW_SHOW, ewNoWait, Code);", failed)

    def test_manual_setup_needs_a_safe_quit_and_no_open_clip(self):
        prepare = SCRIPT.split("function PrepareToInstall(", 1)[1].split("\nend;", 1)[0]
        manual = prepare.split("\n  else\n", 1)[1]
        self.assertEqual(manual.count("QuitCore()"), 1)
        self.assertRegex(manual, r"if LegacyCore\(\) then\s+QuitCore\(\)\s+else if "
                         r"\(RunUpdater\('prepare'\) <> 0\) or not WaitForExit\('\{#CoreMutex\}'\) then\s+Exit;")
        # A clip can outlive Core, even when no Core was running to begin with.
        self.assertRegex(manual, r"end;\s+if CheckForMutexes\('Local\\snip-instance-snip-video'\) then\s+Exit;\s+end;\s+Result := '';")
        legacy = SCRIPT.split("function LegacyCore()", 1)[1].split("\nend;", 1)[0]
        self.assertIn("RegQueryStringValue(HKA, UninstallKey, 'DisplayVersion', Version)", legacy)
        self.assertIn("StrToVersion('0.6.1', Last)", legacy)
        self.assertIn("ComparePackedVersion(Installed, Last) <= 0", legacy)
        # The trial also says 0.6.1, but shipped the helper and models.
        for name in ("facet-update.exe", "text-find.onnx", "text-read.onnx"):
            self.assertIn(f"and not FileExists(Dir + '{name}')", legacy)

    def test_offline_uninstall_does_not_launch_updater_and_cleans_only_known_files(self):
        stop = SCRIPT.split("function StopUpdater()", 1)[1].split("\nend;", 1)[0]
        self.assertRegex(stop, r"if CheckForMutexes\('\{#UpdateMutex\}'\) then\s+if \(RunUpdater\('cancel'\) <> 0\)")
        steps = SCRIPT.split("usUninstall:", 1)[1]
        self.assertLess(steps.index("StopUpdater()"), steps.index("RunCleanup(Code)"))
        self.assertLess(steps.index("DeleteUpdates()"), steps.index("if DeleteSettings then"))
        cleanup = SCRIPT.split("procedure DeleteUpdates()", 1)[1].split("\nend;", 1)[0]
        self.assertNotIn("DelTree", cleanup)
        for name in ("setup.exe", "facet-update-package.exe", "offer.json", "state.json", "checked", "pending", "state.tmp", "update.lock"):
            self.assertIn(f"DeleteFile(Dir + '\\{name}')", cleanup)

    def test_a_worker_in_another_session_can_still_block_removal(self):
        stop = SCRIPT.split("function StopUpdater()", 1)[1].split("\nend;", 1)[0]
        self.assertIn("Lock := Dir + '\\update.lock';", stop)
        self.assertIn("not FileExists(Lock) or DeleteFile(Lock)", stop)
        self.assertLess(stop.index("RunUpdater('cancel')"), stop.index("DeleteFile(Lock)"))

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
