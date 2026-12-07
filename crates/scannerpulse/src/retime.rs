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

pub async fn preview(
    conn: &mut PgConnection,
    source: i16,
    zone: Tz,
) -> sqlx::Result<RetimePreview> {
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
    let job = crate::jobs::create(
        &mut *conn,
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
        .execute(&mut *conn)
        .await?;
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

/// Moves one local day's matches back by their length. The whole day is
/// one savepoint: a broken key or a dangling `ingest_files` row rolls it
/// back and fails the job, so a failure changes nothing.
pub(crate) async fn step(conn: &mut PgConnection, job: &Job) -> sqlx::Result<Outcome> {
    let source = job.params.get("source").and_then(|v| v.as_i64());
    let zone = job
        .params
        .get("zone")
        .and_then(|v| v.as_str())
        .and_then(|z| z.parse::<Tz>().ok());
    let (Some(source), Some(zone), Ok(mut work)) = (
        source,
        zone,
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
    let Some(next) = day.succ_opt() else {
        return Ok(Outcome::Failed(format!("{day} is the last day there is")));
    };
    let bounds = crate::backfill::start_of(day, zone)
        .and_then(|from| Ok((from, crate::backfill::start_of(next, zone)?)));
    let (from, until) = match bounds {
        Ok(bounds) => bounds,
        Err(why) => return Ok(Outcome::Failed(why)),
    };

    use sqlx::Connection;
    let mut tx = conn.begin().await?;
    match move_day(&mut tx, source as i16, zone, from, until, job.id).await {
        Ok(Ok((moved, skipped))) => {
            tx.commit().await?;
            if moved > 0 {
                work.days += 1;
            }
            work.moved += moved;
            work.skipped += skipped;
        }
        Ok(Err(why)) => {
            tx.rollback().await?;
            return Ok(Outcome::Failed(format!(
                "{day}: {why}; nothing of that day was moved"
            )));
        }
        // a broken key or a row with no partition: no retry would fix it
        Err(sqlx::Error::Database(error))
            if error.code().is_some_and(|code| code.starts_with("23")) =>
        {
            tx.rollback().await?;
            return Ok(Outcome::Failed(format!(
                "{day}: {error}; nothing of that day was moved"
            )));
        }
        Err(error) => return Err(error),
    }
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
    let Some(earliest) = news.iter().min() else {
        return Ok(Ok((0, skipped)));
    };
    crate::store::ensure_partition(&mut *conn, *earliest).await?;
    sqlx::query("SET CONSTRAINTS ALL DEFERRED")
        .execute(&mut *conn)
        .await?;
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
    for table in REFERRERS {
        sqlx::query(&format!(
            "UPDATE {table} t SET started_at = m.new FROM {MOVES} \
             WHERE t.call_id = m.id AND t.started_at = m.old"
        ))
        .bind(&ids)
        .bind(&olds)
        .bind(&news)
        .execute(&mut *conn)
        .await?;
    }
    sqlx::query(&format!(
        "UPDATE ingest_files f SET call_started_at = m.new FROM {MOVES} \
         WHERE f.call_id = m.id AND f.call_started_at = m.old"
    ))
    .bind(&ids)
    .bind(&olds)
    .bind(&news)
    .execute(&mut *conn)
    .await?;
    sqlx::query(&format!(
        "UPDATE calls c SET started_at = m.new FROM {MOVES} \
         WHERE c.id = m.id AND c.started_at = m.old AND c.started_at >= $4 AND c.started_at < $5"
    ))
    .bind(&ids)
    .bind(&olds)
    .bind(&news)
    .bind(from)
    .bind(until)
    .execute(&mut *conn)
    .await?;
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
    .bind(&ids)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(row) = dangling {
        return Ok(Err(format!(
            "ingest_files row {row} would point at no call"
        )));
    }
    Ok(Ok((ids.len() as i64, skipped)))
}

/// Undoes a run: built by the next task.
pub(crate) async fn undo_step(_conn: &mut PgConnection, _job: &Job) -> sqlx::Result<Outcome> {
    Ok(Outcome::Failed("undo is not built yet".into()))
}
