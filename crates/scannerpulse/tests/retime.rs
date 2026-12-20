mod common;

use chrono::{NaiveDate, TimeZone, Utc};
use scannerpulse::retime;
use sqlx::PgPool;

#[sqlx::test(migrations = "./migrations")]
async fn the_call_keys_are_deferrable(pool: PgPool) {
    // a month with partitions, so their copies of the keys exist too
    scannerpulse::store::ensure_partition(
        &pool,
        Utc.with_ymd_and_hms(2031, 3, 1, 0, 0, 0).unwrap(),
    )
    .await
    .unwrap();
    // every constraint, parents and partition copies alike
    let rows: Vec<(String, bool)> = sqlx::query_as(
        "SELECT conname::text, condeferrable FROM pg_constraint \
         WHERE confrelid = 'calls'::regclass AND contype = 'f'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(rows.len() >= 6);
    assert!(rows.iter().all(|(_, d)| *d), "{rows:?}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_deferred_transaction_moves_a_call_and_its_transcript(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let places = common::seed_places(&pool, dir.path(), dir.path()).await;
    let old = Utc.with_ymd_and_hms(2031, 3, 1, 12, 0, 10).unwrap();
    let new = Utc.with_ymd_and_hms(2031, 3, 1, 12, 0, 0).unwrap();
    let (call, _) = common::insert_call(&pool, places, "a.mp3", old, 2000, false).await;
    sqlx::query(
        "INSERT INTO transcripts (call_id, started_at, text, origin) VALUES ($1, $2, 'hi', 'machine')",
    )
    .bind(call)
    .bind(old)
    .execute(&pool)
    .await
    .unwrap();

    // Immediate keys: the first update already breaks the key.
    let mut tx = pool.begin().await.unwrap();
    assert!(
        sqlx::query("UPDATE transcripts SET started_at = $2 WHERE call_id = $1")
            .bind(call)
            .bind(new)
            .execute(&mut *tx)
            .await
            .is_err()
    );
    drop(tx);

    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SET CONSTRAINTS ALL DEFERRED")
        .execute(&mut *tx)
        .await
        .unwrap();
    for sql in [
        "UPDATE transcripts SET started_at = $2 WHERE call_id = $1",
        "UPDATE calls SET started_at = $2 WHERE id = $1",
    ] {
        sqlx::query(sql)
            .bind(call)
            .bind(new)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();

    let at: Vec<(chrono::DateTime<Utc>,)> = sqlx::query_as(
        "SELECT started_at FROM calls WHERE id = $1 \
         UNION ALL SELECT started_at FROM transcripts WHERE call_id = $1",
    )
    .bind(call)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(at.len(), 2);
    assert!(at.iter().all(|(t,)| *t == new));
}

#[sqlx::test(migrations = "./migrations")]
async fn the_sql_reads_names_as_the_reader_does(pool: PgPool) {
    let names = [
        "20261023_100902SysA_x.mp3",
        "2026-10-23_100902_x.mp3",
        "x_20261023_100902.mp3",
        "20261023-100902.mp3",
        "2026102_100902.mp3",
        "2026-1023_100902.mp3",
        "20261023_10090.mp3",
        "20261023_1009021.mp3",
    ];
    // an impossible day: the SQL must not fail on it
    let impossible = "20260230_100902_x.mp3";
    let dir = tempfile::tempdir().unwrap();
    let places = common::seed_places(&pool, dir.path(), dir.path()).await;
    let zone = chrono_tz::America::Chicago;
    let mut conn = pool.acquire().await.unwrap();
    let local = NaiveDate::from_ymd_opt(2026, 10, 23)
        .unwrap()
        .and_hms_opt(10, 9, 2)
        .unwrap();
    let mut read_names = 0;
    for name in names {
        // stored at the reader's time (or at the time the name would have
        // given): a move exactly when the reader reads the name; stored a
        // second later: left exactly when the reader reads a date-time
        let read = scannerpulse::reader::start_time(name);
        let at = zone
            .from_local_datetime(&read.unwrap_or(local))
            .unwrap()
            .with_timezone(&Utc);
        common::insert_call(&pool, places, &format!("at/{name}"), at, 1000, false).await;
        let later = at + chrono::Duration::seconds(1);
        common::insert_call(&pool, places, &format!("off/{name}"), later, 1000, false).await;
        read_names += read.is_some() as i64;
        let p = retime::preview(&mut conn, places.1, zone, None)
            .await
            .unwrap();
        assert_eq!((p.moves, p.left), (read_names, read_names), "{name}");
    }
    drop(conn);

    // stored where the day would roll over to (and with no folder), it is
    // not counted as a move, but its name has a date-time
    common::insert_call(
        &pool,
        places,
        impossible,
        Utc.with_ymd_and_hms(2026, 3, 2, 16, 9, 2).unwrap(),
        1000,
        false,
    )
    .await;
    let mut conn = pool.acquire().await.unwrap();
    let p = retime::preview(&mut conn, places.1, zone, None)
        .await
        .unwrap();
    assert_eq!((p.moves, p.left), (read_names, read_names + 1));
}

#[sqlx::test(migrations = "./migrations")]
async fn the_preview_counts_what_would_move(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let (location, a) = common::seed_places(&pool, dir.path(), dir.path()).await;
    let b: i16 = sqlx::query_scalar(
        "INSERT INTO sources (name, kind, path) VALUES ('other', 'sdrtrunk', $1) RETURNING id",
    )
    .bind(dir.path().to_str().unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    // Chicago is on CDT (UTC-5) on 2031-10-05
    let at = |h, m, s| Utc.with_ymd_and_hms(2031, 10, 5, h, m, s).unwrap();
    let (c1, _) = common::insert_call(
        &pool,
        (location, a),
        "d/20311005_100902_a.mp3",
        at(15, 9, 2),
        18072,
        false,
    )
    .await;
    common::insert_call(
        &pool,
        (location, a),
        "d/20311005_101000_a.mp3",
        at(15, 9, 55),
        5000,
        false,
    )
    .await;
    let (c3, _) = common::insert_call(
        &pool,
        (location, a),
        "d/20311005_110000_a.mp3",
        at(16, 0, 0),
        1000,
        false,
    )
    .await;
    sqlx::query("UPDATE calls SET duration_ms = NULL WHERE id = $1")
        .bind(c3)
        .execute(&pool)
        .await
        .unwrap();
    common::insert_call(
        &pool,
        (location, b),
        "d/20311005_100902_b.mp3",
        at(15, 9, 2),
        3000,
        false,
    )
    .await;

    let mut conn = pool.acquire().await.unwrap();
    let p = retime::preview(&mut conn, a, chrono_tz::America::Chicago, None)
        .await
        .unwrap();
    assert_eq!((p.moves, p.left, p.no_length), (1, 1, 1));
    let day = NaiveDate::from_ymd_opt(2031, 10, 5);
    assert_eq!((p.first_day, p.last_day), (day, day));
    let new =
        Utc.with_ymd_and_hms(2031, 10, 5, 15, 8, 43).unwrap() + chrono::Duration::milliseconds(928);
    assert_eq!(p.sample, vec![(c1, at(15, 9, 2), new)]);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_removed_recorder_is_found(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let (_, source) = common::seed_places(&pool, dir.path(), dir.path()).await;
    sqlx::query("UPDATE sources SET removed_at = now()")
        .execute(&pool)
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    assert_eq!(retime::recorder(&mut conn, "live").await.unwrap(), source);
    assert!(retime::recorder(&mut conn, "nope").await.is_err());
}

async fn chicago(pool: &PgPool) {
    sqlx::query("INSERT INTO settings (key, value) VALUES ('time_zone', '\"America/Chicago\"')")
        .execute(pool)
        .await
        .unwrap();
}

async fn run_jobs(pool: &PgPool) {
    let context = scannerpulse::jobs::Context::new(Default::default());
    while scannerpulse::jobs::step(pool, "host-a", &context)
        .await
        .unwrap()
        .is_some()
    {}
}

async fn job_end(pool: &PgPool, job: i64) -> (String, String) {
    sqlx::query_as("SELECT state, message FROM jobs WHERE id = $1")
        .bind(job)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn started(pool: &PgPool, call: i64) -> chrono::DateTime<Utc> {
    sqlx::query_scalar("SELECT started_at FROM calls WHERE id = $1")
        .bind(call)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn retimed(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM retimed_calls")
        .fetch_one(pool)
        .await
        .unwrap()
}

/// A recorder, Chicago as the site's zone, and a call named `name` stored
/// at `at` with `ms` of length.
async fn seeded(
    pool: &PgPool,
    dir: &std::path::Path,
    name: &str,
    at: chrono::DateTime<Utc>,
    ms: i32,
) -> ((i16, i16), i64) {
    chicago(pool).await;
    let places = common::seed_places(pool, dir, dir).await;
    let (call, _) = common::insert_call(pool, places, name, at, ms, false).await;
    (places, call)
}

#[sqlx::test(migrations = "./migrations")]
async fn a_run_moves_calls_and_everything_that_refers_to_them(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    // 10:09:02 CDT is 15:09:02Z
    let old = Utc.with_ymd_and_hms(2031, 10, 5, 15, 9, 2).unwrap();
    let ((_, source), call) =
        seeded(&pool, dir.path(), "d/20311005_100902_a.mp3", old, 18072).await;
    let new = old - chrono::Duration::milliseconds(18072);
    for sql in [
        "INSERT INTO transcripts (call_id, started_at, text, origin) VALUES ($1, $2, 'hi', 'machine')",
        "INSERT INTO transcript_labels (call_id, started_at, text, source) VALUES ($1, $2, 'hi', 'test')",
        "INSERT INTO transcript_ratings (call_id, started_at, rater, stars, origin) VALUES ($1, $2, 'ann', 4, 'web')",
        "INSERT INTO transcription_queue (call_id, started_at, queued_at, next_try_at, state) \
         VALUES ($1, $2, now(), now(), 'queued')",
    ] {
        sqlx::query(sql)
            .bind(call)
            .bind(old)
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO ingest_files (source_id, rel_path, first_seen, seen_at, state, call_id, call_started_at) \
         VALUES ($1, 'd/20311005_100902_a.mp3', now(), now(), 'done', $2, $3)",
    )
    .bind(source)
    .bind(call)
    .bind(old)
    .execute(&pool)
    .await
    .unwrap();

    let mut conn = pool.acquire().await.unwrap();
    let (job, moves) = retime::start(&mut conn, source, None, true, retime::RETIME_CONFIRM, "ann")
        .await
        .unwrap();
    assert_eq!(moves, 1);
    run_jobs(&pool).await;

    let at: Vec<(String, chrono::DateTime<Utc>)> = sqlx::query_as(
        "SELECT 'calls', started_at FROM calls WHERE id = $1 \
         UNION ALL SELECT 'transcripts', started_at FROM transcripts WHERE call_id = $1 \
         UNION ALL SELECT 'labels', started_at FROM transcript_labels WHERE call_id = $1 \
         UNION ALL SELECT 'ratings', started_at FROM transcript_ratings WHERE call_id = $1 \
         UNION ALL SELECT 'queue', started_at FROM transcription_queue WHERE call_id = $1 \
         UNION ALL SELECT 'ingest', call_started_at FROM ingest_files WHERE call_id = $1",
    )
    .bind(call)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(at.len(), 6, "{at:?}");
    assert!(at.iter().all(|(_, t)| *t == new), "{at:?}");
    let row: (chrono::DateTime<Utc>, chrono::DateTime<Utc>, i64) = sqlx::query_as(
        "SELECT old_started_at, new_started_at, job_id FROM retimed_calls WHERE call_id = $1",
    )
    .bind(call)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row, (old, new, job));
    let (state, message) = job_end(&pool, job).await;
    assert_eq!(state, "done", "{message}");
    assert!(
        message.starts_with("1 calls moved back by their length over 1 days"),
        "{message}"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn already_corrected_calls_stay(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let at = Utc.with_ymd_and_hms(2031, 10, 5, 15, 8, 52).unwrap();
    let ((_, source), _) = seeded(&pool, dir.path(), "d/20311005_100902_a.mp3", at, 10000).await;
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        retime::start(&mut conn, source, None, true, retime::RETIME_CONFIRM, "ann")
            .await
            .is_err()
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn names_end_is_required(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let at = Utc.with_ymd_and_hms(2031, 10, 5, 15, 9, 2).unwrap();
    let ((_, source), _) = seeded(&pool, dir.path(), "d/20311005_100902_a.mp3", at, 10000).await;
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        retime::start(
            &mut conn,
            source,
            None,
            false,
            retime::RETIME_CONFIRM,
            "ann"
        )
        .await
        .is_err()
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn only_the_word_confirms(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let at = Utc.with_ymd_and_hms(2031, 10, 5, 15, 9, 2).unwrap();
    let ((_, source), _) = seeded(&pool, dir.path(), "d/20311005_100902_a.mp3", at, 10000).await;
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        retime::start(&mut conn, source, None, true, "yes", "ann")
            .await
            .is_err()
    );
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(jobs, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_second_run_finds_nothing(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let at = Utc.with_ymd_and_hms(2031, 10, 5, 15, 9, 2).unwrap();
    let ((_, source), call) = seeded(&pool, dir.path(), "d/20311005_100902_a.mp3", at, 10000).await;
    let mut conn = pool.acquire().await.unwrap();
    retime::start(&mut conn, source, None, true, retime::RETIME_CONFIRM, "ann")
        .await
        .unwrap();
    run_jobs(&pool).await;
    assert!(
        retime::start(&mut conn, source, None, true, retime::RETIME_CONFIRM, "ann")
            .await
            .is_err()
    );
    assert_eq!(
        started(&pool, call).await,
        at - chrono::Duration::seconds(10)
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn both_passes_of_the_repeated_hour_move(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    chicago(&pool).await;
    let places = common::seed_places(&pool, dir.path(), dir.path()).await;
    // 01:30 local happens twice on 2031-11-02: CDT (06:30Z), then CST (07:30Z)
    let first = Utc.with_ymd_and_hms(2031, 11, 2, 6, 30, 0).unwrap();
    let second = Utc.with_ymd_and_hms(2031, 11, 2, 7, 30, 0).unwrap();
    let (a, _) = common::insert_call(
        &pool,
        places,
        "d/20311102_013000_a.mp3",
        first,
        10000,
        false,
    )
    .await;
    let (b, _) = common::insert_call(
        &pool,
        places,
        "d/20311102_013000_b.mp3",
        second,
        10000,
        false,
    )
    .await;
    let mut conn = pool.acquire().await.unwrap();
    let (_, moves) = retime::start(
        &mut conn,
        places.1,
        None,
        true,
        retime::RETIME_CONFIRM,
        "ann",
    )
    .await
    .unwrap();
    assert_eq!(moves, 2);
    run_jobs(&pool).await;
    let ten = chrono::Duration::seconds(10);
    assert_eq!(started(&pool, a).await, first - ten);
    assert_eq!(started(&pool, b).await, second - ten);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_run_kept_to_days_moves_only_their_calls(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    chicago(&pool).await;
    let places = common::seed_places(&pool, dir.path(), dir.path()).await;
    // local midnight 2031-10-05 is 05:00Z (CDT); the two inside open and close the day
    let mut calls = Vec::new();
    for (name, at, inside) in [
        ("d/20311004_235950_a.mp3", (10, 5, 4, 59, 50), false),
        ("d/20311005_000005_b.mp3", (10, 5, 5, 0, 5), true),
        ("d/20311005_235955_c.mp3", (10, 6, 4, 59, 55), true),
        ("d/20311006_000010_d.mp3", (10, 6, 5, 0, 10), false),
    ] {
        let at = Utc
            .with_ymd_and_hms(2031, at.0, at.1, at.2, at.3, at.4)
            .unwrap();
        let (call, _) = common::insert_call(&pool, places, name, at, 3000, false).await;
        calls.push((call, at, inside));
    }
    let day = chrono::NaiveDate::from_ymd_opt(2031, 10, 5).unwrap();
    let days = Some((day, day));
    let mut conn = pool.acquire().await.unwrap();
    let zone = chrono_tz::America::Chicago;
    let p = retime::preview(&mut conn, places.1, zone, days)
        .await
        .unwrap();
    assert_eq!(
        (p.moves, p.first_day, p.last_day),
        (2, Some(day), Some(day))
    );
    assert_eq!(p.sample.len(), 2);
    let next = day.succ_opt().unwrap();
    assert!(
        retime::preview(&mut conn, places.1, zone, Some((next, day)))
            .await
            .is_err()
    );

    let (_, moves) = retime::start(
        &mut conn,
        places.1,
        days,
        true,
        retime::RETIME_CONFIRM,
        "ann",
    )
    .await
    .unwrap();
    assert_eq!(moves, 2);
    run_jobs(&pool).await;
    for (call, at, inside) in calls {
        let want = if inside {
            at - chrono::Duration::seconds(3)
        } else {
            at
        };
        assert_eq!(started(&pool, call).await, want, "call {call}");
    }
    assert_eq!(retimed(&pool).await, 2);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_call_moves_into_the_previous_month(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    // partitions are UTC months: 2031-11-01 00:00:05Z is 19:00:05 CDT on 10-31
    let old = Utc.with_ymd_and_hms(2031, 11, 1, 0, 0, 5).unwrap();
    let ((_, source), call) =
        seeded(&pool, dir.path(), "d/20311031_190005_a.mp3", old, 20000).await;
    sqlx::query(
        "INSERT INTO transcripts (call_id, started_at, text, origin) VALUES ($1, $2, 'hi', 'machine')",
    )
    .bind(call)
    .bind(old)
    .execute(&pool)
    .await
    .unwrap();
    scannerpulse::store::ensure_partition(
        &pool,
        Utc.with_ymd_and_hms(2031, 10, 1, 0, 0, 0).unwrap(),
    )
    .await
    .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    retime::start(&mut conn, source, None, true, retime::RETIME_CONFIRM, "ann")
        .await
        .unwrap();
    run_jobs(&pool).await;
    let (at, part, transcript): (chrono::DateTime<Utc>, String, String) = sqlx::query_as(
        "SELECT c.started_at, c.tableoid::regclass::text, t.tableoid::regclass::text \
         FROM calls c JOIN transcripts t ON t.call_id = c.id AND t.started_at = c.started_at \
         WHERE c.id = $1",
    )
    .bind(call)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(at, Utc.with_ymd_and_hms(2031, 10, 31, 23, 59, 45).unwrap());
    assert_eq!(part, "calls_y2031m10");
    assert_eq!(transcript, "transcripts_y2031m10");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_broken_step_changes_nothing(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let old = Utc.with_ymd_and_hms(2031, 10, 5, 15, 9, 2).unwrap();
    let ((_, source), call) =
        seeded(&pool, dir.path(), "d/20311005_100902_a.mp3", old, 10000).await;
    // a table the step does not know refers to the call: its key fails at the check
    sqlx::query(
        "CREATE TABLE retime_probe (call_id bigint, started_at timestamptz, \
         FOREIGN KEY (call_id, started_at) REFERENCES calls (id, started_at) \
         DEFERRABLE INITIALLY IMMEDIATE)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO retime_probe VALUES ($1, $2)")
        .bind(call)
        .bind(old)
        .execute(&pool)
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    let (job, _) = retime::start(&mut conn, source, None, true, retime::RETIME_CONFIRM, "ann")
        .await
        .unwrap();
    run_jobs(&pool).await;
    assert_eq!(started(&pool, call).await, old);
    assert_eq!(retimed(&pool).await, 0);
    let (state, message) = job_end(&pool, job).await;
    assert_eq!(state, "failed", "{message}");
    assert!(message.contains("retime_probe"), "{message}");
}

#[sqlx::test(migrations = "./migrations")]
async fn a_stopped_run_resumes_where_it_was(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    chicago(&pool).await;
    let places = common::seed_places(&pool, dir.path(), dir.path()).await;
    for day in [5, 6, 7] {
        // 10:09:02 CDT
        let at = Utc.with_ymd_and_hms(2031, 10, day, 15, 9, 2).unwrap();
        common::insert_call(
            &pool,
            places,
            &format!("d/203110{day:02}_100902_a.mp3"),
            at,
            5000,
            false,
        )
        .await;
    }
    let mut conn = pool.acquire().await.unwrap();
    let (job, _) = retime::start(
        &mut conn,
        places.1,
        None,
        true,
        retime::RETIME_CONFIRM,
        "ann",
    )
    .await
    .unwrap();
    let context = scannerpulse::jobs::Context::new(Default::default());
    scannerpulse::jobs::step(&pool, "host-a", &context)
        .await
        .unwrap();
    scannerpulse::jobs::stop(&mut conn, job, "ann")
        .await
        .unwrap();
    run_jobs(&pool).await;
    assert_eq!(job_end(&pool, job).await.0, "stopped");
    assert_eq!(retimed(&pool).await, 1);

    let (_, moves) = retime::start(
        &mut conn,
        places.1,
        None,
        true,
        retime::RETIME_CONFIRM,
        "ann",
    )
    .await
    .unwrap();
    assert_eq!(moves, 2);
    run_jobs(&pool).await;
    assert_eq!(retimed(&pool).await, 3);
    let distinct: i64 = sqlx::query_scalar("SELECT count(DISTINCT call_id) FROM retimed_calls")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(distinct, 3);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_move_that_would_collide_is_skipped(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let name = "d/20311031_190005_a.mp3";
    let old = Utc.with_ymd_and_hms(2031, 11, 1, 0, 0, 5).unwrap();
    let ((location, source), call) = seeded(&pool, dir.path(), name, old, 20000).await;
    // the same file of the same location in October, the partition it would move into
    common::insert_call(
        &pool,
        (location, source),
        name,
        Utc.with_ymd_and_hms(2031, 10, 2, 0, 0, 0).unwrap(),
        1000,
        false,
    )
    .await;
    let mut conn = pool.acquire().await.unwrap();
    let (job, _) = retime::start(&mut conn, source, None, true, retime::RETIME_CONFIRM, "ann")
        .await
        .unwrap();
    run_jobs(&pool).await;
    assert_eq!(started(&pool, call).await, old);
    let (state, message) = job_end(&pool, job).await;
    assert_eq!(state, "done", "{message}");
    assert_eq!(
        message,
        "0 calls moved back by their length over 0 days; 1 skipped"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn a_call_the_update_misses_fails_the_day(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let old = Utc.with_ymd_and_hms(2031, 10, 5, 15, 9, 2).unwrap();
    let ((_, source), call) =
        seeded(&pool, dir.path(), "d/20311005_100902_a.mp3", old, 10000).await;
    // a trigger that drops every update of a call: the move changes no row
    sqlx::query(
        "CREATE FUNCTION retime_keep() RETURNS trigger LANGUAGE plpgsql \
         AS $$ BEGIN RETURN NULL; END $$",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER retime_keep BEFORE UPDATE ON calls \
         FOR EACH ROW EXECUTE FUNCTION retime_keep()",
    )
    .execute(&pool)
    .await
    .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    let (job, _) = retime::start(&mut conn, source, None, true, retime::RETIME_CONFIRM, "ann")
        .await
        .unwrap();
    run_jobs(&pool).await;
    assert_eq!(started(&pool, call).await, old);
    assert_eq!(retimed(&pool).await, 0);
    let (state, message) = job_end(&pool, job).await;
    assert_eq!(state, "failed", "{message}");
    assert!(message.contains("1 calls to move, 0 moved"), "{message}");
}

/// Runs a retime over `source` to its end.
async fn run(pool: &PgPool, source: i16) {
    let mut conn = pool.acquire().await.unwrap();
    let (job, _) = retime::start(&mut conn, source, None, true, retime::RETIME_CONFIRM, "ann")
        .await
        .unwrap();
    run_jobs(pool).await;
    assert_eq!(job_end(pool, job).await.0, "done");
}

#[sqlx::test(migrations = "./migrations")]
async fn undo_restores_the_old_times(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let old = Utc.with_ymd_and_hms(2031, 10, 5, 15, 9, 2).unwrap();
    let ((location, source), call) =
        seeded(&pool, dir.path(), "d/20311005_100902_a.mp3", old, 18072).await;
    // a second call a day later: a second step
    let old2 = Utc.with_ymd_and_hms(2031, 10, 6, 15, 9, 2).unwrap();
    let (call2, _) = common::insert_call(
        &pool,
        (location, source),
        "d/20311006_100902_a.mp3",
        old2,
        5000,
        false,
    )
    .await;
    sqlx::query(
        "INSERT INTO transcripts (call_id, started_at, text, origin) VALUES ($1, $2, 'hi', 'machine')",
    )
    .bind(call)
    .bind(old)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO ingest_files (source_id, rel_path, first_seen, seen_at, state, call_id, call_started_at) \
         VALUES ($1, 'd/20311005_100902_a.mp3', now(), now(), 'done', $2, $3)",
    )
    .bind(source)
    .bind(call)
    .bind(old)
    .execute(&pool)
    .await
    .unwrap();
    run(&pool, source).await;
    let new = old - chrono::Duration::milliseconds(18072);
    // written after the run, at the new time
    sqlx::query(
        "INSERT INTO transcript_ratings (call_id, started_at, rater, stars, origin) \
         VALUES ($1, $2, 'ann', 4, 'web')",
    )
    .bind(call)
    .bind(new)
    .execute(&pool)
    .await
    .unwrap();

    let mut conn = pool.acquire().await.unwrap();
    assert!(
        retime::start_undo(&mut conn, source, "yes", "ann")
            .await
            .is_err()
    );
    let (job, total) = retime::start_undo(&mut conn, source, retime::UNDO_CONFIRM, "ann")
        .await
        .unwrap();
    assert_eq!(total, 2);
    run_jobs(&pool).await;

    let at: Vec<(String, chrono::DateTime<Utc>)> = sqlx::query_as(
        "SELECT 'calls', started_at FROM calls WHERE id = $1 \
         UNION ALL SELECT 'transcripts', started_at FROM transcripts WHERE call_id = $1 \
         UNION ALL SELECT 'ratings', started_at FROM transcript_ratings WHERE call_id = $1 \
         UNION ALL SELECT 'ingest', call_started_at FROM ingest_files WHERE call_id = $1",
    )
    .bind(call)
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(at.len(), 4, "{at:?}");
    assert!(at.iter().all(|(_, t)| *t == old), "{at:?}");
    assert_eq!(started(&pool, call2).await, old2);
    assert_eq!(retimed(&pool).await, 0);
    let (state, message) = job_end(&pool, job).await;
    assert_eq!(state, "done", "{message}");
    assert_eq!(
        message,
        "2 calls put back at their old times over 2 days; 0 skipped (gone)"
    );
    let audit: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_log WHERE what LIKE 'started job % (retime_undo)%'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(audit, 1);
}

#[sqlx::test(migrations = "./migrations")]
async fn undo_skips_a_call_that_is_gone(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let old = Utc.with_ymd_and_hms(2031, 10, 5, 15, 9, 2).unwrap();
    let ((_, source), call) =
        seeded(&pool, dir.path(), "d/20311005_100902_a.mp3", old, 10000).await;
    run(&pool, source).await;
    sqlx::query("DELETE FROM calls WHERE id = $1")
        .bind(call)
        .execute(&pool)
        .await
        .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    let (job, _) = retime::start_undo(&mut conn, source, retime::UNDO_CONFIRM, "ann")
        .await
        .unwrap();
    run_jobs(&pool).await;
    assert_eq!(retimed(&pool).await, 0);
    let (state, message) = job_end(&pool, job).await;
    assert_eq!(state, "done", "{message}");
    assert_eq!(
        message,
        "0 calls put back at their old times over 0 days; 1 skipped (gone)"
    );
}

#[sqlx::test(migrations = "./migrations")]
async fn nothing_to_undo_is_refused(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    let at = Utc.with_ymd_and_hms(2031, 10, 5, 15, 9, 2).unwrap();
    let ((_, source), _) = seeded(&pool, dir.path(), "d/20311005_100902_a.mp3", at, 10000).await;
    let mut conn = pool.acquire().await.unwrap();
    assert!(
        retime::start_undo(&mut conn, source, retime::UNDO_CONFIRM, "ann")
            .await
            .is_err()
    );
    let jobs: i64 = sqlx::query_scalar("SELECT count(*) FROM jobs")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(jobs, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn undo_moves_a_call_back_into_its_month(pool: PgPool) {
    let dir = tempfile::tempdir().unwrap();
    // 2031-11-01 00:00:05Z moves to 2031-10-31 23:59:45Z and back
    let old = Utc.with_ymd_and_hms(2031, 11, 1, 0, 0, 5).unwrap();
    let ((_, source), call) =
        seeded(&pool, dir.path(), "d/20311031_190005_a.mp3", old, 20000).await;
    sqlx::query(
        "INSERT INTO transcripts (call_id, started_at, text, origin) VALUES ($1, $2, 'hi', 'machine')",
    )
    .bind(call)
    .bind(old)
    .execute(&pool)
    .await
    .unwrap();
    run(&pool, source).await;
    assert_eq!(
        started(&pool, call).await,
        Utc.with_ymd_and_hms(2031, 10, 31, 23, 59, 45).unwrap()
    );
    let mut conn = pool.acquire().await.unwrap();
    let (job, _) = retime::start_undo(&mut conn, source, retime::UNDO_CONFIRM, "ann")
        .await
        .unwrap();
    run_jobs(&pool).await;
    assert_eq!(job_end(&pool, job).await.0, "done");
    let (at, part, transcript): (chrono::DateTime<Utc>, String, String) = sqlx::query_as(
        "SELECT c.started_at, c.tableoid::regclass::text, t.tableoid::regclass::text \
         FROM calls c JOIN transcripts t ON t.call_id = c.id AND t.started_at = c.started_at \
         WHERE c.id = $1",
    )
    .bind(call)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(at, old);
    assert_eq!(part, "calls_y2031m11");
    assert_eq!(transcript, "transcripts_y2031m11");
    assert_eq!(retimed(&pool).await, 0);
}

#[sqlx::test(migrations = "./migrations")]
async fn a_zone_the_database_does_not_know_is_refused(pool: PgPool) {
    let mut conn = pool.acquire().await.unwrap();
    let known: Vec<String> = sqlx::query_scalar("SELECT name FROM pg_timezone_names")
        .fetch_all(&mut *conn)
        .await
        .unwrap();
    // a name chrono-tz parses that this server's tzdata lacks (a legacy link
    // on a Debian 13 server without tzdata-legacy)
    let Some(zone) = chrono_tz::TZ_VARIANTS
        .iter()
        .copied()
        .find(|z| !known.iter().any(|k| k == z.name()))
    else {
        // every name is known here: the check still passes known zones
        retime::check_zone(&mut conn, chrono_tz::America::Chicago)
            .await
            .unwrap();
        eprintln!("no chrono-tz zone is unknown to this Postgres; refusal not exercised");
        return;
    };
    let message = format!(
        "the database does not know the time zone {}; set time_zone to its canonical name (such as America/Chicago) and try again",
        zone.name()
    );
    let error = retime::check_zone(&mut conn, zone).await.unwrap_err();
    assert_eq!(error.to_string(), message);
    let error = retime::preview(&mut conn, 1, zone, None).await.unwrap_err();
    assert_eq!(error.to_string(), message);
}
