"""Regenerate the test-only fixtures. Pass the minisign binary and a scratch folder."""

import hashlib
from pathlib import Path
import subprocess
import sys
import tempfile


def generate(minisign, scratch):
    fixtures = Path(__file__).parent
    with tempfile.TemporaryDirectory(dir=scratch) as work:
        key = Path(work) / "throwaway.key"
        public = Path(work) / "throwaway.pub"
        subprocess.run([minisign, "-G", "-W", "-s", key, "-p", public], check=True)
        (fixtures / "test.pub").write_bytes(public.read_bytes())
        digest = hashlib.sha256(b"test installer").hexdigest()
        for prefix, marker in [("valid", " "), ("binary", "*"), ("path", " ../")]:
            sums = Path(work) / "SHA256SUMS.txt"
            sums.write_bytes(f"{digest} {marker}facet-setup-1.2.3.exe\n".encode())
            sig = Path(work) / (prefix + ".minisig")
            subprocess.run(
                [minisign, "-S", "-s", key, "-t", "facet v1.2.3", "-m", sums, "-x", sig],
                check=True,
            )
            (fixtures / sig.name).write_bytes(sig.read_bytes())


if __name__ == "__main__":
    generate(*sys.argv[1:])
