//! Re-times calls whose recorder named its files with the call's end time:
//! they were stored at the file name's time, which is the call's end.

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use sqlx::PgConnection;

use crate::recorders::{NOT_IMPORT, Refused};

/// SQL: the local time the file name of the call `c` begins with, NULL when
/// it has none. Reads names as `reader::start_time` does; the ranges in the
/// pattern keep `::date` and `::time` from failing on what the reader
/// refuses (shortcut: a day such as 02-30 still fails, as no name has one).
pub const NAME_TIME_SQL: &str = "(SELECT replace(m[1], '-', '')::date \
     + (m[2] || ':' || m[3] || ':' || m[4])::time \
     FROM (SELECT regexp_match(regexp_replace(c.rel_path, '^.*/', ''), \
       '^([0-9]{4}-(?:0[1-9]|1[0-2])-(?:0[1-9]|[12][0-9]|3[01])|[0-9]{4}(?:0[1-9]|1[0-2])(?:0[1-9]|[12][0-9]|3[01]))_([01][0-9]|2[0-3])([0-5][0-9])([0-5][0-9])') AS m) n)";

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

/// The calls of `source` that match, `named` being their name time.
const MATCHED: &str = "FROM (SELECT c.id, c.started_at, c.duration_ms, \
     (NAME) AS named FROM calls c WHERE c.source_id = $1) k";

fn matched() -> String {
    MATCHED.replace("NAME", NAME_TIME_SQL)
}

pub async fn preview(
    conn: &mut PgConnection,
    source: i16,
    zone: Tz,
) -> sqlx::Result<RetimePreview> {
    let at_name = "k.started_at = k.named AT TIME ZONE $2";
    let (moves, left, no_length, first_day, last_day): (
        i64,
        i64,
        i64,
        Option<NaiveDate>,
        Option<NaiveDate>,
    ) = sqlx::query_as(&format!(
        "SELECT count(*) FILTER (WHERE k.duration_ms > 0 AND {at_name}), \
                count(*) FILTER (WHERE k.duration_ms > 0 AND k.named IS NOT NULL AND NOT ({at_name})), \
                count(*) FILTER (WHERE coalesce(k.duration_ms, 0) <= 0 AND {at_name}), \
                min(k.named::date) FILTER (WHERE k.duration_ms > 0 AND {at_name}), \
                max(k.named::date) FILTER (WHERE k.duration_ms > 0 AND {at_name}) {}",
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
