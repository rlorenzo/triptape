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

Selection (check, run, apply): --book reads pages[].photos[].file from a
rendered book.json (cover pins are not in it); --cover and --files add names; with none
of these every image in FOLDER is considered.

Needs ffmpeg (run) and exiftool (apply). Upscayl is only needed for
--method upscayl; set --upscayl-bin / --upscayl-models or UPSCAYL_BIN /
UPSCAYL_MODELS to override the macOS defaults. Python 3 stdlib only.
"""
import argparse
import html
import json
import os
import re
import shutil
import struct
import subprocess
import sys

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
UPSCAYL_BIN = "/Applications/Upscayl.app/Contents/Resources/bin/upscayl-bin"
UPSCAYL_MODELS = "/Applications/Upscayl.app/Contents/Resources/models"
IMAGE_EXT = (".jpg", ".jpeg", ".png", ".heic", ".tif", ".tiff", ".webp")
JPEG_EXT = (".jpg", ".jpeg")


class Fail(Exception):
    pass


# ---------------------------------------------------------------- image size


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


def sh(cmd):
    r = subprocess.run(cmd, capture_output=True, text=True)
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
        sh([args.upscayl_bin, "-i", orig_png, "-o", tmp_png, "-m",
            args.upscayl_models, "-n", model, "-s", "4", "-f", "png"])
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
            key = prior_item["key"]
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


def cmd_apply(args):
    need("exiftool", "Install exiftool (brew install exiftool).")
    folder, work = os.path.abspath(args.folder), os.path.abspath(args.work)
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
    if not wanted:
        raise Fail("Nothing to apply: no approved or selected photo is in "
                   "this work dir's meta.json.")
    bak = args.backup_dir or folder.rstrip(os.sep) + "-preupscale"
    if not args.dry_run:
        os.makedirs(bak, exist_ok=True)
    done = 0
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
        if os.path.basename(n) != n or n in ("", ".", ".."):
            raise Fail(f"unsafe file name in meta.json: {n!r}")
        dst, saved = os.path.join(folder, n), os.path.join(bak, n)
        if not n.lower().endswith(JPEG_EXT):
            print(f"skip (not a JPEG, results are JPEG): {n}", file=sys.stderr)
            continue
        if os.path.exists(saved):
            print(f"skip (already installed; backup exists): {n}")
            continue
        if not os.path.isfile(dst):
            print(f"skip (missing in folder): {n}", file=sys.stderr)
            continue
        src = os.path.realpath(os.path.join(work, res["path"]))
        work_real = os.path.realpath(work)
        if os.path.commonpath([work_real, src]) != work_real:
            raise Fail(f"unsafe result path in meta.json: {res['path']!r}")
        if args.dry_run:
            print(f"would install {n} ({model}) {it['w']}x{it['h']} -> "
                  f"{res['w']}x{res['h']}")
            continue
        new = dst + ".new.jpg"
        backed_up = False
        try:
            shutil.copy(src, new)
            # Pixels are upright now: copy dates, GPS and camera from the
            # current copy and force Orientation to 1.
            sh(["exiftool", "-q", "-q", "-overwrite_original", "-TagsFromFile",
                dst, "-AllDates", "-gps:all", "-Make", "-Model",
                "-Orientation#=1", new])
            # Back up last: a backup marks the photo installed, so a failure
            # before the swap must not leave one behind.
            shutil.copy2(dst, saved)
            backed_up = True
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
