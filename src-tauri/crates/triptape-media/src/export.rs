//! `export` orchestration: one plan in, three keepsakes out.
//!
//! Honors Sec 5.4 eligibility — disabled keepsakes are skipped with the
//! plain-language reason printed (and recorded in the report), never padded
//! and never failed silently.

use crate::ffmpeg::Capabilities;
use crate::progress::Progress;
use crate::render_book::{self, BookOptions, BookPhoto};
use crate::render_reels::{self, ReelOptions};
use crate::render_video::{self, ResolvedEntry, VideoOptions};
use crate::resolution::Resolution;
use crate::segment_cache::{SegmentCache, SegmentCacheConfig};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use triptape_core::itinerary::asset_day;
use triptape_core::places::Spot;
use triptape_core::plan::{
    check_source_integrity, has_caption, plan_eligibility, trip_day, Integrity,
};
use triptape_core::types::{distinct_assets, AssetKind, Plan, PlanEntry, Rendition};

#[derive(Debug, Clone)]
pub struct ExportOptions {
    pub preset: render_book::BookPreset,
    /// Book page cap; `None` keeps the preset's default max.
    pub book_max_pages: Option<usize>,
    /// The print service the book is made for: its safe zone and page
    /// limit.
    pub book_vendor: render_book::BookVendor,
    pub trip_name: String,
    /// The owner's date line for the film's title card; `None` works it
    /// out from the photos.
    pub title_dates: Option<String>,
    pub typst_bin: String,
    /// Music playlist in order (crossfaded); empty uses the bundled theme.
    pub music_paths: Vec<PathBuf>,
    /// Keep the original film audio at 0.12 under the music bed (default
    /// mutes it; the music is the primary audio).
    pub keep_ambience: bool,
    /// Live Photos in a hero collage play their motion in their cell.
    pub live_collages: bool,
    /// Asset ids of a book the owner approved: the book prints only these
    /// and the owner's pins.
    pub book_approved: Option<std::collections::HashSet<String>>,
    /// The hero film shows the route map after its title too (default
    /// false; the closing recap always plays).
    pub opening_map: bool,
    /// "all" (default), or one keepsake: "video" | "reels" | "book".
    pub only: String,
    /// Hero film frame size (default 4K). Reels stay 1080x1920.
    pub resolution: Resolution,
    /// Hero segments rendered at once; `None` picks the machine default.
    pub jobs: Option<usize>,
    /// Progress sink and cancel flag (default: silent, never cancelled).
    pub progress: Progress,
    /// Reuse rendered hero segments across exports; `None` renders all.
    pub segment_cache: Option<SegmentCacheConfig>,
    /// The owner's itinerary: the closing map travels it, and chapters were
    /// relabelled with it before the plan got here (see
    /// `Db::edited_plan_with`).
    pub itinerary: Option<triptape_core::itinerary::Itinerary>,
    /// Face detection for book crops; `None` crops around the centre.
    pub faces: Option<render_book::FaceFinder>,
    /// Named people's regions per asset (from the photo library): the book
    /// frames photos around them first.
    pub known_faces: HashMap<String, Vec<triptape_core::types::KnownFace>>,
    /// How the itinerary's travel is shown in the film.
    pub map_style: crate::render_video::MapStyle,
    /// The owner's own hop clips, one per hop of the itinerary, in order.
    pub hop_clips: Vec<PathBuf>,
    /// The owner's own picture for the book's back cover.
    pub back_cover: Option<PathBuf>,
    /// The owner's own picture for the book's front cover (the sights
    /// mosaic then takes the back).
    pub front_cover: Option<PathBuf>,
    /// Run the covers' pictures to the edge, with no frame around them
    /// (see [`BookOptions::cover_bleed`]).
    pub cover_bleed: bool,
    /// Folder for the film's scratch files (segments, chunks) instead of
    /// `<out>/.work`: see [`scratch_dir`]. `None` keeps them in `<out>/.work`.
    pub work_dir: Option<PathBuf>,
    /// Render the hero film as a draft for reviewing edits (see
    /// [`VideoOptions::draft`]): `hero-draft.mp4` and its sidecars, beside
    /// any keepsake `hero.mp4`, which is left alone.
    pub draft: bool,
    /// The owner's events, for a year in review: the book is told event by
    /// event (not day by day), holds only photos taken during one, shares
    /// its pages among them as the owner weighed them, and has no route
    /// map. The film likewise opens each event with its dates and name,
    /// leaves out days no event covers and has no route. Reels are
    /// unaffected.
    pub events: Option<triptape_core::events::Events>,
}

/// File stem of the hero film and its sidecars: a draft never takes the
/// keepsake's name, so it can neither replace nor be mistaken for it.
pub fn film_stem(draft: bool) -> &'static str {
    if draft {
        "hero-draft"
    } else {
        "hero"
    }
}

/// Where the hero film's intermediates (segments, pre-joined chunks) go.
/// By default `<out>/.work`. With [`ExportOptions::work_dir`] they go to a
/// folder of their own inside it, named after the output folder so two
/// exports sharing a work dir never share files. On the segment cache's
/// volume a cache hit is then a hard link or an APFS clone, where an output
/// folder on a network share costs a full copy of every segment per export.
/// Finished keepsakes are still staged in `<out>/.work/stage`, beside where
/// they end up, so they move into place with a rename.
pub fn scratch_dir(out_dir: &Path, work_dir: Option<&Path>) -> PathBuf {
    match work_dir {
        None => out_dir.join(".work"),
        Some(d) => {
            let out = std::path::absolute(out_dir).unwrap_or_else(|_| out_dir.to_path_buf());
            let id = blake3::hash(out.to_string_lossy().as_bytes()).to_hex();
            d.join(format!("triptape-work-{}", &id[..12]))
        }
    }
}

/// How the segment cache served one export.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SegmentCacheReport {
    pub dir: String,
    /// Segments taken from the cache / segments the cache was asked for.
    pub reused: usize,
    pub total: usize,
    /// Fresh segments written to the cache.
    pub stored: usize,
    /// Lower-third overlays taken from the cache / asked of it.
    pub overlays_reused: usize,
    pub overlays_total: usize,
    /// Fresh segments left out because they would break the free-space floor.
    pub skipped_low_disk: usize,
    /// Old entries removed to stay within the size cap.
    pub evicted: usize,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Skipped {
    pub keepsake: String,
    pub reason: String,
}

#[derive(Debug, serde::Serialize)]
pub struct ExportReport {
    pub trip_name: String,
    pub video: Option<String>,
    /// The film is a draft for review (`hero-draft.mp4`), not the keepsake.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub draft: bool,
    pub reels: Vec<String>,
    pub book_pages: usize,
    pub skipped: Vec<Skipped>,
    pub fallbacks: Vec<String>,
    pub attribution: Vec<String>,
    /// Present when a segment cache was in use.
    pub segment_cache: Option<SegmentCacheReport>,
    /// How the chunk cache served the film's pre-joined chunks (`reused`
    /// of `total`), when the film was long enough to be joined in chunks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub chunk_cache: Option<SegmentCacheReport>,
}

/// Resolve a plan entry to files from the asset map.
fn resolve_entry(
    plan: &Plan,
    assets: &HashMap<String, triptape_core::types::Asset>,
    entry: &PlanEntry,
) -> Option<ResolvedEntry> {
    let asset_id = entry.asset_id.as_str();
    let a = assets.get(asset_id)?;
    let (still_path, motion_path) = match a.kind {
        AssetKind::Photo => (a.path.clone(), None),
        AssetKind::Video => (a.path.clone(), Some(a.path.clone())),
        AssetKind::LivePhoto => (a.path.clone(), a.companion_path.clone()),
    };
    let frame = plan.frame.get(asset_id).copied();
    Some(ResolvedEntry {
        // The caller's entry, not a lookup by asset id: sibling windows of
        // one clip share the id but not the trim.
        entry: entry.clone(),
        still_path,
        motion_path,
        // A hidden (blank) caption is no caption: the reel falls back to
        // its place, as the book does.
        caption: plan
            .captions
            .get(asset_id)
            .filter(|c| has_caption(Some(c)))
            .cloned(),
        taken_at: a.taken_at,
        tz_offset_secs: a.tz_offset_secs,
        aspect: a.framed_aspect(frame),
        gps: a.gps,
        frame,
        still: plan.still.iter().any(|id| id == asset_id),
    })
}

/// Current (size, mtime) of `path`, in the same form the scanner records.
fn current_size_mtime(path: &Path) -> (Option<u64>, Option<i64>) {
    let Ok(md) = std::fs::metadata(path) else {
        return (None, None);
    };
    let mtime = md
        .modified()
        .ok()
        .map(|m| match m.duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => d.as_secs() as i64,
            Err(e) => -(e.duration().as_secs() as i64),
        });
    (Some(md.len()), mtime)
}

/// Sec 8 pre-render check: compare the original on disk against the
/// planned snapshot (size + mtime, hashing only on mismatch). Changed or
/// missing sources are skipped with a reason rather than silently rendered.
fn verify_source(entry: &PlanEntry, path: &Path) -> Result<(), String> {
    let (size, mtime) = current_size_mtime(path);
    match check_source_integrity(entry, path, size, mtime, || {
        triptape_core::hash::blake3_file(path).ok()
    }) {
        Integrity::Ok => Ok(()),
        Integrity::Missing { reason } | Integrity::Changed { reason } => Err(reason),
    }
}

/// The plan as the book sees it. A photo the owner pinned into the book
/// (`--book`) that no chapter holds (a near-duplicate the scan set aside,
/// such as the better take of a burst, or a shot the planner left out)
/// joins the chapter of the shot nearest it in time, beside that shot. Only
/// the book reads this; the film keeps the plan's own chapters.
fn with_book_pins(plan: &Plan, assets: &[triptape_core::types::Asset]) -> Plan {
    let taken: HashMap<&str, i64> = assets
        .iter()
        .filter_map(|a| a.taken_at.map(|t| (a.id.as_str(), t)))
        .collect();
    let mut out = plan.clone();
    for id in &plan.book {
        if out.chapter_of(id).is_some() {
            continue;
        }
        let Some(&t) = taken.get(id.as_str()) else {
            continue;
        };
        let nearest = out
            .chapters
            .iter()
            .enumerate()
            .flat_map(|(ci, c)| c.asset_ids.iter().enumerate().map(move |(i, a)| (ci, i, a)))
            .filter_map(|(ci, i, a)| taken.get(a.as_str()).map(|&ta| (ci, i, ta)))
            .min_by_key(|&(_, _, ta)| ta.abs_diff(t));
        if let Some((ci, i, ta)) = nearest {
            let at = if t < ta { i } else { i + 1 };
            out.chapters[ci].asset_ids.insert(at, id.clone());
        }
    }
    out
}

/// Asset id -> index of its chapter in the plan's book flow.
fn book_chapter_of(plan: &Plan) -> HashMap<&str, usize> {
    plan.chapters
        .iter()
        .enumerate()
        .flat_map(|(i, c)| c.asset_ids.iter().map(move |id| (id.as_str(), i)))
        .collect()
}

/// A stretch of its own inside `area`: photos sharing the tagged name share
/// a page, apart from the rest of the place.
fn stretch_area(area: Option<&str>, tag: &str) -> Option<String> {
    Some(format!("{} \u{b7} {tag}", area.unwrap_or_default()))
}

/// The owner's page groups (`--group`): each group's photos move together
/// to where its earliest photo stands in story order and become one stretch
/// of that photo's day, so they share a page.
fn group_pages(photos: &mut Vec<BookPhoto>, groups: &[Vec<String>]) {
    for (n, group) in groups.iter().enumerate() {
        let in_group = |p: &mut BookPhoto| group.contains(&p.asset_id);
        let Some(at) = photos.iter_mut().position(in_group) else {
            continue;
        };
        let mut members: Vec<BookPhoto> = photos.extract_if(at.., in_group).collect();
        if let [first, _, ..] = members.as_slice() {
            let (day, chapter) = (first.day, first.chapter);
            let area = stretch_area(first.area.as_deref(), &format!("page {}", n + 1));
            for m in &mut members {
                m.day = day;
                m.chapter = chapter;
                m.area = area.clone();
                m.page_group = true;
            }
        }
        photos.splice(at..at, members);
    }
}

/// The owner's placements out of time order (`--book-after`): each photo
/// moves to right after its anchor and joins the anchor's stretch (day,
/// chapter, page group), so the two can share a page. Its own place stays.
fn book_moves(photos: &mut Vec<BookPhoto>, after: &[(String, String)]) {
    for (id, anchor) in after {
        let Some(from) = photos.iter().position(|p| p.asset_id == *id) else {
            continue;
        };
        let mut moved = photos.remove(from);
        let Some(at) = photos.iter().position(|p| p.asset_id == *anchor) else {
            photos.insert(from, moved);
            continue;
        };
        let a = &photos[at];
        moved.day = a.day;
        moved.chapter = a.chapter;
        moved.area.clone_from(&a.area);
        moved.page_group = a.page_group;
        photos.insert(at + 1, moved);
    }
}

/// The owner's pages of their own (`--own-page`): each photo becomes a
/// stretch of one, so it prints alone right where it stands (after its
/// anchor, with `--book-after`), and as the owner's page it is neither
/// folded into a neighbour nor dropped as lone scenery.
fn own_pages(photos: &mut [BookPhoto], own: &[String]) {
    for p in photos.iter_mut().filter(|p| own.contains(&p.asset_id)) {
        p.area = stretch_area(p.area.as_deref(), &format!("own page {}", p.asset_id));
        p.page_group = true;
    }
}

/// A book photo's caption: the user's, else its shared place
/// ([`triptape_core::places::photo_places`]).
fn book_caption(plan: &Plan, places: &HashMap<String, String>, id: &str) -> Option<String> {
    // A hidden (blank) caption still leaves the photo its place.
    match plan.captions.get(id).filter(|c| has_caption(Some(c))) {
        Some(c) => Some(end_sentence(c)),
        None => places.get(id).cloned(),
    }
}

/// The owner's sentence with a full stop, so every caption in the book
/// ends alike ("Alora won Candyland."). A short label ("Lamb curry") or a
/// name ("Canal City Ramen Stadium") stays as written.
fn end_sentence(c: &str) -> String {
    let c = c.trim_end();
    let mut words = c.split_whitespace();
    let lower = words.clone().any(|w| w.starts_with(char::is_lowercase));
    if words.nth(2).is_some()
        && lower
        && !c.ends_with(render_book::SENTENCE_END)
        && !c.ends_with(':')
    {
        format!("{c}.")
    } else {
        c.to_string()
    }
}

/// Book score added to a sharp, well-exposed panorama: on a grid page it
/// takes a full-width row between the other photos, a layout the owner
/// asked for more of, but against ~1,300 candidates for ~350 slots a plain
/// score leaves most panoramas out.
const PANORAMA_BOOK_BONUS: f32 = 0.15;

/// Technical quality a panorama needs for [`PANORAMA_BOOK_BONUS`] (the
/// scorer's quality runs 0.30-0.75): a soft or murky sweep earns nothing.
const PANORAMA_MIN_QUALITY: f32 = 0.55;

fn panorama_bonus(a: &triptape_core::types::Asset, quality: f32) -> f32 {
    let wide = a
        .display_aspect()
        .is_some_and(triptape_core::plan::is_panorama);
    if wide && quality >= PANORAMA_MIN_QUALITY {
        PANORAMA_BOOK_BONUS
    } else {
        0.0
    }
}

/// Book order: the plan's story order (chapters in turn, each chapter's
/// shots as the plan tells them, so a split day reads party by party as
/// in the film), else [`triptape_core::cluster::story_order`] for a plan
/// without chapters. Asset id -> position.
fn book_story_positions<'a>(
    plan: &'a Plan,
    assets: &'a [triptape_core::types::Asset],
) -> HashMap<&'a str, usize> {
    if plan.chapters.is_empty() {
        return triptape_core::cluster::story_positions(assets);
    }
    plan.chapters
        .iter()
        .flat_map(|c| c.asset_ids.iter().map(String::as_str))
        .enumerate()
        .map(|(i, id)| (id, i))
        .collect()
}

/// A leg this long at either end of the route is the flight there or
/// home, not part of the trip (Los Angeles to Tokyo is ~8,800 km; the
/// longest cruise leg, Osaka to Singapore, ~4,900 km).
const LONG_HAUL_M: f64 = 7_000_000.0;

/// `route` without its long-haul legs at the start and end (home to the
/// first stop, the last stop home).
fn trip_route(route: &[(f64, f64)]) -> &[(f64, f64)] {
    let far = |a: (f64, f64), b: (f64, f64)| triptape_core::geo::haversine_m(a, b) > LONG_HAUL_M;
    let mut start = 0;
    while start + 1 < route.len() && far(route[start], route[start + 1]) {
        start += 1;
    }
    let mut end = route.len();
    while end > start + 1 && far(route[end - 2], route[end - 1]) {
        end -= 1;
    }
    &route[start..end]
}

/// Drop every photo whose `_edited` version is in the book too (Photos
/// exports both, and they read as one photo printed twice).
fn drop_originals_of_edits(photos: &mut Vec<render_book::BookPhoto>) {
    // Keyed by folder too, like `cluster::edit_families`: two cameras'
    // IMG_0042 in different folders are different photos.
    let key = |p: &render_book::BookPhoto| {
        let (dir, name) = (p.path.parent()?, p.path.file_name()?);
        let (stem, edited) = triptape_core::cluster::edit_stem(&name.to_string_lossy());
        Some((dir.to_path_buf(), stem, edited))
    };
    let keys: Vec<Option<(std::path::PathBuf, String, bool)>> = photos.iter().map(key).collect();
    let edited: HashSet<(&std::path::Path, &str)> = keys
        .iter()
        .flatten()
        .filter(|(_, _, e)| *e)
        .map(|(d, s, _)| (d.as_path(), s.as_str()))
        .collect();
    let mut keys = keys.iter();
    photos.retain(|_| match keys.next() {
        Some(Some((d, s, e))) => *e || !edited.contains(&(d.as_path(), s.as_str())),
        _ => true,
    });
}

/// Whether the book may use this asset. The plan's chapters hold near-dupe
/// winners only, minus everything removed in the Story editor, so the book
/// and the film draw from the same photos. A plan without chapters (nothing
/// to flow) lets every still in.
fn in_book_flow(chapter_of: &HashMap<&str, usize>, asset_id: &str) -> bool {
    chapter_of.is_empty() || chapter_of.contains_key(asset_id)
}

/// Snapshot entry for an asset row (used for book photos, which are not
/// plan entries).
fn asset_snapshot(a: &triptape_core::types::Asset) -> PlanEntry {
    PlanEntry {
        asset_id: a.id.clone(),
        window: 0,
        content_hash: a.content_hash.clone(),
        size_bytes: a.size_bytes,
        mtime: a.mtime,
        rendition: triptape_core::types::Rendition::Still,
    }
}

/// Resolve a plan entry and verify its original is unchanged; failures
/// are recorded in `fallbacks` and the entry is dropped.
fn resolve_verified(
    plan: &Plan,
    assets: &HashMap<String, triptape_core::types::Asset>,
    entry: &PlanEntry,
    label: &str,
    fallbacks: &mut Vec<String>,
) -> Option<ResolvedEntry> {
    let r = resolve_entry(plan, assets, entry)?;
    match verify_source(entry, &r.still_path) {
        Ok(()) => Some(r),
        Err(reason) => {
            fallbacks.push(format!("{label}: {reason}; skipped"));
            None
        }
    }
}

/// Rough disk use of one export while it renders, intermediates included,
/// sized from a real 110-entry film (near-lossless segments are the bulk).
/// The book budgets two photos per counted page of its cap (120 at the
/// default 60 pages), so a raised cap raises the estimate with it.
fn estimate_export_bytes(plan: &Plan, photos: usize, book_cap: usize, only: &str) -> u64 {
    const PER_FILM_ENTRY: u64 = 30_000_000;
    estimate_with(plan, photos, book_cap, only, PER_FILM_ENTRY)
}

/// Scratch the film needs on the work volume: each entry's cached segment
/// plus its share of the joined chunks, sized for the frame (4K segments
/// run ~50 Mbit/s and chunks ~66 Mbit/s, about 6 s an entry).
fn estimate_work_bytes(plan: &Plan, res: Resolution, draft: bool) -> u64 {
    // A draft still copies the full-size segments in, but joins 1080p
    // chunks at ~20 Mbit/s instead of keepsake chunks at ~66.
    let per_entry = match (res, draft) {
        (Resolution::Uhd4k, false) => 120_000_000,
        (Resolution::Uhd4k, true) => 55_000_000,
        (Resolution::Hd1080, _) => 35_000_000,
    };
    estimate_with(plan, 0, 0, "video", per_entry)
}

fn estimate_with(
    plan: &Plan,
    photos: usize,
    book_cap: usize,
    only: &str,
    per_film_entry: u64,
) -> u64 {
    const PER_REEL: u64 = 60_000_000;
    const PER_BOOK_PHOTO: u64 = 10_000_000;
    const BOOK_PHOTOS_PER_PAGE: u64 = 2;
    let max_book_photos = BOOK_PHOTOS_PER_PAGE * book_cap as u64;
    let wanted = |keepsake: &str| only == "all" || only == keepsake;
    let mut bytes = 0;
    if wanted("video") {
        bytes += per_film_entry * plan.hero.len() as u64;
    }
    if wanted("reels") {
        bytes += PER_REEL * plan.reel_selects.len().min(5) as u64;
    }
    if wanted("book") {
        bytes += PER_BOOK_PHOTO * (photos as u64).min(max_book_photos);
    }
    bytes
}

/// Replace `dst` with `staged`. A rename within the export folder, so `dst` is
/// always either the old file or the complete new one.
fn promote_file(staged: &Path, dst: &Path) -> Result<(), crate::MediaError> {
    std::fs::rename(staged, dst)
        .map_err(|e| crate::MediaError::Io(format!("finish {}: {e}", dst.display())))
}

/// Replace the folder `dst` with `staged`, putting the old one back if the swap
/// fails. `old` must be on the same volume and is removed on success.
fn promote_dir(staged: &Path, dst: &Path, old: &Path) -> Result<(), crate::MediaError> {
    let _ = std::fs::remove_dir_all(old);
    let had_previous = dst.exists();
    if had_previous {
        std::fs::rename(dst, old)
            .map_err(|e| crate::MediaError::Io(format!("replace {}: {e}", dst.display())))?;
    }
    if let Err(e) = std::fs::rename(staged, dst) {
        if had_previous {
            let _ = std::fs::rename(old, dst);
        }
        return Err(crate::MediaError::Io(format!(
            "finish {}: {e}",
            dst.display()
        )));
    }
    let _ = std::fs::remove_dir_all(old);
    Ok(())
}

/// Write a small file so it is never seen half written.
fn write_atomic(path: &Path, text: &str) -> Result<(), crate::MediaError> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            crate::MediaError::Io(e.to_string())
        })
}

/// Run all eligible keepsake renderers. Layout under `out_dir`:
/// `hero.mp4`, `reels/`, `book/`, plus `export.json`.
///
/// Keepsakes render in `.work/stage` and move into place only after their
/// renderer has verified them, so a failed or cancelled export leaves any
/// previous version intact. `.work` is removed when this returns; only a crash
/// leaves it behind.
pub fn export_all(
    caps: &Capabilities,
    plan: &Plan,
    assets: &[triptape_core::types::Asset],
    out_dir: &Path,
    opts: &ExportOptions,
) -> Result<ExportReport, crate::MediaError> {
    // Every renderer polls the one cancel flag through its capabilities.
    let mut caps = crate::ffmpeg::Capabilities {
        progress: opts.progress.clone(),
        ..caps.clone()
    };
    // The cache takes its lease before any segment is used and gives it back
    // however the export ends (the handle also releases on drop).
    let work = out_dir.join(".work");
    // The film's intermediates: `work` itself unless a work dir moved them.
    let scratch = scratch_dir(out_dir, opts.work_dir.as_deref());
    // Read once: both caches key their entries on it, and reading it runs ffmpeg.
    let version = opts
        .segment_cache
        .as_ref()
        .map(|_| crate::segment_cache::ffmpeg_version(&caps.ffmpeg_bin));
    let open = |cfg: &crate::segment_cache::SegmentCacheConfig, what: &str| {
        let version = version.clone().unwrap_or_default();
        match SegmentCache::open(cfg, version, &scratch) {
            Ok(c) => (Some(c), None),
            Err(e) => (
                None,
                Some(format!("{what} cache off ({}): {e}", cfg.dir.display())),
            ),
        }
    };
    let (cache, cache_note) = match &opts.segment_cache {
        None => (None, None),
        Some(cfg) => open(cfg, "segment"),
    };
    caps.segment_cache = cache.clone();
    // The film's joined chunks are cached beside its segments, under their
    // own size limit. Only the film uses them.
    let (chunk_cache, chunk_note) = match &opts.segment_cache {
        Some(cfg) if cache.is_some() && matches!(opts.only.as_str(), "all" | "video") => {
            open(&cfg.chunks(), "chunk")
        }
        _ => (None, None),
    };
    caps.chunk_cache = chunk_cache.clone();
    // Installed for this thread so FFmpeg and Typst children started outside
    // the progress-aware runners die on cancel too (see `triptape_core::process`).
    let mut out = triptape_core::process::with_cancel(&opts.progress.cancel_flag(), || {
        export_inner(&caps, plan, assets, out_dir, opts)
    });
    // Leave no intermediates behind however the export ends. Keepsakes are
    // staged in here, so a failed or cancelled one never reaches `out_dir`. This must
    // precede `cache.finish()`: `.work` holds hard links to cache entries, so
    // while it exists eviction and `cache clear` cannot reclaim their bytes.
    let mut dirs = vec![&work];
    if scratch != work {
        dirs.push(&scratch);
    }
    for dir in dirs {
        if let Err(e) = std::fs::remove_dir_all(dir) {
            if e.kind() != std::io::ErrorKind::NotFound {
                if let Ok(report) = out.as_mut() {
                    report.fallbacks.push(format!(
                        "could not remove intermediates ({}): {e}; cached segments they share stay allocated",
                        dir.display()
                    ));
                }
            }
        }
    }
    // Chunks first: when the volume is under its free-space floor, the
    // chunks give the space back before any segment has to.
    if let Some(chunks) = chunk_cache {
        let evicted = chunks.finish();
        if let Ok(report) = out.as_mut() {
            report.chunk_cache = cache_use(&chunks, evicted.removed, "chunk", report);
        }
    }
    if let Some(cache) = cache {
        // Eviction runs only now: the lease is released first, so nothing
        // this export used is protected any longer than it is needed.
        let evicted = cache.finish();
        if let Ok(report) = out.as_mut() {
            report.segment_cache = cache_use(&cache, evicted.removed, "segment", report);
        }
    }
    for note in [cache_note, chunk_note].into_iter().flatten() {
        if let Ok(report) = out.as_mut() {
            report.fallbacks.push(note);
        }
    }
    // Written last so the durable record includes the cache diagnostics.
    if let Ok(report) = &out {
        write_atomic(
            &out_dir.join("export.json"),
            &serde_json::to_string_pretty(report)?,
        )?;
    }
    out
}

/// How `cache` (the "segment" or the "chunk" cache: `what`) served this
/// export: the reuse summary, when it was asked for anything, and, when the
/// volume ran low, a fallback note added to `report`.
fn cache_use(
    cache: &SegmentCache,
    evicted: usize,
    what: &str,
    report: &mut ExportReport,
) -> Option<SegmentCacheReport> {
    let stats = cache.stats();
    let total = stats.hits + stats.misses;
    if stats.skipped_low_disk > 0 {
        report.fallbacks.push(format!(
            "{what} cache: {} {what}s not cached (storing them would drop free space below the floor)",
            stats.skipped_low_disk
        ));
    }
    (total > 0).then(|| SegmentCacheReport {
        dir: cache.dir().to_string_lossy().into_owned(),
        reused: stats.hits,
        total,
        stored: stats.stored,
        overlays_reused: stats.overlay_hits,
        overlays_total: stats.overlay_hits + stats.overlay_misses,
        skipped_low_disk: stats.skipped_low_disk,
        evicted,
    })
}

/// On board, for the book's day headings: the itinerary puts the shot on
/// the ship, or the owner named the ship for it (a port morning's time
/// window, "Carnival Luminosa" 08:00–08:29 at Fukuoka), so the heading
/// leads with the ship as on every other day aboard.
fn shot_aboard(spot: &Spot, ships: &[String]) -> bool {
    match spot {
        Spot::Aboard(_) => true,
        Spot::Named(name) => ships.iter().any(|s| s == name),
        Spot::Ashore => false,
    }
}

/// The place a chapter's book heading names, when the itinerary adds to
/// the chapter's own: a port day aboard names the port beside the ship
/// ("Carnival Luminosa · Fukuoka"), and a sight leads with the stop it
/// was in ("Singapore · Mount Faber Peak"). `None` keeps the chapter's.
fn book_heading_place(
    ch: &triptape_core::types::Chapter,
    itin: &triptape_core::itinerary::Itinerary,
    ships: &[String],
    by_id: &HashMap<String, triptape_core::types::Asset>,
) -> Option<String> {
    let place = ch.place.as_deref()?;
    let shots: Vec<&triptape_core::types::Asset> =
        ch.asset_ids.iter().filter_map(|id| by_id.get(id)).collect();
    let day = shots.iter().find_map(|a| asset_day(a))?;
    if ships.iter().any(|s| s == place) {
        return itin
            .port_call(day)
            .map(|port| format!("{place} \u{b7} {port}"));
    }
    // A boarding day (`… Embarkation`) keeps its own heading.
    if triptape_core::itinerary::is_ship_place(ships, place) {
        return None;
    }
    // A place that already names its town ("Kamakura, Japan · Tsurugaoka
    // Hachimangū", a day trip out of the stop's city) leads with the town,
    // without its country, and no stop city in front of it. Only a real
    // country goes: "Flower Dome, Gardens by the Bay" is one name.
    let (first, rest) = place
        .split_once(" \u{b7} ")
        .map_or((place, None), |(a, b)| (a, Some(b)));
    let town = triptape_core::geo::without_country(first);
    if town != first {
        return Some(match rest {
            Some(r) => format!("{town} \u{b7} {r}"),
            None => town.to_string(),
        });
    }
    // A day trip out of the city (Kamakura from Tokyo) keeps the sight
    // alone.
    let fixes: Vec<(f64, f64)> = shots.iter().filter_map(|a| a.gps).collect();
    itin.stop_on(day, &fixes)
        .filter(|city| !place.contains(city.as_str()))
        .map(|city| format!("{city} \u{b7} {place}"))
}

fn export_inner(
    caps: &Capabilities,
    plan: &Plan,
    assets: &[triptape_core::types::Asset],
    out_dir: &Path,
    opts: &ExportOptions,
) -> Result<ExportReport, crate::MediaError> {
    // Validate the keepsake selector before touching the output dir, so a
    // typo (e.g. "reel") fails loudly instead of exporting nothing.
    if !matches!(opts.only.as_str(), "all" | "video" | "reels" | "book") {
        return Err(crate::MediaError::InvalidArg(format!(
            "--only must be one of all|video|reels|book, got {:?}",
            opts.only
        )));
    }
    let by_id: HashMap<String, triptape_core::types::Asset> =
        assets.iter().map(|a| (a.id.clone(), a.clone())).collect();
    // Eligibility counts assets, not entries: a scene-split clip plays
    // several windows but is still one usable asset.
    let usable = distinct_assets(&plan.hero);
    let photos = assets.iter().filter(|a| a.kind != AssetKind::Video).count();
    let elig = plan_eligibility(usable, photos, plan.chapters.len());
    // Every keepsake reads its places from here (chapter names are already
    // in the plan): none names a place on its own.
    let places = triptape_core::places::photo_places(plan, assets, opts.itinerary.as_ref());
    // The film and the book share one journey; building it routes every
    // sailing, so it is built once, and only if one of them asks.
    let journey_cell = std::cell::OnceCell::new();
    let journey = || {
        opts.itinerary.as_ref().map(|i| {
            journey_cell
                .get_or_init(|| triptape_core::journey::Journey::build(i, assets))
                .clone()
        })
    };

    // Validated here too, so a bad cap fails before the free-space check.
    let book_cap = opts
        .book_vendor
        .page_cap(opts.preset, opts.book_max_pages)
        .map_err(crate::MediaError::InvalidArg)?;

    std::fs::create_dir_all(out_dir).map_err(|e| crate::MediaError::Io(e.to_string()))?;
    triptape_core::jobs::free_space_precheck(
        out_dir,
        estimate_export_bytes(plan, photos, book_cap, &opts.only),
    )
    .map_err(crate::MediaError::NoSpace)?;
    // With --work-dir the film's segments and chunks land on another
    // volume, so that one needs the room too.
    if let Some(work_root) = opts.work_dir.as_deref() {
        if matches!(opts.only.as_str(), "all" | "video") {
            std::fs::create_dir_all(work_root).map_err(|e| crate::MediaError::Io(e.to_string()))?;
            triptape_core::jobs::free_space_precheck(
                work_root,
                estimate_work_bytes(plan, opts.resolution, opts.draft),
            )
            .map_err(crate::MediaError::NoSpace)?;
        }
    }
    let work = out_dir.join(".work");
    let scratch = scratch_dir(out_dir, opts.work_dir.as_deref());
    let stage = work.join("stage");
    // A crashed run may have left a half-finished keepsake here.
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage).map_err(|e| crate::MediaError::Io(e.to_string()))?;

    let mut report = ExportReport {
        trip_name: opts.trip_name.clone(),
        video: None,
        draft: false,
        reels: vec![],
        book_pages: 0,
        skipped: vec![],
        fallbacks: vec![],
        attribution: vec![crate::map::MAP_ATTRIBUTION.to_string()],
        segment_cache: None,
        chunk_cache: None,
    };

    // Map card once, shared by the hero film and the book map page. A year
    // in review draws no route in either.
    let mut map_card: Option<PathBuf> = None;
    if opts.events.is_none() && !plan.map_polyline.is_empty() {
        let card = work.join("route_card.png");
        let (card_w, card_h) = opts.resolution.dims();
        match crate::map::save_route_card(&plan.map_polyline, &[], card_w, card_h, &card) {
            Ok(note) => {
                report.attribution.push(note);
                map_card = Some(card);
            }
            Err(e) => report.fallbacks.push(format!("map card failed: {e}")),
        }
    }
    write_atomic(
        &out_dir.join("ATTRIBUTION.txt"),
        &format!(
            "TripTape export — {}\nMap route card: plain styled background (no tile basemap; G3 fallback scope).\nAttribution on every map frame/page: {}\n",
            opts.trip_name,
            crate::map::MAP_ATTRIBUTION
        ),
    )?;

    // Keepsake 1 — Trip Video.
    // A year in review: the film is told event by event too, and it is
    // judged by the shots the events keep, not by the whole plan.
    let film_plan = opts
        .events
        .as_ref()
        .map(|ev| triptape_core::events::film_plan(plan, assets, ev));
    let (video_tier, video_reason) = match &film_plan {
        Some((film, _)) if film.hero.is_empty() => (
            "disabled",
            "No selected shot was taken on a day the events cover".to_string(),
        ),
        Some((film, _)) => {
            let e = plan_eligibility(distinct_assets(&film.hero), photos, film.chapters.len());
            (e.video, e.video_reason)
        }
        None => (elig.video, elig.video_reason.clone()),
    };
    if opts.only != "all" && opts.only != "video" {
        report.skipped.push(Skipped {
            keepsake: "video".into(),
            reason: format!("not selected (--only {})", opts.only),
        });
    } else if video_tier == "disabled" {
        report.skipped.push(Skipped {
            keepsake: "video".into(),
            reason: video_reason,
        });
    } else {
        if let Some((_, dropped)) = film_plan.as_ref().filter(|(_, d)| *d > 0) {
            report.fallbacks.push(format!(
                "video: {dropped} shots were taken on days outside every event and are left out"
            ));
        }
        let plan = film_plan.as_ref().map_or(plan, |(film, _)| film);
        let resolved: Vec<ResolvedEntry> = plan
            .hero
            .iter()
            .filter_map(|e| resolve_verified(plan, &by_id, e, "video", &mut report.fallbacks))
            .collect();
        let staged_video = stage.join("video");
        std::fs::create_dir_all(&staged_video).map_err(|e| crate::MediaError::Io(e.to_string()))?;
        let stem = film_stem(opts.draft);
        let film_name = format!("{stem}.mp4");
        let out_mp4 = out_dir.join(&film_name);
        match render_video::render_hero_video(
            caps,
            plan,
            &resolved,
            map_card.as_deref(),
            &scratch.join("video"),
            &staged_video.join(&film_name),
            &VideoOptions {
                trip_name: opts.trip_name.clone(),
                short_mode: video_tier == "short",
                music_paths: opts.music_paths.clone(),
                keep_ambience: opts.keep_ambience,
                live_collages: opts.live_collages,
                opening_map: opts.opening_map,
                typst_bin: opts.typst_bin.clone(),
                draft: opts.draft,
                title_dates: opts.title_dates.clone(),
                // Its closing card lists the owner's events, not places.
                closing_heading: film_plan.as_ref().map(|_| "Our year".to_string()),
                resolution: opts.resolution,
                jobs: opts.jobs,
                map_style: opts.map_style,
                // A year's travels are not one journey: no hops, no
                // closing route.
                hop_clips: if film_plan.is_none() {
                    opts.hop_clips.clone()
                } else {
                    vec![]
                },
                journey: if film_plan.is_none() { journey() } else { None },
                route_stops: if opts.itinerary.is_some() {
                    vec![]
                } else {
                    triptape_core::route_stops::chapter_route_stops(
                        &plan.chapters,
                        assets,
                        &plan.map_polyline,
                    )
                },
                ..Default::default()
            },
        ) {
            Err(crate::MediaError::Cancelled) => return Err(crate::MediaError::Cancelled),
            Ok(v) => {
                opts.progress.check_cancelled()?;
                // Sidecars first, film last. A film with no captions must
                // not keep the previous film's.
                for ext in ["srt", "edl.json"] {
                    let name = format!("{stem}.{ext}");
                    let staged = staged_video.join(&name);
                    if staged.exists() {
                        promote_file(&staged, &out_dir.join(&name))?;
                    } else {
                        let _ = std::fs::remove_file(out_dir.join(&name));
                    }
                }
                promote_file(&staged_video.join(&film_name), &out_mp4)?;
                report.video = Some(out_mp4.to_string_lossy().into_owned());
                report.draft = opts.draft;
                report.fallbacks.extend(v.fallbacks);
            }
            Err(e) => {
                opts.progress.check_cancelled()?;
                report.skipped.push(Skipped {
                    keepsake: "video".into(),
                    reason: format!("render failed: {e}"),
                });
            }
        }
    }

    // Keepsake 2 — Reels Pack.
    if opts.only != "all" && opts.only != "reels" {
        report.skipped.push(Skipped {
            keepsake: "reels".into(),
            reason: format!("not selected (--only {})", opts.only),
        });
    } else if elig.reels == 0 {
        report.skipped.push(Skipped {
            keepsake: "reels".into(),
            reason: elig.reels_reason.clone(),
        });
    } else {
        let mut seen = std::collections::HashSet::new();
        let resolved: Vec<ResolvedEntry> = plan
            .reel_selects
            .iter()
            .filter(|e| seen.insert(e.asset_id.clone()))
            .take(elig.reels)
            .filter_map(|e| resolve_verified(plan, &by_id, e, "reels", &mut report.fallbacks))
            .map(|mut r| {
                // A reel names where it is; the user's caption wins.
                if r.caption.is_none() {
                    r.caption = places.get(&r.entry.asset_id).cloned();
                }
                r
            })
            .collect();
        // Still highlights become slideshows of their chapter neighbors,
        // never reusing a photo across reels.
        // Reserve every selected still first so an earlier reel cannot
        // take a later reel's highlight as a neighbor.
        let mut used_slides: HashSet<PathBuf> =
            resolved.iter().map(|r| r.still_path.clone()).collect();
        let mut slideshows: Vec<Vec<PathBuf>> = Vec::with_capacity(resolved.len());
        for r in &resolved {
            let slides =
                chapter_slideshow(plan, &by_id, r, &mut used_slides, &mut report.fallbacks);
            if slides.len() == 1 && r.motion_path.is_none() {
                report.fallbacks.push(format!(
                    "reel {}: no chapter neighbors; single-still reel",
                    r.entry.asset_id
                ));
            }
            slideshows.push(slides);
        }
        let reels_dir = out_dir.join("reels");
        let staged_reels = stage.join("reels");
        if resolved.is_empty() {
            // Every selected reel was filtered out (missing/changed source);
            // details are already in report.fallbacks.
            report.skipped.push(Skipped {
                keepsake: "reels".into(),
                reason: "no reel sources available (missing or changed); see fallbacks".into(),
            });
        } else {
            match render_reels::render_reels(
                caps,
                &resolved,
                &staged_reels,
                &ReelOptions {
                    // Reels are short: they loop the first playlist track
                    // rather than building the crossfaded bed.
                    music_path: opts.music_paths.first().cloned(),
                    slideshows,
                    typst_bin: opts.typst_bin.clone(),
                    ..Default::default()
                },
            ) {
                Err(crate::MediaError::Cancelled) => return Err(crate::MediaError::Cancelled),
                Ok(r) if r.reels.is_empty() => {
                    opts.progress.check_cancelled()?;
                    report.fallbacks.extend(r.fallbacks);
                    report.skipped.push(Skipped {
                        keepsake: "reels".into(),
                        reason: "render failed: no reel could be made; see fallbacks".into(),
                    });
                }
                Ok(r) => {
                    opts.progress.check_cancelled()?;
                    promote_dir(&staged_reels, &reels_dir, &work.join("old-reels"))?;
                    report.reels = r
                        .reels
                        .iter()
                        .map(|f| {
                            let name = Path::new(&f.path).file_name().unwrap_or_default();
                            reels_dir.join(name).to_string_lossy().into_owned()
                        })
                        .collect();
                    report.fallbacks.extend(r.fallbacks);
                }
                Err(e) => {
                    opts.progress.check_cancelled()?;
                    report.skipped.push(Skipped {
                        keepsake: "reels".into(),
                        reason: format!("render failed: {e}"),
                    });
                }
            }
        }
    }

    // Keepsake 3 — Photo Book.
    if opts.only != "all" && opts.only != "book" {
        report.skipped.push(Skipped {
            keepsake: "book".into(),
            reason: format!("not selected (--only {})", opts.only),
        });
    } else if !elig.book_enabled {
        report.skipped.push(Skipped {
            keepsake: "book".into(),
            reason: elig.book_reason.clone(),
        });
    } else {
        let book_plan = with_book_pins(plan, assets);
        let plan = &book_plan;
        let chapter_of = book_chapter_of(plan);
        // Day 1 is the earliest local date in the project, as the plan
        // numbers its chapters.
        let photo_span = {
            let days = assets.iter().filter_map(asset_day);
            days.clone().min().zip(days.max())
        };
        let trip_start = photo_span.map(|(s, _)| s);
        let mut book_photos: Vec<BookPhoto> = vec![];
        // Where `photo_places` stood a shot without GPS: the same borrowed
        // fix, so its spot (aboard, ashore) agrees with its place.
        let borrowed = triptape_core::places::borrowed_fixes(assets);
        // "Kamakura, Japan" (the nearest town, off the itinerary) prints as
        // "Kamakura" in captions and headings: the book is one trip abroad.
        let book_places: HashMap<String, String> = places
            .iter()
            .map(|(id, p)| {
                (
                    id.clone(),
                    triptape_core::geo::without_country(p).to_string(),
                )
            })
            .collect();
        // The trip's stop cities, to tell a city from a sight in headings.
        let cities: HashSet<String> = opts
            .itinerary
            .as_ref()
            .map(|i| i.stops.iter().map(|s| s.label.clone()).collect())
            .unwrap_or_default();
        let ships: Vec<String> = opts
            .itinerary
            .as_ref()
            .map(|i| i.cruises().into_iter().map(|c| c.ship).collect())
            .unwrap_or_default();
        let layout = &plan.book_layout;
        // Photos taken on a day no event covers stay out of an events book.
        let mut outside_events = 0usize;
        for a in assets
            .iter()
            // Videos only as the frame the owner chose (`--still`).
            .filter(|a| {
                (a.kind != AssetKind::Video || layout.stills.contains_key(&a.id))
                    && in_book_flow(&chapter_of, &a.id)
            })
        {
            let event = match &opts.events {
                Some(ev) => match asset_day(a).and_then(|d| ev.index_of(d)) {
                    None => {
                        outside_events += 1;
                        continue;
                    }
                    found => found,
                },
                None => None,
            };
            if let Err(reason) = verify_source(&asset_snapshot(a), &a.path) {
                report.fallbacks.push(format!("book: {reason}; skipped"));
                continue;
            }
            let (w, h) = match (a.width, a.height) {
                (Some(w), Some(h)) => (w, h),
                _ => match image::image_dimensions(&a.path) {
                    Ok(dims) => dims,
                    Err(_) => {
                        report
                            .fallbacks
                            .push(format!("book: {} unreadable; skipped", a.id));
                        continue;
                    }
                },
            };
            // As displayed: a portrait shot stored sideways (EXIF rotation
            // 90/270) must not lay out or pick the spread as a landscape.
            let (w, h) = if a.rotation_swaps_axes() {
                (h, w)
            } else {
                (w, h)
            };
            // An event is the photo's chapter and its "day" at once: pages
            // break between events, never between an event's days, and
            // each event's first page carries its heading.
            let (chapter, day) = match event {
                Some(e) => (Some(e), u32::try_from(e + 1).ok()),
                None => (
                    chapter_of.get(a.id.as_str()).copied(),
                    asset_day(a).zip(trip_start).map(|(d, s)| trip_day(d, s)),
                ),
            };
            let place = book_places.get(&a.id).cloned();
            let closing = plan.closing.as_deref() == Some(a.id.as_str());
            // Pinned by the owner: into the book, onto the cover, or by a
            // layout choice.
            let pinned = plan.book.contains(&a.id)
                || plan.book_layout.mentions(&a.id)
                // A back-cover sight (front cover is the owner's picture) is
                // not also forced onto the pages: the covers don't repeat them.
                || (opts.front_cover.is_none() && plan.cover.contains_key(&a.id));
            let itin = opts.itinerary.as_ref();
            let spot =
                triptape_core::places::spot_with_fix(itin, a, borrowed.get(a.id.as_str()).copied());
            let photo = BookPhoto {
                asset_id: a.id.clone(),
                path: a.path.clone(),
                width: w,
                height: h,
                caption: book_caption(plan, &book_places, &a.id),
                place,
                aboard: shot_aboard(&spot, &ships),
                faces: vec![],
                closing,
                family: opts
                    .known_faces
                    .get(&a.id)
                    .map(|list| list.iter().map(render_book::KnownBox::from).collect())
                    .unwrap_or_default(),
                area: match spot {
                    Spot::Named(name) if event.is_none() => Some(name.to_string()),
                    _ => None,
                },
                day,
                chapter,
                // Unclamped, so a strong bonus still ranks above a weak one
                // once `total` saturates.
                score: a.score.as_ref().map_or(render_book::NEUTRAL_SCORE, |s| {
                    s.tech_quality() + s.bonus + panorama_bonus(a, s.tech_quality())
                }),
                // Captioned, pinned into the book, or pinned to the cover by
                // the owner: always placed (the page cap never drops it).
                // In a year in review a caption only helps a photo's score:
                // a captioned trip would otherwise take the whole book.
                keep: pinned
                    || closing
                    || (event.is_none()
                        && has_caption(plan.captions.get(&a.id).map(String::as_str))),
                pinned,
                taken_at: a.taken_at,
                phash: a.phash,
                people_sig: a.people_sig,
                embedding: a.embedding.clone(),
                // Tagged people, else detected faces (a stand-in: statues
                // count too, which only makes the layout more careful).
                people: a
                    .people_count
                    .unwrap_or(0)
                    .max(a.faces.as_ref().map_or(0, |f| f.count)),
                tagged_people: a.people_count.unwrap_or(0),
                face_size: a.faces.as_ref().map_or(0.0, |f| f.largest),
                cover_focus: plan.cover.get(&a.id).map(|&f| f32::from(f) / 100.0),
                crop_focus: plan
                    .crop
                    .get(&a.id)
                    .map(|&(x, y)| (f32::from(x) / 100.0, f32::from(y) / 100.0)),
                still_ms: layout.stills.get(&a.id).copied(),
                frame: None,
                feature: layout.feature.contains(&a.id),
                whole: layout.whole.contains(&a.id),
                row: layout.rows.contains(&a.id),
                hide_city: layout.hide_city.contains(&a.id),
                caption_for_page: layout.page_captions.contains(&a.id),
                page_group: false,
                place_is_city: book_places
                    .get(&a.id)
                    .is_some_and(|pl| cities.contains(pl.as_str())),
                event_pages: event
                    .zip(opts.events.as_ref())
                    .map(|(e, ev)| ev.events[e].pages),
            };
            // The owner's framing (`--frame`): the page sees only that part.
            book_photos.push(photo.framed(plan.frame.get(&a.id).copied()));
        }
        if outside_events > 0 {
            report.fallbacks.push(format!(
                "book: {outside_events} photos were taken on days outside every event and are left out"
            ));
        }
        // A photo and the owner's `_edited` version of it are one photo:
        // the edit stays.
        drop_originals_of_edits(&mut book_photos);
        // A cover pin outside the book's photos can't show: say so.
        for id in plan.cover.keys() {
            if !book_photos.iter().any(|p| &p.asset_id == id) {
                report.fallbacks.push(format!(
                    "cover: pinned {id} is not among the book's photos (a near-duplicate, an excluded shot or an original whose _edited version is in); pin a photo the book uses"
                ));
            }
        }
        // The film's story order (stable, so ties keep db order).
        let story_pos = book_story_positions(plan, assets);
        book_photos.sort_by_key(|p| {
            story_pos
                .get(p.asset_id.as_str())
                .copied()
                .unwrap_or(usize::MAX)
        });
        // Events print in the owner's order, each whole: one may gather
        // days that are weeks apart (stable, so its photos keep theirs).
        if opts.events.is_some() {
            book_photos.sort_by_key(|p| p.chapter);
        }
        group_pages(&mut book_photos, &layout.groups);
        book_moves(&mut book_photos, &layout.after);
        own_pages(&mut book_photos, &layout.own_page);
        let book_dir = out_dir.join("book");
        let staged_book = stage.join("book");
        // Day-marker titles: day once, with the location.
        let event_titles: Option<Vec<String>> = opts
            .events
            .as_ref()
            .map(|ev| (0..ev.events.len()).map(|i| ev.heading(i)).collect());
        let chapter_titles: Vec<String> = plan
            .chapters
            .iter()
            .map(|ch| {
                let place = opts
                    .itinerary
                    .as_ref()
                    .and_then(|itin| book_heading_place(ch, itin, &ships, &by_id));
                match place {
                    Some(place) => {
                        crate::titlecard::chapter_book_title(&triptape_core::types::Chapter {
                            place: Some(place),
                            ..ch.clone()
                        })
                    }
                    None => crate::titlecard::chapter_book_title(ch),
                }
            })
            .collect();
        // The book's route map: a square card of the trip itself, without
        // the long-haul flights from and to home, which would stretch it
        // across an ocean and shrink the trip to a corner.
        let book_route = trip_route(&plan.map_polyline);
        // The owner's back cover is the trip's map: no second, plainer
        // route map before it. Their front cover is the trip's map too: the
        // map page shows it, not a plainer drawn one.
        let owner_map = opts.front_cover.as_ref().filter(|p| p.is_file());
        // A year is not a route: its book has no map page.
        let book_map = if opts.events.is_some() {
            None
        } else if let Some(front) = owner_map.filter(|_| opts.back_cover.is_none()) {
            Some(front.clone())
        } else if book_route.len() >= 2 && opts.back_cover.is_none() {
            let card = work.join("route_card_book.png");
            match crate::map::save_route_card(book_route, &[], 1800, 1800, &card) {
                Ok(_) => Some(card),
                Err(e) => {
                    report.fallbacks.push(format!("book map failed: {e}"));
                    None
                }
            }
        } else {
            None
        };
        match render_book::render_book(
            &book_photos,
            // Nor the film's card in its place.
            book_map
                .as_deref()
                .or(map_card.as_deref())
                .filter(|_| opts.back_cover.is_none() && opts.events.is_none()),
            event_titles.as_deref().unwrap_or(&chapter_titles),
            &staged_book,
            &BookOptions {
                preset: opts.preset,
                vendor: opts.book_vendor,
                trip_name: opts.trip_name.clone(),
                typst_bin: opts.typst_bin.clone(),
                ffmpeg_bin: caps.ffmpeg_bin.clone(),
                max_pages: opts.book_max_pages,
                progress: opts.progress.clone(),
                // The events' year; else the itinerary's span, else the
                // first to last photo day.
                dates: opts
                    .events
                    .as_ref()
                    .and_then(|ev| ev.date_line())
                    .or_else(|| {
                        opts.itinerary
                            .as_ref()
                            .and_then(|i| i.span())
                            .or(photo_span)
                            .map(|(a, b)| triptape_core::plan::date_range_label(a, b))
                    }),
                faces: opts.faces.clone(),
                journey: journey(),
                back_cover_image: opts.back_cover.clone(),
                front_cover_image: opts.front_cover.clone(),
                cover_bleed: opts.cover_bleed,
                approved: opts.book_approved.clone(),
            },
        ) {
            Err(crate::MediaError::Cancelled) => return Err(crate::MediaError::Cancelled),
            Ok(b) => {
                opts.progress.check_cancelled()?;
                promote_dir(&staged_book, &book_dir, &work.join("old-book"))?;
                report.book_pages = b.counted_pages;
                report.fallbacks.extend(b.fallbacks);
            }
            Err(e) => {
                opts.progress.check_cancelled()?;
                report.skipped.push(Skipped {
                    keepsake: "book".into(),
                    reason: format!("preflight/render blocked: {e}"),
                });
            }
        }
    }

    Ok(report)
}

/// Most photos in one still-highlight slideshow reel.
const MAX_SLIDES: usize = 5;

/// Slideshow stills for one reel: the selected still, then the next stills
/// of its own chapter in story order (wrapping to earlier ones), skipping
/// clips, photos already in `used` (callers pre-reserve every reel's
/// selected still), and neighbors that fail the source integrity check
/// (recorded in `fallbacks`). Empty for motion reels.
fn chapter_slideshow(
    plan: &Plan,
    by_id: &HashMap<String, triptape_core::types::Asset>,
    r: &ResolvedEntry,
    used: &mut HashSet<PathBuf>,
    fallbacks: &mut Vec<String>,
) -> Vec<PathBuf> {
    // Still highlight: slideshow starts with the select itself. Motion
    // highlight: neighbors only — the reel opens with the motion moment,
    // then extends into the slideshow when the clip is short.
    let is_still = r.motion_path.is_none() && matches!(r.entry.rendition, Rendition::Still);
    let mut slides: Vec<PathBuf> = vec![];
    if is_still {
        slides.push(r.still_path.clone());
        used.insert(r.still_path.clone());
    }
    let id = &r.entry.asset_id;
    let Some((ch, start)) = plan
        .chapters
        .iter()
        .find_map(|c| c.asset_ids.iter().position(|a| a == id).map(|p| (c, p)))
    else {
        return slides;
    };
    let neighbors = ch.asset_ids[start + 1..]
        .iter()
        .chain(&ch.asset_ids[..start]);
    for a in neighbors.filter_map(|nid| by_id.get(nid)) {
        if slides.len() >= MAX_SLIDES {
            break;
        }
        if a.kind == AssetKind::Video || used.contains(&a.path) {
            continue;
        }
        if let Err(reason) = verify_source(&asset_snapshot(a), &a.path) {
            fallbacks.push(format!("reels: {reason}; neighbor skipped"));
            continue;
        }
        used.insert(a.path.clone());
        slides.push(a.path.clone());
    }
    slides
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn book_headings_name_the_port_beside_the_ship_and_the_city_before_a_sight() {
        let itin = triptape_core::itinerary::Itinerary::from_json(
            r#"{
          "stops": [
            { "id": "lax", "label": "Los Angeles", "lat": 33.94, "lon": -118.41, "depart": "2026-10-03", "kind": "home" },
            { "id": "tokyo", "label": "Tokyo", "lat": 35.71, "lon": 139.80, "arrive": "2026-10-04", "depart": "2026-10-09" },
            { "id": "osaka", "label": "Osaka", "lat": 34.656, "lon": 135.4306, "arrive": "2026-10-11", "depart": "2026-10-11", "kind": "port" },
            { "id": "lax2", "label": "Los Angeles", "lat": 33.94, "lon": -118.41, "arrive": "2026-10-20", "kind": "home" }
          ],
          "legs": [
            { "from": "lax", "to": "tokyo", "mode": "flight" },
            { "from": "tokyo", "to": "osaka", "mode": "ship", "ship": "Carnival Luminosa" },
            { "from": "osaka", "to": "lax2", "mode": "flight" }
          ]
        }"#,
        )
        .unwrap();
        let ships = vec!["Carnival Luminosa".to_string()];
        let shot = |id: &str, taken_at: i64, gps: (f64, f64)| {
            let mut a = triptape_core::types::Asset::new(
                id,
                format!("/t/{id}.jpg").into(),
                AssetKind::Photo,
            );
            a.taken_at = Some(taken_at);
            a.tz_offset_secs = Some(9 * 3600);
            a.gps = Some(gps);
            a
        };
        // Oct 5 and Oct 11, noon in Japan.
        let assets = [
            shot("asakusa", 1_791_169_200, (35.7148, 139.7967)),
            shot("kamakura", 1_791_169_200, (35.3192, 139.5467)),
            shot("ship", 1_791_687_600, (34.65, 135.43)),
        ];
        let by_id: HashMap<String, triptape_core::types::Asset> =
            assets.into_iter().map(|a| (a.id.clone(), a)).collect();
        let chapter = |id: &str, place: &str| triptape_core::types::Chapter {
            title: String::new(),
            asset_ids: vec![id.to_string()],
            place: Some(place.to_string()),
            day_index: None,
            date_label: None,
            film_place: None,
            film_place_changes: Default::default(),
        };
        let heading = |id, place| book_heading_place(&chapter(id, place), &itin, &ships, &by_id);
        assert_eq!(
            heading("ship", "Carnival Luminosa").as_deref(),
            Some("Carnival Luminosa \u{b7} Osaka")
        );
        assert_eq!(
            heading("asakusa", "Senso-ji").as_deref(),
            Some("Tokyo \u{b7} Senso-ji")
        );
        // A comma inside a sight's own name is not a country.
        assert_eq!(
            heading("asakusa", "Flower Dome, Gardens by the Bay").as_deref(),
            Some("Tokyo \u{b7} Flower Dome, Gardens by the Bay")
        );
        // A place naming its own town leads with it, without the country.
        assert_eq!(
            heading("asakusa", "Kamakura, Japan \u{b7} Tsurugaoka Hachimangū").as_deref(),
            Some("Kamakura \u{b7} Tsurugaoka Hachimangū")
        );
        // A day trip out of the city, and a sight already naming it, keep
        // the chapter's own place.
        assert_eq!(heading("kamakura", "Kotoku-in"), None);
        assert_eq!(heading("asakusa", "Tokyo Tower"), None);
        // A boarding day keeps its own heading.
        assert_eq!(heading("ship", "Carnival Luminosa Embarkation"), None);
    }

    #[test]
    fn a_shot_the_owner_names_as_the_ship_is_aboard() {
        let ships = vec!["Carnival Luminosa".to_string()];
        assert!(shot_aboard(
            &Spot::Aboard("Carnival Luminosa".into()),
            &ships
        ));
        assert!(shot_aboard(&Spot::Named("Carnival Luminosa"), &ships));
        // The terminal before boarding, and a sight at the dock, are ashore.
        assert!(!shot_aboard(
            &Spot::Named("Carnival Luminosa Embarkation"),
            &ships
        ));
        assert!(!shot_aboard(&Spot::Named("Fukuoka Cruise Center"), &ships));
        assert!(!shot_aboard(&Spot::Ashore, &ships));
    }

    #[test]
    fn promote_dir_replaces_the_old_folder_and_cleans_up() {
        let d = tempfile::tempdir().unwrap();
        let (dst, staged, old) = (
            d.path().join("reels"),
            d.path().join("s"),
            d.path().join("o"),
        );
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join("stale.mp4"), "old").unwrap();
        std::fs::create_dir_all(&staged).unwrap();
        std::fs::write(staged.join("new.mp4"), "new").unwrap();
        promote_dir(&staged, &dst, &old).unwrap();
        assert!(dst.join("new.mp4").exists());
        assert!(!dst.join("stale.mp4").exists());
        assert!(!staged.exists() && !old.exists());
    }

    #[test]
    fn promote_dir_keeps_the_old_folder_when_the_swap_fails() {
        let d = tempfile::tempdir().unwrap();
        let (dst, old) = (d.path().join("reels"), d.path().join("o"));
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(dst.join("keep.mp4"), "old").unwrap();
        assert!(promote_dir(&d.path().join("never-rendered"), &dst, &old).is_err());
        assert!(dst.join("keep.mp4").exists());
    }

    #[test]
    fn the_work_estimate_scales_with_the_frame() {
        let mut plan = empty_plan();
        let entry = PlanEntry {
            asset_id: "a".into(),
            window: 0,
            content_hash: None,
            size_bytes: 0,
            mtime: 0,
            rendition: Rendition::Still,
        };
        plan.hero = vec![entry; 100];
        let uhd = estimate_work_bytes(&plan, Resolution::Uhd4k, false);
        let hd = estimate_work_bytes(&plan, Resolution::Hd1080, false);
        let draft = estimate_work_bytes(&plan, Resolution::Uhd4k, true);
        assert!(hd < draft && draft < uhd, "{hd} {draft} {uhd}");
        assert!(uhd >= 10_000_000_000, "{uhd}");
        // A 1080p film's chunks are already small: a draft saves nothing.
        assert_eq!(estimate_work_bytes(&plan, Resolution::Hd1080, true), hd);
    }

    #[test]
    fn estimate_counts_only_the_selected_keepsake() {
        let mut plan = empty_plan();
        let entry = PlanEntry {
            asset_id: "a".into(),
            window: 0,
            content_hash: None,
            size_bytes: 0,
            mtime: 0,
            rendition: Rendition::Still,
        };
        plan.hero = vec![entry.clone(); 10];
        plan.reel_selects = vec![entry; 9];
        let (video, reels, book) = (
            estimate_export_bytes(&plan, 500, 60, "video"),
            estimate_export_bytes(&plan, 500, 60, "reels"),
            estimate_export_bytes(&plan, 500, 60, "book"),
        );
        assert_eq!(video, 300_000_000);
        assert_eq!(reels, 300_000_000, "the pack caps at five reels");
        assert_eq!(book, 1_200_000_000, "the book caps its photo count");
        assert_eq!(
            estimate_export_bytes(&plan, 500, 60, "all"),
            video + reels + book
        );
        // A raised cap budgets for the extra pages (2 photos per page).
        assert_eq!(
            estimate_export_bytes(&plan, 500, 200, "book"),
            4_000_000_000
        );
        assert_eq!(
            estimate_export_bytes(&plan, 500, 400, "book"),
            5_000_000_000,
            "never more than the photos the trip has"
        );
    }

    #[test]
    fn the_book_draws_only_from_the_plans_chapters() {
        use triptape_core::types::Chapter;
        let chapter = |ids: &[&str]| Chapter {
            title: String::new(),
            asset_ids: ids.iter().map(|s| s.to_string()).collect(),
            place: None,
            day_index: None,
            date_label: None,
            film_place: None,
            film_place_changes: vec![],
        };
        let mut plan = empty_plan();
        // No chapters: nothing was curated, so every still may flow.
        assert!(in_book_flow(&book_chapter_of(&plan), "anything"));
        // "dupe" lost its near-dupe stack and "cut" was removed in the Story
        // editor: neither is in a chapter, so neither reaches the book.
        plan.chapters = vec![chapter(&["a", "b"]), chapter(&["c"])];
        let chapter_of = book_chapter_of(&plan);
        assert_eq!(chapter_of.get("c"), Some(&1));
        assert!(in_book_flow(&chapter_of, "a"));
        assert!(!in_book_flow(&chapter_of, "dupe"));
        assert!(!in_book_flow(&chapter_of, "cut"));
    }

    #[test]
    fn a_book_pin_outside_the_plan_joins_the_shot_nearest_it() {
        use triptape_core::types::{Asset, Chapter};
        let chapter = |ids: &[&str]| Chapter {
            title: String::new(),
            asset_ids: ids.iter().map(|s| s.to_string()).collect(),
            place: None,
            day_index: None,
            date_label: None,
            film_place: None,
            film_place_changes: vec![],
        };
        let at = |id: &str, t: i64| {
            let mut a = Asset::new(id, PathBuf::from(format!("/t/{id}.jpg")), AssetKind::Photo);
            a.taken_at = Some(t);
            a
        };
        let assets = [
            at("a", 100),
            at("b", 200),
            at("c", 1000),
            at("take2", 210),
            at("early", 950),
        ];
        let mut plan = empty_plan();
        plan.chapters = vec![chapter(&["a", "b"]), chapter(&["c"])];
        plan.book = vec!["take2".into(), "early".into(), "b".into()];
        let book = with_book_pins(&plan, &assets);
        // The better take of b's burst lands just after b; a shot 50 s
        // before c lands just before it, in c's chapter.
        assert_eq!(book.chapters[0].asset_ids, ["a", "b", "take2"]);
        assert_eq!(book.chapters[1].asset_ids, ["early", "c"]);
        // The film's plan is untouched.
        assert_eq!(plan.chapters[0].asset_ids, ["a", "b"]);
    }

    #[test]
    fn a_page_group_moves_together_to_its_first_photo() {
        let photo = |id: &str, area: &str| BookPhoto {
            asset_id: id.into(),
            day: Some(19),
            area: Some(area.into()),
            ..BookPhoto::blank()
        };
        let mut photos = vec![
            photo("pano1", "Palace"),
            photo("selfie", "Palace"),
            photo("pano2", "Palace"),
            photo("street", "Street"),
            photo("pano3", "Post Office"),
        ];
        let groups = vec![vec!["pano1".to_string(), "pano2".into(), "pano3".into()]];
        group_pages(&mut photos, &groups);
        let ids: Vec<&str> = photos.iter().map(|p| p.asset_id.as_str()).collect();
        assert_eq!(ids, ["pano1", "pano2", "pano3", "selfie", "street"]);
        assert!(photos[..3].iter().all(|p| p.area == photos[0].area));
        assert_ne!(photos[3].area, photos[0].area, "its own page");
    }

    #[test]
    fn a_photo_the_owner_places_after_another_joins_its_stretch() {
        let photo = |id: &str, area: &str| BookPhoto {
            asset_id: id.into(),
            day: Some(27),
            area: Some(area.into()),
            place: Some(area.into()),
            ..BookPhoto::blank()
        };
        let mut photos = vec![
            photo("bay", "Merlion Park"),
            photo("merlion", "Merlion Park"),
            photo("snack", "Esplanade"),
            photo("group", "Esplanade"),
        ];
        book_moves(&mut photos, &[("bay".into(), "group".into())]);
        let ids: Vec<&str> = photos.iter().map(|p| p.asset_id.as_str()).collect();
        assert_eq!(ids, ["merlion", "snack", "group", "bay"]);
        assert_eq!(photos[3].area.as_deref(), Some("Esplanade"));
        assert_eq!(
            photos[3].place.as_deref(),
            Some("Merlion Park"),
            "its own place"
        );
        // An anchor the book doesn't hold leaves the photo where it was.
        book_moves(&mut photos, &[("snack".into(), "gone".into())]);
        assert_eq!(photos[1].asset_id, "snack");
    }

    #[test]
    fn an_own_page_photo_takes_the_page_after_its_anchors() {
        let photo = |id: &str, area: &str| BookPhoto {
            asset_id: id.into(),
            day: Some(6),
            area: Some(area.into()),
            ..BookPhoto::blank()
        };
        let mut photos = vec![
            photo("castle", "Osaka Castle Park"),
            photo("pikachu", "Osaka Castle Park"),
            photo("alley", "Shinsaibashi-suji"),
            photo("puffs", "Shinsaibashi-suji"),
            photo("dinner", "Dotonbori"),
        ];
        book_moves(&mut photos, &[("pikachu".into(), "puffs".into())]);
        own_pages(&mut photos, &["pikachu".into()]);
        let ids: Vec<&str> = photos.iter().map(|p| p.asset_id.as_str()).collect();
        assert_eq!(ids, ["castle", "alley", "puffs", "pikachu", "dinner"]);
        let area = |i: usize| photos[i].area.clone();
        assert_eq!(area(1), area(2), "the alley page stays whole");
        assert_ne!(area(3), area(2), "a page of its own");
        assert_ne!(area(3), area(4));
        assert!(photos[3].page_group);
    }

    #[test]
    fn owner_sentences_end_with_a_full_stop() {
        assert_eq!(end_sentence("Alora won Candyland"), "Alora won Candyland.");
        assert_eq!(
            end_sentence("Best ramen of the trip!"),
            "Best ramen of the trip!"
        );
        assert_eq!(end_sentence("Lamb curry"), "Lamb curry");
        assert_eq!(
            end_sentence("Canal City Ramen Stadium"),
            "Canal City Ramen Stadium"
        );
    }

    #[test]
    fn book_captions_prefer_user_text_then_the_shared_place() {
        let mut plan = empty_plan();
        let places: HashMap<String, String> =
            [("a".to_string(), "Tokyo DisneySea".to_string())].into();
        assert_eq!(
            book_caption(&plan, &places, "a").as_deref(),
            Some("Tokyo DisneySea")
        );
        assert_eq!(book_caption(&plan, &places, "b"), None);
        plan.captions.insert("a".into(), "Rain all day".into());
        assert_eq!(
            book_caption(&plan, &places, "a").as_deref(),
            Some("Rain all day.")
        );
    }

    #[test]
    fn only_sharp_panoramas_earn_the_book_bonus() {
        let mut a = triptape_core::types::Asset::new("p", "p.jpg".into(), AssetKind::Photo);
        (a.width, a.height) = (Some(8000), Some(2000));
        assert_eq!(
            panorama_bonus(&a, PANORAMA_MIN_QUALITY),
            PANORAMA_BOOK_BONUS
        );
        assert_eq!(panorama_bonus(&a, PANORAMA_MIN_QUALITY - 0.01), 0.0);
        (a.width, a.height) = (Some(4032), Some(3024));
        assert_eq!(panorama_bonus(&a, 0.9), 0.0);
        a.width = None;
        assert_eq!(panorama_bonus(&a, 0.9), 0.0);
    }

    #[test]
    fn the_book_follows_the_plans_story_order() {
        use triptape_core::types::{Asset, Chapter};
        let chapter = |ids: &[&str]| Chapter {
            title: String::new(),
            asset_ids: ids.iter().map(|s| s.to_string()).collect(),
            place: None,
            day_index: None,
            date_label: None,
            film_place: None,
            film_place_changes: vec![],
        };
        let shot = |id: &str, t: i64| {
            let mut a = Asset::new(id, PathBuf::from(format!("/t/{id}.jpg")), AssetKind::Photo);
            a.taken_at = Some(t);
            a
        };
        // Capture order interleaves two parties; the plan tells "c" first.
        let assets = vec![
            shot("p1", 10),
            shot("c1", 20),
            shot("p2", 30),
            shot("c2", 40),
        ];
        let mut plan = empty_plan();
        let order = |plan: &Plan| {
            let pos = book_story_positions(plan, &assets);
            let mut ids: Vec<&str> = assets.iter().map(|a| a.id.as_str()).collect();
            ids.sort_by_key(|id| pos[id]);
            ids.into_iter().map(String::from).collect::<Vec<_>>()
        };
        // No chapters: capture order.
        assert_eq!(order(&plan), ["p1", "c1", "p2", "c2"]);
        plan.chapters = vec![chapter(&["c1", "c2"]), chapter(&["p1", "p2"])];
        assert_eq!(order(&plan), ["c1", "c2", "p1", "p2"]);
    }

    #[test]
    fn the_book_map_leaves_out_the_flights_home() {
        let (lax, tokyo, osaka, sg) = (
            (33.94, -118.41),
            (35.71, 139.80),
            (34.66, 135.43),
            (1.27, 103.86),
        );
        assert_eq!(
            trip_route(&[lax, tokyo, osaka, sg, lax]),
            [tokyo, osaka, sg]
        );
        assert_eq!(trip_route(&[tokyo, osaka]), [tokyo, osaka]);
    }

    #[test]
    fn an_edited_photo_replaces_its_original_in_the_book() {
        let photo = |name: &str| render_book::BookPhoto {
            path: PathBuf::from(format!("/t/{name}")),
            ..render_book::BookPhoto::blank()
        };
        let mut photos = vec![
            photo("IMG_6448.HEIC"),
            photo("IMG_6448 (1).HEIC"),
            photo("IMG_6448_edited.heic"),
            photo("IMG_7000.HEIC"),
        ];
        drop_originals_of_edits(&mut photos);
        let names: Vec<String> = photos
            .iter()
            .map(|p| p.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["IMG_6448_edited.heic", "IMG_7000.HEIC"]);
        // Another folder's same-named original is a different photo.
        let mut photos = vec![
            render_book::BookPhoto {
                path: PathBuf::from("/t/alice/IMG_0042.HEIC"),
                ..render_book::BookPhoto::blank()
            },
            render_book::BookPhoto {
                path: PathBuf::from("/t/bob/IMG_0042_edited.heic"),
                ..render_book::BookPhoto::blank()
            },
        ];
        drop_originals_of_edits(&mut photos);
        assert_eq!(photos.len(), 2);
    }

    #[test]
    fn a_cancelled_export_writes_nothing_and_cleans_up() {
        let d = tempfile::tempdir().unwrap();
        let out = d.path().join("trip");
        std::fs::create_dir_all(out.join("reels")).unwrap();
        std::fs::write(out.join("hero.mp4"), "previous film").unwrap();
        std::fs::write(out.join("reels").join("01.mp4"), "previous reel").unwrap();
        let progress = Progress::default();
        progress.cancel();
        // Enough photos that the book is eligible, but no real sources: the
        // cancel must be reported instead of a skipped keepsake.
        let mut plan = empty_plan();
        plan.hero = (0..50)
            .map(|i| PlanEntry {
                asset_id: format!("a{i}"),
                window: 0,
                content_hash: None,
                size_bytes: 0,
                mtime: 0,
                rendition: Rendition::Still,
            })
            .collect();
        let caps = Capabilities::default();
        let err = export_all(
            &caps,
            &plan,
            &[],
            &out,
            &ExportOptions {
                preset: render_book::BookPreset::P1,
                book_max_pages: None,
                book_vendor: render_book::BookVendor::Generic,
                trip_name: "Trip".into(),
                title_dates: None,
                typst_bin: "typst".into(),
                music_paths: vec![],
                keep_ambience: false,
                live_collages: true,
                book_approved: None,
                opening_map: false,
                only: "all".into(),
                resolution: Resolution::default(),
                jobs: None,
                progress,
                segment_cache: None,
                itinerary: None,
                faces: None,
                known_faces: Default::default(),
                map_style: Default::default(),
                hop_clips: vec![],
                back_cover: None,
                front_cover: None,
                cover_bleed: false,
                work_dir: None,
                draft: false,
                events: None,
            },
        );
        assert!(matches!(err, Err(crate::MediaError::Cancelled)), "{err:?}");
        assert_eq!(
            std::fs::read_to_string(out.join("hero.mp4")).unwrap(),
            "previous film"
        );
        assert!(out.join("reels").join("01.mp4").exists());
        assert!(!out.join(".work").exists());
    }

    fn empty_plan() -> Plan {
        Plan {
            plan_version: 1,
            schema_version: 1,
            hero: vec![],
            reel_selects: vec![],
            chapters: vec![],
            captions: HashMap::new(),
            collage: Default::default(),
            map_polyline: vec![],
            music: triptape_core::types::MusicPick {
                track: "t".into(),
                rationale: "r".into(),
            },
            cover: Default::default(),
            crop: Default::default(),
            frame: Default::default(),
            still: Default::default(),
            book: Default::default(),
            closing: Default::default(),
            book_layout: Default::default(),
        }
    }

    #[test]
    fn finished_export_removes_its_work_dir() {
        // `.work` hard-links cache entries; left behind, it would pin their
        // bytes past eviction and `cache clear`.
        let t = tempfile::tempdir().unwrap();
        let out = t.path().join("out");
        let opts = ExportOptions {
            preset: render_book::BookPreset::P1,
            book_max_pages: None,
            book_vendor: render_book::BookVendor::Generic,
            trip_name: "t".into(),
            title_dates: None,
            typst_bin: "typst".into(),
            music_paths: Vec::new(),
            keep_ambience: false,
            live_collages: true,
            book_approved: None,
            opening_map: false,
            only: "reels".into(),
            resolution: Default::default(),
            jobs: None,
            progress: Default::default(),
            segment_cache: Some(SegmentCacheConfig::roomy(t.path().join("cache"))),
            itinerary: None,
            faces: None,
            known_faces: Default::default(),
            map_style: Default::default(),
            hop_clips: vec![],
            back_cover: None,
            front_cover: None,
            cover_bleed: false,
            work_dir: None,
            draft: false,
            events: None,
        };
        let report = export_all(&Default::default(), &empty_plan(), &[], &out, &opts).unwrap();
        assert!(!out.join(".work").exists(), "{:?}", report.fallbacks);
        assert!(out.join("export.json").exists());
        // A work dir elsewhere holds the film's scratch files in a folder
        // of its own, removed with the export; the folder given stays.
        let local = t.path().join("local");
        let scratch = scratch_dir(&out, Some(&local));
        assert_eq!(scratch.parent(), Some(local.as_path()));
        assert_ne!(scratch, scratch_dir(&t.path().join("other"), Some(&local)));
        std::fs::create_dir_all(scratch.join("video")).unwrap();
        std::fs::write(local.join("mine.txt"), "kept").unwrap();
        let opts = ExportOptions {
            work_dir: Some(local.clone()),
            ..opts
        };
        let report = export_all(&Default::default(), &empty_plan(), &[], &out, &opts).unwrap();
        assert!(!scratch.exists(), "{:?}", report.fallbacks);
        assert!(!out.join(".work").exists());
        assert!(local.join("mine.txt").exists());
        assert_eq!(scratch_dir(&out, None), out.join(".work"));
        // A draft never takes the keepsake's file names.
        assert_eq!(film_stem(false), "hero");
        assert_eq!(film_stem(true), "hero-draft");
    }

    #[test]
    fn chapter_slideshow_takes_neighbors_once_and_skips_clips() {
        let dir = tempfile::tempdir().unwrap();
        let mut by_id = HashMap::new();
        for (id, kind) in [
            ("p0", AssetKind::Photo),
            ("p1", AssetKind::Photo),
            ("v2", AssetKind::Video),
            ("p3", AssetKind::Photo),
            ("p4", AssetKind::Photo),
        ] {
            let path = dir.path().join(format!("{id}.jpg"));
            std::fs::write(&path, b"x").unwrap();
            let mut asset = triptape_core::types::Asset::new(id, path.clone(), kind);
            let (size, mtime) = current_size_mtime(&path);
            asset.size_bytes = size.unwrap();
            asset.mtime = mtime.unwrap();
            by_id.insert(id.to_string(), asset);
        }
        // p4 changed on disk after planning: must not enter a slideshow.
        std::fs::write(&by_id["p4"].path, b"changed").unwrap();
        let mut plan = empty_plan();
        plan.chapters.push(triptape_core::types::Chapter {
            title: "Day 1".into(),
            asset_ids: ["p0", "p1", "v2", "p3", "p4"].map(String::from).to_vec(),
            ..Default::default()
        });
        let still = |id: &str| ResolvedEntry {
            entry: PlanEntry {
                asset_id: id.into(),
                window: 0,
                content_hash: None,
                size_bytes: 1,
                mtime: 0,
                rendition: Rendition::Still,
            },
            still_path: by_id[id].path.clone(),
            motion_path: None,
            caption: None,
            taken_at: None,
            tz_offset_secs: None,
            aspect: None,
            gps: None,
            frame: None,
            still: false,
        };
        // Both selected stills are reserved up front, as export_all does.
        let mut used: HashSet<PathBuf> = [&by_id["p1"].path, &by_id["p3"].path]
            .into_iter()
            .cloned()
            .collect();
        let mut fallbacks = vec![];
        let stems = |v: &[PathBuf]| -> Vec<String> {
            v.iter()
                .map(|p| p.file_stem().unwrap().to_string_lossy().into_owned())
                .collect()
        };
        // From p1: clip skipped, p3 reserved for its own reel, changed p4
        // rejected, then wrap to p0.
        let a = chapter_slideshow(&plan, &by_id, &still("p1"), &mut used, &mut fallbacks);
        assert_eq!(stems(&a), ["p1", "p0"]);
        assert!(
            fallbacks
                .iter()
                .any(|f| f.contains("p4") && f.contains("changed")),
            "{fallbacks:?}"
        );
        // A second reel in the same chapter keeps its still, reuses nothing.
        let b = chapter_slideshow(&plan, &by_id, &still("p3"), &mut used, &mut fallbacks);
        assert_eq!(stems(&b), ["p3"]);
        // Motion highlights take neighbors only, never their own still.
        let mut clip = still("p0");
        clip.motion_path = Some(dir.path().join("p0.mov"));
        assert!(chapter_slideshow(&plan, &by_id, &clip, &mut used, &mut fallbacks).is_empty());
        let mut fresh: HashSet<PathBuf> = HashSet::new();
        let c = chapter_slideshow(&plan, &by_id, &clip, &mut fresh, &mut fallbacks);
        assert_eq!(stems(&c), ["p1", "p3"]);
        assert!(!fresh.contains(&by_id["p0"].path));
    }

    #[test]
    fn resolve_entry_carries_taken_at_and_caption() {
        let mut plan = empty_plan();
        plan.hero.push(PlanEntry {
            asset_id: "a0".into(),
            window: 0,
            content_hash: None,
            size_bytes: 1,
            mtime: 0,
            rendition: triptape_core::types::Rendition::Still,
        });
        plan.captions.insert("a0".into(), "Overlook".into());
        let mut asset =
            triptape_core::types::Asset::new("a0", PathBuf::from("/tmp/a0.jpg"), AssetKind::Photo);
        asset.taken_at = Some(1791288000);
        let assets: HashMap<String, triptape_core::types::Asset> =
            [("a0".to_string(), asset)].into_iter().collect();
        let r = resolve_entry(&plan, &assets, &plan.hero[0]).expect("resolves");
        assert_eq!(r.taken_at, Some(1791288000));
        assert_eq!(r.caption.as_deref(), Some("Overlook"));
    }

    #[test]
    fn reel_places_name_the_chapter_not_the_hero_caption() {
        let mut plan = empty_plan();
        plan.chapters.push(triptape_core::types::Chapter {
            title: "Sensō-ji".into(),
            asset_ids: vec!["a0".into()],
            place: Some("Sensō-ji".into()),
            day_index: None,
            date_label: None,
            film_place: None,
            film_place_changes: vec![],
        });
        plan.captions.insert("a0".into(), "Overlook".into());
        let a0 =
            triptape_core::types::Asset::new("a0", PathBuf::from("/tmp/a0.jpg"), AssetKind::Photo);
        let places = triptape_core::places::photo_places(&plan, &[a0], None);
        assert_eq!(places.get("a0").map(String::as_str), Some("Sensō-ji"));
        assert_eq!(places.get("other"), None);
    }
}
