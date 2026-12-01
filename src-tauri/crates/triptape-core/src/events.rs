//! Events: the sections of a year-in-review book.
//!
//! A trip's book is told day by day. A year is not: it is one long trip,
//! a couple of weekends away and a few dozen single days (a birthday, a
//! theme park, a school play), months apart. The owner's events file names
//! those sections, gives each its dates and says how much of the book it
//! gets:
//!
//! ```json
//! { "events": [
//!   { "name": "Disneyland", "dates": ["2026-03-09", "2026-03-17"], "pages": 3 },
//!   { "name": "Lana's birthday", "dates": ["2026-08-09/2026-08-11"], "pages": 4 },
//!   { "name": "Japan to Singapore", "dates": ["2026-10-03/2026-10-30"], "pages": 18 }
//! ] }
//! ```
//!
//! Each of an event's `dates` is a day or a `first/last` stretch of days,
//! so one event can gather days that are weeks apart. The book prints the
//! events in the file's order. [`draft`] writes a first version from the
//! scanned photos for the owner to rename, merge and re-weigh.

use std::collections::{BTreeMap, HashMap};

use jiff::civil::Date;
use serde::{Deserialize, Serialize};

use crate::geo::haversine_m;
use crate::itinerary::{asset_day, parse_date};
use crate::types::{Asset, AssetKind, Chapter, Plan};

/// One section of the book: every photo taken on its `dates`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// The section's heading (`Lana's birthday`); empty prints the dates
    /// alone.
    #[serde(default)]
    pub name: String,
    /// Its local days: each a `YYYY-MM-DD` day or a `YYYY-MM-DD/YYYY-MM-DD`
    /// stretch, first and last day included.
    pub dates: Vec<String>,
    /// The event's share of the book, in pages. A share, not a promise:
    /// the photos are divided among the events in these proportions, and
    /// an event with few photos uses fewer pages than it was given.
    #[serde(default = "one_page")]
    pub pages: f32,
}

fn one_page() -> f32 {
    1.0
}

/// The owner's events, in the order the book prints them.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Events {
    pub events: Vec<Event>,
    /// Every stretch of every event as (first day, last day, event), in
    /// date order; built by [`Events::validate`].
    #[serde(skip)]
    spans: Vec<(Date, Date, usize)>,
}

/// A `dates` entry as (first day, last day).
fn parse_span(s: &str) -> Result<(Date, Date), String> {
    let (from, to) = match s.split_once('/') {
        Some((a, b)) => (parse_date(a)?, parse_date(b)?),
        None => {
            let d = parse_date(s)?;
            (d, d)
        }
    };
    if to < from {
        return Err(format!("{s:?} ends before it starts"));
    }
    Ok((from, to))
}

/// A stretch as a `dates` entry.
fn span_entry(from: Date, to: Date) -> String {
    if from == to {
        from.to_string()
    } else {
        format!("{from}/{to}")
    }
}

impl Events {
    pub fn from_json(s: &str) -> Result<Self, String> {
        let mut ev: Self = serde_json::from_str(s).map_err(|e| format!("events json: {e}"))?;
        ev.validate()?;
        Ok(ev)
    }

    pub fn load(path: &std::path::Path) -> Result<Self, String> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| format!("read events {}: {e}", path.display()))?;
        Self::from_json(&text)
    }

    /// Events built in code (the [`draft`]), checked like a loaded file.
    pub fn new(events: Vec<Event>) -> Result<Self, String> {
        let mut ev = Self {
            events,
            spans: vec![],
        };
        ev.validate()?;
        Ok(ev)
    }

    /// Event `i` as an error message names it: its name, else its place
    /// in the file (`event 2`).
    fn label(&self, i: usize) -> String {
        match self.events[i].name.trim() {
            "" => format!("event {}", i + 1),
            name => name.to_string(),
        }
    }

    /// Dated, weighted events that share no day.
    fn validate(&mut self) -> Result<(), String> {
        if self.events.is_empty() {
            return Err("events: the list is empty".into());
        }
        let mut spans: Vec<(Date, Date, usize)> = vec![];
        for (i, e) in self.events.iter().enumerate() {
            let label = self.label(i);
            if e.dates.is_empty() {
                return Err(format!("events: {label} has no dates"));
            }
            for d in &e.dates {
                let (from, to) = parse_span(d).map_err(|m| format!("events: {label}: {m}"))?;
                spans.push((from, to, i));
            }
            if !e.pages.is_finite() || e.pages <= 0.0 {
                return Err(format!("events: {label}: pages must be more than 0"));
            }
        }
        spans.sort_unstable();
        if let Some(w) = spans.windows(2).find(|w| w[1].0 <= w[0].1) {
            return Err(format!(
                "events: {} is in both {} and {} (events share no day)",
                w[1].0,
                self.label(w[0].2),
                self.label(w[1].2)
            ));
        }
        self.spans = spans;
        Ok(())
    }

    /// The event `day` belongs to, as an index into [`Events::events`].
    pub fn index_of(&self, day: Date) -> Option<usize> {
        let i = self.spans.partition_point(|&(_, to, _)| to < day);
        self.spans
            .get(i)
            .filter(|&&(from, _, _)| from <= day)
            .map(|&(_, _, event)| event)
    }

    /// Event `i`'s stretches, in date order.
    pub fn spans_of(&self, i: usize) -> Vec<(Date, Date)> {
        self.spans
            .iter()
            .filter(|&&(_, _, e)| e == i)
            .map(|&(from, to, _)| (from, to))
            .collect()
    }

    /// First day of the earliest event to the last day of the latest.
    pub fn whole_span(&self) -> Option<(Date, Date)> {
        let first = self.spans.first()?.0;
        let last = self.spans.iter().map(|&(_, to, _)| to).max()?;
        Some((first, last))
    }

    /// Whether the events span more than one year, so their dates say it.
    fn spans_years(&self) -> bool {
        self.whole_span().is_some_and(|(a, b)| a.year() != b.year())
    }

    /// The book's date line: the year when every event is in one (`2026`),
    /// else the first and last year (`2025–2026`).
    pub fn date_line(&self) -> Option<String> {
        let (a, b) = self.whole_span()?;
        Some(if a.year() == b.year() {
            a.year().to_string()
        } else {
            format!("{}\u{2013}{}", a.year(), b.year())
        })
    }

    /// Event `i`'s heading: its dates, then its name (`August 9–11 —
    /// Lana's birthday`); the dates alone when it has no name. The year is
    /// left to the cover unless the events span more than one.
    pub fn heading(&self, i: usize) -> String {
        let spans = self.spans_of(i);
        let with_year = self.spans_years();
        // Never empty: `validate` gives every event a stretch.
        let dates = dates_label(&spans, with_year).unwrap_or_default();
        match self.events[i].name.trim() {
            "" => dates,
            name => format!("{dates}{HEADING_SEP}{name}"),
        }
    }
}

/// What parts an event heading's dates from its name; the book splits a
/// heading here to set the name and the dates on lines of their own.
pub const HEADING_SEP: &str = " \u{2014} ";

/// The most separate dates a heading spells out before it gives only the
/// months they span.
const MAX_HEADING_DATES: usize = 3;

/// An event's stretches as its heading says them: one stretch as
/// [`days_label`]; a few as a list (`March 9, March 17 & April 12`); more
/// as the months they span (`January – March`).
fn dates_label(spans: &[(Date, Date)], with_year: bool) -> Option<String> {
    let (&(first, _), &(_, last)) = (spans.first()?, spans.last()?);
    if spans.len() > MAX_HEADING_DATES {
        let month = |d: Date| {
            let fmt = if with_year { "%B %Y" } else { "%B" };
            d.strftime(fmt).to_string()
        };
        return Some(
            if (first.year(), first.month()) == (last.year(), last.month()) {
                month(first)
            } else {
                format!("{} \u{2013} {}", month(first), month(last))
            },
        );
    }
    let parts: Vec<String> = spans
        .iter()
        .map(|&(from, to)| days_label(from, to, with_year))
        .collect();
    Some(match parts.split_last()? {
        (only, []) => only.clone(),
        (last, rest) => format!("{} & {last}", rest.join(", ")),
    })
}

/// `August 9`, `August 9–11` or `February 27 – March 4`, with the year
/// after each date when `with_year`.
fn days_label(from: Date, to: Date, with_year: bool) -> String {
    if with_year {
        crate::plan::date_range_label(from, to)
    } else {
        crate::plan::days_label(from, to)
    }
}

/// A day whose photos sit, at the median, this far from home is away.
const AWAY_M: f64 = 80_000.0;
/// Two days of photos this close together are the same place.
const SAME_PLACE_M: f64 = 5_000.0;
/// A day at home with fewer photos than this is not an event on its own:
/// it joins the season's everyday moments.
const SMALL_EVENT_PHOTOS: usize = 8;
/// An album names an event when at least this share of its photos is in
/// it (the owner rarely files every shot of a trip).
const ALBUM_SHARE: f64 = 0.3;
/// Pages a book spends outside its events (opening photo, closing photo,
/// and room for the pages an event rounds up to).
const FIXED_PAGES: usize = 4;
/// The name for a season's small days.
pub const MOMENTS: &str = "Everyday moments";
/// Days this far apart, or less, are still the same trip (one day with
/// no photos between them).
const TRIP_GAP_DAYS: i32 = 2;

/// Days the draft treats as one event.
#[derive(Debug, Clone)]
struct Unit {
    /// Its stretches of days, in date order.
    spans: Vec<(Date, Date)>,
    photos: usize,
    fixes: Vec<(f64, f64)>,
    /// Whether its photos are away from home; `None` with no fix to tell
    /// by (a day at sea).
    away: Option<bool>,
    /// Days away, with the day of leaving and the day of getting back.
    trip: bool,
    /// Photos per album, and per place name.
    albums: HashMap<String, usize>,
    places: HashMap<String, usize>,
    /// A season's small days, gathered.
    moments: bool,
}

impl Unit {
    fn day(day: Date) -> Self {
        Self {
            spans: vec![(day, day)],
            photos: 0,
            fixes: vec![],
            away: None,
            trip: false,
            albums: HashMap::new(),
            places: HashMap::new(),
            moments: false,
        }
    }

    fn from(&self) -> Date {
        self.spans[0].0
    }

    fn to(&self) -> Date {
        self.spans[self.spans.len() - 1].1
    }

    fn centroid(&self) -> Option<(f64, f64)> {
        let n = self.fixes.len() as f64;
        (!self.fixes.is_empty()).then(|| {
            let (lat, lon) = self
                .fixes
                .iter()
                .fold((0.0, 0.0), |s, f| (s.0 + f.0, s.1 + f.1));
            (lat / n, lon / n)
        })
    }

    /// The album enough of its photos are in to name it.
    fn album(&self) -> Option<&str> {
        let (name, &n) = top(&self.albums)?;
        (n as f64 >= self.photos as f64 * ALBUM_SHARE).then_some(name)
    }

    /// Take in `next`'s photos, leaving the days to the caller.
    fn add(&mut self, next: &Unit) {
        self.photos += next.photos;
        self.fixes.extend(&next.fixes);
        self.away = match (self.away, next.away) {
            (Some(a), Some(b)) => Some(a || b),
            (a, b) => a.or(b),
        };
        self.trip |= next.trip;
        for (k, n) in &next.albums {
            *self.albums.entry(k.clone()).or_default() += n;
        }
        for (k, n) in &next.places {
            *self.places.entry(k.clone()).or_default() += n;
        }
    }

    /// Join the next unit in date order: one stretch through to its end.
    fn absorb(&mut self, next: &Unit) {
        self.add(next);
        if let Some(last) = self.spans.last_mut() {
            last.1 = next.to();
        }
    }

    /// Gather a later unit that other events lie before: its days stay a
    /// stretch of their own.
    fn gather(&mut self, next: &Unit) {
        self.add(next);
        self.spans.extend(&next.spans);
    }

    fn gap_days(&self, next: &Unit) -> i32 {
        (next.from() - self.to()).get_days()
    }

    /// A day at home with a handful of photos. An album does not make it
    /// an event: apps file their own (scans, saved chat pictures).
    fn small(&self) -> bool {
        !self.trip && self.photos < SMALL_EVENT_PHOTOS
    }

    /// The quarter it starts in, as (year, 0..=3).
    fn quarter(&self) -> (i16, i8) {
        let d = self.from();
        (d.year(), (d.month() - 1) / 3)
    }
}

/// The most counted key; the alphabetically first on a tie, so the draft
/// is the same on every run.
fn top(counts: &HashMap<String, usize>) -> Option<(&str, &usize)> {
    counts
        .iter()
        .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
        .map(|(k, n)| (k.as_str(), n))
}

/// Home, when the owner gave none: the middle of the 0.1° cell (about
/// 10 km) photographed on the most days.
fn guess_home(days: &[Unit]) -> Option<(f64, f64)> {
    let cell = |f: &(f64, f64)| ((f.0 * 10.0).round() as i32, (f.1 * 10.0).round() as i32);
    let mut seen_on: BTreeMap<(i32, i32), usize> = BTreeMap::new();
    for u in days {
        let mut seen: Vec<(i32, i32)> = u.fixes.iter().map(cell).collect();
        seen.sort_unstable();
        seen.dedup();
        for c in seen {
            *seen_on.entry(c).or_default() += 1;
        }
    }
    let (&best, _) = seen_on
        .iter()
        .max_by_key(|&(c, n)| (*n, std::cmp::Reverse(*c)))?;
    Some((f64::from(best.0) / 10.0, f64::from(best.1) / 10.0))
}

/// Whether a day's photos are, at the median, away from `home`; `None`
/// when none has a fix.
fn is_away(fixes: &[(f64, f64)], home: (f64, f64)) -> Option<bool> {
    let mut d: Vec<f64> = fixes.iter().map(|&f| haversine_m(home, f)).collect();
    d.sort_by(f64::total_cmp);
    d.get(d.len() / 2).map(|&m| m > AWAY_M)
}

/// Fold each trip into one unit: a run of days not at home, at most
/// [`TRIP_GAP_DAYS`] apart and away on at least one, plus the day before
/// and the day after when those are the very next days (boarding the
/// ship is still near home). A day with no fix between days away is a
/// day at sea.
fn fold_trips(units: Vec<Unit>) -> Vec<Unit> {
    let n = units.len();
    let at_home = |i: usize| units[i].away == Some(false);
    let gap = |i: usize| units[i].gap_days(&units[i + 1]);
    // Each trip as an inclusive range of units.
    let mut trips: Vec<(usize, usize)> = vec![];
    let mut i = 0;
    while i < n {
        if at_home(i) {
            i += 1;
            continue;
        }
        let mut j = i;
        while j + 1 < n && !at_home(j + 1) && gap(j) <= TRIP_GAP_DAYS {
            j += 1;
        }
        if (i..=j).any(|k| units[k].away == Some(true)) {
            let taken = trips.last().map(|&(_, end)| end);
            let from = if i > 0 && Some(i - 1) != taken && gap(i - 1) <= 1 {
                i - 1
            } else {
                i
            };
            let to = if j + 1 < n && gap(j) <= 1 { j + 1 } else { j };
            trips.push((from, to));
            i = to + 1;
        } else {
            i = j + 1;
        }
    }
    let mut out: Vec<Unit> = vec![];
    let mut next_trip = trips.into_iter().peekable();
    let mut open_until: Option<usize> = None;
    for (k, u) in units.into_iter().enumerate() {
        if let Some((_, to)) = next_trip.next_if(|&(from, _)| from == k) {
            open_until = Some(to);
            out.push(Unit { trip: true, ..u });
        } else if let Some(trip) = out
            .last_mut()
            .filter(|_| open_until.is_some_and(|end| k <= end))
        {
            trip.absorb(&u);
        } else {
            out.push(u);
        }
    }
    out
}

/// Join neighbours in date order wherever `join` says so.
fn merge_where(units: Vec<Unit>, join: impl Fn(&Unit, &Unit) -> bool) -> Vec<Unit> {
    let mut out: Vec<Unit> = vec![];
    for u in units {
        match out.last_mut() {
            Some(prev) if join(prev, &u) => prev.absorb(&u),
            _ => out.push(u),
        }
    }
    out
}

/// Gather each quarter's small units into one unit of everyday moments,
/// where the quarter's first small day falls.
fn gather_moments(units: Vec<Unit>) -> Vec<Unit> {
    let mut out: Vec<Unit> = vec![];
    let mut moments_at: HashMap<(i16, i8), usize> = HashMap::new();
    // The quarter of the unit before, when that one was small too.
    let mut small_before: Option<(i16, i8)> = None;
    for u in units {
        if !u.small() {
            small_before = None;
            out.push(u);
            continue;
        }
        let quarter = u.quarter();
        match moments_at.get(&quarter) {
            // Straight after the quarter's last small day, no event
            // between: one longer stretch.
            Some(&at) if small_before == Some(quarter) => out[at].absorb(&u),
            Some(&at) => out[at].gather(&u),
            None => {
                moments_at.insert(quarter, out.len());
                out.push(Unit { moments: true, ..u });
            }
        }
        small_before = Some(quarter);
    }
    out
}

/// A fix rounded to 0.0001° (about 10 m): shots this close share a place
/// name.
fn spot((lat, lon): (f64, f64)) -> (i64, i64) {
    ((lat * 1e4).round() as i64, (lon * 1e4).round() as i64)
}

/// The attraction at `gps`, else its city without the country.
fn place_name(gps: (f64, f64)) -> Option<String> {
    crate::geo::attraction_within(gps, crate::places::PLACE_RADIUS_M)
        .or_else(|| crate::geo::city_name(gps).map(|c| crate::geo::without_country(&c).to_string()))
}

/// A first events file from the scanned photos, for a book of `pages`
/// pages. `albums` holds each photo's album names by asset id (empty when
/// unknown); `home` is where the owner lives, guessed from the photos when
/// `None`.
///
/// Days group into events like this:
/// - days away from home, with the day before and after, are one trip;
/// - neighbouring events mostly in one album are one event;
/// - back-to-back days at one place are one event (a party and the
///   morning after);
/// - a day with only a few photos joins its quarter's [`MOMENTS`].
///
/// An event is named for its album, else the place most of its photos
/// were taken, else not at all. Each event's pages follow the square root
/// of its photo count, so a month abroad gets more of the book than a
/// birthday without crowding it out. `None` when no photo has a date.
pub fn draft(
    assets: &[Asset],
    albums: &HashMap<String, Vec<String>>,
    home: Option<(f64, f64)>,
    pages: usize,
) -> Option<Events> {
    let mut by_day: BTreeMap<Date, Unit> = BTreeMap::new();
    // Each spot's place name, looked up once: both lookups scan a whole
    // gazetteer, and a year's photos come from a few hundred spots.
    let mut place_at: HashMap<(i64, i64), Option<String>> = HashMap::new();
    for a in assets.iter().filter(|a| a.kind != AssetKind::Video) {
        let Some(day) = asset_day(a) else { continue };
        let u = by_day.entry(day).or_insert_with(|| Unit::day(day));
        u.photos += 1;
        u.fixes.extend(a.gps);
        for album in albums.get(&a.id).into_iter().flatten() {
            *u.albums.entry(album.clone()).or_default() += 1;
        }
        let place = a.gps.and_then(|gps| {
            place_at
                .entry(spot(gps))
                .or_insert_with(|| place_name(gps))
                .clone()
        });
        if let Some(place) = place {
            *u.places.entry(place).or_default() += 1;
        }
    }
    let mut units: Vec<Unit> = by_day.into_values().collect();
    if let Some(home) = home.or_else(|| guess_home(&units)) {
        for u in &mut units {
            u.away = is_away(&u.fixes, home);
        }
    }
    let units = fold_trips(units);
    let units = merge_where(units, |a, b| a.album().is_some() && a.album() == b.album());
    let units = merge_where(units, |a, b| {
        !a.trip
            && !b.trip
            && !a.small()
            && !b.small()
            && a.album().is_none()
            && b.album().is_none()
            && a.gap_days(b) <= 1
            && matches!((a.centroid(), b.centroid()), (Some(x), Some(y)) if haversine_m(x, y) <= SAME_PLACE_M)
    });
    let units = gather_moments(units);
    if units.is_empty() {
        return None;
    }
    let weights: Vec<f64> = units.iter().map(|u| (u.photos as f64).sqrt()).collect();
    let total: f64 = weights.iter().sum();
    let room = pages.saturating_sub(FIXED_PAGES).max(units.len()) as f64;
    let events = units
        .iter()
        .zip(&weights)
        .map(|(u, w)| Event {
            name: if u.moments {
                MOMENTS.to_string()
            } else {
                u.album()
                    .or_else(|| top(&u.places).map(|(p, _)| p))
                    .unwrap_or_default()
                    .to_string()
            },
            dates: u.spans.iter().map(|&(a, b)| span_entry(a, b)).collect(),
            // Half pages: a share fine enough for a one-photo event.
            pages: ((room * w / total * 2.0).round() / 2.0).max(0.5) as f32,
        })
        .collect();
    Events::new(events).ok()
}

/// The film of a year in review, told event by event.
///
/// A trip's film runs day by day, with "Day 286" lower thirds, and ends on
/// the route it drew. A year's film gets one chapter per event instead, in
/// the file's order, each opening on its dates over its name
/// (`November 9–15` / `Chicago`). Shots taken on a day no event covers are
/// left out, and so is the route: a year's travels drawn as one line say
/// nothing. Returns the film's plan and how many shots it left out.
pub fn film_plan(plan: &Plan, assets: &[Asset], events: &Events) -> (Plan, usize) {
    let event_of: HashMap<&str, usize> = assets
        .iter()
        .filter_map(|a| Some((a.id.as_str(), events.index_of(asset_day(a)?)?)))
        .collect();
    let mut out = plan.clone();
    let before = out.hero.len();
    out.hero
        .retain(|e| event_of.contains_key(e.asset_id.as_str()));
    let dropped = before - out.hero.len();
    // Stable: within an event the plan's own order (and the owner's moves)
    // stands.
    out.hero.sort_by_key(|e| event_of[e.asset_id.as_str()]);
    let with_year = events.spans_years();
    let mut members: Vec<Vec<String>> = vec![vec![]; events.events.len()];
    for id in plan.chapters.iter().flat_map(|c| &c.asset_ids) {
        if let Some(&i) = event_of.get(id.as_str()) {
            members[i].push(id.clone());
        }
    }
    let mut shown = vec![false; events.events.len()];
    for e in &out.hero {
        shown[event_of[e.asset_id.as_str()]] = true;
    }
    out.chapters = (0..events.events.len())
        .filter(|&i| shown[i])
        .map(|i| {
            let name = events.events[i].name.trim();
            let dates = dates_label(&events.spans_of(i), with_year);
            let name = (!name.is_empty()).then(|| name.to_string());
            Chapter {
                title: name.clone().or_else(|| dates.clone()).unwrap_or_default(),
                asset_ids: std::mem::take(&mut members[i]),
                place: name,
                day_index: None,
                date_label: dates,
                film_place: None,
                film_place_changes: vec![],
            }
        })
        .collect();
    out.map_polyline.clear();
    (out, dropped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;
    use std::path::PathBuf;

    fn events(json: &str) -> Result<Events, String> {
        Events::from_json(json)
    }

    #[test]
    fn a_day_finds_its_event() {
        let ev = events(
            r#"{"events":[
                {"name":"Disneyland","dates":["2026-03-09","2026-04-12"]},
                {"name":"Cruise","dates":["2026-02-27/2026-03-04"],"pages":4},
                {"name":"Trip","dates":["2026-10-03/2026-10-30"],"pages":18}
            ]}"#,
        )
        .unwrap();
        assert_eq!(ev.index_of(date(2026, 2, 27)), Some(1));
        assert_eq!(ev.index_of(date(2026, 3, 4)), Some(1));
        assert_eq!(ev.index_of(date(2026, 3, 5)), None);
        assert_eq!(ev.index_of(date(2026, 3, 9)), Some(0));
        assert_eq!(ev.index_of(date(2026, 4, 12)), Some(0), "its second day");
        assert_eq!(ev.index_of(date(2026, 3, 20)), None, "not the days between");
        assert_eq!(ev.index_of(date(2026, 10, 15)), Some(2));
        assert_eq!(ev.index_of(date(2026, 12, 25)), None);
        assert_eq!(ev.events[0].pages, 1.0, "pages default to one");
    }

    #[test]
    fn headings_carry_dates_then_the_name() {
        let ev = events(
            r#"{"events":[
                {"name":"Cruise","dates":["2026-02-27/2026-03-04"]},
                {"name":"Disneyland","dates":["2026-03-09","2026-03-17","2026-04-12"]},
                {"name":"Birthday","dates":["2026-08-09/2026-08-11"]},
                {"name":"Moments","dates":["2026-01-05","2026-01-20","2026-02-02/2026-02-03","2026-03-30"]},
                {"dates":["2026-06-13"]}
            ]}"#,
        )
        .unwrap();
        let heading = |i| ev.heading(i);
        assert_eq!(heading(0), "February 27 \u{2013} March 4 \u{2014} Cruise");
        assert_eq!(
            heading(1),
            "March 9, March 17 & April 12 \u{2014} Disneyland"
        );
        assert_eq!(heading(2), "August 9\u{2013}11 \u{2014} Birthday");
        assert_eq!(heading(3), "January \u{2013} March \u{2014} Moments");
        assert_eq!(heading(4), "June 13", "no name: the date alone");
        assert_eq!(ev.date_line().unwrap(), "2026");
    }

    #[test]
    fn events_over_two_years_say_the_year() {
        let ev = events(
            r#"{"events":[
                {"name":"Christmas","dates":["2025-12-25"]},
                {"name":"New Year","dates":["2026-01-01"]}
            ]}"#,
        )
        .unwrap();
        assert_eq!(ev.heading(0), "December 25, 2025 \u{2014} Christmas");
        assert_eq!(ev.date_line().unwrap(), "2025\u{2013}2026");
    }

    #[test]
    fn bad_files_say_what_is_wrong() {
        let err = |json: &str| events(json).unwrap_err();
        assert!(err(r#"{"events":[]}"#).contains("empty"));
        assert!(err(r#"{"events":[{"name":"A","dates":[]}]}"#).contains("no dates"));
        assert!(err(r#"{"events":[{"name":"A","dates":["Jan 1"]}]}"#).contains("YYYY-MM-DD"));
        assert!(
            err(r#"{"events":[{"name":"A","dates":["2026-01-05/2026-01-01"]}]}"#)
                .contains("ends before")
        );
        assert!(
            err(r#"{"events":[{"name":"A","dates":["2026-01-05"],"pages":0}]}"#).contains("pages")
        );
        let shared = err(
            r#"{"events":[{"name":"A","dates":["2026-01-05/2026-01-08"]},{"dates":["2026-01-08"]}]}"#,
        );
        assert!(
            shared.contains("2026-01-08 is in both A and event 2"),
            "{shared}"
        );
    }

    /// `n` photos at noon on `day`, at `gps`.
    fn shots(prefix: &str, day: Date, n: usize, gps: Option<(f64, f64)>) -> Vec<Asset> {
        let noon = day
            .at(12, 0, 0, 0)
            .to_zoned(jiff::tz::TimeZone::UTC)
            .unwrap()
            .timestamp()
            .as_second();
        (0..n)
            .map(|i| {
                let mut a = Asset::new(
                    format!("{prefix}{i}"),
                    PathBuf::from(format!("/tmp/{prefix}{i}.jpg")),
                    AssetKind::Photo,
                );
                a.taken_at = Some(noon + i as i64);
                a.tz_offset_secs = Some(0);
                a.gps = gps;
                a
            })
            .collect()
    }

    const HOME: (f64, f64) = (34.0, -117.7);
    const PARK: (f64, f64) = (33.81, -117.92);
    const CABO: (f64, f64) = (22.89, -109.91);
    const PORT: (f64, f64) = (33.74, -118.27);

    fn dates(ev: &Events) -> Vec<Vec<&str>> {
        ev.events
            .iter()
            .map(|e| e.dates.iter().map(String::as_str).collect())
            .collect()
    }

    #[test]
    fn a_year_drafts_into_trips_days_out_and_moments() {
        let mut assets = vec![];
        // Scattered days at home, either side of the cruise.
        assets.extend(shots("h1", date(2026, 1, 5), 2, Some(HOME)));
        assets.extend(shots("h2", date(2026, 1, 20), 3, Some(HOME)));
        assets.extend(shots("h3", date(2026, 1, 21), 3, Some(HOME)));
        // A cruise: boards near home, a day at sea, two days away, back.
        assets.extend(shots("c0", date(2026, 2, 27), 10, Some(PORT)));
        assets.extend(shots("c1", date(2026, 2, 28), 20, None));
        assets.extend(shots("c2", date(2026, 3, 1), 30, Some(CABO)));
        assets.extend(shots("c3", date(2026, 3, 2), 30, Some(CABO)));
        assets.extend(shots("c4", date(2026, 3, 3), 10, Some(PORT)));
        // Home the day after next: not the trip's last day.
        assets.extend(shots("h4", date(2026, 3, 5), 4, Some(HOME)));
        assets.extend(shots("h6", date(2026, 3, 7), 2, Some(HOME)));
        // A day at a park, then a party and the morning after at home.
        assets.extend(shots("p", date(2026, 3, 9), 40, Some(PARK)));
        assets.extend(shots("b1", date(2026, 8, 9), 80, Some(HOME)));
        assets.extend(shots("b2", date(2026, 8, 10), 20, Some(HOME)));
        assets.extend(shots("h5", date(2026, 8, 20), 1, Some(HOME)));
        let ev = draft(&assets, &HashMap::new(), None, 54).unwrap();
        assert_eq!(
            dates(&ev),
            [
                // One quarter's small days, the cruise between them.
                vec!["2026-01-05/2026-01-21", "2026-03-05/2026-03-07"],
                vec!["2026-02-27/2026-03-03"],
                vec!["2026-03-09"],
                vec!["2026-08-09/2026-08-10"],
                vec!["2026-08-20"],
            ]
        );
        assert_eq!(ev.events[0].name, MOMENTS);
        assert_eq!(ev.events[4].name, MOMENTS, "the next quarter's own");
        let pages: Vec<f32> = ev.events.iter().map(|e| e.pages).collect();
        assert!(pages[1] > pages[2], "more photos, more pages: {pages:?}");
        assert!(pages.iter().all(|&p| p >= 0.5));
        let total: f32 = pages.iter().sum();
        assert!((total - 50.0).abs() <= 2.0, "fills the book: {total}");
    }

    #[test]
    fn an_album_names_a_trip_and_joins_its_days() {
        let mut assets = vec![];
        assets.extend(shots("a", date(2026, 7, 25), 12, Some(HOME)));
        assets.extend(shots("b", date(2026, 7, 28), 9, Some(HOME)));
        assets.extend(shots("x", date(2026, 7, 29), 9, Some(HOME)));
        // The owner filed only some of each day's shots.
        let albums: HashMap<String, Vec<String>> = assets
            .iter()
            .filter(|a| !a.id.starts_with('x') && !a.id.ends_with(['7', '8']))
            .map(|a| (a.id.clone(), vec!["Kern River 2026".to_string()]))
            .collect();
        let ev = draft(&assets, &albums, Some(HOME), 30).unwrap();
        assert_eq!(
            dates(&ev),
            [vec!["2026-07-25/2026-07-28"], vec!["2026-07-29"]]
        );
        assert_eq!(ev.events[0].name, "Kern River 2026");
        assert_ne!(ev.events[1].name, "Kern River 2026");
    }

    #[test]
    fn a_draft_reads_back_as_written() {
        let assets = shots("p", date(2026, 3, 9), 40, Some(PARK));
        let ev = draft(&assets, &HashMap::new(), Some(HOME), 24).unwrap();
        let json = serde_json::to_string(&ev).unwrap();
        assert_eq!(Events::from_json(&json).unwrap(), ev);
    }

    #[test]
    fn nothing_dated_drafts_nothing() {
        let a = Asset::new("a", PathBuf::from("/tmp/a.jpg"), AssetKind::Photo);
        assert_eq!(draft(&[a], &HashMap::new(), None, 54), None);
    }
    #[test]
    fn the_film_is_told_event_by_event() {
        use crate::types::{MusicPick, PlanEntry, Rendition};
        let ev = events(
            r#"{"events":[
                {"name":"Chicago","dates":["2015-11-09/2015-11-15"]},
                {"name":"","dates":["2015-06-23"]}
            ]}"#,
        )
        .unwrap();
        let mut assets = shots("park", date(2015, 6, 23), 2, Some(PARK));
        assets.extend(shots("stray", date(2015, 7, 4), 1, None));
        assets.extend(shots("chi", date(2015, 11, 10), 2, None));
        let entry = |id: &str| PlanEntry {
            asset_id: id.into(),
            window: 0,
            content_hash: None,
            size_bytes: 0,
            mtime: 0,
            rendition: Rendition::Still,
        };
        let chapter = |ids: &[&str]| Chapter {
            title: "t".into(),
            asset_ids: ids.iter().map(|s| s.to_string()).collect(),
            day_index: Some(1),
            ..Default::default()
        };
        let plan = Plan {
            plan_version: 1,
            schema_version: Plan::SCHEMA_VERSION,
            hero: ["park0", "stray0", "chi0", "park1", "chi1"]
                .map(entry)
                .to_vec(),
            reel_selects: vec![],
            chapters: vec![
                chapter(&["park0", "park1"]),
                chapter(&["stray0"]),
                chapter(&["chi0", "chi1"]),
            ],
            captions: Default::default(),
            collage: Default::default(),
            map_polyline: vec![(0.0, 0.0)],
            music: MusicPick {
                track: String::new(),
                rationale: String::new(),
            },
            cover: Default::default(),
            crop: Default::default(),
            frame: Default::default(),
            still: Default::default(),
            book: Default::default(),
            closing: Default::default(),
            book_layout: Default::default(),
        };
        let (film, dropped) = film_plan(&plan, &assets, &ev);
        assert_eq!(dropped, 1, "the day no event covers is left out");
        let order: Vec<&str> = film.hero.iter().map(|e| e.asset_id.as_str()).collect();
        assert_eq!(
            order,
            ["chi0", "chi1", "park0", "park1"],
            "events in file order"
        );
        let heads: Vec<_> = film
            .chapters
            .iter()
            .map(|c| (c.date_label.as_deref(), c.place.as_deref(), c.day_index))
            .collect();
        assert_eq!(
            heads,
            [
                (Some("November 9\u{2013}15"), Some("Chicago"), None),
                (Some("June 23"), None, None)
            ]
        );
        assert_eq!(film.chapters[0].asset_ids, ["chi0", "chi1"]);
        assert!(film.map_polyline.is_empty(), "no route for a year");
    }
}
