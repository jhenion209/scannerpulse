//! Re-times calls whose recorder named its files with the call's end time:
//! they were stored at the file name's time, which is the call's end.

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;

use crate::jobs::{Job, JobError, Kind, Outcome};
use crate::recorders::{NOT_IMPORT, Refused};

/// SQL: the 14 digits `YYYYMMDDHHMMSS` the file name of the call `c` begins
/// with (the date's dashes removed), NULL when it has no date-time. Text, so
/// no name can make it fail; a name with an impossible day never matches.
pub const NAME_DIGITS_SQL: &str = "(SELECT replace(m[1], '-', '') || m[2] \
     FROM (SELECT regexp_match(regexp_replace(c.rel_path, '^.*/', ''), \
       '^([0-9]{4}-[0-9]{2}-[0-9]{2}|[0-9]{8})_([0-9]{6})') AS m) n)";

/// The id of the recorder named `name`, removed or not (not an import).
pub async fn recorder(conn: &mut PgConnection, name: &str) -> Result<i16, Refused> {
    sqlx::query_scalar(&format!(
        "SELECT id FROM sources s WHERE name = $1 AND {NOT_IMPORT}"
    ))
    .bind(name)
    .fetch_optional(&mut *conn)
    .await?
    .ok_or_else(|| Refused::NoSuch(format!("there is no recorder named {name}")))
}

/// What a run would do to one recorder's calls.
#[derive(Debug, Clone, PartialEq)]
pub struct RetimePreview {
    /// Calls stored at their name's time, with a length: they would move.
    pub moves: i64,
    /// Calls with a length and a name time that are stored elsewhere.
    pub left: i64,
    /// Calls stored at their name's time but without a length.
    pub no_length: i64,
    pub first_day: Option<NaiveDate>,
    pub last_day: Option<NaiveDate>,
    /// Up to five `(call id, old start, new start)`, oldest first.
    pub sample: Vec<(i64, DateTime<Utc>, DateTime<Utc>)>,
}

/// SQL: the call `k` is stored at its name's time in the zone `$2`. Whole
/// seconds only: end-named calls were stored without a fraction.
const AT_NAME: &str =
    "to_char(k.started_at AT TIME ZONE $2, 'YYYYMMDDHH24MISS.US') = k.digits || '.000000'";

/// The calls of `source` that match, `digits` being their name digits.
const MATCHED: &str = "FROM (SELECT c.id, c.started_at, c.duration_ms, \
     (NAME) AS digits FROM calls c WHERE c.source_id = $1) k";

fn matched() -> String {
    MATCHED.replace("NAME", NAME_DIGITS_SQL)
}

/// Refuses a zone the database does not know: chrono-tz accepts legacy
/// names (`US/Central`) that a Postgres without them rejects mid-query.
pub async fn check_zone(conn: &mut PgConnection, zone: Tz) -> Result<(), JobError> {
    let known: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_timezone_names WHERE name = $1)")
            .bind(zone.name())
            .fetch_one(&mut *conn)
            .await?;
    if known {
        return Ok(());
    }
    Err(JobError::Refused(format!(
        "the database does not know the time zone {}; set time_zone to its canonical name (such as America/Chicago) and try again",
        zone.name()
    )))
}

pub async fn preview(
    conn: &mut PgConnection,
    source: i16,
    zone: Tz,
) -> Result<RetimePreview, JobError> {
    check_zone(&mut *conn, zone).await?;
    let at_name = AT_NAME;
    let (moves, left, no_length, first_day, last_day): (
        i64,
        i64,
        i64,
        Option<NaiveDate>,
        Option<NaiveDate>,
    ) = sqlx::query_as(&format!(
        "SELECT count(*) FILTER (WHERE k.duration_ms > 0 AND {at_name}), \
                count(*) FILTER (WHERE k.duration_ms > 0 AND k.digits IS NOT NULL AND NOT ({at_name})), \
                count(*) FILTER (WHERE coalesce(k.duration_ms, 0) <= 0 AND {at_name}), \
                min((k.started_at AT TIME ZONE $2)::date) FILTER (WHERE k.duration_ms > 0 AND {at_name}), \
                max((k.started_at AT TIME ZONE $2)::date) FILTER (WHERE k.duration_ms > 0 AND {at_name}) {}",
        matched()
    ))
    .bind(source)
    .bind(zone.name())
    .fetch_one(&mut *conn)
    .await?;
    let sample = sqlx::query_as(&format!(
        "SELECT k.id, k.started_at, k.started_at - k.duration_ms * interval '1 millisecond' {} \
         WHERE k.duration_ms > 0 AND {at_name} ORDER BY k.started_at, k.id LIMIT 5",
        matched()
    ))
    .bind(source)
    .bind(zone.name())
    .fetch_all(&mut *conn)
    .await?;
    Ok(RetimePreview {
        moves,
        left,
        no_length,
        first_day,
        last_day,
        sample,
    })
}

/// The word that starts a run.
pub const RETIME_CONFIRM: &str = "retime";

/// Adds a job that moves `source`'s calls stored at their name's time back
/// by their length, once the owner states that its names gave end times and
/// types [`RETIME_CONFIRM`]. Returns its id and the number of calls.
pub async fn start(
    conn: &mut PgConnection,
    source: i16,
    names_end: bool,
    confirm: &str,
    started_by: &str,
) -> Result<(i64, i64), JobError> {
    if !names_end {
        return Err(JobError::Refused(
            "say that this recorder's file names gave the calls' end times".into(),
        ));
    }
    if confirm != RETIME_CONFIRM {
        return Err(JobError::Refused(format!(
            "type {RETIME_CONFIRM} to confirm"
        )));
    }
    let zone = crate::settings::load(&mut *conn)
        .await
        .map_err(crate::jobs::from_settings)?
        .time_zone;
    let preview = preview(conn, source, zone).await?;
    let (Some(first), Some(last)) = (preview.first_day, preview.last_day) else {
        return Err(JobError::Refused(
            "no call of this recorder is stored at its file name's time".into(),
        ));
    };
    // the job and its state in one commit: no runner sees it without state
    use sqlx::Connection;
    let mut tx = conn.begin().await?;
    let job = crate::jobs::create(
        &mut *tx,
        Kind::Retime,
        &serde_json::json!({"source": source, "zone": zone.name()}),
        Some(preview.moves),
        started_by,
    )
    .await?;
    let work = RetimeWork {
        next_day: first,
        last_day: last,
        ..RetimeWork::default()
    };
    sqlx::query("UPDATE jobs SET work = $2 WHERE id = $1")
        .bind(job)
        .bind(serde_json::to_value(&work).expect("plain data"))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    crate::audit::record(
        &mut *conn,
        started_by,
        None,
        &format!(
            "started job {job} (retime): recorder {source}, {} calls from {first} to {last}",
            preview.moves
        ),
    )
    .await;
    Ok((job, preview.moves))
}

/// A run's state between steps: the local day it takes next, the last day
/// that had a match when it started, and its counts.
#[derive(Debug, Default, Serialize, Deserialize)]
struct RetimeWork {
    next_day: NaiveDate,
    last_day: NaiveDate,
    /// Days that had calls to move.
    days: i64,
    moved: i64,
    skipped: i64,
}

impl RetimeWork {
    fn summary(&self) -> String {
        format!(
            "{} calls moved back by their length over {} days; {} skipped",
            self.moved, self.days, self.skipped
        )
    }
}

/// The tables whose rows key on a call's `(call_id, started_at)`.
const REFERRERS: [&str; 6] = [
    "transcripts",
    "transcript_labels",
    "transcription_queue",
    "eval_calls",
    "mapped_calls",
    "transcript_ratings",
];

/// SQL: the moves of a step, `$1` ids, `$2` old and `$3` new starts.
const MOVES: &str = "unnest($1::bigint[], $2::timestamptz[], $3::timestamptz[]) m(id, old, new)";

/// The recorder and zone of a retime or undo job.
fn params(job: &Job) -> Option<(i16, Tz)> {
    let source = job.params.get("source")?.as_i64()?;
    let zone = job.params.get("zone")?.as_str()?.parse::<Tz>().ok()?;
    Some((source as i16, zone))
}

/// The instants `[from, until)` of the local day `day` in `zone`, and the
/// day after it.
fn day_bounds(
    day: NaiveDate,
    zone: Tz,
) -> Result<(DateTime<Utc>, DateTime<Utc>, NaiveDate), String> {
    let next = day
        .succ_opt()
        .ok_or_else(|| format!("{day} is the last day there is"))?;
    let from = crate::backfill::start_of(day, zone)?;
    let until = crate::backfill::start_of(next, zone)?;
    Ok((from, until, next))
}

/// Ends the savepoint `tx` of the day `day`: commits it when `result` is a
/// success; rolls it back and gives the job's failure when the day was
/// refused or broke a key (no retry would fix either).
async fn settle<T>(
    tx: sqlx::Transaction<'_, sqlx::Postgres>,
    day: NaiveDate,
    result: sqlx::Result<Result<T, String>>,
) -> sqlx::Result<Result<T, Outcome>> {
    let why = match result {
        Ok(Ok(value)) => {
            tx.commit().await?;
            return Ok(Ok(value));
        }
        Ok(Err(why)) => why,
        // a broken key or a row with no partition
        Err(sqlx::Error::Database(error))
            if error.code().is_some_and(|code| code.starts_with("23")) =>
        {
            error.to_string()
        }
        Err(error) => return Err(error),
    };
    tx.rollback().await?;
    Ok(Err(Outcome::Failed(format!(
        "{day}: {why}; nothing of that day was moved"
    ))))
}

/// Moves one local day's matches back by their length. The whole day is
/// one savepoint: a broken key or a dangling `ingest_files` row rolls it
/// back and fails the job, so a failure changes nothing.
pub(crate) async fn step(conn: &mut PgConnection, job: &Job) -> sqlx::Result<Outcome> {
    let (Some((source, zone)), Ok(mut work)) = (
        params(job),
        serde_json::from_value::<RetimeWork>(job.work.clone()),
    ) else {
        return Ok(Outcome::Failed(format!(
            "the job's parameters are not a retime's: {} {}",
            job.params, job.work
        )));
    };
    if work.next_day > work.last_day {
        return Ok(Outcome::Done(work.moved, work.summary()));
    }
    let day = work.next_day;
    let (from, until, next) = match day_bounds(day, zone) {
        Ok(bounds) => bounds,
        Err(why) => return Ok(Outcome::Failed(why)),
    };

    use sqlx::Connection;
    let mut tx = conn.begin().await?;
    let result = move_day(&mut tx, source, zone, from, until, job.id).await;
    let (moved, skipped) = match settle(tx, day, result).await? {
        Ok(counts) => counts,
        Err(failed) => return Ok(failed),
    };
    if moved > 0 {
        work.days += 1;
    }
    work.moved += moved;
    work.skipped += skipped;
    work.next_day = next;
    if next > work.last_day {
        return Ok(Outcome::Done(work.moved, work.summary()));
    }
    Ok(Outcome::More {
        done: work.moved,
        total: job.total,
        message: format!("{day} done; {}", work.summary()),
        work: serde_json::to_value(&work).expect("plain data"),
    })
}

/// Moves the matches stored in `[from, until)`. Returns the calls moved and
/// skipped, or why the day must not be moved.
async fn move_day(
    conn: &mut PgConnection,
    source: i16,
    zone: Tz,
    from: DateTime<Utc>,
    until: DateTime<Utc>,
    job: i64,
) -> sqlx::Result<Result<(i64, i64), String>> {
    // a call would collide when another call has its file in the location
    // in the (UTC month) partition it moves into
    let rows: Vec<(i64, DateTime<Utc>, DateTime<Utc>, bool)> = sqlx::query_as(&format!(
        "SELECT k.id, k.started_at, k.new, EXISTS (SELECT 1 FROM calls o \
           WHERE o.location_id = k.location_id AND o.rel_path = k.rel_path AND o.id <> k.id \
             AND o.started_at >= date_trunc('month', k.new, 'UTC') \
             AND o.started_at < date_trunc('month', k.new, 'UTC') + interval '1 month') \
         FROM (SELECT c.id, c.started_at, c.duration_ms, c.location_id, c.rel_path, \
                 c.started_at - c.duration_ms * interval '1 millisecond' AS new, \
                 ({NAME_DIGITS_SQL}) AS digits \
               FROM calls c WHERE c.source_id = $1 AND c.started_at >= $3 AND c.started_at < $4) k \
         WHERE k.duration_ms > 0 AND {AT_NAME}"
    ))
    .bind(source)
    .bind(zone.name())
    .bind(from)
    .bind(until)
    .fetch_all(&mut *conn)
    .await?;
    let skipped = rows.iter().filter(|r| r.3).count() as i64;
    let (mut ids, mut olds, mut news) = (vec![], vec![], vec![]);
    for (id, old, new, _) in rows.into_iter().filter(|r| !r.3) {
        ids.push(id);
        olds.push(old);
        news.push(new);
    }
    if ids.is_empty() {
        return Ok(Ok((0, skipped)));
    }
    sqlx::query(&format!(
        "INSERT INTO retimed_calls (call_id, source_id, old_started_at, new_started_at, job_id) \
         SELECT m.id, $4, m.old, m.new, $5 FROM {MOVES}"
    ))
    .bind(&ids)
    .bind(&olds)
    .bind(&news)
    .bind(source)
    .bind(job)
    .execute(&mut *conn)
    .await?;
    Ok(move_calls(conn, &ids, &olds, &news, from, until)
        .await?
        .map(|()| (ids.len() as i64, skipped)))
}

/// Moves the calls `ids` from `olds` (all in `[from, until)`) to `news`,
/// with every row that refers to them. Returns why not when a call was not
/// where it should be or an `ingest_files` row would dangle; a broken key
/// comes back as the database's error. The caller rolls back either.
async fn move_calls(
    conn: &mut PgConnection,
    ids: &[i64],
    olds: &[DateTime<Utc>],
    news: &[DateTime<Utc>],
    from: DateTime<Utc>,
    until: DateTime<Utc>,
) -> sqlx::Result<Result<(), String>> {
    let (Some(earliest), Some(latest)) = (news.iter().min(), news.iter().max()) else {
        return Ok(Ok(()));
    };
    crate::store::ensure_partition(&mut *conn, *earliest).await?;
    crate::store::ensure_partition(&mut *conn, *latest).await?;
    sqlx::query("SET CONSTRAINTS ALL DEFERRED")
        .execute(&mut *conn)
        .await?;
    for table in REFERRERS {
        // the range lets Postgres skip the months of partitioned transcripts
        sqlx::query(&format!(
            "UPDATE {table} t SET started_at = m.new FROM {MOVES} \
             WHERE t.call_id = m.id AND t.started_at = m.old \
               AND t.started_at >= $4 AND t.started_at < $5"
        ))
        .bind(ids)
        .bind(olds)
        .bind(news)
        .bind(from)
        .bind(until)
        .execute(&mut *conn)
        .await?;
    }
    sqlx::query(&format!(
        "UPDATE ingest_files f SET call_started_at = m.new FROM {MOVES} \
         WHERE f.call_id = m.id AND f.call_started_at = m.old"
    ))
    .bind(ids)
    .bind(olds)
    .bind(news)
    .execute(&mut *conn)
    .await?;
    let moved = sqlx::query(&format!(
        "UPDATE calls c SET started_at = m.new FROM {MOVES} \
         WHERE c.id = m.id AND c.started_at = m.old AND c.started_at >= $4 AND c.started_at < $5"
    ))
    .bind(ids)
    .bind(olds)
    .bind(news)
    .bind(from)
    .bind(until)
    .execute(&mut *conn)
    .await?
    .rows_affected();
    if moved != ids.len() as u64 {
        return Ok(Err(format!("{} calls to move, {moved} moved", ids.len())));
    }
    // the keys are checked here, not at the job's commit, so a broken one
    // fails this day alone
    sqlx::query("SET CONSTRAINTS ALL IMMEDIATE")
        .execute(&mut *conn)
        .await?;
    // ingest_files has no key on the call: check it by hand
    let dangling: Option<i64> = sqlx::query_scalar(
        "SELECT f.id FROM ingest_files f WHERE f.call_id = ANY($1) AND f.call_started_at IS NOT NULL \
           AND NOT EXISTS (SELECT 1 FROM calls c WHERE c.id = f.call_id AND c.started_at = f.call_started_at) \
         LIMIT 1",
    )
    .bind(ids)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(row) = dangling {
        return Ok(Err(format!(
            "ingest_files row {row} would point at no call"
        )));
    }
    Ok(Ok(()))
}

/// How many moves a retime logged for `source`.
pub async fn undo_count(conn: &mut PgConnection, source: i16) -> sqlx::Result<i64> {
    sqlx::query_scalar("SELECT count(*) FROM retimed_calls WHERE source_id = $1")
        .bind(source)
        .fetch_one(&mut *conn)
        .await
}

/// The word that starts an undo.
pub const UNDO_CONFIRM: &str = "undo";

/// Adds a job that puts every call of `source` a retime moved back where it
/// was, once the owner types [`UNDO_CONFIRM`]. Returns its id and the
/// number of moves on record.
pub async fn start_undo(
    conn: &mut PgConnection,
    source: i16,
    confirm: &str,
    started_by: &str,
) -> Result<(i64, i64), JobError> {
    if confirm != UNDO_CONFIRM {
        return Err(JobError::Refused(format!("type {UNDO_CONFIRM} to confirm")));
    }
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM retimed_calls WHERE source_id = $1")
        .bind(source)
        .fetch_one(&mut *conn)
        .await?;
    if total == 0 {
        return Err(JobError::Refused(
            "no call of this recorder was moved by a retime".into(),
        ));
    }
    let zone = crate::settings::load(&mut *conn)
        .await
        .map_err(crate::jobs::from_settings)?
        .time_zone;
    check_zone(&mut *conn, zone).await?;
    let job = crate::jobs::create(
        &mut *conn,
        Kind::RetimeUndo,
        &serde_json::json!({"source": source, "zone": zone.name()}),
        Some(total),
        started_by,
    )
    .await?;
    crate::audit::record(
        &mut *conn,
        started_by,
        None,
        &format!("started job {job} (retime_undo): recorder {source}, {total} calls"),
    )
    .await;
    Ok((job, total))
}

/// An undo's counts between steps.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct UndoWork {
    /// Days that had calls to put back.
    days: i64,
    moved: i64,
    /// Calls no longer at their new time.
    skipped: i64,
}

impl UndoWork {
    fn summary(&self) -> String {
        format!(
            "{} calls put back at their old times over {} days; {} skipped (gone)",
            self.moved, self.days, self.skipped
        )
    }
}

/// Puts back one local day (by new time) of the newest run on record for
/// the recorder, in one savepoint as a run's day is. Done when the recorder
/// has no `retimed_calls` left.
pub(crate) async fn undo_step(conn: &mut PgConnection, job: &Job) -> sqlx::Result<Outcome> {
    let (Some((source, zone)), Ok(mut work)) = (
        params(job),
        serde_json::from_value::<UndoWork>(job.work.clone()),
    ) else {
        return Ok(Outcome::Failed(format!(
            "the job's parameters are not a retime undo's: {} {}",
            job.params, job.work
        )));
    };
    let latest: Option<(i64, NaiveDate)> = sqlx::query_as(
        "SELECT job_id, max((new_started_at AT TIME ZONE $2)::date) FROM retimed_calls \
         WHERE source_id = $1 \
           AND job_id = (SELECT max(job_id) FROM retimed_calls WHERE source_id = $1) \
         GROUP BY job_id",
    )
    .bind(source)
    .bind(zone.name())
    .fetch_optional(&mut *conn)
    .await?;
    let Some((run, day)) = latest else {
        return Ok(Outcome::Done(work.moved + work.skipped, work.summary()));
    };
    let (from, until, _) = match day_bounds(day, zone) {
        Ok(bounds) => bounds,
        Err(why) => return Ok(Outcome::Failed(why)),
    };

    use sqlx::Connection;
    let mut tx = conn.begin().await?;
    let result = undo_day(&mut tx, source, run, from, until).await;
    let (moved, skipped) = match settle(tx, day, result).await? {
        Ok(counts) => counts,
        Err(failed) => return Ok(failed),
    };
    if moved > 0 {
        work.days += 1;
    }
    work.moved += moved;
    work.skipped += skipped;
    Ok(Outcome::More {
        done: work.moved + work.skipped,
        total: job.total,
        message: format!("{day} of job {run} done; {}", work.summary()),
        work: serde_json::to_value(&work).expect("plain data"),
    })
}

/// Puts back the calls run `run` moved to `[from, until)` and deletes their
/// `retimed_calls` rows, those of calls no longer at their new time too.
/// Returns the calls put back and skipped, or why the day must not be.
async fn undo_day(
    conn: &mut PgConnection,
    source: i16,
    run: i64,
    from: DateTime<Utc>,
    until: DateTime<Utc>,
) -> sqlx::Result<Result<(i64, i64), String>> {
    let rows: Vec<(i64, DateTime<Utc>, DateTime<Utc>, bool)> = sqlx::query_as(
        "SELECT r.call_id, r.new_started_at, r.old_started_at, EXISTS (SELECT 1 FROM calls c \
           WHERE c.id = r.call_id AND c.started_at = r.new_started_at) \
         FROM retimed_calls r WHERE r.source_id = $1 AND r.job_id = $2 \
           AND r.new_started_at >= $3 AND r.new_started_at < $4",
    )
    .bind(source)
    .bind(run)
    .bind(from)
    .bind(until)
    .fetch_all(&mut *conn)
    .await?;
    let ids: Vec<i64> = rows.iter().map(|r| r.0).collect();
    let at: Vec<DateTime<Utc>> = rows.iter().map(|r| r.1).collect();
    sqlx::query(
        "DELETE FROM retimed_calls r USING unnest($1::bigint[], $2::timestamptz[]) d(id, at) \
         WHERE r.call_id = d.id AND r.new_started_at = d.at",
    )
    .bind(&ids)
    .bind(&at)
    .execute(&mut *conn)
    .await?;
    let skipped = rows.iter().filter(|r| !r.3).count() as i64;
    let (mut ids, mut news, mut olds) = (vec![], vec![], vec![]);
    for (id, new, old, _) in rows.into_iter().filter(|r| r.3) {
        ids.push(id);
        news.push(new);
        olds.push(old);
    }
    // from the new time back to the old: the run's move in reverse
    Ok(move_calls(conn, &ids, &news, &olds, from, until)
        .await?
        .map(|()| (ids.len() as i64, skipped)))
}
