"""Exercise the old and new Linux installers against a disposable profile."""
import hashlib
import os
from pathlib import Path, PurePosixPath
import sqlite3
import subprocess
import sys
import tarfile
import tempfile


def extract(archive, directory):
    directory.mkdir()
    with tarfile.open(archive) as bundle:
        for member in bundle.getmembers():
            parts = PurePosixPath(member.name).parts
            assert member.isfile() and len(parts) == 2 and parts[0] == "DiskReview"
            assert parts[1] not in {".", ".."}
        bundle.extractall(directory)
    return directory / "DiskReview"


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def run_installer(package, env, *args, success=True):
    result = subprocess.run(
        ["/bin/sh", package / "install.sh", "--no-deps", *args],
        env=env, capture_output=True, text=True, check=False,
    )
    assert (result.returncode == 0) == success, (result.stdout, result.stderr)


def main():
    with tempfile.TemporaryDirectory(prefix="diskreview-upgrade-") as directory:
        root = Path(directory)
        old = extract(sys.argv[1], root / "old")
        new = extract(sys.argv[2], root / "new")
        profile = root / "state" / "DiskReview"
        profile.mkdir(parents=True)
        database = profile / "review.sqlite3"
        with sqlite3.connect(database) as connection:
            connection.executescript("""
                CREATE TABLE preferences (key TEXT PRIMARY KEY, value TEXT);
                INSERT INTO preferences VALUES ('theme', 'light');
                CREATE TABLE exclusions (path TEXT PRIMARY KEY);
                INSERT INTO exclusions VALUES ('/example/exclusion');
                CREATE TABLE cleanup_log (id INTEGER PRIMARY KEY, path TEXT);
                INSERT INTO cleanup_log VALUES (1, '/example/journal');
            """)
        before = digest(database)
        data = root / "profile data"
        env = dict(os.environ, XDG_DATA_HOME=str(data), XDG_STATE_HOME=str(root / "state"))

        run_installer(old, env)
        installed = data / "DiskReview"
        (installed / "user.txt").write_text("keep", encoding="utf-8")
        initial = {file.name: digest(file) for file in installed.iterdir() if file.is_file()}

        mock = root / "mock"
        mock.mkdir()
        move = mock / "mv"
        move.write_text(
            '#!/bin/sh\ncase "${3:-}" in */app/diskreview) exit 1;; esac\nexec /usr/bin/mv "$@"\n',
            encoding="utf-8",
        )
        move.chmod(0o755)
        failure_env = dict(env, PATH=str(mock) + os.pathsep + env["PATH"])
        run_installer(new, failure_env, success=False)
        assert all(digest(installed / name) == sha for name, sha in initial.items())

        old_hash = digest(installed / "diskreview")
        run_installer(new, env, "--expect-sha256", old_hash)
        expected = digest(new / "diskreview")
        assert expected != old_hash
        assert digest(installed / "diskreview") == expected
        assert (installed / "user.txt").read_text(encoding="utf-8") == "keep"
        assert digest(database) == before
        assert (data / "applications/io.github.qiisit.DiskReview.desktop").is_file()
        run_installer(new, env, "--expect-sha256", old_hash, success=False)

        (old / "user.txt").write_text("keep", encoding="utf-8")
        run_installer(new, env, "--portable-update", old, "--expect-sha256", old_hash)
        assert digest(old / "diskreview") == expected
        assert (old / "user.txt").read_text(encoding="utf-8") == "keep"
        assert not (old / ".diskreview-install").exists()
    print("Linux upgrade, rollback, portable replacement and profile preservation verified.")


if __name__ == "__main__":
    main()
