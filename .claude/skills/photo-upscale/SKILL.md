---
name: photo-upscale
description: Before EVERY TripTape photo book render, check for low-resolution photos headed for print and suggest upscaling them. Use when about to render or re-render a book (pages, covers, pinned cover tiles), when a book preflight warns about dpi, or when the owner asks to upscale or sharpen photos. Builds a before/after slider page for the owner to approve, then installs approved results non-destructively.
---

# Photo upscale for books

**When:** before every book render, once the photo selection is settled, and again if the owner swaps photos in. Not for films, and never on a film project the owner has edited (see CLAUDE.md, "Owner edits are sacred"). This is for book photo folders.

Tool: `scripts/upscale-photos.py` (Python 3 stdlib, plus ffmpeg and exiftool). The AI step uses Upscayl, free and open source, running locally: `brew install --cask upscayl`. Override the macOS paths with `--upscayl-bin` / `--upscayl-models` or `UPSCAYL_BIN` / `UPSCAYL_MODELS`. Use an ffmpeg with the usual codecs; plain Homebrew `ffmpeg` is enough here.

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
- Only JPEGs are installed (results are JPEG). The owner's library originals are never touched, only the book's photos folder.
- Then rescan the photos folder so the book sees the new sizes, and re-run `check` (it should be clean except for the lanczos ones), then render. Rescan only a book photo folder, never a film project the owner has edited.

## Gotchas

- Run `check` against the folder the book actually reads, not the library.
- Do not put the owner's name, real photo file names or family names in the repo; examples here are generic.
- After the render, the normal book review (agent-photo-book-review) still applies.
