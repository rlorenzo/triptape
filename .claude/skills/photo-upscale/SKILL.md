---
name: photo-upscale
description: Before EVERY TripTape photo book render, check for low-resolution photos headed for print and suggest upscaling them. Use when about to render or re-render a book (pages, covers, pinned cover tiles), when a book preflight warns about dpi, or when the owner asks to upscale or sharpen photos. Builds a before/after slider page for the owner to approve, then installs approved results non-destructively, and can optionally save them into the owner's Apple Photos library as revertible edits.
---

# Photo upscale for books

**When:** before every book render, once the photo selection is settled, and again if the owner swaps photos in. Not for films, and never on a film project the owner has edited (see CLAUDE.md, "Owner edits are sacred"). This is for book photo folders.

Tool: `scripts/upscale-photos.py` (Python 3 stdlib, plus ffmpeg and exiftool; `swiftc` for the optional Photos step). The AI step uses Upscayl, free and open source, running locally: `brew install --cask upscayl`. Override the macOS paths with `--upscayl-bin` / `--upscayl-models` or `UPSCAYL_BIN` / `UPSCAYL_MODELS`. Use an ffmpeg with the usual codecs; plain Homebrew `ffmpeg` is enough here.

## 1. Check

```sh
python3 scripts/upscale-photos.py check PHOTOS_DIR --book RUN/book/book.json --cover COVER_PIN_FILES... --json
```

- `--book` reads `pages[].photos[].file` from a rendered `book.json`. Before a first render there is none: pass `--files` / `--list`, or no selection to check the whole folder.
- Photos pinned to the cover (and back cover) are printed too, but `book.json` does not list them (its `cover` is the rendered image). Pass them with `--cover`.
- Low res means a long side under 2600 px (`--threshold`). Exit 1 means some are low, 0 none, 2 a usage error. The JSON lists `low[]` with `file`, `w`, `h`.
- The render's own preflight is separate: it warns at 200 to 299 dpi at the slot and blocks below 200 dpi. This check is earlier and stricter, on purpose.

If nothing is low, say so in one line and render.

## 2. Offer it to the owner

Say what you found and what it costs, plainly. For example:

> 14 of the photos in this book are small (the smallest is 800x533), so they will print soft. I can enlarge them with Upscayl, a free tool that runs on this Mac. Nothing leaves the machine and your originals are not touched. It takes a few seconds to a minute per photo. I'll put a before/after page on the NAS for you to approve before I replace anything. Limits: it adds believable detail, it does not recover real detail, and it can distort small faces (I will handle those separately). Want me to go ahead?

Wait for a yes before running anything long.

## 3. Small faces: do not AI-upscale

AI upscaling destroys small faces. An 800x533 group photo of about 60 people came out with melted, distorted faces. For any photo where faces are small (roughly under 60 px tall in the source) and for large group shots:

- Do not use Upscayl. Use `--method lanczos`: a plain enlarge with light unsharp (`scale=W:-2:flags=lanczos,unsharp=5:5:0.6`).
- Print it smaller (a half page or less) and tell the owner it will be soft.
- Run these in a separate `run` from the AI photos, with their own work dir and page.

To decide, look at the photo (a contact sheet is too small; view the source at 100% around the faces). When unsure, run both and let the 100% view decide.

## 4. Build the comparison page

```sh
W="/Volumes/Shared/Photos/Photo Books/upscale-compare/<book-name>"
python3 scripts/upscale-photos.py run PHOTOS_DIR --work "$W" --files a.jpg b.jpg --title "<Book> upscale comparison"
# Faces and groups, no AI:
python3 scripts/upscale-photos.py run PHOTOS_DIR --work "$W-lanczos" --method lanczos --files group.jpg
# A few portraits, several models side by side:
python3 scripts/upscale-photos.py run PHOTOS_DIR --work "$W-models" --model upscayl-standard-4x --model high-fidelity-4x --model ultramix-balanced-4x --files portrait.jpg
```

- Put the work dir on the NAS under `/Volumes/Shared/Photos/Photo Books/` (the owner reviews pages there). If the NAS is not mounted, work on local fast storage and copy the finished folder over. `--work` must not be inside the photos folder; sources are only read.
- Without `--files`, `run` takes every selected photo below the threshold (`--all` includes the rest). Selection options match `check`.
- Output: `WORK/site/index.html` (open it from the NAS), `WORK/meta.json`, `WORK/up/<model>/` full-size results (long side capped at 4000 px, JPEG quality 2), `WORK/orig/` upright PNGs.
- The page: left is the original enlarged, right is the result, drag the divider. Zoom buttons (2x, 4x) follow the pointer so faces are easy to inspect, "Open full size" shows the real file, and with several models a button row switches the right side. Each photo has an Approve box and "Copy approved list" gives JSON for `apply`.
- Available models: `upscayl-standard-4x` (default), `upscayl-lite-4x`, `high-fidelity-4x`, `ultramix-balanced-4x`, `remacri-4x`, `ultrasharp-4x`, `digital-art-4x`.
- Re-running with more models into the same work dir keeps earlier results.

Before telling the owner, open a few full-size results yourself and look at faces at 100%. Move any that look wrong to the lanczos run.

## 5. Approval

Send the owner the path or link to `index.html` and ask them to tick the ones they like and paste the copied list back (or say "all but 3 and 7"). Never replace anything before that. Keep the page after approval; it is the record of what was approved.

## 6. Apply, rescan, render

```sh
python3 scripts/upscale-photos.py apply PHOTOS_DIR --work "$W" --approved approved.json --dry-run
python3 scripts/upscale-photos.py apply PHOTOS_DIR --work "$W" --approved approved.json
```

- Each previous copy goes to the sibling `PHOTOS_DIR-preupscale/` and is never overwritten, so a second run skips photos already installed (restore by copying back from it).
- The result is upright, so Orientation is set to 1, and dates, GPS, Make and Model are copied from the previous copy with exiftool. Without this the book sorts the photo wrong or prints it sideways.
- Only JPEGs are installed (results are JPEG). `apply` never touches the owner's library, only the book's photos folder; putting the results into Photos is the separate, optional step 7.
- Then rescan the photos folder so the book sees the new sizes, and re-run `check` (it should be clean except for the lanczos ones), then render. Rescan only a book photo folder, never a film project the owner has edited.

## 7. Optional: putting approved upscales into Apple Photos

Offer this once the owner has approved the results and the book is fine, when the book's photos folder is an `osxphotos export` of their library (it has a `.osxphotos_export.db`, which records each file's Photos UUID). It makes the better versions show up everywhere the library does, not just in this book. macOS only. It is optional: ask, do not assume.

What to tell the owner, for example:

> I can also put the 12 approved upscales into your Photos library. Each one is saved as an edit of the same photo, like an edit you make in Photos, so it keeps its date, place, people, albums, caption, favourite and file name, and Photos keeps the original (Edit > Revert to Original brings it back). Before that I copy the originals to a folder you choose, with a list and a README explaining what was done and how to undo or redo it. I'll test one photo first. Where should the originals go? (Two of these already have edits in Photos; those edits would be replaced, so I'll leave them out unless you say otherwise.)

```sh
A="<owner-chosen archive folder>"
# 1. Read-only check: Photos access, every UUID found, which are already edited.
python3 scripts/upscale-photos.py photos-replace PHOTOS_DIR --work "$W" --approved approved.json --archive "$A" --dry-run
# 2. One photo first, then have the owner look at it in Photos.
python3 scripts/upscale-photos.py photos-replace PHOTOS_DIR --work "$W" --approved approved.json --archive "$A" --limit 1
# 3. The rest (photos already in the manifest are skipped).
python3 scripts/upscale-photos.py photos-replace PHOTOS_DIR --work "$W" --approved approved.json --archive "$A"
```

- **Permission:** the terminal app needs Photos access with full access (System Settings > Privacy & Security > Photos). The first run asks; if it says "no Photos access", have the owner allow it and run again.
- **How it works:** `scripts/photos-replace.swift` is compiled on demand with `swiftc` (cached in `~/Library/Caches/triptape/photos-replace`). Each JPEG is written as the rendered content of a `PHContentEditingOutput` with adjustment data `com.triptape.upscale`, and the whole batch is saved in one `performChanges`. Results must be upright JPEGs (Orientation 1), which `run` produces.
- **Only approved photos:** it reads the same `--approved` list (or `--model` / selection) as `apply`, and only touches those UUIDs. Lanczos results are skipped (a plain enlarge gains nothing in the library). Large group photos with small faces must not be in the approved list at all: AI upscaling distorts them.
- **Already edited:** a photo that has an edit in Photos was exported as its edited render, so the upscale includes that edit, but saving it replaces the old adjustments (they can no longer be tweaked; Revert to Original still works). It is refused unless `--allow-edited`; ask the owner first. Live Photos and videos are refused.
- **Archive first:** before anything changes, each photo's pre-upscale file (from `PHOTOS_DIR-preupscale/` when `apply` ran, else the folder) is copied to `--archive` (never inside the photos folder or work dir). Once Photos confirms the save, the archive gets `manifest.csv` rows for exactly the photos it saved (later runs skip those) (`file, photos_uuid, library_filename, taken, original_pixels, upscaled_pixels, method`), a generated `README.md` (why the files are there, what was done, how to revert, how to retry later with a better upscaler) and a copy of the Swift program. A later run adds to the same archive. Put it somewhere durable that the owner picks (for example cold storage), not a scratch dir.
- **Verify:** with `osxphotos` installed it queries the photos before and after (`osxphotos query --uuid-from-file WORK/photos-replace-uuids.txt --json`) and prints how many of date, original file name, location, albums, persons, title, description, keywords, favourite and hidden changed. Expect 0. Without osxphotos, run that query yourself before and after and compare. Then open a couple in Photos at 100%.
- **Exit codes:** 0 all replaced, 1 some were not (missing, no input; the manifest lists only those that were), 2 refused before any change.
- **Revert:** per photo, Photos > Edit > Revert to Original. To redo later with a better upscaler, follow the archive's README (run `run` on the archived files, then `photos-replace --allow-edited --export-db <original export>/.osxphotos_export.db` with a new `--archive`).
- Never run it on photos the owner has not approved. Run it only on the owner's Mac, signed in to their library.

## Gotchas

- Run `check` against the folder the book actually reads, not the library.
- Do not put the owner's name, real photo file names or family names in the repo; examples here are generic.
- After the render, the normal book review (agent-photo-book-review) still applies.
