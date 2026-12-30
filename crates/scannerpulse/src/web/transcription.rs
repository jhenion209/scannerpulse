//! The admin page's Transcription tab: each talkgroup's switches, the failed
//! calls, and the improvement module's sets and report. The backlog and a
//! talkgroup's past calls are queue jobs (`/api/admin/jobs/queue`), and a
//! candidate's run is a job too (`/api/admin/jobs/asr-run`).

use axum::Json;
use axum::extract::{Path, Query, State};
use serde::Deserialize;
use serde_json::{Value, json};

use super::auth::Admin;
use super::{ApiError, AppState};
use crate::talkgroups;

pub async fn talkgroups(_: Admin, State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    Ok(Json(json!(talkgroups::list(&state.pool).await?)))
}

#[derive(Debug, Deserialize)]
pub struct Switch {
    pub on: bool,
}

/// `PUT /api/admin/talkgroups/<id>/transcribe`: whether the talkgroup's new
/// calls are transcribed.
pub async fn transcribe(
    admin: Admin,
    State(state): State<AppState>,
    Path(id): Path<i32>,
    Json(body): Json<Switch>,
) -> Result<Json<Value>, ApiError> {
    turn(admin, state, talkgroups::Switch::Transcribe, id, body.on).await
}

/// `PUT /api/admin/talkgroups/<id>/streets`: whether its street names are
/// checked against the street list.
pub async fn streets(
    admin: Admin,
    State(state): State<AppState>,
    Path(id): Path<i32>,
    Json(body): Json<Switch>,
) -> Result<Json<Value>, ApiError> {
    turn(admin, state, talkgroups::Switch::Streets, id, body.on).await
}

async fn turn(
    admin: Admin,
    state: AppState,
    switch: talkgroups::Switch,
    id: i32,
    on: bool,
) -> Result<Json<Value>, ApiError> {
    if !talkgroups::set(&state.pool, switch, id, on).await? {
        return Err(ApiError::Missing(format!("there is no talkgroup {id}")));
    }
    admin
        .record(
            &state,
            format!(
                "turned {} {} for talkgroup {id}",
                switch.words(),
                if on { "on" } else { "off" }
            ),
        )
        .await;
    Ok(Json(json!({"id": id, switch.field(): on})))
}

#[derive(Debug, Deserialize)]
pub struct Switches {
    pub ids: Vec<i32>,
    pub on: bool,
}

/// More talkgroups than one request may name; a site has a few thousand.
const MOST_SWITCHES: usize = 20_000;

/// `PUT /api/admin/talkgroups/transcribe`: the switch of every talkgroup the
/// body names, all or none.
pub async fn transcribe_many(
    admin: Admin,
    State(state): State<AppState>,
    Json(body): Json<Switches>,
) -> Result<Json<Value>, ApiError> {
    turn_many(admin, state, talkgroups::Switch::Transcribe, body).await
}

/// `PUT /api/admin/talkgroups/streets`: the same for the street list.
pub async fn streets_many(
    admin: Admin,
    State(state): State<AppState>,
    Json(body): Json<Switches>,
) -> Result<Json<Value>, ApiError> {
    turn_many(admin, state, talkgroups::Switch::Streets, body).await
}

async fn turn_many(
    admin: Admin,
    state: AppState,
    switch: talkgroups::Switch,
    body: Switches,
) -> Result<Json<Value>, ApiError> {
    if body.ids.is_empty() {
        return Err(ApiError::BadRequest("name at least one talkgroup".into()));
    }
    if body.ids.len() > MOST_SWITCHES {
        return Err(ApiError::BadRequest(format!(
            "name at most {MOST_SWITCHES} talkgroups"
        )));
    }
    if !talkgroups::set_many(&state.pool, switch, &body.ids, body.on).await? {
        return Err(ApiError::Missing(
            "one of the talkgroups no longer exists; nothing was changed".into(),
        ));
    }
    let mut ids = body.ids.clone();
    ids.sort_unstable();
    ids.dedup();
    admin
        .record(
            &state,
            format!(
                "turned {} {} for {} talkgroups: {}",
                switch.words(),
                if body.on { "on" } else { "off" },
                ids.len(),
                ids.iter()
                    .map(i32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        )
        .await;
    Ok(Json(json!({"ids": ids, switch.field(): body.on})))
}

/// `POST /api/admin/queue/retry`: every failed call is tried again.
pub async fn retry_failed(
    admin: Admin,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let retried = crate::queue::retry_failed(&state.pool).await?;
    admin
        .record(
            &state,
            format!("put {retried} failed calls back in the queue"),
        )
        .await;
    Ok(Json(json!({"retried": retried})))
}

/// The improvement module's routes answer only while it is on.
async fn improvement_on(state: &AppState) -> Result<(), ApiError> {
    let improvement = crate::settings::load_improvement(&state.pool)
        .await
        .map_err(|error| match error {
            crate::settings::SettingsError::Database(error) => ApiError::Database(error),
            other => ApiError::Internal(other.to_string()),
        })?;
    if improvement.enabled {
        Ok(())
    } else {
        Err(ApiError::Forbidden(
            "the improvement module is off (improvement_module.enabled)".into(),
        ))
    }
}

/// `GET /api/admin/asr/sets`: the evaluation sets.
pub async fn sets(_: Admin, State(state): State<AppState>) -> Result<Json<Value>, ApiError> {
    improvement_on(&state).await?;
    Ok(Json(json!(crate::evaluation::sets(&state.pool).await?)))
}

#[derive(Debug, Deserialize)]
pub struct SetAsk {
    pub set: String,
}

pub(super) fn score(score: &crate::wer::Score) -> Value {
    json!({
        "wer": score.wer(),
        "errors": score.errors,
        "words": score.words,
        "calls": score.calls,
        "silent": score.silent,
        "phantom": score.phantom,
        "summary": score.summary(),
    })
}

/// `GET /api/admin/asr/report?set=NAME`: production's score against the
/// people's texts, and the set's kept runs, as `asr report` gives them.
pub async fn report(
    _: Admin,
    State(state): State<AppState>,
    Query(ask): Query<SetAsk>,
) -> Result<Json<Value>, ApiError> {
    improvement_on(&state).await?;
    let size = crate::evaluation::set_size(&state.pool, &ask.set).await?;
    if size == 0 {
        return Err(ApiError::Missing(format!("there is no set {}", ask.set)));
    }
    let labeled = crate::accuracy::labeled(&state.pool, &ask.set).await?;
    let runs = crate::accuracy::runs(&state.pool, &ask.set).await?;
    Ok(Json(json!({
        "set": ask.set,
        "size": size,
        "labeled": labeled.len(),
        "production": score(&crate::accuracy::production(&labeled)),
        "runs": runs,
    })))
}
