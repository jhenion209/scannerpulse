//! `POST /api/export/timeline`: talkgroups laid out on the clock, as a zip of
//! hour files. Experimental.

use std::path::PathBuf;

use axum::Json;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use chrono::{DateTime, Duration, Utc};
use chrono_tz::Tz;
use serde::Deserialize;

use super::audio::{ExportPart, attachment, export_name, time_zone};
use super::calls::ListParams;
use super::{ApiError, AppState};
use crate::mka::{self, MkaTrack};
use crate::timeline::{self, Call, Hour};
use crate::zipfile;

/// The most talkgroup-hours one export covers.
const MAX_TALKGROUP_HOURS: usize = 24;
/// How long before `from` a call may start and still reach into the range.
const LOOKBACK_MINUTES: i64 = 10;

/// What a timeline covers: the filter's talkgroups and range, and how the
/// files are split.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct TimelineAsk {
    #[serde(flatten)]
    pub filter: ListParams,
    /// `separate` (the default) or `combined`.
    pub mode: Option<String>,
}

#[derive(Debug, sqlx::FromRow)]
struct Group {
    id: i32,
    system: String,
    number: i64,
    name: String,
}

#[derive(Debug, sqlx::FromRow)]
struct Placed {
    started_at: DateTime<Utc>,
    root: String,
    rel_path: String,
}

/// Just enough of a talkgroup for the zip's own name.
struct Named<'a>(&'a Group, DateTime<Utc>);

impl ExportPart for Named<'_> {
    fn started_at(&self) -> DateTime<Utc> {
        self.1
    }
    fn talkgroup(&self) -> Option<i64> {
        Some(self.0.number)
    }
    fn system(&self) -> Option<&str> {
        Some(&self.0.system)
    }
}

/// `[A-Za-z0-9._-]` as it is, anything else as `-`.
fn safe(text: &str) -> String {
    text.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

/// `20310301_120000_130000`, with the UTC offset after the start when the
/// local hour occurs twice.
fn hour_stem(hour: &Hour, zone: Tz) -> String {
    let start = hour.start.with_timezone(&zone);
    let offset = if hour.repeated {
        start.format("%z").to_string()
    } else {
        String::new()
    };
    format!(
        "{}{offset}_{}",
        start.format("%Y%m%d_%H%M%S"),
        hour.end.with_timezone(&zone).format("%H%M%S")
    )
}

/// `POST /api/export/timeline`: each chosen talkgroup's calls at their start
/// times, with silence between, cut into clock hours; at most 24
/// talkgroup-hours. `X-Export-Missing`, `X-Export-Skipped` and
/// `X-Export-Overlaps` sum what [`timeline::Track`] counts.
pub async fn export(
    State(state): State<AppState>,
    Json(ask): Json<TimelineAsk>,
) -> Result<Response, ApiError> {
    let permit = state.exports.clone().try_acquire_owned().map_err(|_| {
        ApiError::Limit(
            StatusCode::TOO_MANY_REQUESTS,
            "two exports are running; try again shortly".into(),
        )
    })?;
    let combined = match ask.mode.as_deref() {
        None | Some("separate") => false,
        Some("combined") => true,
        Some(_) => return Err(ApiError::BadRequest("mode is separate or combined".into())),
    };
    let filter = super::calls::filter(&ask.filter)?;
    let mut ids: Vec<i32> = Vec::new();
    for id in &filter.talkgroups {
        if !ids.contains(id) {
            ids.push(*id);
        }
    }
    if ids.is_empty() {
        return Err(ApiError::BadRequest("choose at least one talkgroup".into()));
    }
    let (Some(from), Some(until)) = (filter.from, filter.until) else {
        return Err(ApiError::BadRequest("from and until are required".into()));
    };
    if until <= from {
        return Err(ApiError::BadRequest("until must be after from".into()));
    }
    if filter.text.is_some() {
        return Err(ApiError::BadRequest(
            "clear the search text: a timeline holds every call".into(),
        ));
    }
    let hours_asked = ((until - from).num_seconds() + 3599) as usize / 3600;
    if ids.len().saturating_mul(hours_asked) > MAX_TALKGROUP_HOURS {
        return Err(ApiError::Limit(
            StatusCode::PAYLOAD_TOO_LARGE,
            format!("a timeline covers at most {MAX_TALKGROUP_HOURS} talkgroup-hours"),
        ));
    }
    let mut groups: Vec<Group> = sqlx::query_as(
        "SELECT t.id, s.name AS system, t.number, t.name FROM talkgroups t \
         JOIN systems s ON s.id = t.system_id WHERE t.id = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(&state.pool)
    .await?;
    if groups.len() != ids.len() {
        return Err(ApiError::BadRequest("unknown talkgroup".into()));
    }
    // In the order the request lists them.
    groups.sort_by_key(|g| ids.iter().position(|id| *id == g.id));
    let mut placed: Vec<Vec<Placed>> = Vec::new();
    for group in &groups {
        placed.push(
            sqlx::query_as(
                "SELECT c.started_at, l.root, c.rel_path FROM calls c \
                 JOIN locations l ON l.id = c.location_id \
                 JOIN talkgroups t ON t.id = c.talkgroup_id \
                 WHERE c.talkgroup_id = $1 AND c.started_at >= $2 AND c.started_at < $3 \
                 AND ($4::int IS NULL OR t.system_id = $4) ORDER BY c.started_at, c.id",
            )
            .bind(group.id)
            .bind(from - Duration::minutes(LOOKBACK_MINUTES))
            .bind(until)
            .bind(filter.system)
            .fetch_all(&state.pool)
            .await?,
        );
    }
    let zone = time_zone(&state).await?;
    // Every requested talkgroup, with or without calls, names the zip.
    let named: Vec<Named> = groups.iter().map(|g| Named(g, from)).collect();
    let zip_name = export_name(&named, Some(from), Some(until), zone, "zip");
    let one_system = groups.iter().all(|g| g.system == groups[0].system);
    let system = if one_system {
        safe(&groups[0].system)
    } else {
        "multi".to_string()
    };
    let hours = timeline::hours(from, until, zone);
    let (zip, counts) = tokio::task::spawn_blocking(move || {
        // The job keeps the permit: it runs on when the client goes away.
        let _permit = permit;
        let mut zip = zipfile::Stored::new();
        let mut counts = [0usize; 3];
        let mut tracks = Vec::new();
        for (group, calls) in groups.iter().zip(&placed) {
            let files: Vec<Option<Vec<u8>>> = calls
                .iter()
                .map(|c| std::fs::read(PathBuf::from(&c.root).join(&c.rel_path)).ok())
                .collect();
            let calls: Vec<Call> = calls
                .iter()
                .zip(&files)
                .map(|(c, f)| Call {
                    started_at: c.started_at,
                    audio: f.as_deref(),
                })
                .collect();
            let mut track = timeline::build(&calls, from, &hours);
            counts[0] += track.missing;
            counts[1] += track.skipped;
            counts[2] += track.overlaps;
            if combined {
                tracks.push(track);
            } else {
                for (hour, audio) in hours.iter().zip(track.hours.drain(..)) {
                    let name = format!(
                        "{}_{}_{}_{}.mp3",
                        hour_stem(hour, zone),
                        safe(&group.system),
                        group.number,
                        safe(&group.name)
                    );
                    zip.add(&name, &audio)?;
                }
            }
        }
        if combined {
            for (i, hour) in hours.iter().enumerate() {
                // Take the hour out of every track so its audio is freed once written.
                let audio: Vec<Vec<u8>> = tracks
                    .iter_mut()
                    .map(|t| std::mem::take(&mut t.hours[i]))
                    .collect();
                let mka_tracks: Vec<MkaTrack> = groups
                    .iter()
                    .zip(&tracks)
                    .zip(&audio)
                    .map(|((g, t), a)| MkaTrack {
                        name: format!("{} {} {}", g.system, g.number, g.name)
                            .trim_end()
                            .to_string(),
                        format: t.format,
                        audio: a,
                    })
                    .collect();
                let name = format!("{}_{system}_combined.mka", hour_stem(hour, zone));
                let mka = mka::write(&mka_tracks);
                drop(mka_tracks);
                zip.add(&name, &mka)?;
            }
        }
        zip.finish().map(|zip| (zip, counts))
    })
    .await
    .map_err(|error| ApiError::Internal(format!("the timeline export failed: {error}")))?
    .map_err(ApiError::Internal)?;
    let mut response = Response::new(Body::from(zip));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    headers.insert(header::CONTENT_DISPOSITION, attachment(&zip_name));
    for (name, n) in ["x-export-missing", "x-export-skipped", "x-export-overlaps"]
        .into_iter()
        .zip(counts)
    {
        headers.insert(name, HeaderValue::from(n));
    }
    Ok(response)
}
