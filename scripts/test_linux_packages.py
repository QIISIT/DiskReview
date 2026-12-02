from pathlib import Path
import subprocess
import tempfile
import unittest
from linux_packages import APP_ID, appimage, deb


class LinuxPackages(unittest.TestCase):
    def test_deb_ownership_and_layout(self):
        with tempfile.TemporaryDirectory() as temp:
            stage = Path(temp)
            binary = stage / "diskreview"
            binary.write_bytes(b"fixture")
            package = deb(binary, stage, "1.0.0")
            listing = subprocess.check_output(["dpkg-deb", "-c", str(package)], text=True)
            self.assertIn("root/root", listing)
            self.assertIn("./usr/bin/diskreview", listing)
            self.assertIn(APP_ID + ".desktop", listing)
            self.assertIn(APP_ID + ".svg", listing)
            self.assertNotIn("autostart/", listing)
            with self.assertRaisesRegex(ValueError, "checksum"):
                appimage(binary, stage, "1.0.0", binary)
