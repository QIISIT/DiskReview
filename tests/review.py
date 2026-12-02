#!/usr/bin/env python3
"""Review controlled local files through the published binary on Linux or Windows."""

import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import time


def cache_entry():
    return (
        struct.pack("<Q4I", 0xFCFB6D1BA7725C30, 5, 1, 0, 0)
        + b"Kdemo cache entry"
        + struct.pack("<Q4I", 0xF4FA6F45970D41D8, 0, 0, 0, 0)
    )


def run(binary, args, environment):
    result = subprocess.run(
        [binary, "--scan-json", *args],
        env=environment, check=True, capture_output=True, encoding="utf-8", timeout=30,
    )
    return json.loads(result.stdout)


def set_windows_fixture_owner():
    import ctypes as ct
    from ctypes import wintypes as wt

    kernel = ct.WinDLL("kernel32", use_last_error=True)
    security = ct.WinDLL("advapi32", use_last_error=True)
    kernel.GetCurrentProcess.argtypes = []
    kernel.GetCurrentProcess.restype = wt.HANDLE
    kernel.CloseHandle.argtypes = [wt.HANDLE]
    security.OpenProcessToken.argtypes = [wt.HANDLE, wt.DWORD, ct.POINTER(wt.HANDLE)]
    security.GetTokenInformation.argtypes = [
        wt.HANDLE, ct.c_int, wt.LPVOID, wt.DWORD, ct.POINTER(wt.DWORD),
    ]
    security.SetTokenInformation.argtypes = [wt.HANDLE, ct.c_int, wt.LPVOID, wt.DWORD]
    query, adjust_default = 0x0008, 0x0080
    token_user, token_owner = 1, 4
    token = wt.HANDLE()
    if not security.OpenProcessToken(kernel.GetCurrentProcess(), query | adjust_default, ct.byref(token)):
        raise ct.WinError(ct.get_last_error())
    try:
        size = wt.DWORD()
        security.GetTokenInformation(token, token_user, None, 0, ct.byref(size))
        user = ct.create_string_buffer(size.value)
        if not security.GetTokenInformation(token, token_user, user, size.value, ct.byref(size)):
            raise ct.WinError(ct.get_last_error())
        # TOKEN_USER and TOKEN_OWNER both begin with the SID pointer.
        if not security.SetTokenInformation(token, token_owner, user, ct.sizeof(ct.c_void_p)):
            raise ct.WinError(ct.get_last_error())
    finally:
        kernel.CloseHandle(token)


def main():
    binary = str(Path(sys.argv[1]).resolve())
    if sys.platform == "win32":
        set_windows_fixture_owner()
    with tempfile.TemporaryDirectory(prefix="diskreview-") as tmp:
        tmp = Path(tmp).resolve()
        home = tmp / "home"
        root = home / ".cache" / "chromium" / "Default" / "Cache" / "Cache_Data"
        root.mkdir(parents=True)
        samples = {
            "IMG_0421.tmp": (b"\xff\xd8\xff\xe0photo", "protected"),
            "Семейное видео": (b"\x00\x00\x00\x14ftypqt  ", "protected"),
            "архив.tmp": (b"PK\x03\x04office archive", "protected"),
            "photo.xmp": (b"<xmpmeta>metadata</xmpmeta>", "protected"),
            "unknown.tmp": (b"\x00unknown or corrupted", "skipped"),
            "0000000000000001_0": (cache_entry(), "skipped"),
            "0000000000000002_0": (cache_entry()[:-20], "skipped"),
        }
        expected_hashes = {}
        old = time.time() - 42 * 86400
        for name, (payload, _) in samples.items():
            path = root / name
            path.write_bytes(payload)
            os.utime(path, (old, old))
            expected_hashes[name] = hashlib.sha256(payload).digest()

        environment = os.environ.copy()
        if sys.platform == "linux":
            environment.update(
                HOME=str(home), XDG_CACHE_HOME=str(home / ".cache"),
                XDG_STATE_HOME=str(tmp / "state"), XDG_CONFIG_HOME=str(tmp / "config"),
            )
        report = run(binary, ["--folder", str(root)], environment)
        statuses = {Path(row["path"]).name: row["status"] for row in report["rows"]}
        assert statuses == {name: status for name, (_, status) in samples.items()}, report
        assert report["sources_scanned"] == 1, report
        assert not report["notes"], report

        if sys.platform == "linux":
            code = root.parents[2] / "Profile 1" / "Code Cache" / "js" / "0000000000000003_0"
            code.parent.mkdir(parents=True)
            code.write_bytes(cache_entry())
            report = run(binary, [], environment)
            cache = {Path(row["path"]): row["rule"] for row in report["rows"] if row["status"] == "cache"}
            assert cache == {
                root / "0000000000000001_0": "chromium-simple-entry@3",
                code: "chromium-simple-entry@3",
            }, report
            assert code.read_bytes() == cache_entry()
            assert not (tmp / "state").exists()

        actual_hashes = {path.name: hashlib.sha256(path.read_bytes()).digest() for path in root.iterdir()}
        assert actual_hashes == expected_hashes
    print("Folder review preserves fixture contents. Personal and unknown files are protected or skipped.")


if __name__ == "__main__":
    main()
