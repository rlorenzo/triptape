//! A print-ready dust jacket for a hardcover photo book, made from the
//! book's own cover pictures (`cover.jpg` and `back-cover.jpg`).
//!
//! The jacket is one sheet, laid out left to right as back flap | back
//! panel | spine | front panel | front flap, sized from the measured book.
//! Each panel's picture runs [`ART_PAST_FOLD_IN`] past its folds, so a fold
//! a little off its mark shows art, not a line of the wrong colour. Crop
//! marks and fold ticks sit in a slug outside the bleed, so nothing extra
//! prints on the jacket itself.

use crate::render_book::{
    page_crop, save_jpg, text_width_em, BOOK_SANS, BOOK_SERIF, PAGE_BG, PX_PER_IN,
};
use crate::titlecard::esc;
use std::path::{Path, PathBuf};
use std::process::Command;

/// How far each panel's picture runs past its folds (in).
pub const ART_PAST_FOLD_IN: f64 = 0.125;

/// Text keeps at least this far from every fold and trim edge (in).
pub const TEXT_CLEAR_IN: f64 = 0.25;

/// Room around the bleed for crop marks and fold ticks (in).
pub const SLUG_IN: f64 = 0.5;

/// Smallest spine type (pt) that still reads; a thinner spine stays plain.
pub const SPINE_MIN_PT: f64 = 7.0;

/// Largest spine type (pt): bigger looks shouty on a thick book.
const SPINE_MAX_PT: f64 = 24.0;

/// Flap blurbs longer than this would not fit a flap at a readable size.
pub const FLAP_TEXT_MAX_CHARS: usize = 600;

/// Flap blurb type size (pt).
const FLAP_PT: f64 = 11.0;

/// Preview resolution (pixels per inch of the whole sheet).
const PREVIEW_PPI: u32 = 60;

/// The book's measurements and the jacket's print allowances, in inches.
#[derive(Debug, Clone, PartialEq)]
pub struct JacketSpec {
    /// Width of one cover board, spine hinge to fore edge.
    pub board_w: f64,
    /// Height of the cover board, top to bottom.
    pub board_h: f64,
    /// Thickness across the spine, cover to cover.
    pub spine: f64,
    /// Width of each flap that tucks inside the cover.
    pub flap: f64,
    /// Art beyond the trim on every side.
    pub bleed: f64,
    /// Extra width per panel so the jacket rounds the board's fore edge.
    pub ease: f64,
    /// Crop marks and fold ticks in a slug around the bleed.
    pub marks: bool,
}

impl Default for JacketSpec {
    /// An 11 x 8.5 in landscape hardcover of about 20 pages, measured from
    /// the outside of its boards.
    fn default() -> Self {
        JacketSpec {
            board_w: 11.30,
            board_h: 8.77,
            spine: 0.65,
            flap: 3.0,
            bleed: 0.125,
            ease: 0.125,
            marks: true,
        }
    }
}

/// A validated jacket layout, in inches. `x` positions are measured from
/// the left trim edge.
#[derive(Debug, Clone, PartialEq)]
pub struct JacketGeometry {
    pub spec: JacketSpec,
    /// Width of each panel (board width plus ease).
    pub panel_w: f64,
    /// Trimmed jacket size.
    pub trim_w: f64,
    pub trim_h: f64,
    /// The four folds, left to right: back flap | back panel | spine |
    /// front panel | front flap.
    pub folds: [f64; 4],
    /// Slug around the bleed (0 without marks).
    pub slug: f64,
}

/// Check `v` is a finite number within `lo..=hi`.
fn in_range(name: &str, v: f64, lo: f64, hi: f64, hint: &str) -> Result<(), String> {
    if !v.is_finite() || v < lo || v > hi {
        return Err(format!(
            "--{name} {v} in is out of range: want {lo} to {hi} in ({hint})"
        ));
    }
    Ok(())
}

impl JacketSpec {
    /// The layout for these measurements, or what is wrong with them.
    pub fn geometry(&self) -> Result<JacketGeometry, String> {
        in_range(
            "board-width",
            self.board_w,
            3.0,
            24.0,
            "one cover board, spine hinge to fore edge",
        )?;
        in_range(
            "board-height",
            self.board_h,
            3.0,
            24.0,
            "the cover board, top to bottom",
        )?;
        in_range(
            "spine",
            self.spine,
            0.05,
            4.0,
            "cover to cover across the spine, measured with calipers",
        )?;
        in_range("flap", self.flap, 1.0, 6.0, "each flap's width")?;
        in_range("bleed", self.bleed, 0.0, 0.5, "0.125 is usual")?;
        in_range(
            "ease",
            self.ease,
            0.0,
            0.5,
            "extra per panel to round the fore edge",
        )?;
        let panel_w = self.board_w + self.ease;
        if self.flap > panel_w / 2.0 {
            return Err(format!(
                "--flap {} in is more than half the panel ({panel_w:.3} in): the flaps would meet inside the cover",
                self.flap
            ));
        }
        let folds = [
            self.flap,
            self.flap + panel_w,
            self.flap + panel_w + self.spine,
            self.flap + 2.0 * panel_w + self.spine,
        ];
        Ok(JacketGeometry {
            spec: self.clone(),
            panel_w,
            trim_w: 2.0 * self.flap + 2.0 * panel_w + self.spine,
            trim_h: self.board_h,
            folds,
            slug: if self.marks { SLUG_IN } else { 0.0 },
        })
    }
}

impl JacketGeometry {
    /// The PDF page: trim, bleed and slug.
    pub fn page_in(&self) -> (f64, f64) {
        let m = 2.0 * (self.spec.bleed + self.slug);
        (self.trim_w + m, self.trim_h + m)
    }

    /// Where the trim's top-left corner sits on the page.
    fn origin(&self) -> (f64, f64) {
        let o = self.spec.bleed + self.slug;
        (o, o)
    }

    /// The spine title's type size (pt), or `None` when `title` would not
    /// read on this spine: it must sit [`ART_PAST_FOLD_IN`] clear of the
    /// art on each side and [`TEXT_CLEAR_IN`] clear of the top and bottom.
    pub fn spine_text_pt(&self, title: &str) -> Option<f64> {
        if title.trim().is_empty() {
            return None;
        }
        // Across the spine: the band of plain colour between the two
        // panels' art, a little inside it.
        let across = self.spec.spine - 2.0 * ART_PAST_FOLD_IN - 0.04;
        let by_width = across * 72.0;
        // Along the spine: the title's length at that size.
        let along = (self.trim_h - 2.0 * TEXT_CLEAR_IN) * 72.0;
        let em = text_width_em(title).max(0.1);
        let pt = by_width.min(along / em).min(SPINE_MAX_PT);
        (pt >= SPINE_MIN_PT).then_some(pt)
    }
}

/// What to print on a jacket.
#[derive(Debug, Clone)]
pub struct JacketInput<'a> {
    pub front: &'a Path,
    pub back: &'a Path,
    pub title: &'a str,
    pub front_flap_text: Option<&'a str>,
    pub back_flap_text: Option<&'a str>,
}

/// The files a jacket render wrote.
#[derive(Debug, Clone)]
pub struct JacketReport {
    pub pdf: PathBuf,
    pub preview: PathBuf,
    pub guide: PathBuf,
    pub notes: Vec<String>,
}

/// Check a flap blurb fits a flap.
fn check_flap_text(name: &str, t: Option<&str>) -> Result<(), String> {
    match t {
        Some(t) if t.chars().count() > FLAP_TEXT_MAX_CHARS => Err(format!(
            "--{name} is {} characters; keep it under {FLAP_TEXT_MAX_CHARS} so it fits the flap",
            t.chars().count()
        )),
        _ => Ok(()),
    }
}

/// `inches` in print pixels at [`PX_PER_IN`].
fn px(inches: f64) -> u32 {
    (inches * PX_PER_IN).round().max(1.0) as u32
}

/// A Typst string literal showing `t` as plain text (no markup).
fn typ_str(t: &str) -> String {
    format!("#\"{}\"", esc(t).replace('\n', "\\n").replace('\r', ""))
}

/// Typst for a box of `fill` at `(x, y)` sized `w`x`h` (page inches).
fn rect_typ(x: f64, y: f64, w: f64, h: f64, fill: &str) -> String {
    format!(
        "#place(top + left, dx: {x:.4}in, dy: {y:.4}in, rect(width: {w:.4}in, height: {h:.4}in, fill: {fill}, stroke: none))\n"
    )
}

/// Typst for a hairline from `(x1, y1)` to `(x2, y2)` (page inches).
fn line_typ(x1: f64, y1: f64, x2: f64, y2: f64, dashed: bool) -> String {
    let dash = if dashed { ", dash: \"dashed\"" } else { "" };
    format!(
        "#place(top + left, line(start: ({x1:.4}in, {y1:.4}in), end: ({x2:.4}in, {y2:.4}in), stroke: (paint: black, thickness: 0.25pt{dash})))\n"
    )
}

/// Crop marks at the trim corners and fold ticks at the folds, all in the
/// slug: each starts a little outside the bleed and runs outwards.
fn marks_typ(g: &JacketGeometry) -> String {
    let (ox, oy) = g.origin();
    let b = g.spec.bleed;
    let gap = 0.0625;
    let len = (g.slug - gap - 0.06).max(0.1);
    let mut t = String::new();
    let xs = [ox, ox + g.trim_w];
    let ys = [oy, oy + g.trim_h];
    for (i, &x) in xs.iter().enumerate() {
        for (j, &y) in ys.iter().enumerate() {
            // Outward directions from this corner.
            let sx = if i == 0 { -1.0 } else { 1.0 };
            let sy = if j == 0 { -1.0 } else { 1.0 };
            // Vertical mark above/below the corner, horizontal one beside it.
            let y0 = y + sy * (b + gap);
            t.push_str(&line_typ(x, y0, x, y0 + sy * len, false));
            let x0 = x + sx * (b + gap);
            t.push_str(&line_typ(x0, y, x0 + sx * len, y, false));
        }
    }
    for f in g.folds {
        let x = ox + f;
        let top = oy - b - gap;
        t.push_str(&line_typ(x, top, x, top - len, true));
        let bottom = oy + g.trim_h + b + gap;
        t.push_str(&line_typ(x, bottom, x, bottom + len, true));
    }
    // A label in the slug, so the sheet explains itself at the printer,
    // starting past the first fold tick so it never crosses one.
    let label = format!(
        "Dust jacket · trim {:.3} x {:.3} in · bleed {} in · solid ticks: trim · dashed ticks: folds",
        g.trim_w, g.trim_h, g.spec.bleed
    );
    t.push_str(&format!(
        "#place(top + left, dx: {:.4}in, dy: {:.4}in, text(font: {BOOK_SANS}, size: 6pt, fill: black)[{}])\n",
        ox + g.folds[0] + 0.5,
        oy + g.trim_h + b + gap,
        typ_str(&label)
    ));
    t
}

/// The jacket's Typst source. `back_art` and `front_art` are image files
/// beside the source, already cut to their boxes at 300 dpi.
fn jacket_typ(g: &JacketGeometry, input: &JacketInput, back_art: &str, front_art: &str) -> String {
    let (pw, ph) = g.page_in();
    let (ox, oy) = g.origin();
    let b = g.spec.bleed;
    let bg = format!("rgb({}, {}, {})", PAGE_BG[0], PAGE_BG[1], PAGE_BG[2]);
    let mut t = format!(
        "#set page(width: {pw:.4}in, height: {ph:.4}in, margin: 0in, fill: white)\n#set text(font: {BOOK_SERIF}, fill: white, number-type: \"lining\")\n"
    );
    // The theme colour under everything inside the bleed: flaps and spine.
    t.push_str(&rect_typ(
        ox - b,
        oy - b,
        g.trim_w + 2.0 * b,
        g.trim_h + 2.0 * b,
        &bg,
    ));
    // Panels, each running past its folds.
    let art_h = g.trim_h + 2.0 * b;
    let art_w = g.panel_w + 2.0 * ART_PAST_FOLD_IN;
    for (x, file) in [(g.folds[0], back_art), (g.folds[2], front_art)] {
        t.push_str(&format!(
            "#place(top + left, dx: {:.4}in, dy: {:.4}in, image(\"{}\", width: {art_w:.4}in, height: {art_h:.4}in, fit: \"cover\"))\n",
            ox + x - ART_PAST_FOLD_IN,
            oy - b,
            esc(file)
        ));
    }
    // Spine title, reading top to bottom.
    if let Some(pt) = g.spine_text_pt(input.title) {
        t.push_str(&format!(
            "#place(top + left, dx: {:.4}in, dy: {oy:.4}in, box(width: {:.4}in, height: {:.4}in, align(center + horizon, rotate(90deg, reflow: true, text(size: {pt:.2}pt, weight: \"semibold\", tracking: 0.06em, top-edge: \"cap-height\", bottom-edge: \"baseline\")[{}]))))\n",
            ox + g.folds[1],
            g.spec.spine,
            g.trim_h,
            typ_str(input.title.trim())
        ));
    }
    // Flap blurbs, clear of the trim and the fold.
    let flap_box = g.spec.flap - 2.0 * TEXT_CLEAR_IN;
    let flaps = [
        (0.0, input.back_flap_text),
        (g.folds[3], input.front_flap_text),
    ];
    for (x, text) in flaps {
        let Some(text) = text.map(str::trim).filter(|t| !t.is_empty()) else {
            continue;
        };
        t.push_str(&format!(
            "#place(top + left, dx: {:.4}in, dy: {:.4}in, block(width: {flap_box:.4}in, height: {:.4}in, align(horizon, par(leading: 0.6em, justify: false, text(size: {FLAP_PT}pt)[{}]))))\n",
            ox + x + TEXT_CLEAR_IN,
            oy + TEXT_CLEAR_IN,
            g.trim_h - 2.0 * TEXT_CLEAR_IN,
            typ_str(text)
        ));
    }
    if g.spec.marks {
        t.push_str(&marks_typ(g));
    }
    t
}

/// Run `typst compile` on `typ`, writing `out` (`extra` adds flags).
fn typst_compile(typst_bin: &str, typ: &Path, out: &Path, extra: &[&str]) -> Result<(), String> {
    let st = triptape_core::process::output(
        Command::new(typst_bin)
            .arg("compile")
            .args(extra)
            .args(crate::fonts::typst_args())
            .arg(typ)
            .arg(out),
    )
    .map_err(|e| format!("spawn {typst_bin}: {e}"))?;
    if !st.status.success() {
        return Err(format!(
            "typst compile failed: {}",
            String::from_utf8_lossy(&st.stderr).trim()
        ));
    }
    Ok(())
}

/// Render the jacket into `out_dir`: `jacket.pdf` (print), `jacket-preview.jpg`
/// and `JACKET-GUIDE.txt`.
pub fn render_jacket(
    spec: &JacketSpec,
    input: &JacketInput,
    out_dir: &Path,
    typst_bin: &str,
) -> Result<JacketReport, String> {
    let g = spec.geometry()?;
    check_flap_text("back-flap-text", input.back_flap_text)?;
    check_flap_text("front-flap-text", input.front_flap_text)?;
    for (what, p) in [("--front", input.front), ("--back", input.back)] {
        if !p.is_file() {
            return Err(format!("{what} {}: no such image", p.display()));
        }
    }
    std::fs::create_dir_all(out_dir).map_err(|e| format!("{}: {e}", out_dir.display()))?;
    let work = tempfile::Builder::new()
        .prefix(".jacket-work")
        .tempdir_in(out_dir)
        .map_err(|e| format!("work dir in {}: {e}", out_dir.display()))?;
    let mut notes = Vec::new();

    // Each panel's picture, cover-fitted at 300 dpi to the box it fills.
    let art = (
        px(g.panel_w + 2.0 * ART_PAST_FOLD_IN),
        px(g.trim_h + 2.0 * spec.bleed),
    );
    for (src, name) in [(input.back, "back.jpg"), (input.front, "front.jpg")] {
        let img = page_crop(src, art).map_err(|e| e.to_string())?;
        if let Ok((w, h)) = image::image_dimensions(src) {
            let dpi = (f64::from(w) / (art.0 as f64 / PX_PER_IN))
                .min(f64::from(h) / (art.1 as f64 / PX_PER_IN));
            if dpi < 250.0 {
                notes.push(format!(
                    "{} is {w}x{h} px: about {dpi:.0} dpi on its panel, soft in print",
                    src.display()
                ));
            }
        }
        save_jpg(&img, &work.path().join(name)).map_err(|e| e.to_string())?;
    }
    if !input.title.trim().is_empty() && g.spine_text_pt(input.title).is_none() {
        notes.push(format!(
            "spine title left off: a {:.3} in spine is too thin for \"{}\" at {SPINE_MIN_PT} pt or more",
            spec.spine, input.title
        ));
    }

    let typ = work.path().join("jacket.typ");
    std::fs::write(&typ, jacket_typ(&g, input, "back.jpg", "front.jpg"))
        .map_err(|e| format!("{}: {e}", typ.display()))?;
    let pdf = out_dir.join("jacket.pdf");
    typst_compile(typst_bin, &typ, &pdf, &[])?;
    let png = work.path().join("preview.png");
    typst_compile(
        typst_bin,
        &typ,
        &png,
        &["--format", "png", "--ppi", &PREVIEW_PPI.to_string()],
    )?;
    let preview = out_dir.join("jacket-preview.jpg");
    let img = image::open(&png)
        .map_err(|e| format!("{}: {e}", png.display()))?
        .to_rgb8();
    save_jpg(&img, &preview).map_err(|e| e.to_string())?;
    let guide = out_dir.join("JACKET-GUIDE.txt");
    std::fs::write(&guide, guide_text(&g, input, &notes))
        .map_err(|e| format!("{}: {e}", guide.display()))?;
    Ok(JacketReport {
        pdf,
        preview,
        guide,
        notes,
    })
}

/// The printing and folding guide written beside the jacket.
pub fn guide_text(g: &JacketGeometry, input: &JacketInput, notes: &[String]) -> String {
    let s = &g.spec;
    let (pw, ph) = g.page_in();
    let spine_title = match g.spine_text_pt(input.title) {
        Some(pt) => format!(
            "\"{}\" at {pt:.1} pt, reading top to bottom",
            input.title.trim()
        ),
        None => "none (the spine is too thin for legible type, or no title)".to_string(),
    };
    let mut t = format!(
        "TripTape dust jacket
====================

Files
  jacket.pdf          print file: one page, sRGB, fonts embedded, art at 300 dpi
  jacket-preview.jpg  a small look at the same page

Sizes used (inches)
  Cover board         {bw:.3} wide x {bh:.3} tall
  Spine               {sp:.3}
  Ease per panel      {ea:.3} (rounds the board's fore edge)
  Panel               {pnl:.3} (board + ease)
  Flap                {fl:.3}
  Trimmed jacket      {tw:.3} x {th:.3}
  Bleed               {bl:.3} on every side
  PDF page            {pw:.3} x {ph:.3} (trim + bleed{slug})
  Spine title         {spine_title}

Left to right: back flap | back panel | spine | front panel | front flap.

Folds, measured from the LEFT trim edge
  1  back flap / back panel     {f1:.3}
  2  back panel / spine         {f2:.3}
  3  spine / front panel        {f3:.3}
  4  front panel / front flap   {f4:.3}
Each panel's picture runs {past} in past its folds, so a fold slightly off
its mark shows art, not a stripe of flap colour.

These sizes are estimates unless you passed your own. Measure the book
before printing for real:
  1. Spine: close the book and measure across the spine, cover to cover,
     with calipers (or a ruler held square). Pass it as --spine.
  2. Board width: from the spine hinge to the fore edge of the front cover.
     Pass it as --board-width.
  3. Board height: top to bottom of the cover board (it overhangs the
     pages a little). Pass it as --board-height.
  4. Check: wrap a strip of paper around the closed book from fore edge to
     fore edge, mark both edges, and lay it flat. Its length should equal
     2 x panel + spine ({wrap:.3} in now). Adjust --ease if it differs.

Before the real print, print a plain-paper mock-up (tile it, or scale it
to a letter sheet and check proportions), cut and fold it around the book,
and check the folds land on the edges and the spine title is centred.

Printing
  The sheet is {pw:.2} in wide: ask a print shop for wide-format (roll)
  printing at 100% scale, no \"fit to page\".
  Stock: about 100 lb gloss or satin text, with matte film lamination so
  it resists scuffs and does not crack at the folds.
  Score all four folds before folding: the dashed ticks in the margins
  mark them; the solid marks at the corners are the trim.
",
        bw = s.board_w,
        bh = s.board_h,
        sp = s.spine,
        ea = s.ease,
        pnl = g.panel_w,
        fl = s.flap,
        tw = g.trim_w,
        th = g.trim_h,
        bl = s.bleed,
        slug = if s.marks {
            format!(" + {:.2} in slug for marks", g.slug)
        } else {
            ", no marks".to_string()
        },
        f1 = g.folds[0],
        f2 = g.folds[1],
        f3 = g.folds[2],
        f4 = g.folds[3],
        past = ART_PAST_FOLD_IN,
        wrap = 2.0 * g.panel_w + s.spine,
    );
    if !notes.is_empty() {
        t.push_str("\nNotes\n");
        for n in notes {
            t.push_str(&format!("  - {n}\n"));
        }
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-9
    }

    #[test]
    fn folds_and_size_follow_the_measurements() {
        let g = JacketSpec::default().geometry().unwrap();
        assert!(close(g.panel_w, 11.425));
        // 2 x 3 + 2 x 11.425 + 0.65
        assert!(close(g.trim_w, 29.5));
        assert!(close(g.trim_h, 8.77));
        let want = [3.0, 14.425, 15.075, 26.5];
        for (f, w) in g.folds.iter().zip(want) {
            assert!(close(*f, w), "{f} vs {w}");
        }
        // Trim + 2 x (bleed + slug).
        let (pw, ph) = g.page_in();
        assert!(close(pw, 29.5 + 2.0 * 0.625));
        assert!(close(ph, 8.77 + 2.0 * 0.625));
        // The right flap ends at the trim.
        assert!(close(g.trim_w - g.folds[3], 3.0));
    }

    #[test]
    fn no_marks_drops_the_slug() {
        let g = JacketSpec {
            marks: false,
            bleed: 0.0,
            ..JacketSpec::default()
        }
        .geometry()
        .unwrap();
        assert_eq!(g.page_in(), (g.trim_w, g.trim_h));
        assert!(!jacket_typ(
            &g,
            &JacketInput {
                front: Path::new("f"),
                back: Path::new("b"),
                title: "2018",
                front_flap_text: None,
                back_flap_text: None,
            },
            "b.jpg",
            "f.jpg"
        )
        .contains("line("));
    }

    #[test]
    fn bad_measurements_are_refused_by_name() {
        let bad = [
            (
                JacketSpec {
                    spine: 0.0,
                    ..JacketSpec::default()
                },
                "--spine",
            ),
            (
                JacketSpec {
                    board_w: -11.0,
                    ..JacketSpec::default()
                },
                "--board-width",
            ),
            (
                JacketSpec {
                    board_h: f64::NAN,
                    ..JacketSpec::default()
                },
                "--board-height",
            ),
            (
                JacketSpec {
                    bleed: 1.0,
                    ..JacketSpec::default()
                },
                "--bleed",
            ),
            (
                JacketSpec {
                    flap: 0.2,
                    ..JacketSpec::default()
                },
                "--flap",
            ),
            (
                JacketSpec {
                    board_w: 4.0,
                    flap: 3.0,
                    ..JacketSpec::default()
                },
                "half the panel",
            ),
            (
                JacketSpec {
                    ease: 2.0,
                    ..JacketSpec::default()
                },
                "--ease",
            ),
        ];
        for (spec, want) in bad {
            let e = spec.geometry().unwrap_err();
            assert!(e.contains(want), "{e} should name {want}");
        }
    }

    #[test]
    fn a_thin_spine_carries_no_title() {
        let g = |spine| {
            JacketSpec {
                spine,
                ..JacketSpec::default()
            }
            .geometry()
            .unwrap()
        };
        let pt = g(0.65).spine_text_pt("2018").unwrap();
        assert!((SPINE_MIN_PT..=SPINE_MAX_PT).contains(&pt));
        // The type fits the colour band between the panels' art.
        assert!(pt / 72.0 <= 0.65 - 2.0 * ART_PAST_FOLD_IN);
        assert_eq!(g(0.3).spine_text_pt("2018"), None);
        assert_eq!(g(0.65).spine_text_pt("  "), None);
        // A long title shrinks to fit the spine's length, then gives up.
        let long = "A very long title that runs on and on and on along the whole of the spine";
        let shrunk = g(0.65).spine_text_pt(long).unwrap();
        assert!(shrunk < pt);
        assert!(shrunk * text_width_em(long) / 72.0 <= 8.77 - 2.0 * TEXT_CLEAR_IN);
        assert_eq!(g(0.65).spine_text_pt(&long.repeat(4)), None);
    }

    #[test]
    fn flap_text_stays_clear_of_folds_and_trim() {
        let g = JacketSpec::default().geometry().unwrap();
        let input = JacketInput {
            front: Path::new("f"),
            back: Path::new("b"),
            title: "2018",
            front_flap_text: Some("Front \"words\" #not [markup]"),
            back_flap_text: Some("Back"),
        };
        let typ = jacket_typ(&g, &input, "b.jpg", "f.jpg");
        let (ox, _) = g.origin();
        // Back flap text starts 0.25 in in from the left trim; front flap
        // text 0.25 in past the last fold; both 2.5 in wide.
        assert!(typ.contains(&format!("dx: {:.4}in", ox + TEXT_CLEAR_IN)));
        assert!(typ.contains(&format!("dx: {:.4}in", ox + g.folds[3] + TEXT_CLEAR_IN)));
        assert!(typ.contains("block(width: 2.5000in"));
        assert!(typ.contains(r#"#"Front \"words\" #not [markup]""#));
        assert!(check_flap_text("x", Some(&"a".repeat(FLAP_TEXT_MAX_CHARS + 1))).is_err());
    }

    /// The `/MediaBox` of a PDF's first page, in points.
    fn media_box(pdf: &[u8]) -> Option<(f64, f64)> {
        let s = String::from_utf8_lossy(pdf);
        let at = s.find("/MediaBox")?;
        let rest = &s[at..];
        let open = rest.find('[')?;
        let close = rest.find(']')?;
        let nums: Vec<f64> = rest[open + 1..close]
            .split_whitespace()
            .filter_map(|n| n.parse().ok())
            .collect();
        (nums.len() == 4).then(|| (nums[2] - nums[0], nums[3] - nums[1]))
    }

    #[test]
    fn renders_a_jacket_from_two_pictures() {
        if !crate::titlecard::typst_available("typst") {
            eprintln!("typst not on PATH; skipping");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let front = dir.path().join("cover.jpg");
        let back = dir.path().join("back-cover.jpg");
        save_jpg(
            &image::RgbImage::from_pixel(330, 255, image::Rgb([200, 60, 40])),
            &front,
        )
        .unwrap();
        save_jpg(
            &image::RgbImage::from_pixel(330, 255, image::Rgb([40, 90, 200])),
            &back,
        )
        .unwrap();
        // A small book keeps the test quick.
        let spec = JacketSpec {
            board_w: 4.0,
            board_h: 3.0,
            spine: 0.5,
            flap: 1.5,
            ..JacketSpec::default()
        };
        let out = dir.path().join("jacket");
        let report = render_jacket(
            &spec,
            &JacketInput {
                front: &front,
                back: &back,
                title: "2018",
                front_flap_text: Some("Our year."),
                back_flap_text: None,
            },
            &out,
            "typst",
        )
        .unwrap();
        for f in [&report.pdf, &report.preview, &report.guide] {
            assert!(f.is_file(), "{} missing", f.display());
        }
        // Low-resolution art is called out.
        assert!(report.notes.iter().any(|n| n.contains("dpi")));
        let (pw, ph) = spec.geometry().unwrap().page_in();
        let (w, h) = media_box(&std::fs::read(&report.pdf).unwrap()).expect("MediaBox");
        assert!((w - pw * 72.0).abs() < 0.5, "{w} vs {}", pw * 72.0);
        assert!((h - ph * 72.0).abs() < 0.5, "{h} vs {}", ph * 72.0);
        let (iw, _) = image::image_dimensions(&report.preview).unwrap();
        assert_eq!(iw, (pw * f64::from(PREVIEW_PPI)).round() as u32);
        let guide = std::fs::read_to_string(&report.guide).unwrap();
        assert!(guide.contains("calipers"));
        assert!(guide.contains("mock-up"));
        // No scratch files are left beside the jacket.
        let left: Vec<_> = std::fs::read_dir(&out)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(left.len(), 3, "{left:?}");
    }
}
