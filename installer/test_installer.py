"""Safety checks on the installer source. Never launch Setup or the uninstaller."""

import unittest
from pathlib import Path


SCRIPT = Path(__file__).with_name("snip.iss").read_text(encoding="utf-8")


class InstallerTests(unittest.TestCase):
    def test_missing_core_cannot_authorize_deleting_the_journal(self):
        cleanup = SCRIPT.split("function RunCleanup(", 1)[1].split("\nend;", 1)[0]
        # A missing file, a failed launch and a nonzero exit must all stop removal,
        # even with DeleteSettings checked or with no user to see the message.
        self.assertRegex(cleanup, r"Result := False;\s+if not FileExists\(Exe\) then\s+Exit;")
        self.assertIn("ewWaitUntilTerminated, Code) and (Code = 0)", cleanup)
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
