mod common;

use std::fs;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use chrono::{DateTime, Utc};
use common::{Answer, FakeAsr, HeldFence};
use scannerpulse::asr::{Client, Keys};
use scannerpulse::queue::Written;
use scannerpulse::settings::{Server, Transcription};
use scannerpulse::streets::{self, Block};
use scannerpulse::transcriber::{Outcome, Transcriber};
use sqlx::PgPool;
use tempfile::TempDir;

const HOLDER: &str = "host-a 100-1900000000";

fn utc(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text).unwrap().to_utc()
}

fn settings(url: &str, weight: u32) -> Transcription {
    Transcription {
        servers: vec![Server {
            url: url.to_string(),
            weight,
            api: Default::default(),
            model: None,
            locale: None,
        }],
        model: "model-x".to_string(),
        language: None,
        min_duration_ms: 1000,
        request_timeout: Duration::from_secs(5),
        prompt: None,
        terms: Vec::new(),
    }
}

/// An archive with `n` queued calls whose files exist, a minute apart, and the
/// lease held; the transcriber against `url` with `weight` places.
async fn site(
    pool: &PgPool,
    n: usize,
    url: &str,
    weight: u32,
) -> (
    TempDir,
    Arc<HeldFence>,
    Transcriber,
    Vec<(i64, DateTime<Utc>)>,
) {
    let root = tempfile::tempdir().unwrap();
    let places = common::seed_places(pool, root.path(), root.path()).await;
    common::hold_lease(pool, HOLDER).await;
    let mut calls = Vec::new();
    for i in 0..n {
        let rel = format!("2031-01-15/127-Alpha Fire/call-{i}.mp3");
        fs::create_dir_all(root.path().join("2031-01-15/127-Alpha Fire")).unwrap();
        fs::write(root.path().join(&rel), format!("audio of call {i}")).unwrap();
        let at = utc(&format!("2031-01-15T18:0{i}:00Z"));
        let (id, _) = common::insert_call(pool, places, &rel, at, 2000, true).await;
        sqlx::query(
            "INSERT INTO transcription_queue (call_id, started_at, queued_at, next_try_at, state) \
             VALUES ($1, $2, now(), now(), 'queued')",
        )
        .bind(id)
        .bind(at)
        .execute(pool)
        .await
        .unwrap();
        calls.push((id, at));
    }
    let fence = HeldFence::new(HOLDER);
    let mut transcriber =
        Transcriber::new(pool.clone(), fence.clone(), Client::new(Keys::default()));
    transcriber.set(Some(settings(url, weight)));
    (root, fence, transcriber, calls)
}

async fn one(t: &mut Transcriber) -> Outcome {
    let done = tokio::time::timeout(Duration::from_secs(10), t.next_done())
        .await
        .expect("a request did not end within 10 s")
        .expect("no request in flight");
    t.settle(done).await.unwrap()
}

async fn queued(pool: &PgPool) -> Vec<(i64, i16, String)> {
    sqlx::query_as("SELECT call_id, attempts, state FROM transcription_queue ORDER BY call_id")
        .fetch_all(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn how_sure_the_server_was_is_kept_with_the_text(pool: PgPool) -> sqlx::Result<()> {
    let server = FakeAsr::start(vec![Answer::Raw(
        r#"{"text": "Engine 5.", "segments": [{"start": 0, "end": 2, "avg_logprob": -0.75}]}"#,
    )]);
    let (_root, _fence, mut t, _calls) = site(&pool, 1, &server.url, 1).await;
    assert_eq!(t.fill().await?, 1);
    one(&mut t).await;
    let kept: Option<f32> = sqlx::query_scalar("SELECT confidence FROM transcripts")
        .fetch_one(&pool)
        .await?;
    assert_eq!(kept, Some(-0.75));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn a_queued_call_is_sent_and_its_text_written(pool: PgPool) -> sqlx::Result<()> {
    let server = FakeAsr::start(vec![Answer::Text("Engine 5 responding.")]);
    let (_root, _fence, mut t, calls) = site(&pool, 1, &server.url, 1).await;
    assert_eq!(t.fill().await?, 1);
    assert_eq!(
        one(&mut t).await,
        Outcome::Written(calls[0].0, Written::Text)
    );
    let text: String = sqlx::query_scalar("SELECT text FROM transcripts")
        .fetch_one(&pool)
        .await?;
    assert_eq!(text, "Engine 5 responding.");
    assert!(queued(&pool).await.is_empty());
    assert!(server.requests()[0].contains("audio of call 0"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn a_server_takes_as_many_calls_as_its_weight_newest_first(pool: PgPool) -> sqlx::Result<()> {
    let server = FakeAsr::start(vec![Answer::Text("Copy.")]);
    let (_root, _fence, mut t, _calls) = site(&pool, 3, &server.url, 2).await;
    assert_eq!(t.fill().await?, 2);
    assert_eq!(t.busy(), 2);
    assert_eq!(t.fill().await?, 0, "no free place");
    one(&mut t).await;
    one(&mut t).await;
    let sent = server.requests();
    assert!(
        sent.iter().any(|r| r.contains("call-2.mp3"))
            && sent.iter().any(|r| r.contains("call-1.mp3"))
    );
    assert_eq!(t.fill().await?, 1);
    one(&mut t).await;
    assert!(queued(&pool).await.is_empty());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn a_failing_server_cools_down_and_the_call_stays_queued(pool: PgPool) -> sqlx::Result<()> {
    let server = FakeAsr::start(vec![Answer::Status(503, "busy")]);
    let (_root, _fence, mut t, calls) = site(&pool, 1, &server.url, 1).await;
    t.fill().await?;
    match one(&mut t).await {
        Outcome::ServerDown { call, .. } => assert_eq!(call, calls[0].0),
        other => panic!("{other:?}"),
    }
    assert_eq!(queued(&pool).await, [(calls[0].0, 0, "queued".to_string())]);
    assert_eq!(t.fill().await?, 0, "the server cools down");
    let states = t.take_server_change().unwrap();
    assert_eq!(states[0].failed_rounds, 1);
    assert!(states[0].cooling_for.is_some());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn a_refused_call_counts_against_the_call_only(pool: PgPool) -> sqlx::Result<()> {
    let server = FakeAsr::start(vec![Answer::Status(400, "unreadable audio")]);
    let (_root, _fence, mut t, calls) = site(&pool, 1, &server.url, 1).await;
    t.fill().await?;
    match one(&mut t).await {
        Outcome::Retry { call, error } => {
            assert_eq!(call, calls[0].0);
            assert!(error.contains("unreadable audio"), "{error}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(queued(&pool).await, [(calls[0].0, 1, "queued".to_string())]);
    assert!(t.server_states()[0].cooling_for.is_none());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn a_missing_file_counts_against_the_call(pool: PgPool) -> sqlx::Result<()> {
    let server = FakeAsr::start(vec![Answer::Text("never sent")]);
    let (root, _fence, mut t, calls) = site(&pool, 1, &server.url, 1).await;
    fs::remove_file(root.path().join("2031-01-15/127-Alpha Fire/call-0.mp3")).unwrap();
    t.fill().await?;
    match one(&mut t).await {
        Outcome::Retry { error, .. } => assert!(error.contains("could not be read"), "{error}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(queued(&pool).await, [(calls[0].0, 1, "queued".to_string())]);
    assert!(server.requests().is_empty());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn after_a_lost_lease_nothing_is_sent_or_written(pool: PgPool) -> sqlx::Result<()> {
    let server = FakeAsr::start(vec![Answer::Text("Engine 5")]);
    let (_root, fence, mut t, calls) = site(&pool, 2, &server.url, 1).await;
    t.fill().await?;
    fence.held.store(false, Ordering::SeqCst);
    assert_eq!(one(&mut t).await, Outcome::LeaseLost(calls[1].0));
    assert_eq!(t.fill().await?, 0);
    let texts: i64 = sqlx::query_scalar("SELECT count(*) FROM transcripts")
        .fetch_one(&pool)
        .await?;
    assert_eq!(texts, 0);
    assert_eq!(queued(&pool).await.len(), 2);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn while_transcription_is_off_nothing_is_sent(pool: PgPool) -> sqlx::Result<()> {
    let server = FakeAsr::start(vec![Answer::Text("Engine 5")]);
    let (_root, _fence, mut t, _calls) = site(&pool, 1, &server.url, 1).await;
    t.set(None);
    assert_eq!(t.fill().await?, 0);
    assert!(server.requests().is_empty());
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn a_call_the_servers_keep_failing_on_is_deferred(pool: PgPool) -> sqlx::Result<()> {
    let a = FakeAsr::start(vec![Answer::Status(500, "broken")]);
    let b = FakeAsr::start(vec![Answer::Status(500, "broken")]);
    let (_root, _fence, mut t, calls) = site(&pool, 1, &a.url, 1).await;
    let mut both = settings(&a.url, 1);
    both.servers.push(Server {
        url: b.url.clone(),
        weight: 1,
        api: Default::default(),
        model: None,
        locale: None,
    });
    t.set(Some(both));
    assert_eq!(t.fill().await?, 1);
    match one(&mut t).await {
        Outcome::ServerDown { deferred, .. } => assert!(!deferred),
        other => panic!("{other:?}"),
    }
    assert!(t.server_states()[1].cooling_for.is_none());
    assert_eq!(t.fill().await?, 1);
    match one(&mut t).await {
        Outcome::ServerDown { call, deferred, .. } => {
            assert_eq!(call, calls[0].0);
            assert!(deferred);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(queued(&pool).await, [(calls[0].0, 0, "queued".to_string())]);
    let ahead: f64 = sqlx::query_scalar(
        "SELECT extract(epoch FROM next_try_at - now())::float8 FROM transcription_queue",
    )
    .fetch_one(&pool)
    .await?;
    assert!((50.0..=61.0).contains(&ahead), "{ahead}");
    assert_eq!(t.fill().await?, 0);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn a_failing_write_is_not_sent_again_for_5_s(pool: PgPool) -> sqlx::Result<()> {
    let server = FakeAsr::start(vec![Answer::Text("Engine 5")]);
    let (_root, _fence, mut t, _calls) = site(&pool, 1, &server.url, 1).await;
    sqlx::query(
        "CREATE FUNCTION refuse() RETURNS trigger LANGUAGE plpgsql AS \
         $$ BEGIN RAISE EXCEPTION 'refused for the test'; END $$",
    )
    .execute(&pool)
    .await?;
    sqlx::query(
        "CREATE TRIGGER refuse BEFORE INSERT ON transcripts \
         FOR EACH ROW EXECUTE FUNCTION refuse()",
    )
    .execute(&pool)
    .await?;
    assert_eq!(t.fill().await?, 1);
    let done = tokio::time::timeout(Duration::from_secs(10), t.next_done())
        .await
        .unwrap()
        .unwrap();
    assert!(t.settle(done).await.is_err());
    assert_eq!(t.fill().await?, 0, "held");
    tokio::time::sleep(Duration::from_millis(5500)).await;
    sqlx::query("DROP TRIGGER refuse ON transcripts")
        .execute(&pool)
        .await?;
    assert_eq!(t.fill().await?, 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn an_azure_server_gets_its_key_and_its_own_model_and_that_model_is_kept(
    pool: PgPool,
) -> sqlx::Result<()> {
    let server = FakeAsr::start(vec![Answer::Text("Medic 7 en route.")]);
    let (_root, fence, _plain, calls) = site(&pool, 1, &server.url, 1).await;
    let keys = Keys {
        openai: Some("key-1".to_string()),
        azure_openai: Some("az-1".to_string()),
        azure_speech: None,
    };
    let mut t = Transcriber::new(pool.clone(), fence, Client::new(keys));
    let mut azure = settings(&server.url, 1);
    azure.servers[0].api = scannerpulse::asr::Api::AzureOpenai;
    azure.servers[0].model = Some("whisper-deployment".to_string());
    t.set(Some(azure));
    assert_eq!(t.fill().await?, 1);
    assert_eq!(
        one(&mut t).await,
        Outcome::Written(calls[0].0, Written::Text)
    );
    let sent = server.requests()[0].to_lowercase();
    assert!(
        sent.contains("api-key: az-1") && !sent.contains("key-1"),
        "{sent}"
    );
    assert!(sent.contains("whisper-deployment") && !sent.contains("model-x"));
    let model: String = sqlx::query_scalar("SELECT model FROM transcripts")
        .fetch_one(&pool)
        .await?;
    assert_eq!(model, "whisper-deployment");
    Ok(())
}

/// A list of one street: 1200 to 1298 North Larkmoor Avenue.
async fn one_street(pool: &PgPool) {
    let block = Block {
        name: "Larkmoor".to_string(),
        direction: "N".to_string(),
        kind: "Ave".to_string(),
        low: 1200,
        high: 1298,
    };
    let mut conn = pool.acquire().await.unwrap();
    streets::replace(&mut conn, &[block]).await.unwrap();
}

async fn the_text(pool: &PgPool) -> String {
    sqlx::query_scalar("SELECT text FROM transcripts")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[sqlx::test(migrations = "./migrations")]
async fn a_misheard_street_is_heard_again_and_corrected(pool: PgPool) -> sqlx::Result<()> {
    one_street(&pool).await;
    let asr = FakeAsr::start(vec![
        Answer::Text("Engine 3, 1200 North Larkmore Avenue, a lift assist."),
        Answer::Text("1200 North Larkmoor Avenue."),
    ]);
    let (_root, _fence, mut t, calls) = site(&pool, 1, &asr.url, 1).await;
    t.fill().await?;
    assert_eq!(
        one(&mut t).await,
        Outcome::Written(calls[0].0, Written::Text)
    );
    assert_eq!(
        the_text(&pool).await,
        "Engine 3, 1200 North Larkmoor Avenue, a lift assist."
    );
    let requests = asr.requests();
    assert_eq!(requests.len(), 2);
    assert!(!requests[0].contains("Larkmoor"));
    assert!(requests[1].contains("\r\n\r\n1200 North Larkmoor.\r\n"));
    assert!(requests[1].contains("audio of call 0"));
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn a_second_listen_that_fails_or_disagrees_costs_the_call_nothing(
    pool: PgPool,
) -> sqlx::Result<()> {
    one_street(&pool).await;
    let heard = "1200 North Larkmore Avenue";
    let (_root, _fence, mut t, calls) = site(&pool, 1, "http://192.0.2.1/", 1).await;
    for second in [
        Answer::Text("1200 North Larkmere Avenue"),
        Answer::Text(""),
        Answer::Status(500, "down"),
        Answer::Status(400, "refused"),
        Answer::Raw("no json"),
    ] {
        let asr = FakeAsr::start(vec![Answer::Text(heard), second.clone()]);
        t.set(Some(settings(&asr.url, 1)));
        t.fill().await?;
        let done = one(&mut t).await;
        assert_eq!(
            done,
            Outcome::Written(calls[0].0, Written::Text),
            "{second:?}"
        );
        assert!(asr.requests().len() > 1, "{second:?}");
        assert_eq!(the_text(&pool).await, heard, "{second:?}");
        assert!(t.server_states()[0].cooling_for.is_none(), "{second:?}");
        assert_eq!(queued(&pool).await, []);
        sqlx::query("DELETE FROM transcripts")
            .execute(&pool)
            .await?;
        sqlx::query(
            "INSERT INTO transcription_queue (call_id, started_at, queued_at, next_try_at, state) \
             VALUES ($1, $2, now(), now(), 'queued')",
        )
        .bind(calls[0].0)
        .bind(calls[0].1)
        .execute(&pool)
        .await?;
    }
    Ok(())
}

/// Its addresses are not on the list, so a street that sounds alike would
/// replace a right name.
#[sqlx::test(migrations = "./migrations")]
async fn a_talkgroup_whose_street_list_is_off_keeps_its_street_names(
    pool: PgPool,
) -> sqlx::Result<()> {
    one_street(&pool).await;
    let heard = "1200 North Larkmore Avenue";
    let asr = FakeAsr::start(vec![Answer::Text(heard)]);
    let (_root, _fence, mut t, calls) = site(&pool, 1, &asr.url, 1).await;
    sqlx::query("UPDATE talkgroups SET streets = false")
        .execute(&pool)
        .await?;
    t.fill().await?;
    assert_eq!(
        one(&mut t).await,
        Outcome::Written(calls[0].0, Written::Text)
    );
    assert_eq!(the_text(&pool).await, heard);
    assert_eq!(asr.requests().len(), 1);
    Ok(())
}

#[sqlx::test(migrations = "./migrations")]
async fn without_a_street_list_a_call_is_heard_once(pool: PgPool) -> sqlx::Result<()> {
    let asr = FakeAsr::start(vec![Answer::Text("1200 North Larkmore Avenue")]);
    let (_root, _fence, mut t, _) = site(&pool, 1, &asr.url, 1).await;
    t.fill().await?;
    one(&mut t).await;
    assert_eq!(asr.requests().len(), 1);
    Ok(())
}
