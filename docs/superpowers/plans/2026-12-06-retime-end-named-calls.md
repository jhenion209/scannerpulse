# Re-time End-Named Calls Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `scannerpulse calls retime RECORDER --names end` moves every stored call whose start equals its file name's time back by its length, with every row that refers to it, as a resumable job that can be undone.

**Architecture:** A migration makes the six `(call_id, started_at)` foreign keys deferrable and adds `retimed_calls`. A new module `retime.rs` holds the match (SQL), the preview, and two job kinds (`retime`, `retime_undo`) whose steps each move one local day in the job runner's transaction with `SET CONSTRAINTS ALL DEFERRED`. `main.rs` adds the command in the shape of `talkgroups identify`.

**Tech Stack:** Rust, sqlx 0.8 (Postgres 17), chrono / chrono-tz, existing `jobs` runner.

**Spec:** `docs/superpowers/specs/2026-12-06-retime-end-named-calls-design.md`

## Global Constraints

- Postgres 17 (production 17.11, test 17.12); the app role owns the tables and is not a superuser: no `session_replication_role`.
- The six foreign keys (production names): `transcripts_call_id_started_at_fkey`, `transcript_labels_call_id_started_at_fkey`, `transcription_queue_call_id_started_at_fkey`, `eval_calls_call_id_started_at_fkey`, `mapped_calls_call_id_started_at_fkey`, `transcript_ratings_call_id_started_at_fkey`; they keep `ON DELETE CASCADE`.
- Match: `source_id` = recorder, `duration_ms > 0`, file name of `rel_path` begins as `reader::START` accepts (`^([0-9]{4}-[0-9]{2}-[0-9]{2}|[0-9]{8})_([0-9]{2})([0-9]{2})([0-9]{2})`), and `started_at AT TIME ZONE zone` equals that local time; `zone` = `settings.time_zone`.
- New start = `started_at - duration_ms * interval '1 ms'`.
- Confirm words: `retime` (run), `undo` (undo). `--names end` is required for a run.
- Job kinds: `retime`, `retime_undo`; neither changes archive files.
- One step = one local day (site zone) of matches, oldest first, re-queried every step.
- Run against the lab only; nothing on production (CTs 551-554) in this plan.
- Commits: plain subject; no Co-Authored-By, session-link or "Generated with" lines.
- Test env: `DATABASE_URL=postgres://postgres@localhost:5433/sp_test CARGO_TARGET_DIR=~/.cache/cargo-target`.

## Review Focus

1. A recorder whose later calls were already taken in as end-named (stored = name less length): those must not move; Task 3 `already_corrected_calls_stay`.
2. The autumn repeated hour (two instants per name): both instants match their own wall time; Task 3 `both_passes_of_the_repeated_hour_move`.
3. A move across the first of a month into the previous partition: Task 3 `a_call_moves_into_the_previous_month`.
4. A step whose keys would fail (a referencing row left behind): the whole day rolls back and the job fails with the reason; Task 3 `a_broken_step_changes_nothing`.
5. Stop and resume mid-run: no day skipped or repeated; Task 3 `a_stopped_run_resumes_where_it_was`.

---

### Task 1: Deferrable keys and `retimed_calls`

**Files:**
- Create: `crates/scannerpulse/migrations/0024_retime.sql`
- Test: `crates/scannerpulse/tests/retime.rs` (new)

**Interfaces:**
- Produces: table `retimed_calls (call_id bigint NOT NULL, source_id smallint NOT NULL, old_started_at timestamptz NOT NULL, new_started_at timestamptz NOT NULL, job_id bigint NOT NULL, at timestamptz NOT NULL DEFAULT now(), PRIMARY KEY (call_id, new_started_at))`, index `(source_id, job_id)`; the six keys `DEFERRABLE INITIALLY IMMEDIATE`.

- [ ] **Step 1: Write the failing tests** in `tests/retime.rs` (`mod common;`, seeding with `common::seed_places` / `common::insert_call` as `tests/data.rs` does):

```rust
#[sqlx::test(migrations = "./migrations")]
async fn the_call_keys_are_deferrable(pool: PgPool) {
    // every constraint, parents and partition copies alike
    let rows: Vec<(String, bool)> = sqlx::query_as(
        "SELECT conname::text, condeferrable FROM pg_constraint \
         WHERE confrelid = 'calls'::regclass AND contype = 'f'")
        .fetch_all(&pool).await.unwrap();
    assert!(rows.len() >= 6);
    assert!(rows.iter().all(|(_, d)| *d), "{rows:?}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_deferred_transaction_moves_a_call_and_its_transcript(pool: PgPool) {
    // seed one call at 2031-03-01T12:00:10Z with a transcript row;
    // BEGIN; SET CONSTRAINTS ALL DEFERRED; update transcripts, then calls, to 12:00:00Z; COMMIT
    // assert both rows at 12:00:00Z; without SET CONSTRAINTS the same updates fail
}
```

- [ ] **Step 2: Run, expect FAIL** — `cargo test -p scannerpulse --test retime` (deferrable = false).
- [ ] **Step 3: Write `0024_retime.sql`:** `ALTER TABLE <t> ALTER CONSTRAINT <name> DEFERRABLE INITIALLY IMMEDIATE` for the six, then `CREATE TABLE retimed_calls` as above. If Postgres 17 refuses `ALTER CONSTRAINT` on a partitioned table's key, or leaves partition copies non-deferrable (the first test shows it), use `DROP CONSTRAINT` + `ADD CONSTRAINT ... FOREIGN KEY (call_id, started_at) REFERENCES calls (id, started_at) ON DELETE CASCADE DEFERRABLE INITIALLY IMMEDIATE` instead, and say in the commit that it validates every row (minutes on production).
- [ ] **Step 4: Run, expect PASS**, plus `cargo test -p scannerpulse --test schema`.
- [ ] **Step 5: Commit** — `Retime: deferrable call keys and the retimed_calls table`

### Task 2: The match and the preview

**Files:**
- Create: `crates/scannerpulse/src/retime.rs`; Modify: `crates/scannerpulse/src/lib.rs` (`pub mod retime;`)
- Test: `crates/scannerpulse/tests/retime.rs`

**Interfaces:**
- Consumes: Task 1 schema.
- Produces:
  - `pub const NAME_TIME_SQL: &str` — SQL expression (local `timestamp`) of the name time of `c.rel_path`, NULL when the name has none; used by every query below.
  - `pub async fn recorder(conn: &mut PgConnection, name: &str) -> Result<i16, crate::recorders::Refused>` — like `recorders::find` but includes removed recorders (production's `live` is removed).
  - `pub struct RetimePreview { pub moves: i64, pub left: i64, pub no_length: i64, pub first_day: Option<NaiveDate>, pub last_day: Option<NaiveDate>, pub sample: Vec<(i64, DateTime<Utc>, DateTime<Utc>)> }` (sample: up to 5 `(call_id, old, new)`, oldest first).
  - `pub async fn preview(conn: &mut PgConnection, source: i16, zone: Tz) -> sqlx::Result<RetimePreview>`.

- [ ] **Step 1: Failing tests.**
  - `the_sql_reads_names_as_the_reader_does`: for `20261023_100902SysA_x.mp3`, `2026-10-23_100902_x.mp3`, `x_20261023_100902.mp3`, `20261023-100902.mp3`, `2026102_100902.mp3`, `reader::start_time(name)` equals `NAME_TIME_SQL` evaluated with `c.rel_path = 'dir/' || name` (Some, Some, None, None, None).
  - `the_preview_counts_what_would_move` (zone `America/Chicago`, recorder A): call 1 named `20311005_100902...` stored at 10:09:02 CDT, 18072 ms → moves; call 2 named `20311005_101000...` stored at 10:09:55 CDT (name less 5000 ms) → left; call 3 at its name time with `duration_ms` NULL (set by UPDATE) → `no_length`; a call of recorder B at its name time → not counted. Assert `moves == 1, left == 1, no_length == 1`, `first_day == last_day == Some(2031-10-05)`, `sample == [(call1, 2031-10-05T15:09:02Z, 2031-10-05T15:08:43.928Z)]`.
  - `a_removed_recorder_is_found`: after `UPDATE sources SET removed_at = now()`, `recorder(conn, name)` is `Ok(id)`; an unknown name is `Err`.
- [ ] **Step 2: Run, expect FAIL.**
- [ ] **Step 3: Implement.** `NAME_TIME_SQL` uses `regexp_match(regexp_replace(c.rel_path, '^.*/', ''), '<START pattern>')` and builds the timestamp from the groups (dashes stripped from the date); `preview` is one query of `FILTER` counts plus one for the sample.
- [ ] **Step 4: Run, expect PASS.**
- [ ] **Step 5: Commit** — `Retime: match calls stored at their file name's time, and preview a run`

### Task 3: The `retime` job

**Files:**
- Modify: `crates/scannerpulse/src/retime.rs`, `crates/scannerpulse/src/jobs.rs` (`Kind::Retime`, `Kind::RetimeUndo` in the enum, `ALL`, `name`, `parse`, the step `match`; in neither `changes_archive` nor the stop-release list)
- Test: `crates/scannerpulse/tests/retime.rs`

**Interfaces:**
- Consumes: Task 2 `recorder`, `preview`, `NAME_TIME_SQL`.
- Produces:
  - `pub const RETIME_CONFIRM: &str = "retime";`
  - `pub async fn start(conn: &mut PgConnection, source: i16, names_end: bool, confirm: &str, started_by: &str) -> Result<(i64, i64), crate::jobs::JobError>` — refuses without `names_end`, without the word, or with nothing to move; job params `{"source": id, "zone": "<zone name>"}`, total = `preview.moves`; returns `(job, moves)`; writes an `audit::record` line.
  - `pub(crate) async fn step(conn: &mut PgConnection, job: &Job) -> sqlx::Result<Outcome>` — one local day: the oldest day with matches; `SET CONSTRAINTS ALL DEFERRED`; inserts `retimed_calls`; updates the six tables and `ingest_files.call_started_at` (matching `call_id` and old time), then `calls`; checks that the moved calls' `ingest_files` rows point at an existing `(id, started_at)`; skips and counts calls whose `(location_id, rel_path)` would collide in the target partition; `Outcome::More` with work `{days, moved, skipped}`, or `Outcome::Done(moved, "N calls moved back by their length over D days; S skipped")` when no day is left, with an `audit::record` of that message.

- [ ] **Step 1: Failing tests** (driving jobs with a `run_jobs` helper as in `tests/data.rs:245`):
  - `a_run_moves_calls_and_everything_that_refers_to_them`: one matching call with a transcript, a transcript label, a rating, a queue entry and an `ingest_files` row (`state 'done'`); after start and run, the call and all five rows are at name − length; `retimed_calls` has the old and new time; job `done`, message starts `1 calls moved back by their length over 1 days`.
  - `already_corrected_calls_stay`: a call stored at name − length; `start` refuses (nothing to move).
  - `names_end_is_required`: `start(.., false, ..)` is `Err`.
  - `only_the_word_confirms`: `"yes"` is refused.
  - `a_second_run_finds_nothing`.
  - `both_passes_of_the_repeated_hour_move`: two calls named `20311102_013000...` (01:30 CDT/CST on 2031-11-02), stored at 06:30Z and 07:30Z, 10000 ms each; both move by 10 s.
  - `a_call_moves_into_the_previous_month`: named `20311101_000005...`, stored at 2031-11-01 00:00:05 CDT, 20000 ms → 2031-10-31 23:59:45 CDT, in the October partition (`tableoid::regclass`; `store::ensure_partition` for October first).
  - `a_broken_step_changes_nothing`: a transcript whose `started_at` is not its call's (inserted with keys deferred in the test, then the call moved by hand) makes the step fail; the matched call keeps its old time; job `failed` with a message naming the key.
  - `a_stopped_run_resumes_where_it_was`: matches on three days; step once, stop, start again; each call is moved exactly once (`retimed_calls` count 3).
- [ ] **Step 2: Run, expect FAIL.**
- [ ] **Step 3: Implement `start`, `step` and the `jobs.rs` wiring.**
- [ ] **Step 4: Run, expect PASS**; also `cargo test -p scannerpulse --test jobs --test data` and `--lib` (`Kind::ALL` users in `roles.rs`, `steps.rs`).
- [ ] **Step 5: Commit** — `Retime: a job that moves end-named calls back by their length, a day a step`

### Task 4: Undo

**Files:** Modify `crates/scannerpulse/src/retime.rs`; Test `crates/scannerpulse/tests/retime.rs`

**Interfaces:**
- Produces: `pub const UNDO_CONFIRM: &str = "undo";`; `pub async fn start_undo(conn: &mut PgConnection, source: i16, confirm: &str, started_by: &str) -> Result<(i64, i64), JobError>` (total = the source's `retimed_calls` rows); `pub(crate) async fn undo_step(conn: &mut PgConnection, job: &Job) -> sqlx::Result<Outcome>` — newest `job_id` first, one day of `new_started_at` per step; moves every row at the new time, including rows written since; skips and counts a call whose new time is gone; deletes the undone `retimed_calls` rows.

- [ ] **Step 1: Failing tests:** `undo_restores_the_old_times` (a rating added after the run comes back too; `retimed_calls` ends empty); `undo_skips_a_call_that_is_gone` (call deleted after the run; message counts 1 skipped); `nothing_to_undo_is_refused`.
- [ ] **Step 2: Run, expect FAIL.** **Step 3: Implement.** **Step 4: Run, expect PASS.**
- [ ] **Step 5: Commit** — `Retime: undo a recorder's re-timing`

### Task 5: The command and the README

**Files:** Modify `crates/scannerpulse/src/main.rs` (usage line beside `talkgroups identify`; `Command::Data(Data::Retime { recorder, names_end, undo, confirm })`; parse tests beside `talkgroups identify`'s near `main.rs:4563`), `README.md` (entry after `talkgroups identify` in Commands, near line 938).

**Interfaces:** Consumes Tasks 2-4.

- [ ] **Step 1: Failing parse tests:** `calls retime live --names end` → `Retime { recorder: "live", names_end: true, undo: false, confirm: None }`; `... --confirm retime` → `confirm: Some("retime")`; `calls retime live --undo` → `undo: true`; `calls retime live --names start` → `None`; `calls retime` → `None`.
- [ ] **Step 2: Run, expect FAIL.**
- [ ] **Step 3: Implement:** a run prints the preview — `N calls of RECORDER are stored at their file name's time and move back by their length (FIRST to LAST); M are left as they are; K have no length and stay; e.g. call ID OLD -> NEW` — then `typed(confirm, "type retime to start: ")` and `retime::start`; undo prints its count and asks for `undo`; both end with the usual `job {job} is started` line. README: what it does, what `--names end` asserts, undo, that it runs as a job.
- [ ] **Step 4: Run, expect PASS**; `cargo clippy -p scannerpulse --all-targets -- -D warnings`; `cargo fmt --check`.
- [ ] **Step 5: Commit** — `Retime: the calls retime command`

### Task 6: Lab trial on the copy (CT 560)

No code. CT 560, database `scannerpulse_timeline` only.

- [ ] **Step 1:** Undo the hand test: as postgres, in one transaction with `session_replication_role = replica` (acceptable on this throwaway copy), set `calls` and `transcripts` rows listed in `retime_backup` back to `old_at`; check 54,668 calls at `old_at`; drop `retime_backup`.
- [ ] **Step 2:** Build the release binary on CT 555, push it as `/root/scannerpulse-timeline`, start `web` once against the copy so migrations run, stop it.
- [ ] **Step 3:** Preview: `scannerpulse calls retime live --names end` against the copy (the lab's recorder name is `live`); record the counts.
- [ ] **Step 4:** Baseline, as postgres on the copy:
  - record `pg_database_size(current_database())`, `pg_total_relation_size('calls')`, `pg_total_relation_size('transcripts')`, `pg_current_wal_lsn()`, and free space of the data and WAL archive volumes (`df -h`);
  - snapshot for the undo check: `\copy (SELECT id, started_at FROM calls WHERE source_id = <live> ORDER BY id) TO '/root/retime-calls.csv'` and `\copy (SELECT t.call_id, t.started_at FROM transcripts t JOIN calls c ON c.id = t.call_id AND c.started_at = t.started_at WHERE c.source_id = <live> ORDER BY 1) TO '/root/retime-transcripts.csv'` (files, so the snapshot does not grow the database);
  - for the step plans: `ALTER DATABASE scannerpulse_timeline SET session_preload_libraries = 'auto_explain'`, with `auto_explain.log_min_duration = '2s'`, `auto_explain.log_analyze = on`, `auto_explain.log_buffers = on`, `log_min_duration_statement = '1s'`; start `web` after this so its sessions load it.
- [ ] **Step 5:** Run with `--confirm retime` and let a job runner step it (the `web` process runs jobs; the README names how). Record:
  - wall time (`finished_at - started_at` in `jobs`);
  - the slowest step and its statements, from the Postgres log;
  - the logged plan of one busy step: the `transcripts` UPDATE must show `Subplans Removed` (one or two month partitions scanned, not all), with its buffers.
- [ ] **Step 6:** After: the same sizes and `pg_current_wal_lsn()` as Step 4; WAL written = `pg_wal_lsn_diff(after, before)`; free space again.
- [ ] **Step 7:** Check: same-talkgroup overlap rate under 1.5 % on 2025-03-12, 2025-08-15, 2026-03-10, 2026-10-23 and 2026-10-24; the TG 9 48-hour export (2026-10-23T08:00Z to 2026-10-25T08:00Z) reports at most 2 overlaps; a second preview shows 0 to move.
- [ ] **Step 8:** Undo round trip: `scannerpulse calls retime live --undo --confirm undo`; record its wall time. Export both snapshots again to new files and `cmp` them with Step 4's: they must match exactly. `retimed_calls` has 0 rows for the recorder.
- [ ] **Step 9:** Run the retime again (Step 5's command) for the final state; repeat Step 7's checks. Then `ALTER DATABASE scannerpulse_timeline RESET` each setting Step 4 set.
- [ ] **Step 10:** Report to the owner: Steps 3-9's numbers. Nothing on the real lab database or production without the owner's go-ahead.

Rollout note: before the production run, check production's free disk and WAL archive space against the growth measured in Steps 4-6 (database size and WAL written), with a wide margin.
