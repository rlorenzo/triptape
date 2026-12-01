#!/usr/bin/env python3
"""Tests for upscale-photos.py: python3 scripts/test_upscale_photos.py
check, the page generator and apply's dry run need no Upscayl."""
import importlib.util
import json
import os
import shutil
import subprocess
import tempfile
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
spec = importlib.util.spec_from_file_location(
    "upscale_photos", os.path.join(HERE, "upscale-photos.py"))
up = importlib.util.module_from_spec(spec)
spec.loader.exec_module(up)

HAVE_FFMPEG = shutil.which("ffmpeg") is not None


def make_jpeg(path, w, h):
    subprocess.run(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i",
                    f"color=c=gray:s={w}x{h}", "-frames:v", "1", path],
                   check=True)


@unittest.skipUnless(HAVE_FFMPEG, "ffmpeg not installed")
class CheckTests(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        make_jpeg(os.path.join(self.d, "small.jpg"), 800, 600)
        make_jpeg(os.path.join(self.d, "big.jpg"), 3000, 2000)
        self.book = os.path.join(self.d, "book.json")
        with open(self.book, "w") as f:
            json.dump({"pages": [{"photos": [{"file": "small.jpg"}, {"file": "big.jpg"},
                                              {"file": "small.jpg"}]}],
                       "cover": "cover.jpg"}, f)

    def tearDown(self):
        shutil.rmtree(self.d)

    def test_size(self):
        self.assertEqual(up.image_size(os.path.join(self.d, "small.jpg")),
                         (800, 600))

    def test_book_files_dedup(self):
        self.assertEqual(up.book_files(self.book),
                         ["small.jpg", "big.jpg", "small.jpg"])
        self.assertEqual(up.image_size(os.path.join(self.d, "big.jpg")),
                         (3000, 2000))

    def test_check_exit_codes(self):
        self.assertEqual(up.main(["check", self.d, "--book", self.book,
                                  "--json"]), 1)
        self.assertEqual(up.main(["check", self.d, "--files", "big.jpg"]), 0)

    def test_run_without_upscayl_fails_clearly(self):
        rc = up.main(["run", self.d, "--work", self.d + "-w", "--upscayl-bin",
                      "/nonexistent/upscayl-bin"])
        self.assertEqual(rc, 2)


class PageTests(unittest.TestCase):
    def test_site_is_written_and_escaped(self):
        d = tempfile.mkdtemp()
        os.makedirs(os.path.join(d, "site"))
        meta = {"models": ["a", "b"], "items": [{
            "key": "p000", "file": "x</script>.jpg", "w": 10, "h": 8,
            "results": {"a": {"path": "up/a/p000.jpg", "w": 40, "h": 32},
                        "b": {"path": "up/b/p000.jpg", "w": 40, "h": 32}}}]}
        up.write_site(d, meta)
        page = open(os.path.join(d, "site", "index.html")).read()
        self.assertIn("p000", page)
        self.assertNotIn("x</script>", page)
        shutil.rmtree(d)


if __name__ == "__main__":
    unittest.main()
