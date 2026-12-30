mod common;

use std::time::Duration;

use common::{Answer, FakeAsr};
use scannerpulse::asr::{Api, AsrError, Client, Heard, Keys, Request};

fn request<'a>(url: &'a str, timeout: Duration) -> Request<'a> {
    Request {
        api: Api::Openai,
        url,
        model: "model-x",
        language: Some("en"),
        prompt: Some("Engine 5, Main Street"),
        locale: None,
        terms: &[],
        timeout,
    }
}

fn heard(text: &str, confidence: Option<f32>) -> Heard {
    Heard {
        text: text.to_string(),
        confidence,
    }
}

#[tokio::test]
async fn the_text_comes_back_trimmed_and_the_request_carries_every_field() {
    let server = FakeAsr::start(vec![Answer::Text("  Engine 5 responding.  ")]);
    let client = Client::new(Keys {
        openai: Some("key-1".to_string()),
        azure_openai: Some("az-1".to_string()),
        azure_speech: Some("sp-1".to_string()),
    });
    let text = client
        .transcribe(
            &request(&server.url, Duration::from_secs(5)),
            "call.mp3",
            b"ID3audio".to_vec(),
        )
        .await;
    assert_eq!(text, Ok(heard("Engine 5 responding.", None)));
    let sent = &server.requests()[0];
    assert!(sent.starts_with("POST /v1/audio/transcriptions "), "{sent}");
    assert!(sent.to_lowercase().contains("authorization: bearer key-1"));
    assert!(
        !sent.contains("az-1") && !sent.contains("sp-1"),
        "only this API's key is sent"
    );
    for part in [
        "name=\"model\"",
        "model-x",
        "name=\"language\"",
        "name=\"prompt\"",
        "Engine 5, Main Street",
        "filename=\"call.mp3\"",
        "ID3audio",
    ] {
        assert!(sent.contains(part), "{part} missing");
    }
}

#[tokio::test]
async fn no_key_no_language_and_no_prompt_are_left_out() {
    let server = FakeAsr::start(vec![Answer::Text("")]);
    let client = Client::new(Keys::default());
    let bare = Request {
        api: Api::Openai,
        url: &server.url,
        model: "model-x",
        language: None,
        prompt: None,
        locale: None,
        terms: &[],
        timeout: Duration::from_secs(5),
    };
    assert_eq!(
        client.transcribe(&bare, "c.mp3", vec![1]).await,
        Ok(heard("", None))
    );
    let sent = &server.requests()[0];
    assert!(!sent.to_lowercase().contains("authorization"));
    assert!(!sent.contains("name=\"language\""));
    assert!(!sent.contains("name=\"prompt\""));
}

#[tokio::test]
async fn a_4xx_is_the_call_s_fault() {
    let server = FakeAsr::start(vec![Answer::Status(400, "{\"error\": \"bad audio\"}")]);
    match Client::new(Keys::default())
        .transcribe(
            &request(&server.url, Duration::from_secs(5)),
            "c.mp3",
            vec![1],
        )
        .await
    {
        Err(AsrError::Call(why)) => {
            assert!(why.contains("400") && why.contains("bad audio"), "{why}")
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn a_5xx_an_answer_without_text_a_refusal_and_silence_are_the_server_s_fault() {
    let busy = FakeAsr::start(vec![Answer::Status(503, "busy")]);
    let odd = FakeAsr::start(vec![Answer::Raw("{\"txt\": 1}")]);
    let silent = FakeAsr::start(vec![Answer::Silent]);
    let refused = common::refused_url();
    let client = Client::new(Keys::default());
    for (url, timeout) in [
        (busy.url.as_str(), 5),
        (odd.url.as_str(), 5),
        (refused.as_str(), 5),
        (silent.url.as_str(), 1),
    ] {
        let result = client
            .transcribe(
                &request(url, Duration::from_secs(timeout)),
                "c.mp3",
                vec![1],
            )
            .await;
        assert!(
            matches!(result, Err(AsrError::Server(_))),
            "{url}: {result:?}"
        );
    }
}

#[tokio::test]
async fn an_auth_path_or_rate_limit_refusal_is_the_server_s_fault() {
    for code in [401u16, 403, 404, 408, 429] {
        let server = FakeAsr::start(vec![Answer::Status(code, "refused")]);
        let result = Client::new(Keys::default())
            .transcribe(
                &request(&server.url, Duration::from_secs(5)),
                "c.mp3",
                vec![1],
            )
            .await;
        match result {
            Err(AsrError::Server(why)) => assert!(why.contains(&code.to_string()), "{why}"),
            other => panic!("{code}: {other:?}"),
        }
    }
    let server = FakeAsr::start(vec![Answer::Status(422, "unprocessable")]);
    let result = Client::new(Keys::default())
        .transcribe(
            &request(&server.url, Duration::from_secs(5)),
            "c.mp3",
            vec![1],
        )
        .await;
    assert!(matches!(result, Err(AsrError::Call(_))), "{result:?}");
}

#[tokio::test]
async fn a_nul_in_the_text_or_in_an_error_body_is_taken_out() {
    let server = FakeAsr::start(vec![
        Answer::Raw(r#"{"text": "Engine\u0000 5"}"#),
        Answer::Status(400, "bad\0 audio"),
    ]);
    let client = Client::new(Keys::default());
    let ask = request(&server.url, Duration::from_secs(5));
    assert_eq!(
        client.transcribe(&ask, "c.mp3", vec![1]).await,
        Ok(heard("Engine 5", None))
    );
    match client.transcribe(&ask, "c.mp3", vec![1]).await {
        Err(AsrError::Call(why)) => {
            assert!(!why.contains('\0'), "{why:?}");
            assert!(why.contains("bad audio"), "{why:?}");
        }
        other => panic!("{other:?}"),
    }
}

fn azure_keys() -> Keys {
    Keys {
        openai: Some("key-1".to_string()),
        azure_openai: Some("az-1".to_string()),
        azure_speech: Some("sp-1".to_string()),
    }
}

#[tokio::test]
async fn azure_openai_sends_the_same_form_with_its_key_in_api_key() {
    let server = FakeAsr::start(vec![Answer::Text("Medic 7 en route.")]);
    let request = Request {
        api: Api::AzureOpenai,
        ..request(&server.url, Duration::from_secs(5))
    };
    let text = Client::new(azure_keys())
        .transcribe(&request, "call.mp3", b"ID3audio".to_vec())
        .await;
    assert_eq!(text, Ok(heard("Medic 7 en route.", None)));
    let sent = server.requests()[0].to_lowercase();
    assert!(sent.contains("api-key: az-1"), "{sent}");
    assert!(!sent.contains("authorization"), "no bearer token to Azure");
    assert!(!sent.contains("response_format"));
    for part in ["name=\"model\"", "name=\"prompt\"", "name=\"file\""] {
        assert!(sent.contains(part), "{part} missing");
    }
}

#[tokio::test]
async fn azure_speech_sends_audio_and_a_definition_and_reads_combined_phrases() {
    let server = FakeAsr::start(vec![Answer::Status(
        200,
        r#"{"durationMilliseconds": 3200, "combinedPhrases": [{"text": "Engine 5 on scene."}], "phrases": []}"#,
    )]);
    let terms = vec![
        "Engine 5".to_string(),
        " ".to_string(),
        "Medic 7".to_string(),
    ];
    let request = Request {
        api: Api::AzureSpeech,
        locale: Some("en-GB"),
        terms: &terms,
        ..request(&server.url, Duration::from_secs(5))
    };
    let text = Client::new(azure_keys())
        .transcribe(&request, "call.mp3", b"ID3audio".to_vec())
        .await;
    assert_eq!(text, Ok(heard("Engine 5 on scene.", None)));
    let sent = &server.requests()[0];
    let lower = sent.to_lowercase();
    assert!(lower.contains("ocp-apim-subscription-key: sp-1"), "{sent}");
    assert!(!lower.contains("authorization") && !lower.contains("api-key:"));
    assert!(sent.contains("name=\"audio\"") && sent.contains("ID3audio"));
    assert!(sent.contains("name=\"definition\""));
    assert!(sent.contains(r#""locales":["en-GB"]"#), "{sent}");
    assert!(
        sent.contains(r#""phraseList":{"phrases":["Engine 5","Medic 7"]}"#),
        "{sent}"
    );
    assert!(!sent.contains("name=\"model\"") && !sent.contains("name=\"prompt\""));
}

#[tokio::test]
async fn azure_speech_without_terms_sends_no_phrase_list_and_defaults_the_locale() {
    let server = FakeAsr::start(vec![Answer::Status(200, r#"{"combinedPhrases": []}"#)]);
    let request = Request {
        api: Api::AzureSpeech,
        ..request(&server.url, Duration::from_secs(5))
    };
    let text = Client::new(azure_keys())
        .transcribe(&request, "c.mp3", vec![1])
        .await;
    assert_eq!(text, Ok(heard("", None)), "no phrases is silence");
    let sent = &server.requests()[0];
    assert!(sent.contains(r#""locales":["en-US"]"#), "{sent}");
    assert!(!sent.contains("phraseList"));
}

#[tokio::test]
async fn an_azure_speech_answer_without_combined_phrases_is_the_server_s_fault() {
    let server = FakeAsr::start(vec![Answer::Status(200, r#"{"text": "wrong api"}"#)]);
    let request = Request {
        api: Api::AzureSpeech,
        ..request(&server.url, Duration::from_secs(5))
    };
    assert!(matches!(
        Client::new(azure_keys())
            .transcribe(&request, "c.mp3", vec![1])
            .await,
        Err(AsrError::Server(_))
    ));
}

#[tokio::test]
async fn an_azure_server_without_its_key_is_not_asked() {
    let server = FakeAsr::start(vec![Answer::Text("never")]);
    for api in [Api::AzureOpenai, Api::AzureSpeech] {
        let request = Request {
            api,
            ..request(&server.url, Duration::from_secs(5))
        };
        let only_openai = Keys {
            openai: Some("key-1".to_string()),
            ..Keys::default()
        };
        match Client::new(only_openai)
            .transcribe(&request, "c.mp3", vec![1])
            .await
        {
            Err(AsrError::Server(why)) => assert!(why.contains(api.key_variable()), "{why}"),
            other => panic!("{other:?}"),
        }
    }
    assert!(
        server.requests().is_empty(),
        "no request, so no other key leaks"
    );
}

#[test]
fn keys_never_show_in_debug() {
    let shown = format!("{:?}", Client::new(azure_keys()));
    assert!(
        !shown.contains("key-1") && !shown.contains("az-1") && !shown.contains("sp-1"),
        "{shown}"
    );
}

#[test]
fn api_names_round_trip() {
    for api in [Api::Openai, Api::AzureOpenai, Api::AzureSpeech] {
        assert_eq!(Api::from_name(api.name()), Some(api));
    }
    assert_eq!(Api::from_name("azure"), None);
}

#[tokio::test]
async fn a_verbose_answer_gives_the_confidence_weighted_by_the_segments_lengths() {
    let answer = r#"{"text": "Engine 5.", "segments": [
        {"start": 0.0, "end": 3.0, "avg_logprob": -0.2},
        {"start": 3.0, "end": 4.0, "avg_logprob": -1.0},
        {"start": 4.0, "end": 9.0}]}"#;
    let server = FakeAsr::start(vec![Answer::Raw(answer)]);
    let got = Client::new(Keys::default())
        .transcribe(
            &request(&server.url, Duration::from_secs(5)),
            "c.mp3",
            vec![1],
        )
        .await;
    assert_eq!(got, Ok(heard("Engine 5.", Some(-0.4))));
    let sent = &server.requests()[0];
    assert!(sent.contains("name=\"response_format\"") && sent.contains("verbose_json"));
}

#[tokio::test]
async fn a_server_that_refuses_the_verbose_format_is_asked_without_it() {
    let server = FakeAsr::start(vec![
        Answer::Status(400, "{\"error\": \"response_format\"}"),
        Answer::Text("Engine 5."),
    ]);
    let got = Client::new(Keys::default())
        .transcribe(
            &request(&server.url, Duration::from_secs(5)),
            "c.mp3",
            b"ID3audio".to_vec(),
        )
        .await;
    assert_eq!(got, Ok(heard("Engine 5.", None)));
    let sent = server.requests();
    assert_eq!(sent.len(), 2);
    assert!(!sent[1].contains("response_format") && sent[1].contains("ID3audio"));
}
