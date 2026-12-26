"""Safety checks on the installer source. Never launch Setup or the uninstaller."""

import unittest
from pathlib import Path


SCRIPT = Path(__file__).with_name("snip.iss").read_text(encoding="utf-8")


class InstallerTests(unittest.TestCase):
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
