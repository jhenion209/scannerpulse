mod common;

use chrono::{TimeZone, Utc};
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
