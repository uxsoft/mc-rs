#!/usr/bin/env python3
"""Run the SSH helper directly, with slow or failing system calls injected."""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

SOURCE = (Path(__file__).resolve().parents[1] / "src/vfs/remote/helper.py").read_text()


class Helper:
    def __init__(self, inject=""):
        self.process = subprocess.Popen([sys.executable, "-u", "-c", inject + "\n" + SOURCE],
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE)

    def send(self, request, data=b""):
        self.process.stdin.write(json.dumps(request).encode() + b"\n" + data)
        self.process.stdin.flush()

    def receive(self):
        return json.loads(self.process.stdout.readline())

    def call(self, op, path, **values):
        self.send(dict(op=op, path=str(path), **values))
        return self.receive()

    def close(self):
        self.process.stdin.close()
        self.process.wait(timeout=5)
        self.process.stdout.close()


class HelperTests(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def helper(self, inject=""):
        helper = Helper(inject)
        self.addCleanup(helper.close)
        return helper

    def test_one_process_serves_many_operations_and_survives_errors(self):
        helper = self.helper()
        self.assertIsNone(helper.call("ping", ""))
        self.assertTrue(helper.call("metadata", self.root / "missing", follow=False)["missing"])
        self.assertIsNone(helper.call("mkdir", self.root / "made"))
        self.assertEqual(helper.call("metadata", self.root / "made", follow=False)["kind"], "directory")

    def test_listing_skips_entries_deleted_meanwhile(self):
        for name in ["gone", "kept"]:
            (self.root / name).touch()
        helper = self.helper("""
import contextlib, os
scan = os.scandir
@contextlib.contextmanager
def racing(path):
    with scan(path) as listing:
        entries = list(listing)
    os.unlink(os.path.join(path, "gone"))
    yield entries
os.scandir = racing
""")
        self.assertEqual(helper.call("list_stream", self.root)["name"], "kept")
        self.assertIsNone(helper.receive())

    def test_slow_flush_reports_in_and_a_missing_mode_follows_the_umask(self):
        helper = self.helper("import os, time\nos.fsync = lambda fd: time.sleep(3.5)")
        target = self.root / "target"
        helper.call("write", target, overwrite=False)
        helper.send({"write": 4}, b"data")
        self.assertIsNone(helper.receive())
        helper.send({"commit": True, "size": 4, "mode": None, "modified": None})
        self.assertEqual(helper.receive(), {"wait": True})
        self.assertIsNone(helper.receive())
        (self.root / "ordinary").touch()
        self.assertEqual(target.read_bytes(), b"data")
        self.assertEqual(target.stat().st_mode, (self.root / "ordinary").stat().st_mode)


if __name__ == "__main__":
    unittest.main()
