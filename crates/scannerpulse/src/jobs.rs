//! Long jobs: the web service or the command line creates them, and the host
//! that holds the processing lease runs them, one at a time, in steps. A stop
//! takes effect between steps; after a failover the new holder resumes a job
//! from what its last step recorded.

use std::fmt;

use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::postgres::PgConnection;

/// What a job does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Queues past calls for transcription: one talkgroup's, or every call
    /// of the talkgroups whose transcription is on (the backlog).
    Queue,
    /// Transcribes a set's labeled calls with a candidate and keeps its score.
    AsrRun,
    /// Corrects a talkgroup's files after a rename.
    Correct,
    /// Moves a talkgroup's calls to another of its system, then corrects them.
    Merge,
    /// Deletes a talkgroup's calls, keeping their files in a holding folder.
    Purge,
    /// Moves a date range of calls into another storage location.
    Move,
    /// Deletes every call before a day, records first, files by the sweep.
    PurgeBefore,
    /// Reviews an older archive's folder before its import; writes nothing.
    ImportReview,
    /// Imports an older archive where it is, as a read-only location.
    Import,
    /// Copies an import's calls into the main archive, as a move does.
    Consolidate,
    /// Gives each call filed without a talkgroup the one its file name
    /// names, then corrects those talkgroups' files.
    Identify,
    /// Moves a recorder's calls stored at their file name's time, which was
    /// their end, back by their length; a local day a step.
    Retime,
    /// Moves the calls a retime moved back to where they were.
    RetimeUndo,
}

impl Kind {
    pub const ALL: [Kind; 13] = [
        Kind::Queue,
        Kind::AsrRun,
        Kind::Correct,
        Kind::Merge,
        Kind::Purge,
        Kind::Move,
        Kind::PurgeBefore,
        Kind::ImportReview,
        Kind::Import,
        Kind::Consolidate,
        Kind::Identify,
        Kind::Retime,
        Kind::RetimeUndo,
    ];

    /// Whether the job changes archive files: a step of the conversion and
    /// it exclude each other (`steps`). A review only reads its folder.
    pub fn changes_archive(self) -> bool {
        matches!(
            self,
            Kind::Correct
                | Kind::Merge
                | Kind::Purge
                | Kind::Move
                | Kind::PurgeBefore
                | Kind::Import
                | Kind::Consolidate
                | Kind::Identify
        )
    }

    pub fn name(self) -> &'static str {
        match self {
            Kind::Queue => "queue",
            Kind::AsrRun => "asr_run",
            Kind::Correct => "correct",
            Kind::Merge => "merge",
            Kind::Purge => "purge",
            Kind::Move => "move",
            Kind::PurgeBefore => "purge_before",
            Kind::ImportReview => "import_review",
            Kind::Import => "import",
            Kind::Consolidate => "consolidate",
            Kind::Identify => "identify",
            Kind::Retime => "retime",
            Kind::RetimeUndo => "retime_undo",
        }
    }

    pub fn parse(name: &str) -> Option<Kind> {
        match name {
            "queue" => Some(Kind::Queue),
            "asr_run" => Some(Kind::AsrRun),
            "correct" => Some(Kind::Correct),
            "merge" => Some(Kind::Merge),
            "purge" => Some(Kind::Purge),
            "move" => Some(Kind::Move),
            "purge_before" => Some(Kind::PurgeBefore),
            "import_review" => Some(Kind::ImportReview),
            "import" => Some(Kind::Import),
            "consolidate" => Some(Kind::Consolidate),
            "identify" => Some(Kind::Identify),
            "retime" => Some(Kind::Retime),
            "retime_undo" => Some(Kind::RetimeUndo),
            _ => None,
        }
    }
}

/// A job as its row holds it.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Job {
    pub id: i64,
    pub kind: String,
    pub params: Value,
    pub state: String,
    pub done: i64,
    pub total: Option<i64>,
    pub message: String,
    pub started_by: String,
    pub created_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub finished_at: Option<DateTime<Utc>>,
    pub updated_at: Option<DateTime<Utc>>,
    /// The host that stepped it last.
    pub host: Option<String>,
    pub stop_requested: bool,
    /// The job's own state between steps.
    #[serde(skip)]
    pub work: Value,
}

const COLUMNS: &str = "id, kind, params, state, done, total, message, started_by, created_at, \
     started_at, finished_at, updated_at, host, stop_requested, work";

#[derive(Debug)]
pub enum JobError {
    /// The job cannot be created as asked; the text says why.
    Refused(String),
    NoSuch(i64),
    /// The job has ended already.
    Ended(i64),
    /// The job's row is locked by a step that is still running.
    Busy(i64),
    /// A step of the conversion is being carried out; the text names it.
    Excluded(String),
    Database(sqlx::Error),
}

impl fmt::Display for JobError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            JobError::Refused(why) | JobError::Excluded(why) => f.write_str(why),
            JobError::NoSuch(id) => write!(f, "there is no job {id}"),
            JobError::Ended(id) => write!(f, "job {id} has ended already"),
            JobError::Busy(id) => write!(
                f,
                "job {id} is in the middle of a step; ask again in a moment"
            ),
            JobError::Database(error) => write!(f, "the database failed: {error}"),
        }
    }
}

impl std::error::Error for JobError {}

impl From<sqlx::Error> for JobError {
    fn from(error: sqlx::Error) -> JobError {
        JobError::Database(error)
    }
}

/// A settings failure as a job's: the database's stays one, the rest are
/// reasons to refuse.
pub(crate) fn from_settings(error: crate::settings::SettingsError) -> JobError {
    match error {
        crate::settings::SettingsError::Database(error) => JobError::Database(error),
        other => JobError::Refused(other.to_string()),
    }
}

/// Adds a job, queued behind any others; returns its id. `params` must
/// already be checked by the kind's own function. A job that changes
/// archive files is refused while a step of the conversion is carried out:
/// the statement that adds it holds the steps' lock shared until its
/// transaction ends, so a step that begins meanwhile waits, then sees it.
pub async fn create(
    db: impl sqlx::PgExecutor<'_>,
    kind: Kind,
    params: &Value,
    total: Option<i64>,
    started_by: &str,
) -> Result<i64, JobError> {
    let (id, running): (Option<i64>, Option<String>) = sqlx::query_as(&format!(
        "WITH free AS (SELECT NOT $5 OR pg_try_advisory_xact_lock_shared($6, $7) AS free), \
              made AS (INSERT INTO jobs (kind, params, total, started_by) \
                       SELECT $1, $2, $3, $4 FROM free WHERE free RETURNING id) \
         SELECT (SELECT id FROM made), ({})",
        crate::steps::RUNNING
    ))
    .bind(kind.name())
    .bind(params)
    .bind(total)
    .bind(started_by)
    .bind(kind.changes_archive())
    .bind(crate::steps::LOCK.0)
    .bind(crate::steps::LOCK.1)
    .fetch_one(db)
    .await?;
    id.ok_or_else(|| {
        JobError::Excluded(format!(
            "{} is being carried out: start this once it has ended",
            running.unwrap_or_else(|| "a step of the conversion".into())
        ))
    })
}

/// The newest jobs first.
pub async fn list(db: impl sqlx::PgExecutor<'_>, limit: i64) -> sqlx::Result<Vec<Job>> {
    sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM jobs ORDER BY id DESC LIMIT $1"
    ))
    .bind(limit)
    .fetch_all(db)
    .await
}

pub async fn get(db: impl sqlx::PgExecutor<'_>, id: i64) -> sqlx::Result<Option<Job>> {
    sqlx::query_as(&format!("SELECT {COLUMNS} FROM jobs WHERE id = $1"))
        .bind(id)
        .fetch_optional(db)
        .await
}

/// What asking a job to stop did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stopped {
    /// It had not started: it is stopped now.
    Now,
    /// It is running: it stops after its current step.
    AfterStep,
}

/// Asks a job to stop; `by` is who asked.
pub async fn stop(conn: &mut PgConnection, id: i64, by: &str) -> Result<Stopped, JobError> {
    use sqlx::Connection;
    let mut tx = conn.begin().await?;
    // A step holds the job's row for as long as it runs: wait a little, then
    // say so rather than hang.
    sqlx::query("SET LOCAL lock_timeout = '5s'")
        .execute(&mut *tx)
        .await?;
    let row: Option<String> = sqlx::query_scalar(
        "UPDATE jobs SET \
           stop_requested = true, stopped_by = $2, \
           state = CASE state WHEN 'queued' THEN 'stopped' ELSE state END, \
           finished_at = CASE state WHEN 'queued' THEN now() ELSE finished_at END, \
           message = CASE state WHEN 'queued' THEN 'stopped by ' || $2 || ' before it started' \
                     ELSE message END \
         WHERE id = $1 AND state IN ('queued', 'running') \
         RETURNING state",
    )
    .bind(id)
    .bind(by)
    .fetch_optional(&mut *tx)
    .await
    .map_err(|error| match &error {
        sqlx::Error::Database(db) if db.code().as_deref() == Some("55P03") => JobError::Busy(id),
        _ => JobError::Database(error),
    })?;
    let stopped = match row.as_deref() {
        Some("stopped") => {
            ended(&mut tx, id).await?;
            Stopped::Now
        }
        Some(_) => Stopped::AfterStep,
        None => {
            return match get(&mut *tx, id).await? {
                Some(_) => Err(JobError::Ended(id)),
                None => Err(JobError::NoSuch(id)),
            };
        }
    };
    tx.commit().await?;
    Ok(stopped)
}

/// The calls a queue job queues in one step.
pub const QUEUE_BATCH: i64 = 1000;

/// The longest a job step's request to a transcription server may take.
pub const REQUEST_LIMIT: std::time::Duration = std::time::Duration::from_secs(300);

/// What a job's step may use.
pub struct Context {
    /// The calls a queue job queues in one step.
    pub batch: i64,
    /// Sends a candidate's requests.
    pub client: crate::asr::Client,
    /// How long a move waits on a location's file before it gives up: a
    /// share that stops answering must not hold the job, or the archive's
    /// writes, for ever.
    pub file_limit: std::time::Duration,
}

/// [`Context::file_limit`]'s value.
pub const FILE_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

impl Context {
    pub fn new(keys: crate::asr::Keys) -> Context {
        Context {
            batch: QUEUE_BATCH,
            client: crate::asr::Client::new(keys),
            file_limit: FILE_LIMIT,
        }
    }
}

/// Adds a job that queues `past`'s calls for transcription; returns its id
/// and the number of calls it will queue.
pub async fn start_queue(
    conn: &mut PgConnection,
    past: &crate::queue::Past,
    started_by: &str,
) -> Result<(i64, i64), JobError> {
    if let Some(talkgroup) = past.talkgroup_id {
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM talkgroups WHERE id = $1)")
                .bind(talkgroup)
                .fetch_one(&mut *conn)
                .await?;
        if !exists {
            return Err(JobError::Refused(format!(
                "there is no talkgroup {talkgroup}"
            )));
        }
    }
    let count = crate::queue::count_past(&mut *conn, past).await?;
    let params = serde_json::to_value(past).expect("a Past is plain data");
    let id = create(&mut *conn, Kind::Queue, &params, Some(count), started_by).await?;
    Ok((id, count))
}

/// The calls a queue job takes: those of one talkgroup, or with `None` the
/// backlog of every talkgroup whose transcription is on; from the local day
/// `from` and through the local day `to`, when given; at least the minimum
/// length of the transcription settings, which must be on. With `again`,
/// calls a machine already transcribed are taken too (see `queue::Past`).
pub async fn queue_plan(
    conn: &mut PgConnection,
    talkgroup_id: Option<i32>,
    from: Option<chrono::NaiveDate>,
    to: Option<chrono::NaiveDate>,
    again: bool,
) -> Result<crate::queue::Past, JobError> {
    use chrono::Datelike;
    if [from, to]
        .into_iter()
        .flatten()
        .any(|day| !(1970..=9999).contains(&day.year()))
    {
        return Err(JobError::Refused(
            "days must be between 1970 and 9999".into(),
        ));
    }
    let zone = crate::settings::load(&mut *conn)
        .await
        .map_err(from_settings)?
        .time_zone;
    let transcription = crate::settings::load_transcription(&mut *conn)
        .await
        .map_err(from_settings)?
        .ok_or_else(|| JobError::Refused("transcription is off: turn it on first".into()))?;
    if let (Some(from), Some(to)) = (from, to)
        && to < from
    {
        return Err(JobError::Refused(format!("{to} is before {from}")));
    }
    let start =
        |day: chrono::NaiveDate| crate::backfill::start_of(day, zone).map_err(JobError::Refused);
    let until = match to {
        None => None,
        Some(day) => {
            Some(start(day.succ_opt().ok_or_else(|| {
                JobError::Refused("the last day is too far".into())
            })?)?)
        }
    };
    Ok(crate::queue::Past {
        talkgroup_id,
        from: from.map(start).transpose()?,
        until,
        min_ms: transcription.min_duration_ms,
        again,
    })
}

/// What one step of a job did.
pub(crate) enum Outcome {
    /// There is more to do: the counts and the state to resume from.
    More {
        done: i64,
        total: Option<i64>,
        work: Value,
        message: String,
    },
    Done(i64, String),
    Failed(String),
    /// A stop was asked for: the job ends where its last step left it.
    Stopped,
}

/// Runs one step of the job at the head of the line. Returns that job's id
/// and its state after the step; `None` when no job waits, or when another
/// host is stepping the head of the line (jobs run one at a time). The step
/// and the record of it are one transaction: a step that fails part way
/// changes nothing, and is tried again.
pub async fn step(
    pool: &sqlx::PgPool,
    host: &str,
    context: &Context,
) -> sqlx::Result<Option<(i64, String)>> {
    use sqlx::Connection;
    let mut conn = pool.acquire().await?;
    let mut tx = conn.begin().await?;
    // A host frozen or cut off in the middle of a step must not keep the head
    // job locked: the server ends the session and the next lease holder
    // carries on.
    sqlx::query(&format!(
        "SET LOCAL idle_in_transaction_session_timeout = '{}s'",
        REQUEST_LIMIT.as_secs() + 30
    ))
    .execute(&mut *tx)
    .await?;
    let job: Option<Job> = sqlx::query_as(&format!(
        "SELECT {COLUMNS} FROM jobs \
         WHERE id = (SELECT min(id) FROM jobs WHERE state IN ('queued', 'running')) \
           AND state IN ('queued', 'running') \
         FOR UPDATE SKIP LOCKED"
    ))
    .fetch_optional(&mut *tx)
    .await?;
    let Some(job) = job else {
        return Ok(None);
    };
    let outcome = if job.stop_requested {
        if matches!(
            Kind::parse(&job.kind),
            Some(Kind::Correct | Kind::Merge | Kind::Purge | Kind::Identify)
        ) {
            // The files its last step replaced go before it stops: a later
            // job would not know them.
            crate::data::release(&mut tx, &job, context.file_limit).await?;
        }
        Outcome::Stopped
    } else {
        match Kind::parse(&job.kind) {
            Some(Kind::Queue) => queue_step(&mut tx, &job, context.batch).await?,
            Some(Kind::AsrRun) => asr_step(&mut tx, &job, context).await?,
            Some(Kind::Correct) => {
                crate::data::correct_step(&mut tx, &job, context.file_limit).await?
            }
            Some(Kind::Merge) => crate::data::merge_step(&mut tx, &job, context.file_limit).await?,
            Some(Kind::Purge) => crate::data::purge_step(&mut tx, &job, context.file_limit).await?,
            Some(Kind::Move) => crate::moves::step(&mut tx, &job, context.file_limit).await?,
            Some(Kind::PurgeBefore) => crate::purges::step(&mut tx, &job).await?,
            Some(Kind::ImportReview) => {
                crate::imports::review_step(&mut tx, &job, context.file_limit).await?
            }
            Some(Kind::Import) => {
                crate::imports::import_step(&mut tx, pool, &job, context.file_limit).await?
            }
            Some(Kind::Consolidate) => {
                crate::consolidate::step(&mut tx, &job, context.file_limit).await?
            }
            Some(Kind::Identify) => {
                crate::data::identify_step(&mut tx, &job, context.file_limit).await?
            }
            Some(Kind::Retime) => crate::retime::step(&mut tx, &job).await?,
            Some(Kind::RetimeUndo) => crate::retime::undo_step(&mut tx, &job).await?,
            None => Outcome::Failed(format!("no runner knows jobs of the kind {:?}", job.kind)),
        }
    };
    let (state, done, total, work, message) = match outcome {
        Outcome::Stopped => (
            "stopped",
            job.done,
            job.total,
            job.work.clone(),
            format!("stopped by request after {}", progress(job.done, job.total)),
        ),
        Outcome::Failed(why) => ("failed", job.done, job.total, job.work.clone(), why),
        Outcome::Done(done, message) => (
            "done",
            done,
            job.total.map(|_| done),
            job.work.clone(),
            message,
        ),
        Outcome::More {
            done,
            total,
            work,
            message,
        } => ("running", done, total, work, message),
    };
    sqlx::query(
        "UPDATE jobs SET state = $2, done = $3, total = $4, work = $5, message = $6, host = $7, \
           started_at = COALESCE(started_at, now()), updated_at = now(), \
           finished_at = CASE WHEN $2 = 'running' THEN NULL ELSE now() END \
         WHERE id = $1",
    )
    .bind(job.id)
    .bind(state)
    .bind(done)
    .bind(total)
    .bind(&work)
    .bind(&message)
    .bind(host)
    .execute(&mut *tx)
    .await?;
    if state != "running" {
        ended(&mut tx, job.id).await?;
    }
    tx.commit().await?;
    Ok(Some((job.id, state.to_string())))
}

/// The audit log's entry of a job's end, in the transaction that ends it,
/// in the name of who started it: how it ended and, for a stop, who asked
/// (a job stopped before it started says so in its message).
async fn ended(tx: &mut PgConnection, id: i64) -> sqlx::Result<()> {
    let (actor, what): (String, String) = sqlx::query_as(
        "INSERT INTO audit_log (actor, what) \
         SELECT started_by, 'job ' || id || ' (' || kind || ') ' || state \
                || CASE WHEN state = 'stopped' AND started_at IS NOT NULL \
                        THEN coalesce(' by ' || stopped_by, '') ELSE '' END \
                || ': ' || message \
         FROM jobs WHERE id = $1 \
         RETURNING actor, what",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    crate::audit::journal(&actor, None, &what);
    Ok(())
}

pub(crate) fn progress(done: i64, total: Option<i64>) -> String {
    match total {
        Some(total) => format!("{done} of {total}"),
        None => done.to_string(),
    }
}

/// Queues the next `batch` calls, newest first, from where the last step
/// stopped (`work.before`).
async fn queue_step(conn: &mut PgConnection, job: &Job, batch: i64) -> sqlx::Result<Outcome> {
    let Ok(past) = serde_json::from_value::<crate::queue::Past>(job.params.clone()) else {
        return Ok(Outcome::Failed(format!(
            "the job's parameters are not a queue's: {}",
            job.params
        )));
    };
    let before = job
        .work
        .get("before")
        .and_then(|v| serde_json::from_value::<DateTime<Utc>>(v.clone()).ok());
    // A job begun before the id was kept goes on from every call of that
    // instant, as it did then.
    let id = job.work.get("before_id").and_then(|v| v.as_i64());
    let before = before.map(|start| (start, id.unwrap_or(i64::MAX)));
    let (n, last) = crate::queue::queue_past(&mut *conn, &past, batch, before).await?;
    let done = job.done + i64::try_from(n).unwrap_or(0);
    if n == 0 {
        return Ok(Outcome::Done(done, format!("queued {done} calls")));
    }
    Ok(Outcome::More {
        done,
        total: job.total.map(|total| total.max(done)),
        work: serde_json::json!({
            "before": last.map(|(start, _)| start),
            "before_id": last.map(|(_, id)| id),
        }),
        message: format!("queued {}", progress(done, job.total.map(|t| t.max(done)))),
    })
}

/// A candidate's run: the set, the server and the model, and the request's
/// prompt, language and time limit.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AsrRun {
    pub set: String,
    /// Absent in runs started before Azure: an OpenAI-compatible server.
    #[serde(default)]
    pub api: crate::asr::Api,
    pub server: String,
    pub model: String,
    pub prompt: Option<String>,
    pub language: Option<String>,
    pub timeout_secs: u64,
    #[serde(default)]
    pub locale: Option<String>,
    /// Production's term list, for Azure AI Speech's phrase list.
    #[serde(default)]
    pub terms: Vec<String>,
    /// The labeled calls, in order, as the run started.
    pub calls: Vec<i64>,
}

/// A candidate run's state between steps.
#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct AsrWork {
    candidate: crate::wer::Score,
    /// Production's first output, on the same calls the candidate answered.
    production: crate::wer::Score,
    skipped: u64,
    elapsed_ms: u64,
    /// Calls in a row without an answer.
    faults: usize,
}

/// Adds a job that runs a candidate over a set's labeled calls, as `asr run`
/// does; returns its id and the number of calls. The language and the time
/// limit are production's.
#[allow(clippy::too_many_arguments)]
pub async fn start_asr_run(
    conn: &mut PgConnection,
    set: &str,
    server: &str,
    model: &str,
    prompt: Option<String>,
    api: Option<&str>,
    locale: Option<&str>,
    started_by: &str,
) -> Result<(i64, i64), JobError> {
    let improvement = crate::settings::load_improvement(&mut *conn)
        .await
        .map_err(from_settings)?;
    if !improvement.enabled {
        return Err(JobError::Refused(
            "the improvement module is off (improvement_module.enabled)".into(),
        ));
    }
    let api = crate::accuracy::candidate_api(server, api, locale).map_err(JobError::Refused)?;
    if model.trim().is_empty() {
        return Err(JobError::Refused("a model is needed".into()));
    }
    let labeled = crate::accuracy::labeled(&mut *conn, set).await?;
    if labeled.is_empty() {
        return Err(JobError::Refused(format!(
            "no call of the set {set} has a person's text yet"
        )));
    }
    let production = crate::settings::load_transcription(&mut *conn)
        .await
        .map_err(from_settings)?;
    let run = AsrRun {
        set: set.to_string(),
        api,
        server: server.to_string(),
        model: model.trim().to_string(),
        prompt: prompt.filter(|p| !p.trim().is_empty()),
        language: production.as_ref().and_then(|p| p.language.clone()),
        timeout_secs: production
            .as_ref()
            .map_or(120, |p| p.request_timeout.as_secs()),
        locale: locale.map(str::to_string),
        terms: production
            .as_ref()
            .map(|p| p.terms.clone())
            .unwrap_or_default(),
        calls: labeled.iter().map(|call| call.call_id).collect(),
    };
    let params = serde_json::to_value(&run).expect("an AsrRun is plain data");
    let total = run.calls.len() as i64;
    let id = create(&mut *conn, Kind::AsrRun, &params, Some(total), started_by).await?;
    Ok((id, total))
}

/// Transcribes the next labeled call with the candidate; after the last,
/// keeps the run's score.
async fn asr_step(conn: &mut PgConnection, job: &Job, context: &Context) -> sqlx::Result<Outcome> {
    use crate::accuracy::{self, Tried1};
    let Ok(run) = serde_json::from_value::<AsrRun>(job.params.clone()) else {
        return Ok(Outcome::Failed(
            "the job's parameters are not a candidate run's".into(),
        ));
    };
    let labeled = accuracy::labeled(&mut *conn, &run.set).await?;
    let mut work: AsrWork = serde_json::from_value(job.work.clone()).unwrap_or_default();
    let index = usize::try_from(job.done).unwrap_or(usize::MAX);
    let total = run.calls.len() as i64;
    let Some(&call_id) = run.calls.get(index) else {
        let (Some(wer), calls) = (work.candidate.wer(), work.candidate.calls) else {
            return Ok(Outcome::Failed(
                "no call was scored; nothing was kept".into(),
            ));
        };
        let seconds = work.elapsed_ms as f64 / 1000.0 / calls as f64;
        let id = accuracy::save_run(
            &mut *conn,
            &run.set,
            &accuracy::Run {
                run_at: Utc::now(),
                server: run.server.clone(),
                model: run.model.clone(),
                prompt: run.prompt.clone(),
                calls: calls as i32,
                wer: wer as f32,
                seconds_per_call: seconds as f32,
            },
        )
        .await?;
        return Ok(Outcome::Done(
            job.done,
            format!(
                "kept as run {id}: candidate {}; production on the same calls {}; {seconds:.2} s per call",
                work.candidate.summary(),
                work.production.summary()
            ),
        ));
    };
    let Some(call) = labeled.iter().find(|call| call.call_id == call_id) else {
        // The label was taken away since the run started: the call is passed
        // over, with no request, no score and no fault.
        return Ok(more(job.done + 1, total, &work));
    };
    let candidate = accuracy::Candidate {
        api: run.api,
        server: &run.server,
        model: &run.model,
        language: run.language.as_deref(),
        prompt: run.prompt.as_deref(),
        locale: run.locale.as_deref(),
        terms: &run.terms,
        timeout: std::time::Duration::from_secs(run.timeout_secs).min(REQUEST_LIMIT),
    };
    match accuracy::try_one(&context.client, call, &candidate).await {
        Tried1::Text(text, took) => {
            work.faults = 0;
            work.elapsed_ms += u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
            work.candidate.add(&call.said, &text);
            work.production
                .add(&call.said, call.first_output.as_deref().unwrap_or(""));
        }
        Tried1::NoAnswer(why) => {
            work.faults += 1;
            work.skipped += 1;
            if work.faults >= accuracy::STOP_AFTER_FAULTS {
                return Ok(Outcome::Failed(format!(
                    "{} calls in a row without an answer, the last: {why}; nothing was kept",
                    accuracy::STOP_AFTER_FAULTS
                )));
            }
        }
        Tried1::Unreadable(_) => work.skipped += 1,
    }
    Ok(more(job.done + 1, total, &work))
}

/// The outcome of a step that leaves the run at `done` calls.
fn more(done: i64, total: i64, work: &AsrWork) -> Outcome {
    Outcome::More {
        done,
        total: Some(total),
        work: serde_json::to_value(work).expect("the work is plain data"),
        message: format!(
            "{} calls, {} skipped",
            progress(done, Some(total)),
            work.skipped
        ),
    }
}
