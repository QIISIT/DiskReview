"""Render an existing source revision in a native Windows or Linux window."""
import argparse
import os
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile
import zlib

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
PAGES = {"overview", "cleanup", "registry", "startup-services", "programs", "disk-map", "privacy", "history"}


def write_png(raw):
    data = raw.read_bytes()
    width, height = struct.unpack("<II", data[:8])
    pixels = data[8:]
    if width < 750 or height < 550 or len(pixels) != 4 * width * height:
        raise ValueError(f"Invalid rendering dimensions in {raw}")
    # The software renderer stores display RGB in an opaque native surface.
    # Its fourth byte is unused on some platforms, including X11 and Windows.
    rgb = bytearray(width * height * 3)
    for channel in range(3):
        rgb[channel::3] = pixels[channel::4]
    stride = width * 3
    rows = b"".join(b"\x00" + rgb[i:i + stride] for i in range(0, len(rgb), stride))

    def chunk(tag, value):
        return struct.pack(">I", len(value)) + tag + value + struct.pack(">I", zlib.crc32(tag + value))

    raw.with_suffix(".png").write_bytes(
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">2I5B", width, height, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(rows, 9))
        + chunk(b"IEND", b"")
    )
    raw.unlink()


def capture(revision, stage, out):
    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(ignore_cleanup_errors=True) as temp:
        work = Path(temp)
        archive = work / "source.zip"
        subprocess.run(["git", "archive", "--format=zip", "-o", archive, revision], cwd=ROOT, check=True)
        shutil.unpack_archive(archive, work)
        source = work / "crates/diskreview-desktop/src"
        main = source / "main.rs"
        text = main.read_text(encoding="utf-8")
        anchor = "    slint::run_event_loop_until_quit()?;"
        assert text.count(anchor) == 1
        text = text.replace(anchor, "    let _capture = ui_capture::start(&app)?;\n" + anchor)
        main.write_text(text + "\nmod ui_capture;\n", encoding="utf-8")
        shutil.copyfile(HERE / "capture.rs", source / "ui_capture.rs")
        env = {**os.environ, "DISKREVIEW_CAPTURE_OUTPUT": str(out), "DISKREVIEW_CAPTURE_STAGE": stage,
               "SLINT_BACKEND": "winit-software", "CARGO_TARGET_DIR": os.environ.get("CARGO_TARGET_DIR", str(ROOT / "target"))}
        subprocess.run(["cargo", "build", "--locked", "--bin", "diskreview"],
                       cwd=work, env=env, check=True, timeout=2100)
        exe = Path(env["CARGO_TARGET_DIR"]) / "debug" / ("diskreview.exe" if os.name == "nt" else "diskreview")
        subprocess.run([exe], cwd=out, env=env, check=True, timeout=120)
    renders = list(out.glob("*.rgba"))
    if {file.stem for file in renders} != PAGES:
        raise ValueError("Missing section screenshots")
    for raw in renders:
        write_png(raw)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("revision")
    parser.add_argument("stage", choices=["before", "after"])
    parser.add_argument("out", type=Path)
    args = parser.parse_args()
    capture(args.revision, args.stage, args.out.resolve())
