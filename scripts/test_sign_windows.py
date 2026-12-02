import base64
import hashlib
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest

from sign_windows import PASSWORD_SECRET, PFX_SECRET, sign_installer


class SignWindowsTests(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.dist = Path(directory.name)
        self.installer = self.dist / "DiskReview-0.1.8-Windows-x64-Setup.exe"
        self.sidecar = self.installer.with_suffix(".exe.sha256")
        self.installer.write_bytes(b"unsigned")
        self.sidecar.write_text("old checksum")
        self.env = {
            PFX_SECRET: base64.b64encode(b"fake PFX").decode(),
            PASSWORD_SECRET: "test password",
        }

    def test_missing_certificate_skips_without_touching_artifacts(self):
        def unexpected(*_args, **_kwargs):
            self.fail("SignTool should not be invoked")
        self.assertFalse(sign_installer(self.dist, {}, signer=unexpected, run=unexpected))
        self.assertEqual(self.installer.read_bytes(), b"unsigned")
        self.assertEqual(self.sidecar.read_text(), "old checksum")

    def test_signs_verifies_and_updates_the_published_checksum(self):
        calls = []
        pfx_files = []

        def run(command, **kwargs):
            self.assertNotIn(PFX_SECRET, kwargs["env"])
            self.assertNotIn(PASSWORD_SECRET, kwargs["env"])
            calls.append(command[1])
            staged = Path(command[-1])
            if command[1] == "sign":
                pfx = Path(command[command.index("/f") + 1])
                pfx_files.append(pfx)
                self.assertEqual(pfx.read_bytes(), b"fake PFX")
                self.assertNotIn(self.dist, pfx.parents)
                self.assertEqual(command[command.index("/td") + 1], "SHA256")
                staged.write_bytes(b"signed")
            else:
                self.assertIn("/pa", command)
                self.assertIn("/tw", command)
                self.assertEqual(staged.read_bytes(), b"signed")
            return subprocess.CompletedProcess(command, 0)

        self.assertTrue(sign_installer(self.dist, self.env, signer=lambda _: "signtool", run=run))
        self.assertEqual(calls, ["sign", "verify"])
        self.assertTrue(all(not pfx.exists() for pfx in pfx_files))
        self.assertEqual(self.installer.read_bytes(), b"signed")
        self.assertEqual(
            self.sidecar.read_text(),
            f"{hashlib.sha256(b'signed').hexdigest()}  {self.installer.name}\n",
        )

    def test_verification_failure_preserves_unsigned_output_and_checksum(self):
        def run(command, **_kwargs):
            Path(command[-1]).write_bytes(b"invalid")
            return subprocess.CompletedProcess(command, 2 if command[1] == "verify" else 0)

        with self.assertRaisesRegex(ValueError, "Could not verify"):
            sign_installer(self.dist, self.env, signer=lambda _: "signtool", run=run)
        self.assertEqual(self.installer.read_bytes(), b"unsigned")
        self.assertEqual(self.sidecar.read_text(), "old checksum")

    def test_configured_certificate_requires_a_password(self):
        with self.assertRaisesRegex(ValueError, "without the PFX password"):
            sign_installer(self.dist, {PFX_SECRET: self.env[PFX_SECRET]})
