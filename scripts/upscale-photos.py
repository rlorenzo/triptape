#!/usr/bin/env python3
"""Find low-resolution photos headed for print, upscale them, and install the
approved results without touching the originals.

Subcommands (see .claude/skills/photo-upscale/SKILL.md for the workflow):

  check  FOLDER [--book book.json] [--cover F ...] [--files F ...] [--json]
         List printed photos whose long side is below --threshold (default
         2600 px). Exit 1 when any are low, 0 when none, 2 on a usage error.
  run    FOLDER --work DIR [selection] [--model M ...] [--method upscayl|lanczos]
         Upscale into DIR (sources are only read) and write the before/after
         comparison site DIR/site/index.html plus DIR/meta.json.
  apply  FOLDER --work DIR [--model M | --approved approved.json]
         Install approved results into FOLDER. The previous copy goes to the
         sibling folder FOLDER-preupscale and is never overwritten.
  photos-replace FOLDER --work DIR --archive DIR [--approved approved.json |
         --model M] [--allow-edited] [--limit N] [--dry-run]
         macOS only. Save approved results into the Apple Photos library as
         edits of the same photos (FOLDER must be an osxphotos export, which
         records each file's Photos UUID). Originals are archived to --archive
         first; manifest.csv and README.md then list the photos Photos saved.
         Photos keeps its own original
         too (Edit > Revert to Original). --dry-run only checks access and
         lists what would change.

Selection (check, run, apply): --book reads pages[].photos[].file from a
rendered book.json (cover pins are not in it); --cover and --files add names; with none
of these every image in FOLDER is considered.

Needs ffmpeg (run), exiftool (apply) and swiftc (photos-replace, from the
Xcode command line tools). Upscayl is only needed for --method upscayl; set
--upscayl-bin / --upscayl-models or UPSCAYL_BIN / UPSCAYL_MODELS to override
the macOS defaults. Python 3 stdlib only.
"""
import argparse
import csv
import datetime
import filecmp
import hashlib
import html
import json
import os
import re
import shutil
import sqlite3
import struct
import subprocess
import sys
import urllib.parse

THRESHOLD = 2600  # long side in px; below this a printed photo is "low res"
MAX_LONG = 4000  # cap on an AI upscale's long side
LANCZOS_LONG = 3000  # target long side of a plain enlarge
WEB_LONG = 2000  # long side of the comparison page's images
DEFAULT_MODEL = "upscayl-standard-4x"
MODELS = [
    "upscayl-standard-4x",
    "upscayl-lite-4x",
    "high-fidelity-4x",
    "ultramix-balanced-4x",
    "remacri-4x",
    "ultrasharp-4x",
    "digital-art-4x",
]
UPSCAYL_NAME = "upscayl-bin"
UPSCAYL_BIN = "/Applications/Upscayl.app/Contents/Resources/bin/" + UPSCAYL_NAME
UPSCAYL_MODELS = "/Applications/Upscayl.app/Contents/Resources/models"
IMAGE_EXT = (".jpg", ".jpeg", ".png", ".heic", ".tif", ".tiff", ".webp")
JPEG_EXT = (".jpg", ".jpeg")


class Fail(Exception):
    pass


def inside(root, rel):
    """Real path of `rel` under `root`; Fail if it would land outside root.

    Every path built from file contents (meta.json, an approved list, a
    book.json) goes through here before it is opened, copied or replaced."""
    base = os.path.realpath(root)
    path = os.path.realpath(os.path.join(base, rel))
    if not path.startswith(base + os.sep):
        raise Fail(f"refusing a path outside {root}: {rel!r}")
    return path


def bare_name(n):
    """n when it is a plain file name (no directory part), else Fail."""
    if not isinstance(n, str) or n in ("", ".", "..") or os.path.basename(n) != n:
        raise Fail(f"unsafe file name: {n!r}")
    return n


# ---------------------------------------------------------------- image size
# JPEG and PNG headers are parsed here rather than with one ffprobe/exiftool
# process per file: `check` reads a whole book's photos, often over a NAS.


def _jpeg_size(data):
    """(width, height, orientation) from JPEG bytes, or None."""
    if data[:2] != b"\xff\xd8":
        return None
    i, n, orient, size = 2, len(data), 1, None
    while i + 4 <= n and data[i] == 0xFF:
        marker = data[i + 1]
        if marker in (0xD8, 0x01) or 0xD0 <= marker <= 0xD7:
            i += 2
            continue
        if marker == 0xFF:
            i += 1
            continue
        seg = struct.unpack(">H", data[i + 2 : i + 4])[0]
        if seg < 2:
            return None  # corrupt length; it counts its own two bytes
        body = data[i + 4 : i + 2 + seg]
        if marker == 0xE1 and body[:6] == b"Exif\0\0":
            orient = _exif_orientation(body[6:]) or orient
        if 0xC0 <= marker <= 0xCF and marker not in (0xC4, 0xC8, 0xCC):
            if len(body) < 5:
                return None  # cut off at the read boundary
            h, w = struct.unpack(">HH", body[1:5])
            size = (w, h)
            break
        i += 2 + seg
    if size is None:
        return None
    return size[0], size[1], orient


def _exif_orientation(t):
    if t[:2] == b"II":
        e = "<"
    elif t[:2] == b"MM":
        e = ">"
    else:
        return None
    try:
        off = struct.unpack(e + "I", t[4:8])[0]
        count = struct.unpack(e + "H", t[off : off + 2])[0]
        for k in range(count):
            ent = t[off + 2 + 12 * k : off + 14 + 12 * k]
            if struct.unpack(e + "H", ent[:2])[0] == 0x0112:
                return struct.unpack(e + "H", ent[8:10])[0]
    except struct.error:
        return None
    return None


def image_size(path):
    """Upright (width, height) in pixels, or None if it cannot be read."""
    try:
        with open(path, "rb") as f:
            head = f.read(1 << 16)
            if head[:8] == b"\x89PNG\r\n\x1a\n":
                if len(head) < 24:
                    return None
                return struct.unpack(">II", head[16:24])
            j = _jpeg_size(head)
            if j is None and head[:2] == b"\xff\xd8":
                # A large EXIF thumbnail can push the frame header past 64 KiB.
                j = _jpeg_size(head + f.read((1 << 20) - len(head)))
    except OSError:
        return None
    if j:
        w, h, o = j
        return (h, w) if o in (5, 6, 7, 8) else (w, h)
    return _probe_size(path)


def _probe_size(path):
    """Fallback for HEIC and friends: ffprobe, honouring a rotation tag."""
    if not shutil.which("ffprobe"):
        return None
    r = subprocess.run(
        ["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries",
         "stream=width,height:stream_side_data=rotation", "-of", "json", path],
        capture_output=True, text=True)
    try:
        s = json.loads(r.stdout)["streams"][0]
    except (ValueError, KeyError, IndexError):
        return None
    w, h = s["width"], s["height"]
    rot = int((s.get("side_data_list") or [{}])[0].get("rotation", 0))
    return (h, w) if abs(rot) % 180 == 90 else (w, h)


def jpeg_orientation(path):
    """EXIF Orientation of a JPEG (1 when absent); None if not a JPEG."""
    try:
        with open(path, "rb") as f:
            head = f.read(1 << 20)
    except OSError:
        return None
    j = _jpeg_size(head)
    return j[2] if j else None


# ----------------------------------------------------------------- selection


def _is_image(name):
    return name.lower().endswith(IMAGE_EXT) and not name.startswith(".")


def _photo_name(x):
    """Bare file name of a photo reference (FILE, FILE@x,y or {"file": ...})."""
    if isinstance(x, dict):
        x = x.get("file")
    return os.path.basename(x.split("@")[0]) if isinstance(x, str) else None


def book_files(book_path):
    """File names a rendered book.json prints: pages[].photos[].file. Its
    cover and back_cover are rendered images, not photos; the photos pinned
    to the cover are not recorded there, so pass them with --cover."""
    with open(book_path, encoding="utf-8") as f:
        book = json.load(f)
    refs = [x for page in book.get("pages", []) for x in page.get("photos", [])]
    return [n for n in map(_photo_name, refs) if n]


def select_files(args, default=None):
    """Ordered, de-duplicated names selected by --book/--cover/--files/--list.
    With none of these: `default` if given, else every image in the folder."""
    if not (args.book or args.cover or args.files or args.list):
        if default is not None:
            return default
        return sorted(n for n in os.listdir(args.folder) if _is_image(n))
    names = []
    if args.book:
        names += book_files(args.book)
    names += [_photo_name(c) for c in args.cover or []]
    names += [os.path.basename(f) for f in args.files or []]
    if args.list:
        with open(args.list, encoding="utf-8") as f:
            names += [os.path.basename(x.strip()) for x in f if x.strip()]
    return list(dict.fromkeys(names))


def measure(folder, names, threshold):
    """[{file, w, h, long, low}] plus names that are missing or unreadable."""
    rows, problems = [], []
    for n in names:
        p = os.path.join(folder, n)
        if not os.path.isfile(p):
            problems.append({"file": n, "problem": "missing"})
            continue
        s = image_size(p)
        if not s:
            problems.append({"file": n, "problem": "unreadable"})
            continue
        rows.append({"file": n, "w": s[0], "h": s[1], "long": max(s),
                     "low": max(s) < threshold})
    return rows, problems


# ------------------------------------------------------------------ commands


def cmd_check(args):
    names = select_files(args)
    rows, problems = measure(args.folder, names, args.threshold)
    low = sorted((r for r in rows if r["low"]), key=lambda r: r["long"])
    if args.json:
        print(json.dumps({"folder": args.folder, "threshold": args.threshold,
                          "checked": len(rows), "low": low,
                          "problems": problems}, indent=2))
    else:
        print(f"{len(rows)} photos checked, {len(low)} below "
              f"{args.threshold} px on the long side")
        for r in low:
            print(f"  {r['w']}x{r['h']}  {r['file']}")
        for p in problems:
            print(f"  {p['problem']}: {p['file']}", file=sys.stderr)
    return 1 if low else 0


def need(tool, hint):
    if not shutil.which(tool):
        raise Fail(f"{tool} not found on PATH. {hint}")


def sh(cmd, env=None):
    r = subprocess.run(cmd, capture_output=True, text=True, env=env)
    if r.returncode:
        raise Fail(f"{cmd[0]} failed: {(r.stderr or r.stdout).strip()[:400]}")


def ffmpeg(*a):
    sh(["ffmpeg", "-v", "error", "-y", *a])


# Fit (enlarging if need be) into a WEB_LONG box, whatever the orientation.
WEB_VF = (f"scale={WEB_LONG}:{WEB_LONG}:force_original_aspect_ratio=decrease:"
          "force_divisible_by=2:flags=lanczos")


def encode(src, vf, dst, web):
    """One decode of src: dst at print quality through vf, web for the page."""
    # The web copy is split off after vf so the page shows what gets printed.
    fc = f"[0:v]{vf},split=2[hi][lo];[lo]{WEB_VF}[web]"
    ffmpeg("-i", src, "-filter_complex", fc,
           "-map", "[hi]", "-q:v", "2", dst,
           "-map", "[web]", "-q:v", "3", web)


def model_dir(model):
    """A model name made safe as a path segment and a relative URL."""
    return re.sub(r"[^A-Za-z0-9._-]", "_", model).strip(".") or "model"


def upscale_one(args, orig_png, long, model, dst_jpg, web_jpg):
    """Enlarge orig_png (long side `long`) into dst_jpg plus its web copy."""
    if model == "lanczos":
        if long >= args.lanczos_long:
            vf = "null"
        else:
            f = args.lanczos_long / long
            vf = f"scale=trunc(iw*{f:.6f}/2)*2:-2:flags=lanczos,unsharp=5:5:0.6"
        encode(orig_png, vf, dst_jpg, web_jpg)
        return
    tmp_png = os.path.splitext(dst_jpg)[0] + ".png"
    try:
        # Run by its fixed name from its own directory, so no path read from
        # the environment or the command line becomes the program run.
        bindir = os.path.dirname(os.path.abspath(args.upscayl_bin))
        sh([UPSCAYL_NAME, "-i", orig_png, "-o", tmp_png, "-m",
            args.upscayl_models, "-n", model, "-s", "4", "-f", "png"],
           env=dict(os.environ, PATH=bindir))
        if not os.path.exists(tmp_png):
            raise Fail(f"upscayl wrote no output for {orig_png}")
        cap = args.max_long / (4 * long)
        vf = f"scale=iw*{cap:.6f}:-2:flags=lanczos" if cap < 1 else "null"
        encode(tmp_png, vf, dst_jpg, web_jpg)
    finally:
        if os.path.exists(tmp_png):
            os.remove(tmp_png)


def cmd_run(args):
    models = args.model or [DEFAULT_MODEL]
    if args.method == "lanczos":
        models = ["lanczos"]
    else:
        if not (os.path.isfile(args.upscayl_bin)
                and os.access(args.upscayl_bin, os.X_OK)):
            raise Fail(
                f"Upscayl binary not found at {args.upscayl_bin}. Install it "
                "with `brew install --cask upscayl`, or pass --upscayl-bin / "
                "set UPSCAYL_BIN; or use --method lanczos.")
        if os.path.basename(args.upscayl_bin) != UPSCAYL_NAME:
            raise Fail(f"--upscayl-bin must be a file named {UPSCAYL_NAME}.")
        if not os.path.isdir(args.upscayl_models):
            raise Fail(f"Upscayl models dir not found: {args.upscayl_models} "
                       "(pass --upscayl-models or set UPSCAYL_MODELS).")
    need("ffmpeg", "Install ffmpeg.")
    folder, work = os.path.abspath(args.folder), os.path.abspath(args.work)
    rf, rw = os.path.realpath(folder), os.path.realpath(work)
    if os.path.commonpath([rf, rw]) == rf:
        raise Fail("--work must not be the photos folder or inside it.")
    names = select_files(args)
    rows, problems = measure(folder, names, args.threshold)
    for p in problems:
        print(f"skip {p['problem']}: {p['file']}", file=sys.stderr)
    todo = rows if args.all else [r for r in rows if r["low"]]
    if not todo:
        print("Nothing to upscale: no selected photo is below "
              f"{args.threshold} px.")
        return 0
    meta_path = os.path.join(work, "meta.json")
    old = {}
    if os.path.exists(meta_path):
        with open(meta_path, encoding="utf-8") as f:
            old = {i["file"]: i for i in json.load(f).get("items", [])}
    site = os.path.join(work, "site")
    os.makedirs(os.path.join(work, "orig"), exist_ok=True)
    os.makedirs(os.path.join(site, "img"), exist_ok=True)
    # Re-running into the same work dir adds to it: a photo keeps its key.
    used = {i["key"] for i in old.values()}
    items = []
    for r in todo:
        prior_item = old.get(r["file"])
        if prior_item:
            # meta.json may sit on a shared NAS: its key names files here.
            key = bare_name(prior_item["key"])
        else:
            key = next(f"p{n:03d}" for n in range(len(used) + 1)
                       if f"p{n:03d}" not in used)
            used.add(key)
        src = os.path.join(folder, r["file"])
        orig = os.path.join(work, "orig", key + ".png")
        # Both outputs have the rotation baked in.
        ffmpeg("-i", src, "-frames:v", "1", orig, "-frames:v", "1",
               "-vf", WEB_VF, "-q:v", "3",
               os.path.join(site, "img", f"{key}-orig.jpg"))
        ow, oh = image_size(orig)
        results = {}
        for m in models:
            # Stored relative: path to the work dir, web to the site.
            path = f"up/{model_dir(m)}/{key}.jpg"
            web = f"img/{key}-{model_dir(m)}.jpg"
            dst = os.path.join(work, path)
            os.makedirs(os.path.dirname(dst), exist_ok=True)
            print(f"{r['file']} ({ow}x{oh}) -> {m}", flush=True)
            upscale_one(args, orig, max(ow, oh), m, dst,
                        os.path.join(site, web))
            s = image_size(dst)
            results[m] = {"path": path, "web": web, "w": s[0], "h": s[1]}
        prior = (prior_item or {}).get("results", {})
        items.append({"key": key, "file": r["file"], "w": ow, "h": oh,
                      "results": {**prior, **results}})
    done = {i["file"] for i in items}
    items = [i for i in old.values() if i["file"] not in done] + items
    all_models = list(dict.fromkeys(m for i in items for m in i["results"]))
    meta = {"folder": folder, "threshold": args.threshold,
            "method": args.method, "models": all_models, "items": items}
    with open(meta_path, "w", encoding="utf-8") as f:
        json.dump(meta, f, indent=2)
    write_site(work, meta, args.title)
    print(f"Wrote {len(items)} comparisons: {work}/site/index.html")
    return 0


# ---------------------------------------------------------- comparison page

PAGE = """<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>__TITLE__</title>
<style>
:root{--bg:#f6f4ef;--fg:#1d1b18;--mut:#6b665e;--card:#fff;--line:#d8d3c9;--acc:#0b6b5f}
@media (prefers-color-scheme:dark){:root{--bg:#161513;--fg:#ece8e0;--mut:#a39d92;--card:#201f1c;--line:#38352f;--acc:#4cc2b0}}
*{box-sizing:border-box}
body{margin:0;background:var(--bg);color:var(--fg);font:16px/1.45 system-ui,sans-serif}
main{max-width:1100px;margin:0 auto;padding:24px 16px 80px}
h1{font-size:1.5rem;margin:0 0 8px}
p.lead{color:var(--mut);max-width:70ch}
.card{background:var(--card);border:1px solid var(--line);border-radius:10px;padding:14px;margin:24px 0}
.card h2{font-size:1rem;margin:0 0 2px;word-break:break-all}
.card .sub{color:var(--mut);font-size:.85rem;margin-bottom:10px}
.cmp{position:relative;overflow:hidden;border-radius:6px;background:#000;user-select:none;touch-action:pan-y;line-height:0}
.cmp img{display:block;width:100%;height:auto;pointer-events:none;transform-origin:var(--ox,50%) var(--oy,50%);transform:scale(var(--z,1))}
.cmp .top{position:absolute;inset:0;clip-path:inset(0 0 0 var(--pos,50%))}
.cmp .top img{position:absolute;inset:0;height:100%;object-fit:cover}
.hdl{position:absolute;top:0;bottom:0;left:var(--pos,50%);width:44px;margin-left:-22px;cursor:ew-resize;z-index:3;touch-action:none}
.hdl::before{content:"";position:absolute;left:21px;top:0;bottom:0;width:2px;background:#fff;box-shadow:0 0 3px #000}
.hdl::after{content:"\\2194";position:absolute;left:4px;top:50%;margin-top:-18px;width:36px;height:36px;border-radius:50%;background:#fff;color:#000;line-height:36px;text-align:center;font-size:20px;box-shadow:0 0 4px #000}
.tag{position:absolute;top:8px;padding:2px 8px;border-radius:4px;background:rgba(0,0,0,.65);color:#fff;font:12px/1.6 system-ui;z-index:2}
.tag.l{left:8px}.tag.r{right:8px}
.bar{display:flex;flex-wrap:wrap;gap:8px;align-items:center;margin-top:10px}
button,label.ok{font:inherit;font-size:.85rem;border:1px solid var(--line);background:var(--card);color:var(--fg);border-radius:6px;padding:5px 10px;cursor:pointer}
button[aria-pressed=true]{background:var(--acc);border-color:var(--acc);color:#fff}
label.ok{display:inline-flex;gap:6px;align-items:center;margin-left:auto}
a{color:var(--acc)}
.sum{position:sticky;bottom:0;background:var(--card);border-top:1px solid var(--line);padding:10px 16px;display:flex;gap:12px;align-items:center;flex-wrap:wrap}
textarea{width:100%;height:5rem;font:12px monospace;margin-top:8px;display:none}
.note{color:var(--mut);font-size:.8rem}
</style></head><body><main>
<h1>__TITLE__</h1>
<p class="lead">__N__ low-resolution photos. Drag the divider: the left side is the original enlarged the plain way, the right side is the upscaled version. Use the zoom buttons and move the pointer to inspect faces at close range, or open the full-size file. __MODELNOTE__ Tick "Approve" on the ones that look right; nothing is replaced until you approve.</p>
<div id="cards"></div>
</main>
<div class="sum"><span id="count">0 approved</span><button id="copy">Copy approved list</button><span class="note">Paste it back to Claude to install the approved photos.</span><textarea id="out" readonly></textarea></div>
<script>
const ITEMS=__ITEMS__;
const KEY="upscale-approved:"+location.pathname;
let st={};try{st=JSON.parse(localStorage.getItem(KEY)||"{}")}catch(e){}
const save=()=>{try{localStorage.setItem(KEY,JSON.stringify(st))}catch(e){}
  const n=Object.values(st).filter(v=>v&&v.ok).length;document.getElementById("count").textContent=n+" approved"};
const root=document.getElementById("cards");
ITEMS.forEach(it=>{
  const ms=Object.keys(it.results);const s=st[it.key]||(st[it.key]={model:ms[0],ok:false});
  if(!ms.includes(s.model))s.model=ms[0];
  const c=document.createElement("section");c.className="card";
  c.innerHTML=`<h2></h2><div class="sub"></div>
  <div class="cmp"><img class="bot" alt="Original, enlarged"><div class="top"><img alt="Upscaled"></div>
  <span class="tag l">Original (enlarged)</span><span class="tag r"></span><div class="hdl" role="slider" aria-label="Comparison divider" tabindex="0"></div></div>
  <div class="bar"></div>`;
  c.querySelector("h2").textContent=it.file;
  c.querySelector(".sub").textContent=`original ${it.w}\\u00d7${it.h} px`;
  const cmp=c.querySelector(".cmp"),bot=c.querySelector(".bot"),top=c.querySelector(".top img"),tag=c.querySelector(".tag.r"),h=c.querySelector(".hdl"),bar=c.querySelector(".bar");
  bot.src="img/"+it.key+"-orig.jpg";
  let link;
  const setModel=m=>{s.model=m;top.src=it.results[m].web;tag.textContent=m;
    link.href="../"+it.results[m].path;link.textContent="Open full size ("+it.results[m].w+"\\u00d7"+it.results[m].h+")";
    bar.querySelectorAll("[data-m]").forEach(b=>b.setAttribute("aria-pressed",b.dataset.m===m));save()};
  if(ms.length>1)ms.forEach(m=>{const b=document.createElement("button");b.dataset.m=m;b.textContent=m;b.onclick=()=>setModel(m);bar.append(b)});
  [1,2,4].forEach(z=>{const b=document.createElement("button");b.dataset.z=z;b.textContent=z===1?"Fit":z+"\\u00d7 zoom";b.setAttribute("aria-pressed",z===1);
    b.onclick=()=>{cmp.style.setProperty("--z",z);bar.querySelectorAll("[data-z]").forEach(x=>x.setAttribute("aria-pressed",x===b))};bar.append(b)});
  link=document.createElement("a");link.target="_blank";bar.append(link);
  const lb=document.createElement("label");lb.className="ok";lb.innerHTML='<input type="checkbox"> Approve';
  const cb=lb.querySelector("input");cb.checked=!!s.ok;cb.onchange=()=>{s.ok=cb.checked;save()};bar.append(lb);
  const setPos=p=>{p=Math.max(0,Math.min(100,p));cmp.style.setProperty("--pos",p+"%");h.setAttribute("aria-valuenow",Math.round(p))};
  const fromEvent=e=>{const r=cmp.getBoundingClientRect();setPos((e.clientX-r.left)/r.width*100)};
  h.addEventListener("pointerdown",e=>{h.setPointerCapture(e.pointerId);fromEvent(e);e.preventDefault()});
  h.addEventListener("pointermove",e=>{if(h.hasPointerCapture(e.pointerId))fromEvent(e)});
  h.addEventListener("keydown",e=>{const p=parseFloat(getComputedStyle(cmp).getPropertyValue("--pos"))||50;
    if(e.key==="ArrowLeft")setPos(p-3);if(e.key==="ArrowRight")setPos(p+3)});
  cmp.addEventListener("pointermove",e=>{if(e.pointerType==="touch")return;const r=cmp.getBoundingClientRect();
    cmp.style.setProperty("--ox",(e.clientX-r.left)/r.width*100+"%");cmp.style.setProperty("--oy",(e.clientY-r.top)/r.height*100+"%")});
  setPos(50);setModel(s.model);root.append(c);
});
document.getElementById("copy").onclick=()=>{
  const out=ITEMS.filter(i=>st[i.key]&&st[i.key].ok).map(i=>({file:i.file,model:st[i.key].model}));
  const t=document.getElementById("out");t.style.display="block";t.value=JSON.stringify(out);t.select();
  try{navigator.clipboard.writeText(t.value)}catch(e){}};
save();
</script></body></html>
"""


def write_site(work, meta, title=None):
    title = title or "Upscale comparison"
    models = meta["models"]
    if models == ["lanczos"]:
        note = ("These use a plain enlarge with light sharpening (no AI), "
                "so they stay soft; print them smaller.")
    elif len(models) > 1:
        note = "Pick a model with the buttons under each photo."
    else:
        note = f"Model: {models[0]}."
    items = meta["items"]
    page = (PAGE.replace("__TITLE__", html.escape(title))
            .replace("__N__", str(len(items)))
            .replace("__MODELNOTE__", html.escape(note))
            .replace("__ITEMS__", _js(items)))
    with open(os.path.join(work, "site", "index.html"), "w",
              encoding="utf-8") as f:
        f.write(page)


def _js(obj):
    """JSON safe to embed in a <script> block."""
    return json.dumps(obj).replace("<", "\\u003c")


# --------------------------------------------------------------------- apply


def approved_results(args, work):
    """The approved (or selected) results in work/meta.json, in order:
    [{file, model, item, res, src}] with src the result's real path, checked
    to be inside the work dir. Skips are reported on stderr."""
    with open(os.path.join(work, "meta.json"), encoding="utf-8") as f:
        meta = json.load(f)
    by_file = {i["file"]: i for i in meta["items"]}
    if args.approved:
        with open(args.approved, encoding="utf-8") as f:
            wanted = [(a["file"], a.get("model") or args.model)
                      for a in json.load(f)]
    else:
        names = select_files(args, default=list(by_file))
        wanted = [(n, args.model) for n in names if n in by_file]
    # One entry per photo: a duplicate would edit the same asset twice.
    seen = set()
    wanted = [w for w in wanted if not (w[0] in seen or seen.add(w[0]))]
    if not wanted:
        raise Fail("Nothing to apply: no approved or selected photo is in "
                   "this work dir's meta.json.")
    out = []
    for n, model in wanted:
        it = by_file.get(n)
        if not it:
            print(f"skip (not in work dir): {n}", file=sys.stderr)
            continue
        model = model or next(iter(it["results"]))
        res = it["results"].get(model)
        if not res:
            print(f"skip (no {model} result): {n}", file=sys.stderr)
            continue
        if not n.lower().endswith(JPEG_EXT):
            print(f"skip (not a JPEG, results are JPEG): {n}", file=sys.stderr)
            continue
        out.append({"file": bare_name(n), "model": model, "item": it,
                    "res": res, "src": inside(work, res["path"])})
    return out


def backup_dir(args, folder):
    return args.backup_dir or folder.rstrip(os.sep) + "-preupscale"


def cmd_apply(args):
    need("exiftool", "Install exiftool (brew install exiftool).")
    folder, work = os.path.abspath(args.folder), os.path.abspath(args.work)
    plan = approved_results(args, work)
    bak = backup_dir(args, folder)
    if not args.dry_run:
        os.makedirs(bak, exist_ok=True)
    done = 0
    for p in plan:
        n, model, it, res = p["file"], p["model"], p["item"], p["res"]
        dst, saved = inside(folder, n), inside(bak, n)
        if os.path.exists(saved):
            print(f"skip (already installed; backup exists): {n}")
            continue
        if not os.path.isfile(dst):
            print(f"skip (missing in folder): {n}", file=sys.stderr)
            continue
        if args.dry_run:
            print(f"would install {n} ({model}) {it['w']}x{it['h']} -> "
                  f"{res['w']}x{res['h']}")
            continue
        new = dst + ".new.jpg"
        backed_up = False
        try:
            shutil.copy(p["src"], new)
            # Pixels are upright now: copy dates, GPS and camera from the
            # current copy and force Orientation to 1.
            sh(["exiftool", "-q", "-q", "-overwrite_original", "-TagsFromFile",
                dst, "-AllDates", "-gps:all", "-Make", "-Model",
                "-Orientation#=1", new])
            # Back up last: a backup marks the photo installed, so a failure
            # before the swap must not leave one behind.
            # Set first: a copy cut short must not leave a partial backup
            # that later runs read as "already installed".
            backed_up = True
            shutil.copy2(dst, saved)
            os.replace(new, dst)
        except BaseException:
            if backed_up and os.path.exists(saved):
                os.remove(saved)
            raise
        finally:
            if os.path.exists(new):
                os.remove(new)
        done += 1
        print(f"installed {n} ({model}): {it['w']}x{it['h']} -> "
              f"{res['w']}x{res['h']}")
    print(f"{done} installed; previous copies in {bak}. Rescan the photos "
          "folder before rendering.")
    return 0


# ------------------------------------------------------------ photos-replace

HERE = os.path.dirname(os.path.abspath(__file__))
HELPER_SRC = os.path.join(HERE, "photos-replace.swift")
HELPER = "triptape-photos-replace"
EXPORT_DB = ".osxphotos_export.db"
UUID_RE = re.compile(r"[0-9A-Fa-f]{8}(-[0-9A-Fa-f]{4}){3}-[0-9A-Fa-f]{12}")
MANIFEST_FIELDS = ["file", "photos_uuid", "library_filename", "taken",
                   "original_pixels", "upscaled_pixels", "method"]
# osxphotos query --json fields an edit must leave alone.
VERIFY_FIELDS = ["date", "original_filename", "latitude", "longitude",
                 "albums", "persons", "title", "description", "keywords",
                 "favorite", "hidden"]


def require_macos():
    if sys.platform != "darwin":
        raise Fail("photos-replace needs macOS (Apple Photos and PhotoKit).")


def export_uuids(db, names):
    """({name: Photos UUID}, [names not found]) from an osxphotos export
    database (export_data.filepath is relative to the export folder). Opened
    read-only."""
    if not os.path.isfile(db):
        raise Fail(f"No osxphotos export database at {db}. The folder must be "
                   "an `osxphotos export`; or pass --export-db.")
    uri = "file:" + urllib.parse.quote(os.path.abspath(db)) + "?mode=ro"
    try:
        con = sqlite3.connect(uri, uri=True)
        try:
            rows = con.execute("SELECT filepath, uuid FROM export_data").fetchall()
        finally:
            con.close()
    except sqlite3.Error as e:
        raise Fail(f"cannot read {db}: {e}") from e
    exact, by_base = {}, {}
    for fp, uuid in rows:
        if not (isinstance(fp, str) and isinstance(uuid, str)
                and UUID_RE.fullmatch(uuid)):
            continue
        exact[fp] = uuid.upper()
        by_base.setdefault(os.path.basename(fp).lower(), set()).add(uuid.upper())
    found, missing = {}, []
    for n in names:
        u = exact.get(n)
        if u is None:
            cands = by_base.get(n.lower(), set())
            u = next(iter(cands)) if len(cands) == 1 else None
        if u:
            found[n] = u
        else:
            missing.append(n)
    return found, missing


def helper_dir():
    """Local cache dir holding the compiled helper (never the NAS work dir)."""
    return os.path.join(os.path.expanduser("~/Library/Caches"), "triptape",
                        "photos-replace")


def build_helper():
    """Compile scripts/photos-replace.swift when it changed; returns its dir."""
    need("swiftc", "Install the Xcode command line tools: xcode-select --install")
    d = helper_dir()
    os.makedirs(d, exist_ok=True)
    with open(HELPER_SRC, "rb") as f:
        digest = hashlib.sha256(f.read()).hexdigest()
    stamp, exe = os.path.join(d, "source.sha256"), os.path.join(d, HELPER)
    try:
        with open(stamp, encoding="utf-8") as f:
            if f.read().strip() == digest and os.access(exe, os.X_OK):
                return d
    except OSError:
        pass
    sh(["swiftc", "-O", HELPER_SRC, "-o", exe])
    with open(stamp, "w", encoding="utf-8") as f:
        f.write(digest)
    return d


def run_helper(mode, tsv, bindir, allow_edited=False):
    """Run the helper in `check` (read only) or `apply` mode; returns
    (exit code, its JSON lines)."""
    cmd = [HELPER, mode, tsv]
    if allow_edited:
        cmd.append("--allow-edited")
    # Fixed program name, found only in the helper's own dir.
    r = subprocess.run(cmd, capture_output=True, text=True,
                       env=dict(os.environ, PATH=bindir))
    recs = []
    for line in r.stdout.splitlines():
        try:
            recs.append(json.loads(line))
        except ValueError:
            pass
    if r.stderr.strip():
        print(r.stderr.strip()[:400], file=sys.stderr)
    return r.returncode, recs


def helper_error(recs):
    return next((x["error"] for x in recs if x.get("error")), None)


def check_assets(plan, recs, allow_edited):
    """Attach each photo's Photos record (from the helper's check) to the
    plan. Fail, before anything is written, when one is missing, is not a
    still photo, or already has an edit and allow_edited is off."""
    err = helper_error(recs)
    if err:
        raise Fail(f"Photos check failed: {err}")
    by_uuid = {x.get("uuid"): x for x in recs}
    missing, live, edited, unreadable = [], [], [], []
    for p in plan:
        a = by_uuid.get(p["uuid"])
        if not a or not a.get("found"):
            missing.append(p["file"])
            continue
        p["asset"] = a
        if not a.get("image") or a.get("live"):
            live.append(p["file"])
        if a.get("edited"):
            edited.append(p["file"])
        if not a.get("jpeg_readable"):
            unreadable.append(p["file"])
    problems = []
    if missing:
        problems.append("not found in the Photos library: " + ", ".join(missing))
    if live:
        problems.append("Live Photos and videos are not replaced (drop them "
                        "from the approved list): " + ", ".join(live))
    if unreadable:
        problems.append("upscaled file not readable: " + ", ".join(unreadable))
    if edited and not allow_edited:
        problems.append(
            "already edited in Photos (the upscale was made from the edited "
            "version, and saving it replaces those edits, so they can no "
            "longer be adjusted; Revert to Original still works). Pass "
            "--allow-edited after the owner agrees: " + ", ".join(edited))
    if problems:
        raise Fail("\n".join(problems))
    return edited


def _taken(iso):
    """'2015-11-13 10:54' local time from the helper's ISO date."""
    try:
        d = datetime.datetime.fromisoformat(iso.replace("Z", "+00:00"))
    except (AttributeError, ValueError):
        return ""
    return d.astimezone().strftime("%Y-%m-%d %H:%M")


def read_manifest(path):
    if not os.path.exists(path):
        return []
    with open(path, newline="", encoding="utf-8") as f:
        return list(csv.DictReader(f))


def write_manifest(path, old, rows):
    """Write `old` rows plus `rows`; a photo's newer row wins. Returns all."""
    merged = {r["photos_uuid"]: r for r in old}
    merged.update((r["photos_uuid"], r) for r in rows)
    with open(path, "w", newline="", encoding="utf-8") as f:
        w = csv.DictWriter(f, fieldnames=MANIFEST_FIELDS, extrasaction="ignore")
        w.writeheader()
        w.writerows(merged.values())
    return list(merged.values())


def write_archive_docs(archive, rows):
    shutil.copy2(HELPER_SRC, os.path.join(archive, "photos-replace.swift"))
    with open(os.path.join(archive, "README.md"), "w", encoding="utf-8") as f:
        f.write(archive_readme(rows, datetime.date.today().isoformat()))


def archive_readme(rows, today):
    """README.md for the archive folder: why the files are there, what was
    done to the library, how to undo it and how to redo it later."""
    methods = sorted({r["method"] for r in rows if r.get("method")})
    return f"""# Photo originals kept before AI upscaling

Last updated {today}. {len(rows)} photos (see `manifest.csv`).

## Why these files are here

These photos in the Apple Photos library were low resolution (shared-album,
social-media or messaging copies), so they printed soft in a photo book. They
were enlarged with an AI upscaler, and the enlarged versions were saved into
the Photos library in place of the small ones.

The files in this folder are the untouched originals, exactly as exported from
the library before that. They are kept so the enlargement can be redone if
upscaling tools get better.

- `manifest.csv`: one row per photo with the file name here, the Photos
  library UUID, the library file name, the date taken, the original and
  upscaled pixel sizes and the method used.
- `photos-replace.swift`: the program that saved the upscaled versions into
  Photos.

## What was done to the Photos library

Each upscaled picture was saved as an **edit** of the existing library photo
(through Apple's PhotoKit), not as a new photo. The photo keeps its date,
location, people, albums, caption, favourite flag and original file name, and
nothing was deleted.

Method: {"; ".join(methods) or "see manifest.csv"}. Results are upright JPEGs
with the long side capped at 4000 px.

## How to undo it

Photos keeps its own copy of the original: open the photo in Photos, choose
Edit, then **Revert to Original**. That brings the small version back. The
files here are a second copy.

## How to try again with a better upscaler

1. Upscale the files in this folder with the new tool. Keep the same file
   names and save upright JPEGs (rotation baked in, EXIF Orientation 1).
2. With the TripTape repository (see its `photo-upscale` skill): run
   `scripts/upscale-photos.py run` on this folder, then `photos-replace` on
   it with `--allow-edited` (each photo now carries the earlier edit),
   `--export-db` pointing at the original export folder's
   `.osxphotos_export.db` (the file names here match it) and a new
   `--archive` folder.
3. Without it: make a tab-separated list, one line per photo: the
   `photos_uuid` from `manifest.csv`, a tab, the full path of the new file, a
   tab, the model name. Then on a Mac signed in to the library:
   `swiftc -O photos-replace.swift -o photos-replace`,
   `./photos-replace check list.tsv` (reads only), then
   `./photos-replace apply list.tsv --allow-edited`.
   The terminal app needs Photos access (System Settings > Privacy &
   Security > Photos). Test with one photo first.
4. Check a few photos in Photos. The new version replaces the previous edit;
   Revert to Original still returns the small original.

## Things to know

- AI upscaling ruins small faces. Large group photos were left out on
  purpose. Look at faces at full size before replacing anything.
- The library can hand out a different-sized copy than the one first checked
  (iCloud keeps several), so sizes here may differ slightly from the
  library's.
"""


def archive_originals(plan, archive, folder, bak):
    """Copy each photo's pre-upscale file into the archive (never
    overwriting a different file) and return manifest rows."""
    os.makedirs(archive, exist_ok=True)
    rows = []
    for p in plan:
        n = p["file"]
        pre = inside(bak, n)
        src = pre if os.path.isfile(pre) else inside(folder, n)
        dst = inside(archive, n)
        if os.path.exists(dst):
            if not filecmp.cmp(src, dst, shallow=False):
                raise Fail(f"{dst} already exists and differs from {src}; "
                           "move it aside or pick another --archive.")
        else:
            shutil.copy2(src, dst)
        size = image_size(dst) or (p["item"]["w"], p["item"]["h"])
        if max(size) != max(p["item"]["w"], p["item"]["h"]):
            print(f"warning: archived {n} is {size[0]}x{size[1]}, but the "
                  f"upscale was made from {p['item']['w']}x{p['item']['h']}",
                  file=sys.stderr)
        a = p.get("asset", {})
        rows.append({
            "file": n, "photos_uuid": p["uuid"],
            "library_filename": a.get("filename", ""),
            "taken": _taken(a.get("taken", "")),
            "original_pixels": f"{size[0]}x{size[1]}",
            "upscaled_pixels": f"{p['res']['w']}x{p['res']['h']}",
            "method": f"Upscayl {p['model']}"})
    return rows


def osxphotos_snapshot(uuid_file):
    """osxphotos query --json for the UUIDs, or None without osxphotos."""
    if not shutil.which("osxphotos"):
        return None
    r = subprocess.run(["osxphotos", "query", "--uuid-from-file", uuid_file,
                        "--json"], capture_output=True, text=True)
    try:
        return json.loads(r.stdout) if r.returncode == 0 else None
    except ValueError:
        return None


def compare_snapshots(before, after):
    """[(uuid, field, before, after)] for VERIFY_FIELDS that changed."""
    old = {p.get("uuid"): p for p in before}
    diffs = []
    seen = set()
    for q in after:
        u = q.get("uuid")
        seen.add(u)
        p = old.get(u)
        if p is None:
            continue
        for k in VERIFY_FIELDS:
            a, b = p.get(k), q.get(k)
            if isinstance(a, list) and isinstance(b, list):
                a, b = sorted(map(str, a)), sorted(map(str, b))
            if a != b:
                diffs.append((u, k, a, b))
    diffs += [(u, "photo", "present", "missing") for u in old if u not in seen]
    return diffs


def cmd_photos_replace(args):
    require_macos()
    folder, work = os.path.abspath(args.folder), os.path.abspath(args.work)
    archive = os.path.abspath(args.archive)
    for d, what in ((folder, "photos folder"), (work, "work dir")):
        rd, ra = os.path.realpath(d), os.path.realpath(archive)
        if os.path.commonpath([rd, ra]) == rd:
            raise Fail(f"--archive must not be the {what} or inside it.")
    plan = approved_results(args, work)
    manifest = os.path.join(archive, "manifest.csv")
    prior = read_manifest(manifest)
    already_replaced = {r["photos_uuid"] for r in prior}
    uuids, missing = export_uuids(
        args.export_db or os.path.join(folder, EXPORT_DB),
        [p["file"] for p in plan])
    if missing:
        raise Fail("no Photos UUID in the export database for: "
                   + ", ".join(missing))
    todo = []
    for p in plan:
        p["uuid"] = uuids[p["file"]]
        if p["model"] == "lanczos":
            print(f"skip (plain enlarge, nothing gained in the library): "
                  f"{p['file']}", file=sys.stderr)
        elif p["uuid"] in already_replaced and not args.allow_edited:
            print(f"skip (already replaced, in {manifest}; --allow-edited "
                  f"replaces it again): {p['file']}")
        elif jpeg_orientation(p["src"]) != 1:
            raise Fail(f"{p['src']} is not an upright JPEG (EXIF Orientation "
                       "must be 1 or absent).")
        elif any(c in p["src"] for c in "\t\n\r"):
            raise Fail(f"tab or newline in a path: {p['src']!r}")
        else:
            todo.append(p)
    if args.limit is not None:
        if args.limit < 1:
            raise Fail("--limit must be 1 or more.")
        todo = todo[:args.limit]
    if not todo:
        print("Nothing to replace.")
        return 0
    tsv = os.path.join(work, "photos-replace.tsv")
    with open(tsv, "w", encoding="utf-8") as f:
        for p in todo:
            f.write(f"{p['uuid']}\t{p['src']}\t{model_dir(p['model'])}\n")
    bindir = build_helper()
    _, recs = run_helper("check", tsv, bindir)
    edited = check_assets(todo, recs, args.allow_edited)
    for p in todo:
        a = p["asset"]
        print(f"{'would replace' if args.dry_run else 'replace'} {p['file']} "
              f"({p['uuid']}): {a['width']}x{a['height']} -> "
              f"{p['res']['w']}x{p['res']['h']}"
              + (" [replaces an earlier edit]" if p["file"] in edited else ""))
    if args.dry_run:
        print(f"Dry run: Photos access OK, {len(todo)} photo(s) would change. "
              "Nothing was written to the library or the archive.")
        return 0
    # Originals are archived first; the manifest (which later runs read as
    # "already replaced") is written only for photos Photos actually saved.
    rows = archive_originals(todo, archive, folder,
                             backup_dir(args, folder))
    print(f"Archived {len(rows)} original(s) to {archive}")
    uuid_file = os.path.join(work, "photos-replace-uuids.txt")
    with open(uuid_file, "w", encoding="utf-8") as f:
        f.write("".join(p["uuid"] + "\n" for p in todo))
    before = None if args.no_verify else osxphotos_snapshot(uuid_file)
    rc, recs = run_helper("apply", tsv, bindir, args.allow_edited)
    replaced = [x for x in recs if x.get("status") == "replaced"]
    for x in recs:
        if x.get("status") and x["status"] != "replaced":
            print(f"{x['status']}: {x.get('uuid')}", file=sys.stderr)
    ok = {x["uuid"] for x in replaced}
    if ok:
        write_archive_docs(archive, write_manifest(
            manifest, prior, [r for r in rows if r["photos_uuid"] in ok]))
    if rc or not replaced:
        raise Fail(f"Photos did not save the edits: "
                   f"{helper_error(recs) or 'see above'}. The archive is in "
                   f"{archive}; the library is unchanged.")
    print(f"Replaced {len(replaced)} of {len(todo)} photo(s) in Photos.")
    after = None if before is None else osxphotos_snapshot(uuid_file)
    if after is not None:
        diffs = compare_snapshots(before, after)
        for u, k, a, b in diffs:
            print(f"  changed {k} on {u}: {a!r} -> {b!r}", file=sys.stderr)
        print(f"Metadata check (osxphotos): {len(diffs)} difference(s) in "
              + ", ".join(VERIFY_FIELDS) + ".")
    else:
        print("Verify: osxphotos query --uuid-from-file "
              f"{uuid_file} --json, and compare date, original_filename, "
              "location, albums and persons with a query from before.")
    print("Undo one photo in Photos with Edit > Revert to Original.")
    return 1 if len(replaced) < len(todo) else 0


# ---------------------------------------------------------------------- main


def add_selection(p):
    p.add_argument("folder", help="photos folder (the one the book reads)")
    p.add_argument("--book", help="rendered book.json (pages[].photos[].file)")
    p.add_argument("--cover", nargs="*", help="cover/pinned photo names "
                   "(FILE or FILE@x,y)")
    p.add_argument("--files", nargs="*", help="photo names in the folder")
    p.add_argument("--list", help="text file, one photo name per line")
    p.add_argument("--threshold", type=int, default=THRESHOLD,
                   help="long side in px below which a photo is low res "
                   f"(default {THRESHOLD})")


def build_parser():
    ap = argparse.ArgumentParser(
        description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("check", help="list low-resolution printed photos")
    add_selection(c)
    c.add_argument("--json", action="store_true", help="machine-readable output")
    c.set_defaults(fn=cmd_check)
    r = sub.add_parser("run", help="upscale and build the comparison page")
    add_selection(r)
    r.add_argument("--work", required=True, help="work dir (never the folder)")
    r.add_argument("--method", choices=["upscayl", "lanczos"], default="upscayl")
    r.add_argument("--model", action="append", help="Upscayl model; repeat to "
                   f"compare (default {DEFAULT_MODEL}); known: "
                   + ", ".join(MODELS))
    r.add_argument("--all", action="store_true",
                   help="also process photos above the threshold")
    r.add_argument("--title", help="comparison page title")
    r.add_argument("--max-long", type=int, default=MAX_LONG)
    r.add_argument("--lanczos-long", type=int, default=LANCZOS_LONG)
    r.add_argument("--upscayl-bin",
                   default=os.environ.get("UPSCAYL_BIN", UPSCAYL_BIN))
    r.add_argument("--upscayl-models",
                   default=os.environ.get("UPSCAYL_MODELS", UPSCAYL_MODELS))
    r.set_defaults(fn=cmd_run)
    a = sub.add_parser("apply", help="install approved results, with backup")
    add_selection(a)
    a.add_argument("--work", required=True)
    a.add_argument("--model", help="model to install (default: the first "
                   "result of each photo)")
    a.add_argument("--approved", help="JSON from the page's Copy button: "
                   '[{"file": ..., "model": ...}]')
    a.add_argument("--backup-dir", help="default: FOLDER-preupscale (sibling)")
    a.add_argument("--dry-run", action="store_true")
    a.set_defaults(fn=cmd_apply)
    pr = sub.add_parser("photos-replace", help="save approved results into "
                        "Apple Photos as edits (macOS)")
    add_selection(pr)
    pr.add_argument("--work", required=True)
    pr.add_argument("--archive", required=True, help="folder for the "
                    "originals, manifest.csv and README.md (owner's choice)")
    pr.add_argument("--model", help="model to use (default: the first result "
                    "of each photo)")
    pr.add_argument("--approved", help="JSON from the page's Copy button")
    pr.add_argument("--export-db", help=f"default: FOLDER/{EXPORT_DB}")
    pr.add_argument("--backup-dir", help="where apply kept the folder's "
                    "originals (default: FOLDER-preupscale)")
    pr.add_argument("--allow-edited", action="store_true",
                    help="also replace photos that already have an edit")
    pr.add_argument("--limit", type=int, help="only the first N (use 1 to "
                    "test on one photo)")
    pr.add_argument("--no-verify", action="store_true",
                    help="skip the osxphotos before/after metadata check")
    pr.add_argument("--dry-run", action="store_true",
                    help="check Photos access and list changes; write nothing")
    pr.set_defaults(fn=cmd_photos_replace)
    return ap


def main(argv=None):
    args = build_parser().parse_args(argv)
    try:
        return args.fn(args)
    except (Fail, OSError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main())
