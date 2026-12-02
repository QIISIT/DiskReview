#!/usr/bin/env python3
"""Build and package the desktop application for the host or a Rust target."""

import argparse
import hashlib
import json
from pathlib import Path
import os
import platform
import shutil
import subprocess
import tarfile
import zipfile


ROOT = Path(__file__).resolve().parent.parent
BINARY = "diskreview"
ICON_LICENSE = ROOT / "crates/diskreview-desktop/ui/icons/LICENSE-Lucide.txt"
APP_LICENSE = ROOT / "LICENSE"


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
            (ROOT / "packaging/linux/install.sh", "install.sh", 0o755),
            (ROOT / "packaging/linux/uninstall.sh", "uninstall.sh", 0o755),
            (ROOT / "packaging/linux/README.txt", "README.txt", 0o644),
            (ROOT / "packaging/linux/INSTALL.md", "INSTALL.md", 0o644),
            (ROOT / "packaging/linux/DiskReview.svg", "DiskReview.svg", 0o644),
            (APP_LICENSE, "LICENSE.txt", 0o644),
            (ICON_LICENSE, "LICENSE-Lucide.txt", 0o644),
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


def nsis_compiler(explicit):
    if explicit:
        return explicit
    compiler = shutil.which("makensis")
    if compiler:
        return compiler
    if os.name == "nt":
        programs = os.environ.get("ProgramFiles(x86)")
        if programs:
            candidate = Path(programs) / "NSIS" / "makensis.exe"
            if candidate.is_file():
                return str(candidate)
    raise SystemExit("NSIS makensis was not found. Use --makensis to specify its path.")


def verify_pe(binary):
    with binary.open("rb") as data:
        assert data.read(2) == b"MZ", f"Windows PE header missing in {binary}"


def windows_packages(binary, directory, prefix, app_version, compiler):
    verify_pe(binary)
    portable = directory / f"{prefix}-portable.zip"
    files = [
        (binary, "DiskReview.exe"),
        (ROOT / "packaging/windows/README.txt", "README.txt"),
        (APP_LICENSE, "LICENSE.txt"),
        (ICON_LICENSE, "LICENSE-Lucide.txt"),
    ]
    with zipfile.ZipFile(portable, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=6) as archive:
        for source, name in files:
            archive.write(source, f"DiskReview/{name}")
    with zipfile.ZipFile(portable, "r") as archive:
        assert archive.namelist() == [f"DiskReview/{name}" for _, name in files]
        assert archive.testzip() is None
    setup = directory / f"{prefix}-Setup.exe"
    option = "/" if os.name == "nt" else "-"
    subprocess.run(
        [compiler, f"{option}DAPP_SETUP={setup.resolve()}", f"{option}DAPP_FILE={binary.resolve()}",
         f"{option}DICON_LICENSE={ICON_LICENSE}", f"{option}DAPP_LICENSE={APP_LICENSE}",
         f"{option}DAPP_VERSION={app_version}",
         str(ROOT / "packaging/windows/setup.nsi")],
        cwd=ROOT, check=True,
    )
    verify_pe(setup)
    return [portable, setup]


def write_checksum(path):
    digest = hashlib.sha256()
    with path.open("rb") as data:
        for chunk in iter(lambda: data.read(1024 * 1024), b""):
            digest.update(chunk)
    path.with_name(path.name + ".sha256").write_text(f"{digest.hexdigest()}  {path.name}\n", encoding="ascii")
    print(path)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", help="Rust target triple, defaults to the host")
    parser.add_argument("--output", type=Path, default=ROOT / "dist")
    parser.add_argument("--makensis", help="path to the NSIS compiler")
    parser.add_argument("--no-build", action="store_true", help="package an existing release build")
    parser.add_argument("--deb", action="store_true", help="also build the glibc 2.28 Debian package")
    parser.add_argument("--appimage-runtime", type=Path, help="pinned x86-64 AppImage type-2 runtime")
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
        environment = os.environ.copy()
        if system == "Windows" and (args.target or "").endswith("-msvc"):
            flag = "-Ctarget-feature=+crt-static"
            flags = environment.get("RUSTFLAGS", "")
            if flag not in flags.split():
                environment["RUSTFLAGS"] = f"{flags} {flag}".strip()
        subprocess.run(
            ["cargo", "build", "--release", "--locked", *target_arg],
            cwd=ROOT, env=environment, check=True,
        )
    if args.target:
        build_dir /= args.target
    binary = build_dir / "release" / (BINARY + (".exe" if system == "Windows" else ""))
    if not binary.is_file():
        parser.error(f"release build missing: {binary}")

    args.output.mkdir(parents=True, exist_ok=True)
    prefix = f"DiskReview-{app_version}-{system}-x64"
    if system == "Windows":
        packages = windows_packages(binary, args.output, prefix, app_version, nsis_compiler(args.makensis))
    else:
        path = args.output / f"{prefix}-portable.tar.gz"
        linux_portable(binary, path)
        packages = [path]
        if args.deb or args.appimage_runtime:
            import linux_packages
            required = linux_packages.maximum_glibc(binary)
            if required > (2, 28):
                parser.error("binary needs glibc " + ".".join(map(str, required)) + "; build on Debian 10")
            if args.deb:
                packages.append(linux_packages.deb(binary, args.output, app_version))
            if args.appimage_runtime:
                packages.append(linux_packages.appimage(binary, args.output, app_version, args.appimage_runtime))
    for path in packages:
        write_checksum(path)


if __name__ == "__main__":
    main()
