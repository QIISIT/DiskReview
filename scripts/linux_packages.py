"""Linux package layouts and ABI check for the distributable x86-64 binary."""

from pathlib import Path
import hashlib
import os
import re
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parent.parent
LINUX = ROOT / "packaging/linux"
APP_ID = "io.github.qiisit.DiskReview"
RUNTIME_SHA256 = "2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d"
DEPENDS = ("libc6 (>= 2.28), libgcc1 | libgcc-s1, libstdc++6, libfontconfig1, "
           "libx11-6, libxcb1, libxkbcommon0, libxkbcommon-x11-0, libxcursor1, "
           "libxi6, libxrandr2, libwayland-client0, libwayland-cursor0, "
           "libglib2.0-bin, gvfs, xdg-utils, curl")


def maximum_glibc(binary):
    output = subprocess.check_output(["readelf", "--version-info", str(binary)],
                                     env=dict(os.environ, LC_ALL="C"), text=True)
    versions = re.findall(r"\bName: GLIBC_([0-9]+(?:\.[0-9]+)+)", output)
    if not versions:
        raise ValueError("expected a dynamically linked glibc executable")
    return max(tuple(map(int, version.split("."))) for version in versions)


def payload(directory, binary):
    for src, dest, mode in [
        (binary, "usr/bin/diskreview", 0o755),
        (LINUX / (APP_ID + ".desktop"), "usr/share/applications/" + APP_ID + ".desktop", 0o644),
        (LINUX / "DiskReview.svg", "usr/share/icons/hicolor/scalable/apps/" + APP_ID + ".svg", 0o644),
        (ROOT / "LICENSE", "usr/share/doc/diskreview/copyright", 0o644),
        (ROOT / "crates/diskreview-desktop/ui/icons/LICENSE-Lucide.txt", "usr/share/doc/diskreview/LICENSE-Lucide", 0o644),
    ]:
        path = directory / dest
        path.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, path)
        path.chmod(mode)


def deb(binary, directory, version):
    output = directory / ("diskreview_" + version + "_amd64.deb")
    with tempfile.TemporaryDirectory() as temp:
        stage = Path(temp)
        stage.chmod(0o755)
        payload(stage, binary)
        metadata = stage / "DEBIAN"
        metadata.mkdir()
        (metadata / "control").write_text(
            "Package: diskreview\nVersion: " + version + "\nArchitecture: amd64\n"
            "Section: utils\nPriority: optional\nMaintainer: QIISIT <167737985+QIISIT@users.noreply.github.com>\n"
            "Homepage: https://github.com/QIISIT/DiskReview\nDepends: " + DEPENDS +
            "\nDescription: Review disk usage and safely clean selected files\n"
            " Desktop application with a review plan, Trash integration and operation history.\n",
            encoding="utf-8")
        subprocess.run(["dpkg-deb", "--root-owner-group", "-Zxz", "--build", str(stage), str(output)], check=True)
    return output


def appimage(binary, directory, version, runtime):
    if hashlib.sha256(runtime.read_bytes()).hexdigest() != RUNTIME_SHA256:
        raise ValueError("AppImage runtime checksum mismatch")
    output = directory / ("DiskReview-" + version + "-Linux-x64.AppImage")
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp) / "AppDir"
        root.mkdir()
        payload(root, binary)
        desktop = root / "usr/share/applications" / (APP_ID + ".desktop")
        with desktop.open("a", encoding="utf-8") as entry:
            entry.write("X-AppImage-Version=" + version + "\n")
        (root / "AppRun").symlink_to("usr/bin/diskreview")
        (root / (APP_ID + ".desktop")).symlink_to("usr/share/applications/" + APP_ID + ".desktop")
        (root / (APP_ID + ".svg")).symlink_to("usr/share/icons/hicolor/scalable/apps/" + APP_ID + ".svg")
        (root / ".DirIcon").symlink_to(APP_ID + ".svg")
        image = Path(temp) / "payload"
        subprocess.run(["mksquashfs", str(root), str(image), "-all-root", "-noappend", "-comp", "gzip"], check=True)
        with output.open("wb") as stream:
            for part in (runtime, image):
                with part.open("rb") as source:
                    shutil.copyfileobj(source, stream)
        output.chmod(0o755)
    return output
