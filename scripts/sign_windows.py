#!/usr/bin/env python3
"""Sign and verify a Windows binary using the build user's certificate store."""

import argparse
import base64
import ctypes
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
from uuid import uuid4

from package import write_checksum


PFX_SECRET = "DISKREVIEW_WINDOWS_SIGNING_PFX"
PASSWORD_SECRET = "DISKREVIEW_WINDOWS_SIGNING_PASSWORD"
PUBLISHER = "DISKREVIEW_WINDOWS_PUBLISHER_SHA256"
REQUIRE_SIGNING = "DISKREVIEW_REQUIRE_SIGNING"
TIMESTAMP_URL = "http://timestamp.digicert.com"


def find_signtool(environ):
    installed = shutil.which("signtool.exe", path=environ.get("PATH"))
    if installed:
        return installed
    programs = environ.get("ProgramFiles(x86)")
    if programs:
        sdk = Path(programs) / "Windows Kits" / "10" / "bin"
        matches = []
        for file in sdk.glob("*/x64/signtool.exe"):
            parts = file.parents[1].name.split(".")
            if all(part.isdecimal() for part in parts):
                matches.append((tuple(int(part) for part in parts), file))
        if matches:
            return str(max(matches)[1])
    raise ValueError("Windows SDK SignTool was not found.")


def windows_system_directory():
    """Resolve Windows' system directory without trusting environment variables."""
    if os.name != "nt":
        raise ValueError("Windows signing requires a Windows system directory.")
    get_directory = ctypes.WinDLL("kernel32", use_last_error=True).GetSystemDirectoryW
    get_directory.argtypes = (ctypes.c_wchar_p, ctypes.c_uint)
    get_directory.restype = ctypes.c_uint
    buffer = ctypes.create_unicode_buffer(32768)
    length = get_directory(buffer, len(buffer))
    if not 0 < length < len(buffer):
        raise OSError(ctypes.get_last_error(), "Could not resolve the Windows system directory.")
    return Path(buffer.value)


def sign(target, environ, *, signer=find_signtool, run=subprocess.run, system_directory=windows_system_directory):
    encoded = "".join(environ.get(PFX_SECRET, "").split())
    pin = environ.get(PUBLISHER, "").strip().lower()
    expected = environ.get(REQUIRE_SIGNING, "").strip().lower() in ("true", "1")
    if not encoded:
        if expected or pin:
            raise ValueError("Windows signing is required and the PFX secret is missing.")
        return False
    password = environ.get(PASSWORD_SECRET)
    if not password:
        raise ValueError("Windows signing is configured without the PFX password.")
    if not re.fullmatch(r"[0-9a-f]{64}", pin):
        raise ValueError("Configure the SHA-256 fingerprint of the expected signing certificate.")
    if not base64.b64decode(encoded, validate=True):
        raise ValueError("The Windows signing certificate is empty.")

    tool = signer(environ)
    child_env = {name: value for name, value in environ.items()
                 if name not in (PFX_SECRET, PASSWORD_SECRET)}
    child_env["DISKREVIEW_SIGNING_STORE"] = f"DiskReviewSigning{uuid4().hex}"
    shell = system_directory() / "WindowsPowerShell" / "v1.0" / "powershell.exe"
    store_command = [str(shell), "-NoProfile", "-NonInteractive", "-File",
                     str(Path(__file__).resolve().with_name("signing_store.ps1"))]

    def checked(arguments, message, **options):
        result = run(arguments, env=child_env, check=False, stderr=subprocess.DEVNULL, **options)
        if result.returncode != 0:
            raise ValueError(f"{message} (exit code {result.returncode}).")
        return result

    try:
        imported = checked(
            store_command, "Unable to import the signing certificate",
            input=json.dumps({"pfx": encoded, "password": password}).encode("ascii"),
            stdout=subprocess.PIPE,
        )
        certificate = json.loads(imported.stdout)
        thumbprint = certificate.get("thumbprint", "")
        if certificate.get("sha256", "").lower() != pin or not re.fullmatch(r"[A-Fa-f0-9]{40}", thumbprint):
            raise ValueError("The PFX certificate does not match the configured publisher.")
        with tempfile.TemporaryDirectory(prefix=".diskreview-sign-", dir=target.parent) as staging:
            signed = Path(staging) / target.name
            shutil.copyfile(target, signed)
            checked(
                [tool, "sign", "/fd", "SHA256", "/s", child_env["DISKREVIEW_SIGNING_STORE"],
                 "/sha1", thumbprint, "/tr", TIMESTAMP_URL, "/td", "SHA256", str(signed)],
                "Could not sign and timestamp the Windows binary", stdout=subprocess.DEVNULL,
            )
            checked(
                [tool, "verify", "/pa", "/tw", str(signed)],
                "Could not verify the timestamped Authenticode signature", stdout=subprocess.DEVNULL,
            )
            signed.replace(target)
    finally:
        child_env["DISKREVIEW_SIGNING_STORE_CLEANUP"] = "1"
        checked(store_command, "Could not remove the temporary signing key", stdout=subprocess.DEVNULL)
    print("Verified timestamped Authenticode signature.")
    return True


def sign_installer(output, environ, **options):
    installers = sorted(Path(output).glob("DiskReview-*-Windows-x64-Setup.exe"))
    if len(installers) != 1 or not installers[0].is_file():
        raise ValueError("Expected exactly one Windows x64 installer in the package directory.")
    installer = installers[0]
    if sign(installer, environ, **options):
        write_checksum(installer)
        return True
    marker = installer.with_name(installer.name.removesuffix("-Setup.exe") + "-UNSIGNED.txt")
    marker.write_text("This Windows installer has no Authenticode signature. In-app updates are disabled.\n", encoding="ascii")
    print("Windows signing is unconfigured. The installer is labeled unsigned.")
    return False


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dist", type=Path, nargs="?", help="directory containing the generated installer")
    parser.add_argument("--binary", type=Path, help="application binary to sign before packaging")
    args = parser.parse_args()
    if (args.dist is None) == (args.binary is None):
        parser.error("specify either dist or --binary")
    try:
        if args.binary is not None:
            sign(args.binary, os.environ)
        else:
            sign_installer(args.dist, os.environ)
    except (OSError, ValueError) as error:
        parser.exit(1, f"Windows signing failed. {error}\n")


if __name__ == "__main__":
    main()
