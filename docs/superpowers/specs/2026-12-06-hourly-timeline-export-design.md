# Hourly timeline audio export: design

Status: experimental, sandbox only (lab CTs 559/560). Not for a release until
the owner has tried it and says so.

## Intent

The owner used an older SDR platform that recorded P25 audio with ffmpeg into
60-minute mp3 files that restarted at the top of every hour. The files held
the dead air too, so opening one in an audio editor such as Audacity showed at
a glance when a talkgroup was busy. SDRTrunk records one file per
transmission and ScannerPulse archives them that way. This export rebuilds
the hour-long view from the archive: for one or more talkgroups and a time
range, each call is placed at the moment it started, with silence between
calls.

Success: the owner picks talkgroups and a range, downloads one zip, opens an
hour file in Audacity, and the waveform shows each talkgroup's activity at
the right clock times.

## Goals

> **2026-12-06, after the lab trial:** the combined (`.mka`) mode was dropped. The owner tried several tracks on one Audacity canvas and found no export format that shows them as wanted; separate files are sufficient. The sections on Matroska below are kept as history.

- One or more talkgroups, a `from` and an `until`: a zip of hour files, one
  per clock hour of the range, in the site's time zone.
- With several talkgroups, two modes (the owner's request):
  - **Separate** (default): one mp3 per talkgroup per hour, named
    `date_starttime_endtime_sys_tgid_tgname.mp3`, for example
    `20261206_090000_100000_SysA_51_SysA-Simulcast.mp3`.
  - **Combined**: one Matroska audio file (`.mka`) per hour, each talkgroup
    its own track (its mp3 frames, not re-encoded), named
    `date_starttime_endtime_sys_combined.mka` (builder's call on the exact
    name when talkgroups span systems). An mp3 cannot hold several tracks,
    hence Matroska.
- With one talkgroup only the separate mode applies.
- A file starts at the top of the hour, or at `from` when the range starts
  mid-hour, and ends at the top of the next hour, or at `until`. No file is
  longer than 60 minutes.
- Each call's audio sits at its `started_at` offset in the file; every gap is
  silence.
- An hour with no calls still gets a file of silence (the empty hour is part
  of the picture).

## Non-goals

- Mixing overlapping audio. Calls are spliced, not decoded.
- Mixing several talkgroups into one track.
- A dashboard or viewer (the owner may want one later, with event log
  analysis; that is a separate project).
- Changing the existing "Call audio" export.
- Any change to production (551/552) in this round.

## Anti-goals

- A timeline whose clock is wrong: a call shown minutes from when it was
  heard defeats the purpose. Each call is placed at its stored `started_at`
  to within one mp3 frame (36 ms), with no drift that builds over the hour.
  `started_at` itself is only accurate to about a second (the recorder's file
  name holds whole seconds; end-time recorders subtract `duration_ms`), so
  the timeline is true to the clock to about a second. Builder's note, the
  owner's trade-off accepted for the trial: no new time source.
- New runtime dependencies (no ffmpeg on the hosts).

## Constraints found

- The recordings sampled (400 recent files on the lab CT) are all MPEG-2
  Layer III, 16 kbps CBR, 16 kHz, mono: 576 samples per frame, 36 ms, 72
  bytes. One hour is 100,000 frames, about 7.2 MB. The production recorder
  on .45 is assumed to use the same settings; the builder checks a few
  production-recorder files in the lab archive before relying on it.
- `crate::mp3` already parses frames (`stream`, `audio`) and strips tags and
  Xing/Info frames.
- `xlsx.rs` already writes a stored (uncompressed) zip with `crc32fast` and
  32-bit offsets; mp3 does not compress, so stored is right. A 24-hour export
  is about 173 MB, inside 32-bit zip limits.
- Exports share a permit of two at a time (`state.exports`); this export uses
  the same permit.
- Calls carry `started_at` and `duration_ms`; `started_at` has whole-second
  precision (`clocks.rs`, `reader.rs:126`).
- The listing filter keeps `started_at >= from` (`listing.rs:111`), so it
  does not return calls already in progress at `from`.

## Approaches

- **A. Splice mp3 frames in Rust (chosen by the owner).** Reuse `crate::mp3`
  and the zip writer; place frames on a 36 ms grid and fill gaps with silent
  frames. No dependency, little CPU. Cannot mix overlaps; needs one format
  per timeline.
- B. ffmpeg on the server: mixes overlaps and takes any format, but adds
  ffmpeg to every install and re-encodes each hour. Rejected: overlaps on one
  talkgroup are rare, and the dependency is unwanted.
- C. Build in the browser: no server CPU, but downloads, decodes and
  re-encodes every call client-side; slow and heavy for long ranges.
  Rejected.

For the combined mode:

- **Matroska audio, one track per talkgroup (chosen by the owner, with a
  warning in the UI).** Keeps the frame splicing; needs a small hand-written
  Matroska writer; Audacity needs its FFmpeg library to open it.
- No combined file: drag the separate files of one hour into Audacity
  together (they line up because they share a start). No code, more hand
  work each time.
- Stereo mp3: plays anywhere, but two talkgroups at most and needs decoding
  and encoding (approach B). Rejected.

## Design

### Endpoint

`POST /api/export/timeline` with the same filter body as
`/api/export/audio` (no `ids`), plus `mode`: `separate` (default) or
`combined`. Rules (builder's call on wording):

- at least one talkgroup in the filter, else 400 (a timeline of "every
  talkgroup" is not offered);
- `from` and `until` both set, `until` after `from`, else 400;
- talkgroups times hours at most 24 (24 hours for one talkgroup, 6 hours for
  four), else 413; this keeps one export near the single-talkgroup size of
  about 173 MB (decided as a builder's call; the owner can raise it);
- other filter fields (system, search text, and so on) apply as they do to
  the listing, except that the start bound is widened so calls already in
  progress at `from` are fetched too (decided: include them; widen by the
  longest call's `duration_ms` or a fixed bound, builder's call).

Response: `application/zip`, `Content-Disposition` from `export_name` with
the filter's range and the talkgroups, extension `zip`. Headers in the style
of `X-Export-Missing`:

- `X-Export-Missing`: calls whose file could not be read or holds no frames;
- `X-Export-Skipped`: calls in a different mp3 format from the timeline's;
- `X-Export-Overlaps`: calls that started before the previous call ended
  (the earlier call's tail was cut, see step 5).

### Building one timeline

One timeline is built per talkgroup, each on its own; the steps below are
for one. Every talkgroup's timeline starts at `from`, so the hour files (or
the tracks of a combined file) line up.

1. Read the matching calls, oldest first (no 200-call cap; the 24-hour cap
   and the byte cap bound the work).
2. The timeline's format is the first readable call's frame format (version,
   layer, sample rate, channel mode, bitrate). A call in another format is
   skipped and counted. When no call is readable, the export still answers
   with silent hours in the 16 kHz mono 16 kbps format above.
3. Positions are frame indexes from `from`, computed from `started_at`
   (`round((started_at - from) / frame_duration)`), never by adding up
   lengths, so error does not accumulate.
4. A call's length is its own frame count, not `duration_ms`.
5. Every call starts at its own position; the clock is never moved. When a
   call starts before the previous call has ended, the previous call's
   remaining frames are dropped and the call is counted as overlapping
   (`X-Export-Overlaps`). The owner's rule: the time the transmission
   started wins. Talkgroups cannot carry two transmissions at once, so an
   overlap is a recorder artifact: in the lab archive (7 days to
   2026-10-25, 185,710 calls) 17% of calls start before the previous call's
   recorded end, a third of them by over 3 s, all on one site and source,
   with different radios; the earlier file most likely runs past its
   transmission (hang time or trailing audio, not yet listened to). Whole-
   second start times add sub-second overlaps on top.
6. A call that began before `from` keeps only the frames from `from` on; a
   call running past `until` is cut at `until`.
7. The timeline is cut at each top of the hour (site zone) into files; a
   call crossing the hour continues at the start of the next file.
   On the night clocks go back, the repeated hour gets the UTC offset in its
   file name (for example `..._010000-0500-...`) so names stay unique; other
   hours keep the plain name (decided as a builder's call).
8. Gaps are filled with a silent frame of the timeline's format. Builder's
   call on how to make it (a frame with zeroed side information decodes to
   silence); a unit test decodes or inspects it.

### Files and zip

- Separate mode: `date_starttime_endtime_sys_tgid_tgname.mp3` per talkgroup
  per hour, `date` and times in the site zone, names made file-system safe
  as `export_name` does.
- Combined mode: one `.mka` per hour holding one audio track per talkgroup,
  each track named after its talkgroup (`sys tgid tgname`) so Audacity
  labels the tracks. Matroska is written by hand (EBML header, Segment,
  Tracks with `A_MPEG/L3` CodecID, Clusters of SimpleBlocks), as the zip is,
  with no new dependency; a unit test reads the structure back and, on the
  lab CT, `ffprobe` (or `mkvinfo`) is used once by hand to confirm it opens.
- Stored zip, built with the `xlsx.rs` writer moved to a shared module (it
  takes bytes instead of strings).
- Built in `spawn_blocking`, holding the export permit, like the existing
  export. Held in memory (at most about 173 MB per export, two at a time).

### Web

A new item in the Export menu, "Hourly timeline (zip)", enabled only when
the filter has at least one talkgroup and both a from and an until time,
with a one-line hint of why it is disabled otherwise. With several
talkgroups it asks for the mode: "Separate files per talkgroup" or
"Combined, one track per talkgroup (.mka)". The combined choice shows a
warning (the owner's request): Audacity opens `.mka` only with its FFmpeg
library installed, and asks which tracks to import. It saves the zip and
reports the missing, skipped and overlap counts as the Call audio item
does.

### Testing

- Unit: placement on the frame grid, hour cuts across a call, overlap cut,
  range-edge cuts, format skip, the silent frame, empty hours, the
  talkgroup-hours cap, the Matroska structure (tracks, names, block
  timestamps), file names in both modes.
- Integration (`tests/web_audio.rs` style): a seeded talkgroup over a
  two-hour-plus range gives the right files, sizes (frame counts) and
  headers.
- e2e: the menu item's enabled/disabled rule, the mode choice and the
  combined-mode warning, and one download.

### Sandbox

Branch `timeline-export`. Built and run against the lab archive on CT 559
(sp-lab-a), not 551/552. The owner opens the hour files in Audacity to judge
it. Merging and releasing are a separate decision.

## Left to the builder

- Exact error texts, the hint wording, and where the timeline code lives
  (`web/timeline.rs` or beside `audio.rs`).
- How the silent frame is produced.
- How the lab instance is started on 559 for the trial.
