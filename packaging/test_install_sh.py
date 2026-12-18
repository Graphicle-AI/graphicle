#!/usr/bin/env python3
"""Tests for the POSIX release installer."""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path


ROOT = Path(__file__).resolve().parent.parent
INSTALLER = Path(os.environ.get("GRAPHICLE_INSTALL_SCRIPT", ROOT / "install.sh"))


@unittest.skipIf(os.name == "nt", "install.sh is for macOS and Linux")
class VersionValidation(unittest.TestCase):
    def test_malformed_versions_are_rejected_before_download(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            curl = folder / "curl"
            curl.write_text("#!/bin/sh\nexit 99\n", encoding="utf-8")
            curl.chmod(0o755)
            env = {
                **os.environ,
                "PATH": f"{folder}{os.pathsep}{os.environ.get('PATH', '')}",
                "GRAPHICLE_BIN_DIR": str(folder / "bin"),
                "GRAPHICLE_BASE_URL": "https://invalid.example/releases",
            }
            for version in ("1.2x.3", "1.2.3junk", "1.2.3/extra"):
                with self.subTest(version=version):
                    result = subprocess.run(
                        [str(INSTALLER), "--version", version],
                        env=env,
                        capture_output=True,
                        text=True,
                    )
                    self.assertEqual(result.returncode, 1)
                    self.assertIn("is not a release version", result.stderr)
                    self.assertNotIn("downloading Graphicle", result.stderr)


if __name__ == "__main__":
    unittest.main()
