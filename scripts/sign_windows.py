#!/usr/bin/env python3
"""Optionally sign and verify the generated Windows installer."""

import argparse
import base64
import binascii
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from package import write_checksum


PFX_SECRET = "DISKREVIEW_WINDOWS_SIGNING_PFX"
PASSWORD_SECRET = "DISKREVIEW_WINDOWS_SIGNING_PASSWORD"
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


def sign_installer(output, environ, *, signer=find_signtool, run=subprocess.run):
    encoded = "".join(environ.get(PFX_SECRET, "").split())
    if not encoded:
        print("No Windows signing certificate configured. Installer remains unsigned.")
        return False

    password = environ.get(PASSWORD_SECRET)
    if not password:
        raise ValueError("Windows signing is configured without the PFX password.")
    try:
        certificate = base64.b64decode(encoded, validate=True)
    except (ValueError, binascii.Error):
        raise ValueError("The Windows signing certificate secret is not valid base64.") from None
    if not certificate:
        raise ValueError("The Windows signing certificate is empty.")

    installers = sorted(Path(output).glob("DiskReview-*-Windows-x64-Setup.exe"))
    if len(installers) != 1 or not installers[0].is_file():
        raise ValueError("Expected exactly one Windows x64 installer in the package directory.")
    installer = installers[0]
    tool = signer(environ)
    child_env = {name: value for name, value in environ.items()
                 if name not in (PFX_SECRET, PASSWORD_SECRET)}

    def signtool(arguments, failure):
        result = run([tool, *arguments], env=child_env, check=False,
                     stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        if result.returncode != 0:
            raise ValueError(f"{failure} (SignTool exit code {result.returncode}).")

    with tempfile.TemporaryDirectory(prefix="diskreview-certificate-") as secrets:
        pfx = Path(secrets) / "codesign.pfx"
        pfx.write_bytes(certificate)
        with tempfile.TemporaryDirectory(prefix=".diskreview-sign-", dir=installer.parent) as staging:
            signed = Path(staging) / installer.name
            shutil.copyfile(installer, signed)
            signtool(
                ["sign", "/fd", "SHA256", "/f", str(pfx), "/p", password,
                 "/tr", TIMESTAMP_URL, "/td", "SHA256", str(signed)],
                "Could not sign and timestamp the installer",
            )
            signtool(
                ["verify", "/pa", "/tw", str(signed)],
                "Could not verify the timestamped Authenticode signature",
            )
            signed.replace(installer)

    write_checksum(installer)
    print("Verified timestamped Authenticode signature for the Windows installer.")
    return True


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("dist", type=Path, help="directory containing the generated installer")
    args = parser.parse_args()
    try:
        sign_installer(args.dist, os.environ)
    except (OSError, ValueError) as error:
        parser.exit(1, f"Windows signing failed. {error}\n")


if __name__ == "__main__":
    main()
