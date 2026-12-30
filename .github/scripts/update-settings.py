"""Check the seeded settings and the one switch changed through Core IPC."""

import sys
import tomllib
from pathlib import Path


def check(text, seed, screenclip):
    expected = tomllib.loads(seed)
    actual = tomllib.loads(text)
    # This is the header of the seeded file. A string containing the same
    # characters (even in a multiline TOML value) isn't the user's comment.
    if text.lstrip("\r\n").splitlines()[:1] != ["# keep my custom update-test comment"]:
        raise ValueError("settings lost the literal update-test comment")
    expected["shortcuts"]["always_win_shift_s"] = screenclip
    for table, fields in expected.items():
        for key, value in fields.items():
            found = actual[table][key]
            if type(found) is not type(value) or found != value:
                raise ValueError(f"expected [{table}] {key} = {value!r}, got {found!r}")


if __name__ == "__main__":
    check(Path(sys.argv[1]).read_text(encoding="utf-8"), sys.stdin.read(), sys.argv[2] == "True")
