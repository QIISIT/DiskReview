import base64
import hashlib
import json
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest

from sign_windows import PASSWORD_SECRET, PFX_SECRET, PUBLISHER, REQUIRE_SIGNING, sign_installer


class SignWindowsTests(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.dist = Path(directory.name)
        self.installer = self.dist / "DiskReview-0.1.9-Windows-x64-Setup.exe"
        self.marker = self.dist / "DiskReview-0.1.9-Windows-x64-UNSIGNED.txt"
        self.sidecar = self.installer.with_suffix(".exe.sha256")
        self.installer.write_bytes(b"unsigned")
        self.sidecar.write_text("old checksum")
        self.system_directory = self.dist / "actual-system"
        self.env = {
            "SystemRoot": str(self.dist / "untrusted-root"),
            PFX_SECRET: base64.b64encode(b"fake PFX").decode(),
            PASSWORD_SECRET: "test password",
            PUBLISHER: "ab" * 32,
        }

    def test_missing_certificate_labels_unsigned_installer(self):
        def unexpected(*_args, **_kwargs):
            self.fail("signing should not be invoked")
        self.assertFalse(sign_installer(self.dist, {}, signer=unexpected, run=unexpected))
        self.assertTrue(self.marker.is_file())
        self.assertEqual(self.installer.read_bytes(), b"unsigned")
        self.assertEqual(self.sidecar.read_text(), "old checksum")

    def fake_signer(self, *, fail_verify=False, wrong_publisher=False):
        calls = []

        def run(command, **kwargs):
            self.assertNotIn(PFX_SECRET, kwargs["env"])
            self.assertNotIn(PASSWORD_SECRET, kwargs["env"])
            self.assertNotIn(self.env[PASSWORD_SECRET], command)
            self.assertNotIn("/p", command)
            if command[0] != "signtool":
                self.assertEqual(Path(command[0]), self.system_directory / "WindowsPowerShell" / "v1.0" / "powershell.exe")
                if kwargs["env"].get("DISKREVIEW_SIGNING_STORE_CLEANUP"):
                    calls.append("cleanup")
                else:
                    calls.append("import")
                    data = json.loads(kwargs["input"])
                    self.assertEqual(data["password"], self.env[PASSWORD_SECRET])
                    self.assertEqual(data["pfx"], self.env[PFX_SECRET])
                    return subprocess.CompletedProcess(command, 0, json.dumps({
                        "sha256": "cd" * 32 if wrong_publisher else self.env[PUBLISHER],
                        "thumbprint": "01" * 20,
                    }).encode("ascii"))
            elif command[1] == "sign":
                calls.append("sign")
                self.assertEqual(command[command.index("/td") + 1], "SHA256")
                self.assertIn("/s", command)
                Path(command[-1]).write_bytes(b"signed")
            else:
                calls.append("verify")
                self.assertIn("/pa", command)
                self.assertIn("/tw", command)
                self.assertEqual(Path(command[-1]).read_bytes(), b"signed")
                if fail_verify:
                    return subprocess.CompletedProcess(command, 2)
            return subprocess.CompletedProcess(command, 0)

        return run, calls

    def test_signs_verifies_updates_checksum_and_cleans_private_store(self):
        run, calls = self.fake_signer()
        self.assertTrue(sign_installer(self.dist, self.env, signer=lambda _: "signtool", run=run, system_directory=lambda: self.system_directory))
        self.assertEqual(calls, ["import", "sign", "verify", "cleanup"])
        self.assertFalse(self.marker.exists())
        self.assertEqual(self.installer.read_bytes(), b"signed")
        self.assertEqual(
            self.sidecar.read_text(),
            f"{hashlib.sha256(b'signed').hexdigest()}  {self.installer.name}\n",
        )

    def test_bad_signature_and_wrong_publisher_preserve_unsigned_output(self):
        for opts, reason, expected in [
            ({"fail_verify": True}, "Could not verify", ["import", "sign", "verify", "cleanup"]),
            ({"wrong_publisher": True}, "does not match", ["import", "cleanup"]),
        ]:
            with self.subTest(reason=reason):
                run, calls = self.fake_signer(**opts)
                with self.assertRaisesRegex(ValueError, reason):
                    sign_installer(self.dist, self.env, signer=lambda _: "signtool", run=run, system_directory=lambda: self.system_directory)
                self.assertEqual(calls, expected)
                self.assertEqual(self.installer.read_bytes(), b"unsigned")
                self.assertEqual(self.sidecar.read_text(), "old checksum")

    def test_required_signing_refuses_a_missing_certificate(self):
        with self.assertRaisesRegex(ValueError, "PFX secret is missing"):
            sign_installer(self.dist, {REQUIRE_SIGNING: "1"})
        self.assertFalse(self.marker.exists())

    def test_configured_certificate_requires_a_password(self):
        with self.assertRaisesRegex(ValueError, "without the PFX password"):
            sign_installer(self.dist, {PFX_SECRET: self.env[PFX_SECRET]})
