mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use chrono::{DateTime, TimeZone, Utc};
use http_body_util::BodyExt;
use scannerpulse::mp3;
use scannerpulse::web::{self, AppState};
use sqlx::PgPool;
use tempfile::TempDir;
use tower::ServiceExt;

fn at(hour: u32, minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2031, 3, 1, hour, minute, 0).unwrap()
}

async fn send(
    pool: &PgPool,
    request: Request<Body>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let app = web::router(AppState::new(pool.clone()));
    let response = app.oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, headers, body.to_vec())
}

fn post(json: serde_json::Value) -> Request<Body> {
    Request::post("/api/export/timeline")
        .header("content-type", "application/json")
        .body(Body::from(json.to_string()))
        .unwrap()
}

/// The zip's entries, in order, read back from the stored zip.
fn entries(data: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut pos = 0;
    while data[pos..pos + 4] == 0x0403_4b50u32.to_le_bytes() {
        let size = u32::from_le_bytes(data[pos + 18..pos + 22].try_into().unwrap()) as usize;
        let name_len = u16::from_le_bytes(data[pos + 26..pos + 28].try_into().unwrap()) as usize;
        let name = String::from_utf8(data[pos + 30..pos + 30 + name_len].to_vec()).unwrap();
        let body = data[pos + 30 + name_len..pos + 30 + name_len + size].to_vec();
        out.push((name, body));
        pos += 30 + name_len + size;
    }
    out
}

/// SYSA/127 `Dispatch` and SYSA/9 `Fire`; returns their ids.
async fn talkgroups(pool: &PgPool) -> (i32, i32) {
    let dispatch = common::talkgroup(pool, "SYSA", 127).await;
    let fire = common::talkgroup(pool, "SYSA", 9).await;
    sqlx::query(
        "UPDATE talkgroups SET name = CASE number WHEN 127 THEN 'Dispatch' ELSE 'Fire' END",
    )
    .execute(pool)
    .await
    .unwrap();
    (dispatch, fire)
}

/// A call of `talkgroup` at `started`, 100 ms long, whose file has `frames`
/// frames, or none when `frames` is `None`.
async fn call_with_file(
    pool: &PgPool,
    root: &TempDir,
    talkgroup: i32,
    started: DateTime<Utc>,
    frames: Option<usize>,
) {
    let rel_path = format!("call-{talkgroup}-{}.mp3", started.timestamp());
    if let Some(n) = frames {
        let mut frame = common::frame();
        frame[100] = 0xAB;
        std::fs::write(root.path().join(&rel_path), frame.repeat(n)).unwrap();
    }
    scannerpulse::store::ensure_partition(pool, started)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO calls (started_at, duration_ms, talkgroup_id, source_id, location_id, rel_path) \
         SELECT $1, 100, $2, (SELECT id FROM sources LIMIT 1), (SELECT id FROM locations LIMIT 1), $3",
    )
    .bind(started)
    .bind(talkgroup)
    .bind(rel_path)
    .execute(pool)
    .await
    .unwrap();
}

async fn seeded(pool: &PgPool) -> (TempDir, i32, i32) {
    let root = tempfile::tempdir().unwrap();
    common::seed_places(pool, root.path(), root.path()).await;
    let (dispatch, fire) = talkgroups(pool).await;
    (root, dispatch, fire)
}

fn ask(dispatch: i32, fire: i32) -> serde_json::Value {
    serde_json::json!({
        "talkgroups": format!("{dispatch},{fire}"),
        "from": "2031-03-01T12:00:00Z",
        "until": "2031-03-01T14:00:00Z",
    })
}

#[sqlx::test(migrations = "./migrations")]
async fn separate_files_per_talkgroup_per_hour(pool: PgPool) {
    let (root, dispatch, fire) = seeded(&pool).await;
    call_with_file(&pool, &root, dispatch, at(12, 10), Some(5)).await;
    call_with_file(&pool, &root, dispatch, at(13, 20), Some(5)).await;
    let (status, headers, body) = send(&pool, post(ask(dispatch, fire))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "application/zip");
    assert_eq!(headers["x-export-missing"], "0");
    assert_eq!(headers["x-export-skipped"], "0");
    assert_eq!(headers["x-export-overlaps"], "0");
    let disposition = headers["content-disposition"].to_str().unwrap();
    assert!(
        disposition.contains("TG-127-SYSA,9-SYSA.zip"),
        "{disposition}"
    );
    let files = entries(&body);
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "20310301_120000_130000_SYSA_127_Dispatch.mp3",
            "20310301_130000_140000_SYSA_127_Dispatch.mp3",
            "20310301_120000_130000_SYSA_9_Fire.mp3",
            "20310301_130000_140000_SYSA_9_Fire.mp3",
        ]
    );
    for (_, data) in &files {
        assert_eq!(mp3::stream(data).unwrap().frames, 100_000);
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn combined_is_one_mka_per_hour(pool: PgPool) {
    let (root, dispatch, fire) = seeded(&pool).await;
    call_with_file(&pool, &root, dispatch, at(12, 10), Some(5)).await;
    call_with_file(&pool, &root, dispatch, at(13, 20), Some(5)).await;
    let mut json = ask(dispatch, fire);
    json["mode"] = "combined".into();
    let (status, _, body) = send(&pool, post(json)).await;
    assert_eq!(status, StatusCode::OK);
    let files = entries(&body);
    let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "20310301_120000_130000_SYSA_combined.mka",
            "20310301_130000_140000_SYSA_combined.mka",
        ]
    );
    for (_, data) in &files {
        assert_eq!(data[..4], [0x1A, 0x45, 0xDF, 0xA3]);
        // Each track is named "system number name" (EBML Name, id 0x536E).
        for want in ["SYSA 127 Dispatch", "SYSA 9 Fire"] {
            let mut needle = vec![0x53, 0x6E, 0x80 | want.len() as u8];
            needle.extend_from_slice(want.as_bytes());
            assert!(data.windows(needle.len()).any(|w| w == needle), "{want}");
        }
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn a_missing_file_leaves_silence_and_is_counted(pool: PgPool) {
    let (root, dispatch, _) = seeded(&pool).await;
    call_with_file(&pool, &root, dispatch, at(12, 0), None).await;
    // 36 ms frames: 10 minutes is frame 16_667 (600 s / 0.036 s).
    call_with_file(&pool, &root, dispatch, at(12, 10), Some(3)).await;
    let json = serde_json::json!({
        "talkgroups": dispatch.to_string(),
        "from": "2031-03-01T12:00:00Z",
        "until": "2031-03-01T13:00:00Z",
    });
    let (status, headers, body) = send(&pool, post(json)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["x-export-missing"], "1");
    let files = entries(&body);
    assert_eq!(files.len(), 1);
    let audio = &files[0].1;
    assert_eq!(mp3::stream(audio).unwrap().frames, 100_000);
    // The call's frames carry a payload; the padding is all zeros.
    let own: Vec<usize> = (0..100_000)
        .filter(|i| audio[i * 144 + 4..(i + 1) * 144].contains(&0xAB))
        .collect();
    assert_eq!(own, [16_667, 16_668, 16_669]);
}

#[sqlx::test(migrations = "./migrations")]
async fn limits_are_refused(pool: PgPool) {
    let (_root, dispatch, fire) = seeded(&pool).await;
    let from = "2031-03-01T12:00:00Z";
    for (json, want) in [
        (
            serde_json::json!({ "from": from, "until": "2031-03-01T13:00:00Z" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            serde_json::json!({ "talkgroups": dispatch.to_string(), "from": from }),
            StatusCode::BAD_REQUEST,
        ),
        (
            serde_json::json!({
                "talkgroups": format!("{dispatch},{fire}"),
                "from": from,
                "until": "2031-03-02T01:00:00Z",
            }),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
        (
            serde_json::json!({
                "talkgroups": dispatch.to_string(),
                "from": from,
                "until": "2031-03-01T13:00:00Z",
                "mode": "x",
            }),
            StatusCode::BAD_REQUEST,
        ),
        (
            serde_json::json!({
                "talkgroups": "99999",
                "from": from,
                "until": "2031-03-01T13:00:00Z",
            }),
            StatusCode::BAD_REQUEST,
        ),
    ] {
        let (status, _, body) = send(&pool, post(json.clone())).await;
        assert_eq!(status, want, "{json} {}", String::from_utf8_lossy(&body));
    }
}

#[sqlx::test(migrations = "./migrations")]
async fn search_text_is_refused(pool: PgPool) {
    let (_root, dispatch, _) = seeded(&pool).await;
    let json = serde_json::json!({
        "talkgroups": dispatch.to_string(),
        "from": "2031-03-01T12:00:00Z",
        "until": "2031-03-01T13:00:00Z",
        "q": "fire",
    });
    let (status, _, body) = send(&pool, post(json)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(String::from_utf8_lossy(&body).contains("clear the search text"));
}

#[sqlx::test(migrations = "./migrations")]
async fn the_repeated_hour_has_its_offset(pool: PgPool) {
    let (_root, dispatch, _) = seeded(&pool).await;
    sqlx::query("INSERT INTO settings (key, value) VALUES ('time_zone', '\"America/Chicago\"')")
        .execute(&pool)
        .await
        .unwrap();
    let json = serde_json::json!({
        "talkgroups": dispatch.to_string(),
        "from": "2026-11-01T05:30:00Z",
        "until": "2026-11-01T08:30:00Z",
    });
    let (status, _, body) = send(&pool, post(json)).await;
    assert_eq!(status, StatusCode::OK);
    let names: Vec<String> = entries(&body).into_iter().map(|(n, _)| n).collect();
    assert_eq!(names.len(), 4, "{names:?}");
    assert_eq!(
        names
            .iter()
            .filter(|n| n.starts_with("20261101_010000-0500_")
                || n.starts_with("20261101_010000-0600_"))
            .count(),
        2,
        "{names:?}"
    );
}
