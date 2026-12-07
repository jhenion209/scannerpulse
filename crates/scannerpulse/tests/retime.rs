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
    ];
    // an impossible day: the SQL must not fail on it
    let impossible = "20260230_100902_x.mp3";
    for name in names.into_iter().chain([impossible]) {
        let got: Option<String> = sqlx::query_scalar(&format!(
            "SELECT {} FROM (SELECT 'dir/' || $1 AS rel_path) c",
            retime::NAME_DIGITS_SQL
        ))
        .bind(name)
        .fetch_one(&pool)
        .await
        .unwrap();
        if name != impossible {
            let want = scannerpulse::reader::start_time(name)
                .map(|t| t.format("%Y%m%d%H%M%S").to_string());
            assert_eq!(got, want, "{name}");
        }
    }

    // stored where the day would roll over to, it is not counted as a move
    let dir = tempfile::tempdir().unwrap();
    let places = common::seed_places(&pool, dir.path(), dir.path()).await;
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
    let p = retime::preview(&mut conn, places.1, chrono_tz::America::Chicago)
        .await
        .unwrap();
    assert_eq!(p.moves, 0);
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
    let p = retime::preview(&mut conn, a, chrono_tz::America::Chicago)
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
