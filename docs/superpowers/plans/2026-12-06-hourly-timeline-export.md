# Hourly Timeline Audio Export Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `POST /api/export/timeline` turns one or more talkgroups and a time range into a zip of hour-long audio files with every call at its transmission start and silence between, plus an Export menu item for it.

**Architecture:** Pure Rust frame splicing: `mp3.rs` gains a frame format and a silent frame, a new `timeline.rs` places each talkgroup's call frames on a frame grid and cuts it into clock hours, a new `mka.rs` writes the combined mode's Matroska file, a shared `zipfile.rs` (moved out of `xlsx.rs`) packs the result. A new `web/timeline.rs` handler reads the calls and wires it together; the Svelte Export menu gets one item.

**Tech Stack:** Rust (axum 0.8, sqlx/Postgres, chrono, chrono-tz, crc32fast), Svelte 5 + TypeScript, vitest, Playwright.

**Spec:** `docs/superpowers/specs/2026-12-06-hourly-timeline-export-design.md`

## Global Constraints

- No new dependency in `Cargo.toml` or `web/package.json`; no ffmpeg at run time.
- Experimental, lab only: branch `timeline-export`, built and tried on CT 559 (sp-lab-a). Never deployed to 551/552, never tagged or released, not pushed unless the owner asks.
- Commit messages carry no `Co-Authored-By`, `session-link` or "Generated with" lines (the repo's push guard rejects them).
- A call sits at `round((started_at - from) / frame_duration)` frames; positions are never built by adding lengths.
- Overlap rule: the transmission start wins. A call that starts before the previous call's end cuts the previous call's remaining frames; counted in `X-Export-Overlaps`.
- Limits: at least one talkgroup; `from` and `until` both set and `until > from`; talkgroups × hours of the range (hours rounded up) ≤ 24, else 413.
- File names, site time zone: separate `date_starttime_endtime_sys_tgid_tgname.mp3` (e.g. `20261206_090000_100000_SysA_51_SysA-Simulcast.mp3`); combined `date_starttime_endtime_sys_combined.mka`. The repeated hour when clocks go back carries the UTC offset after its start time (`20261101_010000-0500_020000_...`).
- Headers: `X-Export-Missing`, `X-Export-Skipped`, `X-Export-Overlaps`.
- Combined-mode warning text (owner's request), shown in the menu before download: "Audacity opens .mka files only with its FFmpeg library installed, and asks which tracks to import."
- Exports share `state.exports` (two at a time) and run in `spawn_blocking`.

## Review Focus

1. A call whose `started_at` is exactly on an hour boundary goes at frame 0 of the new hour, not at the end of the old one. Test in Task 3 (`a_call_on_the_hour_opens_the_next_file`).
2. A range over the night clocks go back (America/Chicago, 2026-11-01 00:30 CDT to 02:30 CST) gives four files with unique names, the repeated 01:00 hour twice. Tests in Task 3 (`the_repeated_hour_is_split_and_named_apart`) and Task 5 (`the_repeated_hour_has_its_offset`).
3. A talkgroup with no calls in the range still gives silent files for every hour, in the default format (MPEG-2 L3, 16 kHz, mono, 16 kbps). Test in Task 3 (`an_empty_range_is_silence_of_the_default_format`).
4. Filter search text (`q`) set: refused with 400 "clear the search text: a timeline holds every call", since a text-filtered timeline would show false silence. Plan decision (the spec let other filter fields apply); test in Task 5 (`search_text_is_refused`).
5. A call's file missing on disk, or holding no frames, leaves silence where it was and counts in `X-Export-Missing`; it never moves later calls. Test in Task 5 (`a_missing_file_leaves_silence_and_is_counted`).

---

### Task 1: mp3 frame format and silent frame

**Files:**
- Modify: `crates/scannerpulse/src/mp3.rs`
- Test: `crates/scannerpulse/src/mp3.rs` (`#[cfg(test)] mod tests`, existing)

**Interfaces:**
- Produces:
  - `#[derive(Debug, Clone, Copy, PartialEq, Eq)] pub struct Format { pub header: [u8; 4] }`: a frame header normalized with the protection bit set (no CRC) and the padding, private, copyright and original bits cleared; two frames are the same format when these are equal.
  - `impl Format { pub fn frame_micros(&self) -> u64; pub fn frame_len(&self) -> usize; pub fn samples(&self) -> u32; pub fn sample_rate(&self) -> u32; pub fn mono(&self) -> bool }`
  - `pub const DEFAULT_FORMAT: Format` = header `[0xFF, 0xF3, 0x28, 0xC0]` (MPEG-2, Layer III, no CRC, 16 kbps, 16 kHz, mono): 72 bytes, 576 samples, 36,000 µs.
  - `pub fn frames(data: &[u8]) -> Option<(Format, Vec<&[u8]>)>`: the audio frames of `data` as `audio()` yields them (tags and a leading Xing/Info/VBRI frame left out); the format is the first frame's; `None` when there is no frame or when any frame's format differs from the first.
  - `pub fn silent_frame(format: Format) -> Vec<u8>`: the header then zeros to `frame_len()`.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn the_default_format_is_72_bytes_of_36_ms() {
    assert_eq!(DEFAULT_FORMAT.frame_len(), 72);
    assert_eq!(DEFAULT_FORMAT.frame_micros(), 36_000);
    assert!(DEFAULT_FORMAT.mono());
}

#[test]
fn frames_split_a_stream_and_name_its_format() {
    let one = silent_frame(DEFAULT_FORMAT);
    let data = [one.clone(), one.clone(), one.clone()].concat();
    let (format, frames) = frames(&data).unwrap();
    assert_eq!(format, DEFAULT_FORMAT);
    assert_eq!(frames.len(), 3);
    assert!(frames.iter().all(|f| *f == &one[..]));
    assert_eq!(stream(&data).unwrap().frames, 3);
}

#[test]
fn a_stream_that_changes_format_has_no_frames() {
    let mut other = silent_frame(DEFAULT_FORMAT);
    other[2] = 0x48; // 32 kbps: 144 bytes
    other.resize(144, 0);
    let data = [silent_frame(DEFAULT_FORMAT), other].concat();
    assert_eq!(frames(&data), None);
}

#[test]
fn copyright_and_original_bits_do_not_change_the_format() {
    let mut a = silent_frame(DEFAULT_FORMAT);
    a[3] |= 0x0C;
    assert_eq!(frames(&a).unwrap().0, DEFAULT_FORMAT);
}
```

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p scannerpulse --lib mp3::tests`
Expected: FAIL, `Format`, `frames`, `silent_frame`, `DEFAULT_FORMAT` not found.

- [ ] **Step 3: Implement `Format`, `DEFAULT_FORMAT`, `frames`, `silent_frame` in `src/mp3.rs`**

Build on the private `header()` and `walk()`; `frame_micros = samples * 1_000_000 / sample_rate`. `stream()` and `audio()` keep their behavior.

- [ ] **Step 4: Run to verify they pass**

Run: `cargo test -p scannerpulse --lib mp3::tests`
Expected: PASS (old and new tests).

- [ ] **Step 5: Commit**

```bash
git add crates/scannerpulse/src/mp3.rs
git commit -m "mp3: frame format, frame split and silent frame"
```

### Task 2: Shared stored-zip writer

**Files:**
- Create: `crates/scannerpulse/src/zipfile.rs`
- Modify: `crates/scannerpulse/src/xlsx.rs:158-218` (remove `zip`, `u32_of`; call `zipfile::stored`), `crates/scannerpulse/src/lib.rs` (`pub mod zipfile;`)
- Test: `crates/scannerpulse/src/zipfile.rs` (move `unzip`, `u16_at`, `u32_at` and `the_central_directory_reads_back_as_a_zip_reader_reads_it` from the `xlsx.rs` tests)

**Interfaces:**
- Produces: `pub fn stored(parts: &[(String, Vec<u8>)]) -> Result<Vec<u8>, String>`: an uncompressed zip, entries in the given order, names UTF-8 (general-purpose flag bit 11 set).

- [ ] **Step 1: Write the failing test**

```rust
#[test]
fn binary_entries_read_back_whole() {
    let audio = vec![0xFFu8, 0xF3, 0x28, 0xC0, 0, 0, 0];
    let zip = stored(&[("a.mp3".into(), audio.clone()), ("b.mka".into(), vec![1, 2, 3])]).unwrap();
    assert_eq!(unzip(&zip), vec![("a.mp3".to_string(), audio), ("b.mka".to_string(), vec![1, 2, 3])]);
}
```

(`unzip` returns `Vec<(String, Vec<u8>)>`; the xlsx tests convert to text where they need it.)

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test -p scannerpulse --lib zipfile`
Expected: FAIL, module not found.

- [ ] **Step 3: Move the writer to `src/zipfile.rs` as `stored`, taking bytes; `xlsx::workbook` calls it**

- [ ] **Step 4: Run to verify**

Run: `cargo test -p scannerpulse --lib zipfile && cargo test -p scannerpulse --lib xlsx`
Expected: PASS; the xlsx tests assert what they asserted before.

- [ ] **Step 5: Commit**

```bash
git add crates/scannerpulse/src/zipfile.rs crates/scannerpulse/src/xlsx.rs crates/scannerpulse/src/lib.rs
git commit -m "zipfile: share the stored zip writer with xlsx"
```

### Task 3: Timeline placement and hour cuts

**Files:**
- Create: `crates/scannerpulse/src/timeline.rs`
- Modify: `crates/scannerpulse/src/lib.rs` (`pub mod timeline;`)
- Test: `crates/scannerpulse/src/timeline.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Consumes: `mp3::{Format, DEFAULT_FORMAT, frames, silent_frame}` (Task 1).
- Produces:
  - `pub struct Hour { pub start: DateTime<Utc>, pub end: DateTime<Utc>, pub repeated: bool }`: `repeated` is true for both passes of a local hour that occurs twice.
  - `pub fn hours(from: DateTime<Utc>, until: DateTime<Utc>, zone: Tz) -> Vec<Hour>`: cut at every top of the local hour strictly inside `(from, until)`.
  - `pub struct Call<'a> { pub started_at: DateTime<Utc>, pub audio: Option<&'a [u8]> }`: `None` when the file could not be read.
  - `pub struct Track { pub format: Format, pub hours: Vec<Vec<u8>>, pub missing: usize, pub skipped: usize, pub overlaps: usize }`: `hours[i]` is whole frames for `hours()[i]`.
  - `pub fn build(calls: &[Call], from: DateTime<Utc>, hours: &[Hour]) -> Track`: calls taken in `started_at` order; the format is the first call's whose `frames()` is `Some`, else `DEFAULT_FORMAT`.

Placement, for each call in order (the one algorithm the signatures do not fix):

```text
pos    = round((started_at - from) / frame_micros)        // may be negative
frames = mp3::frames(audio); None or no audio -> missing += 1, skip;
         other format than the track's -> skipped += 1, skip
if pos < end of what is written so far: overlaps += 1; truncate to pos
drop the call's frames before index 0 (it began before `from`)
pad with silent frames up to pos, then append the call's frames
at the end: pad with silence; hour i is frames [off(hour.start), off(hour.end))
where off(t) = round((t - from) / frame_micros); anything past off(until) is cut
```

- [ ] **Step 1: Write the failing tests**

With `f = DEFAULT_FORMAT` (36 ms), `t0 = 2031-03-01 12:00:00 UTC`, zone UTC unless named, and `call_audio(n)` = `n` frames of `f` with the body filled `0x11` (so they differ from silence):

- `a_call_lands_on_its_frame`: from `t0`, until `t0+60s`, a call at `t0+10s` of 5 frames: one hour entry of 1667 frames; frames 278..283 are the call's, every other frame equals `silent_frame(f)`.
- `an_overlap_cuts_the_earlier_tail`: call A at `t0` of 100 frames, call B at `t0+2s` of 5 frames: B's frames at 56..61; A's frames at 0..56; `overlaps == 1`.
- `a_call_crossing_the_hour_continues`: from `t0+59min`, until `t0+61min`, a call at `t0+59min59s` of 100 frames: two entries of 1667 frames; the call's frames run 1639..1667 in the first and 0..72 in the second.
- `a_call_on_the_hour_opens_the_next_file`: from `t0+59min`, until `t0+61min`, a call at exactly `t0+60min`: its first frame is frame 0 of the second entry.
- `a_call_begun_before_from_keeps_its_tail`: from `t0`, a call at `t0-1s` of 100 frames: frames 0..72 of the first entry are its last 72 frames.
- `other_formats_and_unreadable_calls_are_counted`: a 32 kbps call after a 16 kbps one gives `skipped == 1`; a call with `audio: None` gives `missing == 1`; both leave silence.
- `an_empty_range_is_silence_of_the_default_format`: no calls, from `t0` until `t0+2h`: two entries, each 100,000 frames, each equal to `silent_frame(DEFAULT_FORMAT)` repeated.
- `the_repeated_hour_is_split_and_named_apart`: zone `America/Chicago`, from 2026-11-01 05:30 UTC (00:30 CDT) until 08:30 UTC (02:30 CST): `hours()` gives 05:30-06:00 (not repeated), 06:00-07:00 (repeated), 07:00-08:00 (repeated), 08:00-08:30 (not repeated), all UTC.

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p scannerpulse --lib timeline`
Expected: FAIL, module not found.

- [ ] **Step 3: Implement `hours`, `build` in `src/timeline.rs`**

- [ ] **Step 4: Run to verify they pass**

Run: `cargo test -p scannerpulse --lib timeline`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/scannerpulse/src/timeline.rs crates/scannerpulse/src/lib.rs
git commit -m "timeline: place calls on a frame grid and cut clock hours"
```

### Task 4: Matroska audio writer

**Files:**
- Create: `crates/scannerpulse/src/mka.rs`
- Modify: `crates/scannerpulse/src/lib.rs` (`pub mod mka;`)
- Test: `crates/scannerpulse/src/mka.rs`

**Interfaces:**
- Consumes: `mp3::Format` (Task 1).
- Produces:
  - `pub struct MkaTrack<'a> { pub name: String, pub format: Format, pub audio: &'a [u8] }`: `audio` is whole frames of `format` (one `Track.hours[i]`).
  - `pub fn write(tracks: &[MkaTrack]) -> Vec<u8>`

Structure (fixed by the format; the reader test checks it): EBML header (DocType `matroska`, DocTypeVersion 4, DocTypeReadVersion 2); a Segment with its size written; Info (TimestampScale 1,000,000 ns, Duration in ms as a float, MuxingApp and WritingApp `ScannerPulse`); Tracks with one TrackEntry per input (TrackNumber and TrackUID from 1, TrackType 2, CodecID `A_MPEG/L3`, Name, Language `und`, Audio with SamplingFrequency and Channels 1 or 2); Clusters of at most 5 seconds, each with its Timestamp in ms and one SimpleBlock per frame per track (keyframe flag set), block time `round(frame_index * frame_micros / 1000) - cluster_timestamp`, tracks interleaved by time.

- [ ] **Step 1: Write the failing tests** (a test-only EBML reader `fn elements(data: &[u8]) -> Vec<(u32, &[u8])>`, recursive for master elements, lives in the test module)

- `tracks_are_named_and_typed`: two tracks named `SysA 51 SysA-Simulcast` and `SysA 9 Fire`: two TrackEntry elements, CodecID `A_MPEG/L3`, the names in order, SamplingFrequency 16000.0, Channels 1.
- `every_frame_is_a_block_at_its_time`: 300 frames per track (10.8 s): 600 SimpleBlocks; Clusters at 0, 5000 and 10000 ms; frame 150 of track 2 is at absolute time 5400 ms; each block's payload equals its input frame.
- `the_duration_is_the_longest_track`: Info Duration == 10800.0.

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p scannerpulse --lib mka`
Expected: FAIL, module not found.

- [ ] **Step 3: Implement `write` in `src/mka.rs`** (EBML IDs and variable-length sizes by hand; 8-byte sizes for Segment and Cluster).

- [ ] **Step 4: Run to verify they pass**

Run: `cargo test -p scannerpulse --lib mka`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/scannerpulse/src/mka.rs crates/scannerpulse/src/lib.rs
git commit -m "mka: write mp3 frames as Matroska audio tracks"
```

### Task 5: `POST /api/export/timeline`

**Files:**
- Create: `crates/scannerpulse/src/web/timeline.rs`
- Modify: `crates/scannerpulse/src/web/mod.rs` (`mod timeline;`, `.route("/api/export/timeline", post(timeline::export))` beside line 415), `crates/scannerpulse/src/web/audio.rs` (`time_zone` and `attachment` reachable from the new module), `README.md:726-729` (one API line)
- Test: `crates/scannerpulse/tests/web_timeline.rs` (helpers as in `tests/web_audio.rs`: `send`, a `post` to the new path, calls seeded with `common::insert_call` and files from `common::frames`)

**Interfaces:**
- Consumes: `timeline::{hours, build, Call, Track, Hour}`, `mka::{write, MkaTrack}`, `zipfile::stored`, `super::calls::{filter, ListParams}`, `super::audio::{time_zone, attachment}`.
- Produces: the endpoint. Body: `ListParams` flattened plus `mode: Option<String>` (`"separate"` default, `"combined"`; anything else 400).

Handler order: take the export permit (429 as `audio::export`); `filter()`; checks: no talkgroups → 400 "choose at least one talkgroup"; `from` or `until` missing, or `until <= from` → 400; `q` with text → 400 "clear the search text: a timeline holds every call"; talkgroups × hours rounded up > 24 → 413 "a timeline covers at most 24 talkgroup-hours". Read each talkgroup's system name, number and name, and its calls with `started_at >= from - 10 min AND started_at < until` and the filter's `system`, joined to `locations` for the path (shortcut: a call longer than 10 minutes that began before `from` loses its head; raise the window if one is ever seen). In `spawn_blocking`: read the files, `build()` per talkgroup, name the hour files, `mka::write` per hour in combined mode, `stored()`. Answer `application/zip`, the three headers summed over talkgroups, and `Content-Disposition` via `attachment()` with the range-and-talkgroups name `export_name` would give, extension `zip`.

Hour file names (site zone): `{start:%Y%m%d_%H%M%S}{offset}_{end:%H%M%S}_{system}_{number}_{name}.mp3`, where `offset` is the `-0500`-style UTC offset only when `Hour.repeated`; combined `..._{system}_combined.mka`, `system` being the one system's name or `multi` when the talkgroups span systems. Characters outside `[A-Za-z0-9._-]` in system and talkgroup names become `-`.

- [ ] **Step 1: Write the failing tests** (`#[sqlx::test(migrations = "./migrations")]`, site zone UTC, SYSA/127 named `Dispatch` and SYSA/9 named `Fire`, range 2031-03-01 12:00 to 14:00)

- `separate_files_per_talkgroup_per_hour`: TG 127 calls at 12:10 and 13:20, TG 9 none: 200, `content-type: application/zip`; entries exactly `20310301_120000_130000_SYSA_127_Dispatch.mp3`, `20310301_130000_140000_SYSA_127_Dispatch.mp3`, `20310301_120000_130000_SYSA_9_Fire.mp3`, `20310301_130000_140000_SYSA_9_Fire.mp3`; each entry's `mp3::stream(..).frames == 100_000`; `x-export-missing: 0`.
- `combined_is_one_mka_per_hour`: same seed, `mode: "combined"`: entries `20310301_120000_130000_SYSA_combined.mka` and `20310301_130000_140000_SYSA_combined.mka`, each starting with `1A 45 DF A3`.
- `a_missing_file_leaves_silence_and_is_counted`: two calls, the first without a file: `x-export-missing: 1`; the second call's frames sit at its own frame index.
- `limits_are_refused`: no talkgroup → 400; no `until` → 400; 2 talkgroups over 13 hours → 413; `mode: "x"` → 400.
- `search_text_is_refused`: `q: "fire"` → 400, body contains "clear the search text".
- `the_repeated_hour_has_its_offset`: site zone `America/Chicago`, 2026-11-01 05:30 to 08:30 UTC, one talkgroup: four entries, two of them starting `20261101_010000-0500_` and `20261101_010000-0600_`.

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p scannerpulse --test web_timeline`
Expected: FAIL, 404 on the route.

- [ ] **Step 3: Implement `export` in `src/web/timeline.rs`, the route, and the README line**

README line, after the audio export item: `` `POST /api/export/timeline`: one or more talkgroups between `from` and `until` (at most 24 talkgroup-hours) as a zip of clock-hour files, each call at its start time with silence between; `mode` `separate` (an mp3 per talkgroup per hour) or `combined` (an .mka per hour, a track per talkgroup); experimental; ``

- [ ] **Step 4: Run to verify they pass**

Run: `cargo test -p scannerpulse --test web_timeline && cargo clippy -p scannerpulse --all-targets -- -D warnings`
Expected: PASS, no warnings.

- [ ] **Step 5: Commit**

```bash
git add crates/scannerpulse/src/web/timeline.rs crates/scannerpulse/src/web/mod.rs crates/scannerpulse/src/web/audio.rs crates/scannerpulse/tests/web_timeline.rs README.md
git commit -m "Export: hourly timeline of talkgroups as a zip (experimental)"
```

### Task 6: Export menu item

**Files:**
- Modify: `web/src/lib/api.ts` (beside `fetchAudio`, line 141), `web/src/lib/exporting.ts` (beside `audioBody`, line 85), `web/src/lib/ExportMenu.svelte`
- Test: `web/src/lib/api.test.ts`, `web/e2e/export.spec.ts`

**Interfaces:**
- Consumes: the endpoint (Task 5).
- Produces:
  - `export function timelineBody(list: URLSearchParams, mode: 'separate' | 'combined'): Record<string, unknown>` in `exporting.ts` (as `audioBody`, without ids, plus `mode`).
  - `export function timelineReady(list: URLSearchParams): string | null` in `exporting.ts`: `null` when the export may run, else the hint "Choose a talkgroup" or "Set a from and an until time".
  - `export async function fetchTimeline(body: Record<string, unknown>): Promise<Download>` in `api.ts`: as `fetchAudio`, fallback name `ScannerPulse-timeline.zip`, a note joining the non-zero counts: "N calls could not be read", "N calls in another audio format were left out", "N calls started before the one before them ended; its tail was cut".

Menu: item "Hourly timeline (zip)" after "Call audio", disabled with `timelineReady()`'s hint shown under it when not ready. With one talkgroup a click downloads at once (`separate`). With several, the click shows two buttons in its place: "Separate files per talkgroup" and "Combined, one track per talkgroup (.mka)", the second with the warning from Global Constraints beside it.

- [ ] **Step 1: Write the failing tests**

`api.test.ts`: `timelineReady` gives "Choose a talkgroup" without `talkgroups`, "Set a from and an until time" without `until`, `null` with both; `timelineBody(list, 'combined').mode === 'combined'`; `fetchTimeline` puts the three header counts in its note (mock `fetch` as the existing `fetchAudio` test does).

`export.spec.ts`: one talkgroup and a range: the item is enabled and a click posts to `/api/export/timeline` with `mode: "separate"`; two talkgroups: the two mode buttons appear and the `.mka` warning text is visible; no `until`: the item is disabled and the hint shows.

- [ ] **Step 2: Run to verify they fail**

Run: `cd web && npx vitest run src/lib/api.test.ts && npx playwright test e2e/export.spec.ts`
Expected: FAIL.

- [ ] **Step 3: Implement the three functions and the menu item**

- [ ] **Step 4: Run to verify they pass**

Run: `cd web && npm test && npm run check && npx playwright test e2e/export.spec.ts`
Expected: PASS (the e2e run needs its throwaway Postgres on 5433 and the seed, as the repo's e2e setup describes).

- [ ] **Step 5: Commit**

```bash
git add web/src/lib/api.ts web/src/lib/exporting.ts web/src/lib/ExportMenu.svelte web/src/lib/api.test.ts web/e2e/export.spec.ts
git commit -m "Export menu: hourly timeline item with separate and combined modes"
```

### Task 7: Lab trial on CT 559

No production host is touched. The agent runs these steps; the listening is the owner's.

- [ ] **Step 1: Check the production recorder's format**

On CT 559, run `file -b` over 50 recent files of each recorder present in the lab archive (the `.45` recorder's and the Pi's).
Expected: all `MPEG ADTS, layer III, v2, 16 kbps, 16 kHz, Monaural`. Anything else: stop and report the formats to the owner.

- [ ] **Step 2: Build the branch for the lab**

Run: `cargo build --release --locked` (target `~/.cache/cargo-target`), copy the binary to CT 559 under a new name, and start it beside the hand-started `scannerpulse-web` (localhost:8092) on a free port, against the lab database on CT 560.
Expected: `/healthz` answers 200 on the new port.

- [ ] **Step 3: Export a real range both ways**

`curl` the endpoint for one busy talkgroup over 2 hours (separate) and two talkgroups over 2 hours (combined).
Expected: zips with the named entries; each mp3 100,000 frames per full hour; `ffprobe` (installed on CT 559 only, if absent) shows each `.mka` with two `mp3` audio streams carrying the talkgroup names, 3600 s long.

- [ ] **Step 4: Hand the files to the owner**

Copy the zips to `~/AI/scannerpulse-timeline-trial/` (SynologyDrive, reachable from the Mac) and report the paths, the header counts, and the talkgroups and hours they cover.
