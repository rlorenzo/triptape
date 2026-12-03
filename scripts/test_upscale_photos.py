#!/usr/bin/env python3
"""Tests for upscale-photos.py: python3 scripts/test_upscale_photos.py
check, the page generator and apply's dry run need no Upscayl; the
photos-replace tests fake the Swift helper and never touch Photos."""
import csv
import importlib.util
import json
import os
import shutil
import sqlite3
import struct
import subprocess
import tempfile
import unittest
from unittest import mock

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
        self.assertTrue(os.path.isfile(
            os.path.join(work, "up", "lanczos", "p000.jpg")))
        self.assertTrue(os.path.isfile(
            os.path.join(work, "site", "img", "p000-lanczos.jpg")))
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

    @unittest.skipUnless(HAVE_EXIFTOOL, "exiftool not installed")
    def test_apply_installs_with_backup_once(self):
        work = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, work)
        bak = os.path.join(work, "bak")
        os.makedirs(os.path.join(work, "up", "m"))
        make_jpeg(os.path.join(work, "up", "m", "p000.jpg"), 3200, 2400)
        with open(os.path.join(work, "meta.json"), "w") as f:
            json.dump({"items": [{
                "key": "p000", "file": "small.jpg", "w": 800, "h": 600,
                "results": {"m": {"path": "up/m/p000.jpg", "w": 3200,
                                  "h": 2400}}}]}, f)
        argv = ["apply", self.d, "--work", work, "--backup-dir", bak]
        self.assertEqual(up.main(argv), 0)
        small = os.path.join(self.d, "small.jpg")
        self.assertEqual(up.image_size(small), (3200, 2400))
        self.assertEqual(up.image_size(os.path.join(bak, "small.jpg")),
                         (800, 600))
        self.assertEqual(sorted(os.listdir(self.d)),
                         ["big.jpg", "book.json", "small.jpg"])
        # A second apply finds the backup and leaves both copies alone.
        with open(os.path.join(bak, "small.jpg"), "rb") as f:
            saved = f.read()
        self.assertEqual(up.main(argv), 0)
        with open(os.path.join(bak, "small.jpg"), "rb") as f:
            self.assertEqual(f.read(), saved)
        self.assertEqual(up.image_size(small), (3200, 2400))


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


def fake_jpeg(path, w, h, orientation=None):
    """Smallest JPEG header image_size() reads: SOI, optional EXIF, SOF0."""
    data = b"\xff\xd8"
    if orientation is not None:
        ifd = (b"MM\x00\x2a\x00\x00\x00\x08\x00\x01"
               + struct.pack(">HHIHH", 0x0112, 3, 1, orientation, 0)
               + b"\x00\x00\x00\x00")
        body = b"Exif\x00\x00" + ifd
        data += b"\xff\xe1" + struct.pack(">H", len(body) + 2) + body
    sof = struct.pack(">BHHB", 8, h, w, 3) + b"\x01\x11\x00" * 3
    data += b"\xff\xc0" + struct.pack(">H", len(sof) + 2) + sof + b"\xff\xd9"
    with open(path, "wb") as f:
        f.write(data)


U1 = "11111111-2222-3333-4444-555555555555"
U2 = "AAAAAAAA-BBBB-CCCC-DDDD-EEEEEEEEEEEE"


def make_export_db(path, rows):
    con = sqlite3.connect(path)
    con.execute("CREATE TABLE export_data (id INTEGER PRIMARY KEY, "
                "filepath_normalized TEXT, filepath TEXT, uuid TEXT)")
    con.executemany("INSERT INTO export_data (filepath_normalized, filepath, "
                    "uuid) VALUES (?, ?, ?)",
                    [(fp.lower(), fp, u) for fp, u in rows])
    con.commit()
    con.close()


class FakeHelper:
    """Stands in for run_helper: answers `check` from self.assets and
    `apply` by marking every line replaced (or self.apply_status[uuid])."""

    def __init__(self, assets):
        self.assets, self.calls, self.apply_status = assets, [], {}

    def __call__(self, mode, tsv, bindir, allow_edited=False):
        self.calls.append(mode)
        with open(tsv, encoding="utf-8") as f:
            uuids = [line.split("\t")[0] for line in f if line.strip()]
        if mode == "check":
            return 0, [dict(self.assets[u], uuid=u) for u in uuids]
        recs = [{"uuid": u, "status": self.apply_status.get(u, "replaced")}
                for u in uuids]
        return 0, recs + [{"changes": True, "error": ""}]


def asset(edited=False, live=False):
    return {"found": True, "width": 800, "height": 600, "edited": edited,
            "image": True, "live": live, "filename": "IMG_0001.JPG",
            "taken": "2015-06-01T10:00:00Z", "jpeg_readable": True}


class PhotosReplaceTests(unittest.TestCase):
    def setUp(self):
        root = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, root)
        self.folder = os.path.join(root, "photos")
        self.work = os.path.join(root, "work")
        self.archive = os.path.join(root, "archive")
        os.makedirs(self.folder)
        os.makedirs(os.path.join(self.work, "up", "m"))
        items = []
        for i, name in enumerate(["a.jpg", "b.jpg"]):
            fake_jpeg(os.path.join(self.folder, name), 800, 600)
            fake_jpeg(os.path.join(self.work, "up", "m", f"p00{i}.jpg"),
                      3200, 2400)
            items.append({"key": f"p00{i}", "file": name, "w": 800, "h": 600,
                          "results": {"m": {"path": f"up/m/p00{i}.jpg",
                                            "w": 3200, "h": 2400}}})
        with open(os.path.join(self.work, "meta.json"), "w") as f:
            json.dump({"models": ["m"], "items": items}, f)
        make_export_db(os.path.join(self.folder, up.EXPORT_DB),
                       [("a.jpg", U1), ("b.jpg", U2.lower())])
        self.helper = FakeHelper({U1: asset(), U2: asset()})
        for name, value in (("require_macos", lambda: None),
                            ("build_helper", lambda: "/nonexistent"),
                            ("run_helper", self.helper),
                            ("osxphotos_snapshot", lambda f: None)):
            patcher = mock.patch.object(up, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)

    def replace(self, *extra):
        return up.main(["photos-replace", self.folder, "--work", self.work,
                        "--archive", self.archive, *extra])

    def manifest(self):
        with open(os.path.join(self.archive, "manifest.csv"),
                  newline="") as f:
            return list(csv.DictReader(f))

    def test_export_uuids(self):
        db = os.path.join(self.folder, "x.db")
        make_export_db(db, [("sub/One.JPG", U1), ("two.jpg", U2),
                            ("x/two.jpg", U1), ("bad.jpg", "not-a-uuid")])
        found, missing = up.export_uuids(db, ["one.jpg", "two.jpg",
                                              "bad.jpg", "nope.jpg"])
        # Exact relative path wins over an ambiguous basename.
        self.assertEqual(found, {"one.jpg": U1, "two.jpg": U2})
        self.assertEqual(missing, ["bad.jpg", "nope.jpg"])
        with self.assertRaises(up.Fail):
            up.export_uuids(os.path.join(self.folder, "none.db"), ["a.jpg"])

    def test_dry_run_only_checks(self):
        self.assertEqual(self.replace("--dry-run"), 0)
        self.assertEqual(self.helper.calls, ["check"])
        self.assertFalse(os.path.exists(self.archive))

    def test_refuses_edited_without_flag(self):
        self.helper.assets[U2] = asset(edited=True)
        self.assertEqual(self.replace(), 2)
        self.assertEqual(self.helper.calls, ["check"])
        self.assertFalse(os.path.exists(self.archive))
        self.assertEqual(self.replace("--allow-edited", "--dry-run"), 0)

    def test_refuses_live_photo(self):
        self.helper.assets[U1] = asset(live=True)
        self.assertEqual(self.replace(), 2)
        self.assertNotIn("apply", self.helper.calls)

    def test_replace_archives_then_skips_done(self):
        self.assertEqual(self.replace(), 0)
        self.assertEqual(self.helper.calls, ["check", "apply"])
        rows = self.manifest()
        self.assertEqual([r["file"] for r in rows], ["a.jpg", "b.jpg"])
        self.assertEqual(rows[0]["photos_uuid"], U1)
        self.assertEqual(rows[1]["photos_uuid"], U2)
        self.assertEqual(list(rows[0]), up.MANIFEST_FIELDS)
        self.assertEqual((rows[0]["original_pixels"],
                          rows[0]["upscaled_pixels"]),
                         ("800x600", "3200x2400"))
        self.assertTrue(os.path.isfile(os.path.join(self.archive, "a.jpg")))
        self.assertTrue(os.path.isfile(
            os.path.join(self.archive, "photos-replace.swift")))
        with open(os.path.join(self.archive, "README.md")) as f:
            readme = f.read()
        for want in ("Why these files are here", "Revert to Original",
                     "try again with a better upscaler", "2 photos"):
            self.assertIn(want, readme)
        self.helper.calls.clear()
        self.assertEqual(self.replace(), 0)  # both already replaced
        self.assertEqual(self.helper.calls, [])

    def test_limit_and_partial_failure_keep_manifest_true(self):
        self.helper.apply_status[U2] = "no-input"
        self.assertEqual(self.replace(), 1)
        self.assertEqual([r["photos_uuid"] for r in self.manifest()], [U1])
        self.helper.apply_status.clear()
        self.helper.calls.clear()
        self.assertEqual(self.replace("--limit", "1"), 0)
        self.assertEqual([r["photos_uuid"] for r in self.manifest()],
                         [U1, U2])

    def test_failed_apply_writes_no_manifest(self):
        self.helper.apply_status[U1] = "no-input"
        self.helper.apply_status[U2] = "no-input"
        self.assertEqual(self.replace(), 2)
        self.assertFalse(os.path.exists(
            os.path.join(self.archive, "manifest.csv")))

    def test_limit_below_one_is_refused(self):
        for n in ("0", "-1"):
            self.assertEqual(self.replace("--limit", n), 2)
        self.assertEqual(self.helper.calls, [])

    def test_refuses_rotated_result(self):
        fake_jpeg(os.path.join(self.work, "up", "m", "p000.jpg"), 3200, 2400,
                  orientation=6)
        self.assertEqual(self.replace("--dry-run"), 2)
        self.assertEqual(self.helper.calls, [])

    def test_refuses_archive_inside_folder(self):
        self.archive = os.path.join(self.folder, "keep")
        self.assertEqual(self.replace("--dry-run"), 2)

    def test_result_path_must_stay_in_work_dir(self):
        with open(os.path.join(self.work, "meta.json"), "w") as f:
            json.dump({"items": [{"key": "p000", "file": "a.jpg", "w": 1,
                                  "h": 1, "results": {"m": {
                                      "path": "../photos/b.jpg", "w": 2,
                                      "h": 2}}}]}, f)
        self.assertEqual(self.replace("--dry-run"), 2)
        self.assertEqual(self.helper.calls, [])

    def test_compare_snapshots(self):
        before = [{"uuid": U1, "date": "d", "albums": ["x", "y"],
                   "width": 800}, {"uuid": U2, "title": "t"}]
        after = [{"uuid": U1, "date": "d", "albums": ["y", "x"],
                  "width": 3200}, {"uuid": U2, "title": "u"}]
        self.assertEqual(up.compare_snapshots(before, after),
                         [(U2, "title", "t", "u")])
        self.assertEqual(up.compare_snapshots(before, after[:1])[-1],
                         (U2, "photo", "present", "missing"))


class PathTests(unittest.TestCase):
    def test_inside(self):
        d = tempfile.mkdtemp()
        self.addCleanup(shutil.rmtree, d)
        self.assertEqual(up.inside(d, "a/b.jpg"),
                         os.path.join(os.path.realpath(d), "a", "b.jpg"))
        for bad in ("../x.jpg", "/etc/passwd", ""):
            with self.assertRaises(up.Fail):
                up.inside(d, bad)
        with self.assertRaises(up.Fail):
            up.bare_name("x/y.jpg")


if __name__ == "__main__":
    unittest.main()
