//! Re-times calls whose recorder named its files with the call's end time:
//! they were stored at the file name's time, which is the call's end.

use chrono::{DateTime, NaiveDate, Utc};
use chrono_tz::Tz;
use sqlx::PgConnection;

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
    // whole seconds only: end-named calls were stored without a fraction
    let at_name =
        "to_char(k.started_at AT TIME ZONE $2, 'YYYYMMDDHH24MISS.US') = k.digits || '.000000'";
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
