import { convertFileSrc, invoke, isTauri } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { simulateDemoIngestBackground } from "./store";
import { formatDay } from "./trip";

// Tauri IPC layer with a graceful browser-preview fallback.
//
// Inside the Tauri webview, commands go to the Rust glue (`src-tauri/`).
// In a plain browser (e.g. `npm run dev` without the shell), every call
// resolves against an in-memory demo state so the UI is still clickable
// end to end. The banner in App.svelte marks this mode explicitly.

export interface AssetView {
  id: string;
  kind: string;
  width?: number;
  height?: number;
  durationSecs?: number;
  takenAt?: number;
  timeGuessed: boolean;
  hasGps: boolean;
  isLivePhoto: boolean;
  place?: string | null;
  score?: number | null;
  highlight: boolean;
}

export interface ScanSummary {
  projectId: string;
  projectName: string;
  filesSeen: number;
  jobId: string;
}

export interface ExportSummary {
  jobId: string;
  outDir: string;
  video?: string;
  reels: string[];
  bookPages: number;
  skipped: { keepsake: string; reason: string }[];
  /** The book's print-check results in plain words. Absent in records saved before they existed. */
  bookNotes?: string[];
}

export const REELS_DISCLOSURE =
  "Reels are made for sharing. Watch them first and post only what you're comfortable sharing, especially videos with kids or other people in them.";

// `isTauri` reads the runtime flag Tauri v2 always injects; `window.__TAURI__`
// only exists with `app.withGlobalTauri`, which this app does not enable.
export { isTauri };

// --- Demo state (browser fallback) -----------------------------------------

/**
 * Browser preview only: `?demo=<name>` (repeatable) switches on a scenario
 * so states the default demo trip never reaches can be shown: `thin` (too few
 * photos for a book), `soft` (book pages with soft photos), `missing`
 * (originals moved or changed before a run).
 */
function demoScenario(name: string): boolean {
  try {
    return new URLSearchParams(window.location.search).getAll("demo").includes(name);
  } catch {
    return false;
  }
}

const demoPlaces = ["Kyoto, Japan", "Osaka, Japan", undefined];

// Deterministic demo scores so the browser preview demonstrates the Best
// filter: a fixed subset is marked highlight, mirroring stored scores.
const demoAssets: AssetView[] = Array.from({ length: 12 }, (_, i) => ({
  id: `demo_a${i.toString().padStart(6, "0")}`,
  kind: i % 4 === 3 ? "video" : "photo",
  width: 4000,
  height: 3000,
  // Four files a day across three days, matching the demo story's chapters.
  takenAt: 1720000000 + Math.floor(i / 4) * 86400 + (i % 4) * 3600,
  timeGuessed: false,
  hasGps: i % 3 !== 0,
  isLivePhoto: false,
  place: i % 3 === 0 ? undefined : demoPlaces[Math.floor(i / 4) % 3],
  score: 0.45 + (i % 5) * 0.1,
  highlight: i % 3 === 0
}));

// One demo Live Photo so the browser preview shows the paired treatment
// (kind string matches the backend `AssetKind::LivePhoto` serialization).
demoAssets[0] = {
  ...demoAssets[0],
  kind: "live-photo",
  durationSecs: 2.5,
  isLivePhoto: true
};

export async function scanFolder(folder: string): Promise<ScanSummary> {
  if (isTauri()) return invoke("scan_folder", { folder });
  await new Promise((r) => setTimeout(r, 400));
  return { projectId: "demo_prj", projectName: "Demo Trip", filesSeen: demoAssets.length, jobId: "demo_job" };
}

/**
 * Re-run the scan for the current trip's folder in place (same project,
 * no folder picker). The backend reuses the stored folder; the raw path
 * never crosses IPC. Demo mode returns the same demo project and drives
 * the nav indicator through the shared background simulation.
 */
export async function rescanProject(projectId: string): Promise<ScanSummary> {
  if (isTauri()) return invoke("rescan_project", { projectId });
  await new Promise((r) => setTimeout(r, 400));
  simulateDemoIngestBackground();
  return { projectId, projectName: "Demo Trip", filesSeen: demoAssets.length, jobId: "demo_job" };
}

async function getAssets(projectId: string, page = 0, perPage = 100): Promise<AssetView[]> {
  if (isTauri()) return invoke("get_assets", { projectId, page, perPage });
  return demoAssets.slice(page * perPage, page * perPage + perPage);
}

/**
 * Reopen the last trip after a relaunch: the latest project's summary, or
 * null when the store is empty. When unfinished hashing remains, the backend
 * resumes it as a fresh ingest job and returns its id in the summary.
 */
export async function restoreLatestProject(): Promise<ScanSummary | null> {
  if (isTauri()) return invoke("restore_latest_project");
  return null;
}

/** Fetch every page; a short page marks the end. Shared by scan + restore. */
export async function loadAllAssets(projectId: string): Promise<AssetView[]> {
  const PER_PAGE = 500;
  const all: AssetView[] = [];
  for (let page = 0; ; page++) {
    const batch = await getAssets(projectId, page, PER_PAGE);
    all.push(...batch);
    if (batch.length < PER_PAGE) return all;
  }
}

/** Play a finished film in the default player. The backend opens only a finished film. */
export async function playFilm(path: string): Promise<void> {
  if (!isTauri()) throw new Error("Opening files works in the desktop app, not this browser preview.");
  await invoke("open_film", { path });
}

// Browser preview: where a "picked" folder lands, so the chosen-folder state can be shown.
const DEMO_DEFAULT_FOLDER = "~/Movies/TripTape";
const DEMO_PICKED_FOLDER = "/Users/demo/Desktop/Family keepsakes";

/**
 * The folder exports go into: `folder` checked by the backend (it must be a
 * folder TripTape can write to, or can create), or the default when null.
 * Rejects with a plain-words reason when the folder can't be used.
 */
export async function checkExportFolder(folder: string | null): Promise<string> {
  if (isTauri()) return invoke("check_export_folder", { folder });
  return folder ?? DEMO_DEFAULT_FOLDER;
}

/** Ask for a folder in the OS dialog; null when the owner closes it. */
export async function pickFolder(title: string): Promise<string | null> {
  if (!isTauri()) return DEMO_PICKED_FOLDER;
  const { open } = await import("@tauri-apps/plugin-dialog");
  const picked = await open({ directory: true, multiple: false, title });
  return typeof picked === "string" ? picked : null;
}

/** Show a finished export in Finder or Explorer. */
export async function revealExport(path: string): Promise<void> {
  if (!isTauri()) throw new Error("Showing files works in the desktop app, not this browser preview.");
  const { revealItemInDir } = await import("@tauri-apps/plugin-opener");
  await revealItemInDir(path);
}

export async function cancelJob(jobId: string): Promise<void> {
  if (isTauri()) await invoke("cancel_job", { jobId });
}

/** The export a quit or crash stopped on this trip, as its job kind. */
export async function getInterruptedExport(projectId: string): Promise<ExportCmd | null> {
  if (!isTauri()) return null;
  const job = await invoke<ProgressEvent | null>("get_interrupted_export", { projectId });
  if (!job) return null;
  const byKind: Record<string, ExportCmd> = {
    "render-video": "export_video",
    "render-reels": "export_reels",
    "render-book": "export_book"
  };
  return byKind[job.kind] ?? "export_all";
}

export async function dismissInterruptedExport(projectId: string): Promise<void> {
  if (isTauri()) await invoke("dismiss_interrupted_export", { projectId });
}

export type ExportCmd = "export_video" | "export_reels" | "export_book" | "export_all";

export interface KeepsakeEligibility {
  enabled: boolean;
  /** Why it can't be made, or why the film will be the short version. */
  reason: string;
}

export interface Eligibility {
  video: KeepsakeEligibility;
  reels: KeepsakeEligibility;
  book: KeepsakeEligibility;
}

/** One original that failed the check before a run; only its file name is known here. */
export interface SourceProblem {
  assetId: string;
  name: string;
}

export interface SourceCheck {
  missing: SourceProblem[];
  changed: SourceProblem[];
  checked: number;
}

const KEEPSAKE_OF: Record<ExportCmd, string> = {
  export_video: "video",
  export_reels: "reels",
  export_book: "book",
  export_all: "all"
};

// Browser preview of `?demo=missing`: Relink finds the missing files once.
let demoRelinked = false;

/** Check the originals an export will read: missing ones, and ones changed since the scan. */
export async function checkSources(projectId: string, cmd: ExportCmd): Promise<SourceCheck> {
  if (isTauri()) return invoke("check_sources", { projectId, keepsake: KEEPSAKE_OF[cmd] });
  if (!demoScenario("missing")) return { missing: [], changed: [], checked: demoAssets.length };
  const missing = demoRelinked ? [] : ["IMG_0412.HEIC", "IMG_0413.HEIC", "IMG_0420.MOV"];
  return {
    missing: missing.map((name, i) => ({ assetId: `demo_m${i}`, name })),
    changed: [{ assetId: "demo_c0", name: "IMG_0398.JPG" }],
    checked: demoAssets.length
  };
}

export interface RelinkResult {
  found: number;
  notFound: number;
}

/** Look for the trip's missing originals in `folder` and use them where they are now. */
export async function relinkSources(projectId: string, folder: string): Promise<RelinkResult> {
  if (isTauri()) return invoke("relink_sources", { projectId, folder });
  await new Promise((r) => setTimeout(r, 400));
  demoRelinked = true;
  return { found: 3, notFound: 0 };
}

/** Which keepsakes this trip can make, decided from its plan before any run. */
export async function getExportEligibility(projectId: string): Promise<Eligibility> {
  if (isTauri()) return invoke("get_export_eligibility", { projectId });
  const ok = { enabled: true, reason: "" };
  return {
    video: ok,
    reels: ok,
    // The backend's reason, word for word.
    book: demoScenario("thin") ? { enabled: false, reason: "Add more photos for a printable book (24-page vendor minimum)" } : ok
  };
}

export type BookPresetId = "P1" | "P2";

/** One book shape, with the page limits the pages field follows. */
export interface BookPreset {
  id: BookPresetId;
  name: string;
  minPages: number;
  /** The page cap used when the owner doesn't set one. */
  defaultPages: number;
  maxPages: number;
}

/** Browser preview: the backend's two shapes, as `book_presets()` returns them. */
export const DEMO_BOOK_PRESETS: BookPreset[] = [
  { id: "P1", name: "Classic Square 12x12", minPages: 24, defaultPages: 60, maxPages: 400 },
  { id: "P2", name: "Travel Landscape 11x8.5", minPages: 24, defaultPages: 80, maxPages: 400 }
];

export async function getBookPresets(): Promise<BookPreset[]> {
  if (isTauri()) return invoke("get_book_presets");
  return DEMO_BOOK_PRESETS;
}

export type BookVendorId = "generic" | "shutterfly" | "snapfish" | "mixbook";

/** One print service: the most pages it binds and how far text keeps from its trim. */
export interface BookVendor {
  id: BookVendorId;
  name: string;
  maxPages: number;
  /** Inches text keeps from the outer edges. */
  edgeIn: number;
}

/** Browser preview: the backend's print services, as `book_vendors()` returns them. */
export const DEMO_BOOK_VENDORS: BookVendor[] = [
  { id: "generic", name: "Any print service", maxPages: 400, edgeIn: 0.75 },
  { id: "shutterfly", name: "Shutterfly", maxPages: 111, edgeIn: 0.75 },
  { id: "snapfish", name: "Snapfish", maxPages: 150, edgeIn: 0.5 },
  { id: "mixbook", name: "Mixbook", maxPages: 400, edgeIn: 0.5 }
];

export async function getBookVendors(): Promise<BookVendor[]> {
  if (isTauri()) return invoke("get_book_vendors");
  return DEMO_BOOK_VENDORS;
}

/**
 * Why keepsakes may come out simpler on this computer: a media tool taken
 * from PATH instead of the bundled copy, or an FFmpeg without captions or
 * stabilization. Empty with the bundled tools (and in the browser preview).
 */
export async function getToolNotes(): Promise<string[]> {
  if (!isTauri()) return [];
  const status = await invoke<{ notes: string[] }>("get_tool_status");
  return status.notes;
}

export interface ExportChoices {
  /** Caps the book's pages (book and all only). */
  bookPages?: number;
  /** The book's shape (book and all only); omitted means P1. */
  bookPreset?: BookPresetId;
  /** The print service the book is made for (book and all only); omitted means any. */
  bookVendor?: BookVendorId;
  /** Live Photo motion in the film's collages (film and all only; omitted means on). */
  liveCollages?: boolean;
  /** The folder the trip's export folder goes inside; omitted uses the default. */
  destination?: string;
}

export async function exportKeepsake(cmd: ExportCmd, projectId: string, choices: ExportChoices = {}): Promise<ExportSummary> {
  const withBook = cmd === "export_book" || cmd === "export_all";
  const withFilm = cmd === "export_video" || cmd === "export_all";
  if (isTauri()) {
    return invoke(cmd, {
      projectId,
      destination: choices.destination,
      ...(withBook ? { bookPages: choices.bookPages, bookPreset: choices.bookPreset, bookVendor: choices.bookVendor } : {}),
      ...(withFilm ? { liveCollages: choices.liveCollages } : {})
    });
  }
  await new Promise((r) => setTimeout(r, 600));
  return {
    jobId: "demo_job",
    outDir: `${choices.destination ?? DEMO_DEFAULT_FOLDER}/Demo Trip (demo_prj)`,
    video: withFilm ? "hero.mp4" : undefined,
    reels: cmd === "export_reels" || cmd === "export_all" ? ["reel-01.mp4", "reel-02.mp4"] : [],
    bookPages: withBook && !demoScenario("thin") ? 24 : 0,
    skipped:
      cmd === "export_all" && demoScenario("thin")
        ? [{ keepsake: "book", reason: "Add more photos for a printable book (24-page vendor minimum)" }]
        : [],
    // The backend's wording for a book with soft photos and a trimmed selection.
    bookNotes:
      withBook && demoScenario("soft")
        ? [
            "6 pages have a photo at 200-299 dpi and may print a little soft: pages 3, 7, 12, 15, 20, 31.",
            "2 photos were left out because they were too small to print sharply.",
            "The book uses 120 of 180 photos to stay within 60 pages. Allow more pages to fit more."
          ]
        : []
  };
}

// --- Story editor ---------------------------------------------------------

/**
 * The film segment a pick plays in (backend `FilmGroupView`): photos with the
 * same `id` share one collage, shown at its first photo's place. `size` 1
 * plays on its own. Both indices are 0-based.
 */
export interface FilmGroup {
  id: number;
  position: number;
  size: number;
  /** The user chose "Show on its own". */
  userSolo: boolean;
  /** The user joined it to a photo of its collage. */
  userJoined: boolean;
  /** For a photo on its own: the neighbouring film photo it can join. */
  joinPrev?: string;
  joinNext?: string;
  /** Why a photo on its own can't join either neighbour. */
  joinHint?: string;
}

export interface StoryEntryView extends AssetView {
  caption?: string;
  inHero: boolean;
  inReels: boolean;
  /** Set for film picks only, and not when the file is missing. */
  filmGroup?: FilmGroup;
}

export interface ChapterView {
  key: string;
  title: string;
  place?: string;
  dayIndex?: number;
  dateLabel?: string;
  entries: StoryEntryView[];
}

export interface StoryView {
  chapters: ChapterView[];
  excluded: StoryEntryView[];
  heroCount: number;
  reelCount: number;
}

// Demo story for the browser preview: three days of the demo assets.
function buildDemoStory(): StoryView {
  const chapters: ChapterView[] = [0, 1, 2].map((c) => {
    const items = demoAssets.slice(c * 4, c * 4 + 4);
    const place = ["Kyoto, Japan", "Osaka, Japan", undefined][c];
    return {
      key: items[0]?.id ?? `demo_c${c}`,
      title: place ?? "At sea",
      place,
      dayIndex: c + 1,
      dateLabel: formatDay(items[0]?.takenAt),
      entries: items.map((a, i) => ({ ...a, inHero: i < 3, inReels: i === 0 }))
    };
  }).filter((c) => c.entries.length > 0);
  // Day 2: a caption keeps the middle photo on its own, which leaves the two
  // beside it apart too (until joined). Day 3: one photo was shown on its own.
  const captioned = chapters[1]?.entries[1];
  if (captioned) captioned.caption = "Mia on the ferry";
  const shownAlone = chapters[2]?.entries[2];
  if (shownAlone) demoCollage.solo.add(shownAlone.id);
  const story: StoryView = { chapters, excluded: [], heroCount: 9, reelCount: 3 };
  demoRegroup(story);
  return story;
}

// The browser preview's collage edits (backend `PlanEdits.solo` / `joins`).
const demoCollage = { solo: new Set<string>(), joins: [] as [string, string][] };

const DEMO_FULL = "The collage next to it is full (4 photos at most).";

/** Why a demo film pick always plays on its own (backend `plays_alone_because`). */
function demoAloneBecause(e: StoryEntryView): string | undefined {
  if (e.kind === "video") return "Videos play on their own in the film.";
  if (e.isLivePhoto) return "Live Photos that play their motion play on their own.";
  if (e.caption) return "Photos with a caption play on their own, so the caption fits one photo. Clear the caption to join it.";
  return undefined;
}

/**
 * Browser preview stand-in for the backend's collage grouping, simpler than
 * the real one: a day's film photos without a caption join the photo right
 * before them (the real rule reaches across up to three other shots), up to
 * four a collage. "Show on its own" and joins apply as in the app.
 */
function demoRegroup(s: StoryView) {
  let id = 0;
  const linked = (a: string, b: string) => demoCollage.joins.some(([x, y]) => (x === a && y === b) || (x === b && y === a));
  for (const ch of s.chapters) {
    const film = ch.entries.filter((e) => e.inHero);
    const joins = (e: StoryEntryView) => !demoAloneBecause(e) && !demoCollage.solo.has(e.id);
    const groups: StoryEntryView[][] = [];
    let last: StoryEntryView | undefined;
    film.forEach((e, i) => {
      const group = groups.find((g) => last && g.includes(last));
      const adjacent = last !== undefined && film[i - 1] === last;
      if (joins(e) && last && group && group.length < 4 && (adjacent || linked(last.id, e.id))) group.push(e);
      else groups.push([e]);
      if (joins(e)) last = e;
    });
    groups.sort((a, b) => film.indexOf(a[0]) - film.indexOf(b[0]));
    for (const e of ch.entries) e.filmGroup = undefined;
    for (const g of groups) {
      g.forEach((e, position) => {
        e.filmGroup = {
          id,
          position,
          size: g.length,
          userSolo: demoCollage.solo.has(e.id) && !demoAloneBecause(e),
          userJoined: g.some((o) => o !== e && linked(o.id, e.id))
        };
      });
      id++;
    }
    const sizeOf = (e: StoryEntryView) => e.filmGroup?.size ?? 0;
    film.forEach((e, i) => {
      const g = e.filmGroup;
      if (!g || g.size > 1 || g.userSolo) return;
      const why = demoAloneBecause(e);
      if (why) {
        g.joinHint = why;
        return;
      }
      const prev = film.slice(0, i).reverse().find(joins);
      const next = film.slice(i + 1).find(joins);
      if (prev && sizeOf(prev) < 4) g.joinPrev = prev.id;
      if (next && sizeOf(next) < 4) g.joinNext = next.id;
      if (!g.joinPrev && !g.joinNext) g.joinHint = prev || next ? DEMO_FULL : "No other film photo of this day can share a collage with it.";
    });
  }
}

const demoStory: StoryView = buildDemoStory();

export async function getStory(projectId: string): Promise<StoryView> {
  if (isTauri()) return invoke("get_story", { projectId });
  return structuredClone(demoStory);
}

export async function getAlternatives(projectId: string, assetId: string): Promise<StoryEntryView[]> {
  if (isTauri()) return invoke("get_alternatives", { projectId, assetId });
  const ch = demoStory.chapters.find((c) => c.entries.some((e) => e.id === assetId));
  return structuredClone(ch?.entries ?? []);
}

async function demoEdit(mutate: (s: StoryView) => void): Promise<StoryView> {
  mutate(demoStory);
  demoRegroup(demoStory);
  return structuredClone(demoStory);
}

export async function setChapterPlace(projectId: string, chapterKey: string, place: string | null): Promise<StoryView> {
  if (isTauri()) return invoke("set_chapter_place", { projectId, chapterKey, place });
  return demoEdit((s) => {
    const ch = s.chapters.find((c) => c.key === chapterKey);
    if (ch && place) {
      ch.place = place;
      ch.title = place;
    }
  });
}

export async function setAssetCaption(projectId: string, assetId: string, caption: string | null): Promise<StoryView> {
  if (isTauri()) return invoke("set_asset_caption", { projectId, assetId, caption });
  return demoEdit((s) => {
    for (const ch of s.chapters) for (const e of ch.entries) if (e.id === assetId) e.caption = caption ?? undefined;
  });
}

export async function setAssetExcluded(projectId: string, assetId: string, excluded: boolean): Promise<StoryView> {
  if (isTauri()) return invoke("set_asset_excluded", { projectId, assetId, excluded });
  return demoEdit((s) => {
    if (excluded) {
      for (const ch of s.chapters) {
        const i = ch.entries.findIndex((e) => e.id === assetId);
        if (i >= 0) s.excluded.push(...ch.entries.splice(i, 1));
      }
    } else {
      const i = s.excluded.findIndex((e) => e.id === assetId);
      if (i >= 0 && s.chapters[0]) s.chapters[0].entries.push(...s.excluded.splice(i, 1));
    }
  });
}

export async function setAssetIncluded(projectId: string, assetId: string, included: boolean): Promise<StoryView> {
  if (isTauri()) return invoke("set_asset_included", { projectId, assetId, included });
  return demoEdit((s) => {
    for (const ch of s.chapters) for (const e of ch.entries) if (e.id === assetId) e.inHero = included;
  });
}

export async function swapAsset(projectId: string, fromAssetId: string, toAssetId: string): Promise<StoryView> {
  if (isTauri()) return invoke("swap_asset", { projectId, fromAssetId, toAssetId });
  return demoEdit((s) => {
    for (const ch of s.chapters) {
      const from = ch.entries.find((e) => e.id === fromAssetId);
      const to = ch.entries.find((e) => e.id === toAssetId);
      if (from && to) {
        const wasHero = from.inHero;
        const wasReels = from.inReels;
        from.inHero = false;
        from.inReels = false;
        to.inHero = wasHero;
        to.inReels = wasReels;
      }
    }
  });
}

export async function setAssetSolo(projectId: string, assetId: string, solo: boolean): Promise<StoryView> {
  if (isTauri()) return invoke("set_asset_solo", { projectId, assetId, solo });
  return demoEdit(() => {
    if (solo) {
      demoCollage.solo.add(assetId);
      demoCollage.joins = demoCollage.joins.filter((j) => !j.includes(assetId));
    } else {
      demoCollage.solo.delete(assetId);
    }
  });
}

/** Join `firstAssetId` with the film photo right after it, `secondAssetId`. */
export async function joinAssets(projectId: string, firstAssetId: string, secondAssetId: string): Promise<StoryView> {
  if (isTauri()) return invoke("join_assets", { projectId, firstAssetId, secondAssetId });
  return demoEdit(() => {
    demoCollage.solo.delete(firstAssetId);
    demoCollage.solo.delete(secondAssetId);
    demoCollage.joins.push([firstAssetId, secondAssetId]);
  });
}

export async function unjoinAsset(projectId: string, assetId: string): Promise<StoryView> {
  if (isTauri()) return invoke("unjoin_asset", { projectId, assetId });
  return demoEdit(() => {
    demoCollage.joins = demoCollage.joins.filter((j) => !j.includes(assetId));
  });
}

// Browser preview only: flat synthetic scenes stand in for real thumbnails.
function demoThumbnail(assetId: string): string {
  const scenes = [
    ["#f7b267", "#f4845f", "#22577a"],
    ["#9bd1e5", "#3a86a8", "#e9d8a6"],
    ["#264d36", "#5f9e5a", "#d7c98a"],
    ["#ef476f", "#ffd166", "#118ab2"],
    ["#1b3a5c", "#5c7fa3", "#2c2c34"],
    ["#ffe8c7", "#e07a5f", "#3d405b"]
  ];
  const n = [...assetId].reduce((sum, c) => sum + c.charCodeAt(0), 0);
  const [a, b, c] = scenes[n % scenes.length];
  const svg = `<svg xmlns="http://www.w3.org/2000/svg" width="320" height="240"><rect width="320" height="240" fill="${a}"/><rect y="110" width="320" height="70" fill="${b}"/><rect y="180" width="320" height="60" fill="${c}"/></svg>`;
  return `data:image/svg+xml,${encodeURIComponent(svg)}`;
}

const MAX_THUMB_JOBS = 4;
let activeThumbJobs = 0;
const thumbQueue: (() => void)[] = [];

/**
 * Run `job` once a slot is free: each cold thumbnail spawns a decoder.
 * Queued requests run newest-first, so tiles scrolled into view jump ahead
 * of stale requests queued while scrolling past. Running jobs are never
 * preempted; every queued request still runs once scrolling settles.
 */
async function withThumbSlot<T>(job: () => Promise<T>): Promise<T> {
  if (activeThumbJobs < MAX_THUMB_JOBS) activeThumbJobs++;
  else await new Promise<void>((resolve) => thumbQueue.push(resolve));
  try {
    return await job();
  } finally {
    const next = thumbQueue.pop();
    if (next) next(); // hands this slot over
    else activeThumbJobs--;
  }
}

const thumbsInFlight = new Map<string, Promise<string | null>>();

/**
 * 320 px editor thumbnail as an `asset://` URL, or null. Only in-flight requests
 * are shared: the backend re-checks the source each time, so edits show up.
 */
export function getThumbnail(projectId: string, assetId: string): Promise<string | null> {
  if (!isTauri()) return Promise.resolve(demoThumbnail(assetId));
  const key = `${projectId}/${assetId}`;
  let hit = thumbsInFlight.get(key);
  if (!hit) {
    hit = withThumbSlot(() => invoke<string | null>("get_thumbnail", { projectId, assetId }))
      .then((path) => (path ? convertFileSrc(path) : null))
      .catch(() => null)
      .finally(() => thumbsInFlight.delete(key));
    thumbsInFlight.set(key, hit);
  }
  return hit;
}

/** Mirrors the backend `JobView` payload of `job://progress`. */
export interface ProgressEvent {
  id: string;
  projectId: string;
  kind: string;
  state: string;
  progress: number;
  currentStep?: string;
  error?: string;
}

/** Subscribe to `job://progress`; returns a synchronous unsubscribe. */
export function onProgress(cb: (e: ProgressEvent) => void): () => void {
  if (!isTauri()) return () => {};
  const pending = listen<ProgressEvent>("job://progress", (e) => cb(e.payload));
  // Unsubscribing before `listen` resolves must still detach the listener.
  return () => void pending.then((unlisten) => unlisten());
}

// --- Settings ---------------------------------------------------------------

/** Home, in decimal degrees. Kept on this computer only. */
export interface Home {
  lat: number;
  lon: number;
}

export interface PrivacySettings {
  home: Home | null;
  /** Move the route out of a 500 m circle around home on every map. */
  hideHome: boolean;
}

export interface CacheInfo {
  thumbnailBytes: number;
  thumbnailFiles: number;
  segmentBytes: number;
  segmentEntries: number;
  /** Exports using the film pieces right now. */
  segmentInUse: number;
  /** The owner's limit; null means the default. */
  segmentCapBytes: number | null;
  defaultSegmentCapBytes: number;
}

export interface ClearResult {
  removed: number;
  freedBytes: number;
  /** Kept because an export is using them. */
  kept: number;
}

export interface LicenseInfo {
  id: string;
  title: string;
  summary: string;
  text: string;
  links: { label: string; url: string }[];
}

const GB = 1024 ** 3;

// Browser preview: settings and caches live in memory.
const demoSettings: PrivacySettings = { home: null, hideHome: true };
const demoCache: CacheInfo = {
  thumbnailBytes: 48.2 * 1024 ** 2,
  thumbnailFiles: 1240,
  segmentBytes: 3.4 * GB,
  segmentEntries: 212,
  segmentInUse: 0,
  segmentCapBytes: null,
  defaultSegmentCapBytes: 20 * GB
};

export async function getPrivacySettings(): Promise<PrivacySettings> {
  if (isTauri()) return invoke("get_privacy_settings");
  return structuredClone(demoSettings);
}

/** Save home, or forget it with null. A new home switches hiding on. */
export async function setHome(home: Home | null): Promise<PrivacySettings> {
  if (isTauri()) return invoke("set_home", { lat: home?.lat ?? null, lon: home?.lon ?? null });
  if (home && (Math.abs(home.lat) > 90 || Math.abs(home.lon) > 180)) {
    throw new Error("Latitude must be from -90 to 90 and longitude from -180 to 180.");
  }
  if (home) demoSettings.hideHome = true;
  demoSettings.home = home;
  return structuredClone(demoSettings);
}

export async function setHideHome(hide: boolean): Promise<PrivacySettings> {
  if (isTauri()) return invoke("set_hide_home", { hide });
  demoSettings.hideHome = hide;
  return structuredClone(demoSettings);
}

/** Where the trip's route starts or ends, to fill in as home. */
export async function tripEndAsHome(projectId: string, which: "first" | "last"): Promise<Home> {
  if (isTauri()) return invoke("trip_end_as_home", { projectId, which });
  return which === "first" ? { lat: 35.0116, lon: 135.7681 } : { lat: 34.6937, lon: 135.5023 };
}

export async function getCacheInfo(): Promise<CacheInfo> {
  if (isTauri()) return invoke("get_cache_info");
  return structuredClone(demoCache);
}

/** The film-piece cache limit in bytes, or null for the default. */
export async function setSegmentCacheCap(bytes: number | null): Promise<number | null> {
  if (isTauri()) return invoke("set_segment_cache_cap", { bytes });
  demoCache.segmentCapBytes = bytes;
  return bytes;
}

export async function clearCache(which: "thumbnails" | "segments"): Promise<ClearResult> {
  if (isTauri()) return invoke(which === "thumbnails" ? "clear_thumbnail_cache" : "clear_segment_cache");
  await new Promise((r) => setTimeout(r, 300));
  const thumbs = which === "thumbnails";
  const result = {
    removed: thumbs ? demoCache.thumbnailFiles : demoCache.segmentEntries,
    freedBytes: thumbs ? demoCache.thumbnailBytes : demoCache.segmentBytes,
    kept: 0
  };
  if (thumbs) Object.assign(demoCache, { thumbnailBytes: 0, thumbnailFiles: 0 });
  else Object.assign(demoCache, { segmentBytes: 0, segmentEntries: 0 });
  return result;
}

/** The licences, read from the files bundled with the app. */
export async function getLicenses(): Promise<LicenseInfo[]> {
  if (isTauri()) return invoke("get_licenses");
  // Browser preview: the same files, from the checkout. The licence texts
  // only load here, so the app's bundle does not carry them.
  const [mit, gpl, typst, notice, bundled, models] = await Promise.all([
    import("../../LICENSE?raw"),
    import("../../resources/licenses/GPL-3.0.txt?raw"),
    import("../../resources/licenses/Typst-LICENSE-Apache-2.0.txt?raw"),
    import("../../resources/licenses/Typst-NOTICE.txt?raw"),
    import("../../resources/licenses/THIRD_PARTY.md?raw"),
    import("../../THIRD_PARTY_MODELS.md?raw")
  ]);
  const link = (label: string, url: string) => ({ label, url });
  return [
    {
      id: "triptape",
      title: "TripTape",
      summary: "MIT License. Free to use, change and share.",
      text: mit.default,
      links: [link("Source code", "https://github.com/rlorenzo/triptape")]
    },
    {
      id: "ffmpeg",
      title: "FFmpeg and ffprobe 9.0.2",
      summary:
        "GNU General Public License, version 3. A separate program TripTape runs to make films and reels; it is not part of TripTape's code.",
      text: gpl.default,
      links: [
        link("FFmpeg 9.0.2 source code", "https://ffmpeg.org/releases/ffmpeg-9.0.2.tar.xz"),
        link("Windows build commit", "https://github.com/FFmpeg/FFmpeg/commit/946fcce07b"),
        link("macOS build", "https://evermeet.cx/ffmpeg/"),
        link("Windows build", "https://www.gyan.dev/ffmpeg/builds/")
      ]
    },
    {
      id: "typst",
      title: "Typst 0.15.1",
      summary: "Apache License 2.0. A separate program TripTape runs to lay out the photo book and titles.",
      text: `${typst.default}\n\n${notice.default}`,
      links: [link("Typst 0.15.1 source code", "https://github.com/typst/typst/tree/v0.15.1")]
    },
    {
      id: "bundled",
      title: "Bundled programs",
      summary: "How the bundled programs are built and where their source is.",
      text: bundled.default,
      links: []
    },
    {
      id: "models",
      title: "Third-party models",
      summary: "TripTape ships no machine-learning models yet. This ledger lists the ones planned and the licence each must have.",
      text: models.default,
      links: []
    }
  ];
}

/** A redacted report for asking for help: app, system, tools, caches and recent log lines. */
export async function getDiagnosticReport(): Promise<string> {
  if (isTauri()) return invoke("get_diagnostic_report");
  return [
    "TripTape diagnostic report",
    `Made ${new Date().toISOString()}`,
    "Nothing here was sent anywhere. Folder and file names are short codes; places, captions and names are left out.",
    "",
    "App: TripTape 0.1.0 (browser preview)",
    "",
    "Last 2 log lines:",
    "2026-11-20T16:00:00Z INFO TripTape 0.1.0 started (macos aarch64)",
    "2026-11-20T16:02:11Z INFO export job_demo render-video: done, folder ~/Movies/TripTape/<dir:1a2b3c4d>"
  ].join("\n");
}

/** Save the report as a file in the log folder; returns its path. */
export async function saveDiagnosticReport(): Promise<string> {
  if (isTauri()) return invoke("save_diagnostic_report");
  throw new Error("Saving files works in the desktop app, not this browser preview.");
}
