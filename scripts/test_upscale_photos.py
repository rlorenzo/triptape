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
HAVE_EXIFTOOL = shutil.which("exiftool") is not None


def make_jpeg(path, w, h):
    subprocess.run(["ffmpeg", "-v", "error", "-y", "-f", "lavfi", "-i",
                    f"color=c=gray:s={w}x{h}", "-frames:v", "1", path],
                   check=True)


@unittest.skipUnless(HAVE_FFMPEG, "ffmpeg not installed")
class CheckTests(unittest.TestCase):
    def setUp(self):
        self.d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, self.d)
        make_jpeg(os.path.join(self.d, "small.jpg"), 800, 600)
        make_jpeg(os.path.join(self.d, "big.jpg"), 3000, 2000)
        self.book = os.path.join(self.d, "book.json")
        with open(self.book, "w") as f:
            json.dump({"pages": [{"photos": [{"file": "small.jpg"}, {"file": "big.jpg"},
                                              {"file": "small.jpg"}]}],
                       "cover": "cover.jpg"}, f)

    def test_size(self):
        self.assertEqual(up.image_size(os.path.join(self.d, "small.jpg")),
                         (800, 600))
        self.assertEqual(up.image_size(os.path.join(self.d, "big.jpg")),
                         (3000, 2000))

    def test_book_files_reads_pages_only(self):
        # Repeats are kept here (select_files de-duplicates); the cover is not
        # a photo.
        self.assertEqual(up.book_files(self.book),
                         ["small.jpg", "big.jpg", "small.jpg"])

    def test_select_files(self):
        args = up.build_parser().parse_args(
            ["check", self.d, "--book", self.book,
             "--cover", "pin.jpg@0.2,0.3", "big.jpg", "--files", "x/a.jpg"])
        self.assertEqual(up.select_files(args),
                         ["small.jpg", "big.jpg", "pin.jpg", "a.jpg"])
        bare = up.build_parser().parse_args(["check", self.d])
        self.assertEqual(up.select_files(bare), ["big.jpg", "small.jpg"])
        self.assertEqual(up.select_files(bare, default=["z.jpg"]), ["z.jpg"])

    def test_check_exit_codes(self):
        self.assertEqual(up.main(["check", self.d, "--book", self.book,
                                  "--json"]), 1)
        self.assertEqual(up.main(["check", self.d, "--files", "big.jpg"]), 0)

    def test_run_without_upscayl_fails_clearly(self):
        work = os.path.join(tempfile.mkdtemp(), "w")
        self.addCleanup(shutil.rmtree, os.path.dirname(work))
        rc = up.main(["run", self.d, "--work", work, "--upscayl-bin",
                      "/nonexistent/upscayl-bin"])
        self.assertEqual(rc, 2)
        self.assertFalse(os.path.exists(work))

    def test_run_lanczos_writes_results_and_keeps_keys(self):
        work = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, work)
        argv = ["run", self.d, "--work", work, "--method", "lanczos"]
        self.assertEqual(up.main(argv), 0)
        with open(os.path.join(work, "meta.json")) as f:
            meta = json.load(f)
        [item] = meta["items"]
        res = item["results"]["lanczos"]
        self.assertEqual((item["file"], res["path"], res["web"]),
                         ("small.jpg", "up/lanczos/p000.jpg",
                          "img/p000-lanczos.jpg"))
        self.assertEqual(max(res["w"], res["h"]), up.LANCZOS_LONG)
        self.assertTrue(os.path.isfile(os.path.join(work, res["path"])))
        self.assertTrue(os.path.isfile(os.path.join(work, "site", res["web"])))
        self.assertEqual(up.main(argv), 0)
        with open(os.path.join(work, "meta.json")) as f:
            self.assertEqual(json.load(f)["items"][0]["key"], "p000")

    @unittest.skipUnless(HAVE_EXIFTOOL, "exiftool not installed")
    def test_apply_dry_run_touches_nothing(self):
        work = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, work)
        with open(os.path.join(work, "meta.json"), "w") as f:
            json.dump({"items": [{
                "key": "p000", "file": "small.jpg", "w": 800, "h": 600,
                "results": {"m": {"path": "up/m/p000.jpg", "w": 3200,
                                  "h": 2400}}}]}, f)
        before = sorted(os.listdir(self.d))
        rc = up.main(["apply", self.d, "--work", work, "--dry-run"])
        self.assertEqual(rc, 0)
        self.assertEqual(sorted(os.listdir(self.d)), before)
        self.assertFalse(os.path.exists(self.d + "-preupscale"))


class PageTests(unittest.TestCase):
    def test_site_is_written_and_escaped(self):
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        os.makedirs(os.path.join(d, "site"))
        meta = {"models": ["a", "b"], "items": [{
            "key": "p000", "file": "x</script>.jpg", "w": 10, "h": 8,
            "results": {"a": {"path": "up/a/p000.jpg", "w": 40, "h": 32},
                        "b": {"path": "up/b/p000.jpg", "w": 40, "h": 32}}}]}
        up.write_site(d, meta)
        with open(os.path.join(d, "site", "index.html")) as f:
            page = f.read()
        self.assertIn("p000", page)
        self.assertNotIn("x</script>", page)


if __name__ == "__main__":
    unittest.main()
