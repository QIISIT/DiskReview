#!/usr/bin/env python3
"""Build and package the desktop application for the host or a Rust target."""

import argparse
import hashlib
import json
from pathlib import Path
import platform
import shutil
import subprocess
import tarfile


ROOT = Path(__file__).resolve().parent.parent
BINARY = "diskreview"


def version():
    metadata = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--no-deps", "--locked"],
        cwd=ROOT, check=True, capture_output=True, encoding="utf-8",
    )
    result = json.loads(metadata.stdout)
    package = next(p for p in result["packages"] if p["name"] == "diskreview-desktop")
    return package["version"], Path(result["target_directory"])


def linux_portable(binary, path):
    with tarfile.open(path, "w:gz") as tar:
        files = [
            (binary, "diskreview", 0o755),
            (ROOT / "packaging/linux/start.sh", "start.sh", 0o755),
            (ROOT / "packaging/linux/README.txt", "README.txt", 0o644),
            (ROOT / "crates/diskreview-desktop/ui/icons/LICENSE-Lucide.txt", "LICENSE-Lucide.txt", 0o644),
        ]
        for source, name, mode in files:
            entry = tar.gettarinfo(source, f"DiskReview/{name}")
            entry.mode, entry.uid, entry.gid, entry.uname, entry.gname = mode, 0, 0, "", ""
            with source.open("rb") as data:
                tar.addfile(entry, data)
    with tarfile.open(path, "r:gz") as tar:
        assert [(item.name, item.mode) for item in tar.getmembers()] == [
            (f"DiskReview/{name}", mode) for _, name, mode in files
        ]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", help="Rust target triple, defaults to the host")
    parser.add_argument("--output", type=Path, default=ROOT / "dist")
    parser.add_argument("--no-build", action="store_true", help="package an existing release build")
    args = parser.parse_args()
    if args.target:
        system = "Windows" if "-windows-" in args.target else "Linux" if "-linux-" in args.target else None
        x64 = args.target.startswith("x86_64-")
    else:
        system, x64 = platform.system(), platform.machine().lower() in {"x86_64", "amd64"}
    if not x64 or system not in {"Linux", "Windows"}:
        parser.error("supported packages are Linux x64 and Windows x64")

    app_version, build_dir = version()
    target_arg = ["--target", args.target] if args.target else []
    if not args.no_build:
        subprocess.run(["cargo", "build", "--release", "--locked", *target_arg], cwd=ROOT, check=True)
    if args.target:
        build_dir /= args.target
    binary = build_dir / "release" / (BINARY + (".exe" if system == "Windows" else ""))
    if not binary.is_file():
        parser.error(f"release build missing: {binary}")

    args.output.mkdir(parents=True, exist_ok=True)
    prefix = f"DiskReview-{app_version}-{system}-x64"
    if system == "Windows":
        path = args.output / f"{prefix}.exe"
        with binary.open("rb") as data:
            assert data.read(2) == b"MZ", "Windows PE header missing"
        shutil.copyfile(binary, path)
    else:
        path = args.output / f"{prefix}-portable.tar.gz"
        linux_portable(binary, path)

    with path.open("rb") as data:
        digest = hashlib.file_digest(data, "sha256").hexdigest()
    path.with_name(path.name + ".sha256").write_text(f"{digest}  {path.name}\n", encoding="ascii")
    print(path)


if __name__ == "__main__":
    main()
