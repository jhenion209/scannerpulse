# Re-time calls whose file names gave their end: design

Status: approved in outline by the owner (2026-12-06); this document is the
written design. Lab first (CT 560), production only after the owner approves
each step there.

## Intent

SDRTrunk 0.6.1 names each recording with the time the call **ended**.
ScannerPulse read those names as start times for most of its history, so every
such call is stored late by its own length. On a busy talkgroup a reply then
appears to start before the call it answers has finished. The owner found it
through the hourly timeline export: on TG 9 at 10:09 CDT on 2026-10-23 a
unit's 18 s report is stored at 10:09:02, and the dispatcher's reply to it at
10:09:09; the transcripts show the reply answers the whole report. Read as end
times, the conversation lines up with 1-2 s gaps and no overlap.

ScannerPulse already handles new files (`sources.name_time = 'end'`, migration
0022, "Files filed before keep their times") and warns about a recorder whose
names look like end times (`clocks.rs`). Nothing corrects calls already
stored. This design adds that.

Success: every call stored from an end-named file starts at its name's time
less its length; the timeline export of a busy talkgroup shows no false
overlaps; the listing, the player and every table that holds a call's time
agree.

## Goals

- A command that corrects one recorder's stored calls, chosen call by call by
  a test that does not depend on dates or file times (below).
- Every row that names a call by `(call_id, started_at)` moves with it, in the
  same transaction, so nothing is left pointing at an old time.
- A dry run that reports what would change, before anything does.
- Day-sized steps that commit as they go and resume after a stop, so 17
  million calls do not need one transaction.
- A record of every call's old time, kept, so a run can be undone.

## Non-goals

- New files: already handled by `name_time` at intake.
- Renaming or moving archive files. A file's name keeps the time it was given
  (it is the end time, and true as such).
- Calls with no stored length (`duration_ms` NULL): nothing to subtract; they
  keep their time and are counted.
- The timeline export: it places calls by `started_at` and needs no change.

## Anti-goals

- Moving a call that was already correct. A second run, or a run over a
  recorder whose later files were taken in as `end`, must change nothing.
- A run that leaves a transcript, label, rating or queue entry pointing at a
  call time that no longer exists.
- Changing production without the owner's go-ahead for that host.

## What was found (2026-12-06)

- **Lab copy test (CT 560, database `scannerpulse_timeline`):** 54,668 calls
  from 2026-10-23 07:50Z to 2026-10-25 08:20Z moved back by their length (and
  46,801 transcripts with them). TG 9's 48-hour export went from 500 overlaps
  to 1. Old times are in the table `retime_backup` there.
- **Production (read-only, CT 553):** recorder 1 `live` holds 17,176,423 calls
  from 2025-03-10 to 2026-11-25. Same-talkgroup overlap rates on the days
  checked: 17-23 % every day up to 2026-11-22 17:5x CDT, under 1.5 % after,
  and under 1 % when the earlier days are read as end times. From about 17:56
  CDT on 2026-11-22 its calls were already taken in as end-named (their
  stored start is the name's time less the length). Recorders 3 and 6-10 are
  correct as stored. The site zone is `America/Chicago`.
- **File modified times are not a reliable test.** Where intact, an end-named
  file was closed about 0.2 s after its name's time; but in some periods
  (2025-03-10 to 03-12, 2025-08-09 onward) the times were reset, apparently by
  a copy of the archive, and point the wrong way while those days still show
  about 20 % overlaps.

## Approaches

- **A. Per call, by its file name (chosen).** A call needs moving when its
  stored start, as a local time in the site's zone, equals the date and time
  its file name begins with. A call taken in as end-named was stored at the
  name's time less its length, so it never matches; a correct start-named call
  matches too, which is why the command runs only on a recorder the owner
  names as end-named (see Selection). Needs no dates and survives reset file
  times.
- B. By recorder and a cut-off time (recorder 1 before 2026-11-22 17:56 CDT).
  Simple, but the cut-off is found by hand, is only known to the minute, and
  a mistake moves correct calls.
- C. By file modified time. Rejected: reset in some periods (above).

## Design

### Command

```
scannerpulse calls retime RECORDER --names end [--confirm retime]
scannerpulse calls retime RECORDER --undo [--confirm undo]
```

Shaped like `talkgroups identify`: without `--confirm` it prints the preview
and changes nothing; with it, it starts a job (`jobs`, kind `retime`) and
prints the job's id. `scannerpulse jobs show` follows it; `jobs stop` stops
it after its current step. Each start and its result go to `audit_log`.

Preview: the recorder, how many of its calls match (to be moved), how many do
not (left), how many have no length, the first and last day that has a match,
and a sample of 5 matches with old and new start.

### Selection

For recorder `RECORDER` (its `sources.id`), the calls where:

- `source_id` is the recorder's;
- `duration_ms` is not NULL and above 0;
- the file name of `rel_path` begins with a date and time
  (`reader::start_time`, the same parser the intake uses);
- `started_at AT TIME ZONE zone` equals that date and time, where `zone` is
  the site's (`settings.time_zone`). Comparing local wall times sidesteps the
  autumn repeated hour: either instant of a repeated name matches its own
  wall time.

The command requires `--names end`, the owner's statement that this
recorder's file names gave end times; without it the command refuses. It
does not read or change the recorder's `name_time` setting: production's
`live` is removed and set to `start`, and its later calls were already taken
in correctly, so the setting is no guide to its history (and changing it
would move `name_time_set_at`).

The test runs in SQL, per recorder and per day: a regular expression on the
file name of `rel_path` that accepts exactly what `reader::start_time`
accepts (`YYYYMMDD_HHMMSS` and `YYYY-MM-DD_HHMMSS` at the head), with a unit
test that the two agree on the same names. A preview over 17 million calls
may take minutes; that is acceptable.

### One step (a local day)

A job step takes the next local day (site zone) with matches, oldest first,
and in one transaction:

1. records each matched call in `retimed_calls (call_id, source_id,
   old_started_at, new_started_at, job_id, at)`;
2. runs `SET CONSTRAINTS ALL DEFERRED`, so the foreign keys on
   `(call_id, started_at)` are checked when the step commits rather than row
   by row (see Schema change);
3. moves `started_at` to the new time in `transcripts`, `transcript_labels`,
   `transcription_queue`, `eval_calls`, `mapped_calls`, `transcript_ratings`,
   `ingest_files.call_started_at` (`done` and `duplicate` rows) and last
   `calls`, matching each row on the call's id and old time;
4. commits; the deferred foreign keys then check that every referencing
   row points at a call that exists, and a failure rolls the whole step back.
   `ingest_files.call_started_at` has no foreign key, so the step checks it
   itself before committing;
5. saves the job's progress (days done, calls moved). The count of days is
   progress only: each step re-queries the oldest day that still has a
   match, so a resume neither skips nor repeats work, and a call moved back
   across midnight into a finished day is simply never matched again.

A step is about one day: 5,000-40,000 calls on production. Partitioned
tables move rows between partitions on their own; a call near midnight on the
first of a month moves to the previous month's partition.

Re-running is safe: a moved call no longer matches. Undo walks
`retimed_calls` for the recorder (newest job first) the same way in reverse:
it moves every row that refers to the call at its new time (including rows
written since the run, such as a later rating), skips and counts a call whose
new time is no longer in `calls`, and deletes the `retimed_calls` rows it
undid.

A call whose move would collide with another call's `(location_id,
rel_path)` in the target partition is skipped and counted, not failed on.

### Schema change

Production connects as the role `scannerpulse` (checked 2026-12-06): it owns
the tables but is not a superuser, so it cannot switch foreign keys off with
`session_replication_role`. A migration makes the six foreign keys on
`(call_id, started_at)` (`transcripts`, `transcript_labels`,
`transcription_queue`, `eval_calls`, `mapped_calls`, `transcript_ratings`)
`DEFERRABLE INITIALLY IMMEDIATE`. Ordinary use is unchanged (checked per
statement, as now); only a transaction that asks for `SET CONSTRAINTS ALL
DEFERRED` defers them. Their action stays `ON DELETE CASCADE`, update action
`NO ACTION` (which can be deferred). Builder: `ALTER CONSTRAINT ... DEFERRABLE`
on these partitioned tables needs to work on the production Postgres version;
if it does not, drop and re-add each key as `DEFERRABLE ... NOT VALID`, then
`VALIDATE CONSTRAINT`.

### Rollout

1. Lab copy (`scannerpulse_timeline` on CT 560): restore the 48-hour test
   from `retime_backup` first, then run the command over all of recorder 1;
   check overlap rates by day, the TG 9 export, and spot-check transcripts in
   the web interface.
2. Real lab database (`scannerpulse` on CT 560), after the owner's go-ahead.
3. Production, after the owner's go-ahead: the owner runs it, or approves it
   being run. It runs while ScannerPulse serves; pages read during a step see
   a day half moved for a moment.

## Testing

- `sqlx::test`: calls of an end-named recorder (with transcripts, a label, a
  rating, a queue entry and an `ingest_files` row) move back by their
  lengths; every referencing row follows; a call already stored as name less
  length is left; a call with NULL length is left and counted; a
  start-named recorder is refused; a second run moves nothing; undo restores
  the old times; a call in the autumn repeated hour (2025-11-02 01:xx CDT,
  both instants) is matched; a call crossing a month boundary moves partition.
- The preview's counts against the same seed.
- The lab run in Rollout step 1, by overlap rate.

## Left to the builder

- Wording of the preview and messages.
- Where the code lives (`data.rs` beside `identify`, or a new `retime.rs`).
- Whether `retimed_calls` gets a migration of its own (it should be a normal
  table, kept until the owner removes it).

## Open points for the owner

- None blocking. Calls without a length (count to be shown by the preview)
  keep their stored time.

## Checked and not affected

- `source_health`, `location_health` and `clock_checks` hold check times
  only, not call times. The clocks warning samples only the last day of files
  from recorders that are not removed, so moving `live`'s past calls does not
  change it.
- No table holds per-day counts or other rollups of call times.
