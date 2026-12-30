//! One request to a transcription server: a multipart POST of the audio.
//! Three APIs are spoken: an OpenAI-compatible server (`/v1/audio/transcriptions`,
//! JSON answer with `text`), Azure OpenAI (the same form, key in `api-key`)
//! and Azure AI Speech fast transcription (`audio` + `definition` parts, answer
//! with `combinedPhrases`).

use std::time::Duration;

use reqwest::multipart::{Form, Part};

/// How long the connection to a server may take. A server that is switched
/// off sends nothing back, so this keeps the wait short.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// The largest answer read from a server.
pub const MAX_ANSWER_BYTES: usize = 1 << 20;

/// The longest text kept from an answer, cut at a character boundary.
pub const MAX_TEXT_BYTES: usize = 64 << 10;

/// The API a transcription server speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Api {
    /// An OpenAI-compatible server such as Speaches; the key, when set, is a
    /// bearer token.
    #[default]
    Openai,
    /// Azure OpenAI (`.../openai/v1/audio/transcriptions`, model = the
    /// deployment, or `.../openai/deployments/NAME/audio/transcriptions?api-version=...`);
    /// the key goes in `api-key`.
    AzureOpenai,
    /// Azure AI Speech fast transcription
    /// (`.../speechtotext/transcriptions:transcribe?api-version=...`); the key
    /// goes in `Ocp-Apim-Subscription-Key`, the terms are sent as a phrase list.
    AzureSpeech,
}

impl Api {
    /// The name in settings and on the command line.
    pub fn name(self) -> &'static str {
        match self {
            Api::Openai => "openai",
            Api::AzureOpenai => "azure-openai",
            Api::AzureSpeech => "azure-speech",
        }
    }

    pub fn from_name(name: &str) -> Option<Api> {
        [Api::Openai, Api::AzureOpenai, Api::AzureSpeech]
            .into_iter()
            .find(|api| api.name() == name)
    }

    /// The environment variable that holds this API's key.
    pub fn key_variable(self) -> &'static str {
        match self {
            Api::Openai => "SCANNERPULSE_TRANSCRIPTION_API_KEY",
            Api::AzureOpenai => "SCANNERPULSE_AZURE_OPENAI_KEY",
            Api::AzureSpeech => "SCANNERPULSE_AZURE_SPEECH_KEY",
        }
    }
}

/// The keys, one per API, from the environment: keys never go in the
/// database. Debug never shows them.
#[derive(Clone, Default)]
pub struct Keys {
    pub openai: Option<String>,
    pub azure_openai: Option<String>,
    pub azure_speech: Option<String>,
}

impl Keys {
    pub fn from_env() -> Keys {
        let read = |api: Api| {
            std::env::var(api.key_variable())
                .ok()
                .map(|key| key.trim().to_string())
                .filter(|key| !key.is_empty())
        };
        Keys {
            openai: read(Api::Openai),
            azure_openai: read(Api::AzureOpenai),
            azure_speech: read(Api::AzureSpeech),
        }
    }

    fn get(&self, api: Api) -> Option<&str> {
        match api {
            Api::Openai => self.openai.as_deref(),
            Api::AzureOpenai => self.azure_openai.as_deref(),
            Api::AzureSpeech => self.azure_speech.as_deref(),
        }
    }
}

impl std::fmt::Debug for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let shown = |key: &Option<String>| if key.is_some() { "set" } else { "unset" };
        f.debug_struct("Keys")
            .field("openai", &shown(&self.openai))
            .field("azure_openai", &shown(&self.azure_openai))
            .field("azure_speech", &shown(&self.azure_speech))
            .finish()
    }
}

/// What one request asks for.
#[derive(Debug, Clone, Copy)]
pub struct Request<'a> {
    pub api: Api,
    /// The server's transcription URL, for example
    /// `http://host:8000/v1/audio/transcriptions`.
    pub url: &'a str,
    /// Not sent to Azure AI Speech.
    pub model: &'a str,
    /// OpenAI APIs only.
    pub language: Option<&'a str>,
    /// OpenAI APIs only (the terms are already in it).
    pub prompt: Option<&'a str>,
    /// Azure AI Speech only: its locale, for example `en-US`.
    pub locale: Option<&'a str>,
    /// Azure AI Speech only: sent as the phrase list.
    pub terms: &'a [String],
    /// The limit on the whole request, the transcription included.
    pub timeout: Duration,
}

/// What a server heard in a call.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Heard {
    /// Trimmed; empty when the server heard no speech.
    pub text: String,
    /// The mean log probability of the words, 0 or below (nearer 0 is surer);
    /// `None` when the server does not say.
    pub confidence: Option<f32>,
}

/// Why a request gave no text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AsrError {
    /// The server's fault: it refused, did not answer in time, answered 5xx,
    /// or answered without text, or it refused the key (401, 403), the path
    /// (404), the request's time (408) or the rate (429). The call is not to
    /// blame.
    Server(String),
    /// The server refused this call (any other 4xx): it counts against the
    /// call.
    Call(String),
    /// The audio could not be read: it counts against the call.
    Audio(String),
}

impl std::fmt::Display for AsrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AsrError::Server(why) | AsrError::Call(why) | AsrError::Audio(why) => {
                write!(f, "{why}")
            }
        }
    }
}

/// Sends the requests, each with the key of its server's API.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    keys: Keys,
}

impl Client {
    pub fn new(keys: Keys) -> Client {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .unwrap_or_default();
        Client { http, keys }
    }

    /// Transcribes `audio`, the bytes of the file named `file_name`.
    ///
    /// An OpenAI-compatible server is asked for `verbose_json`, the answer
    /// that says how sure it was. Some models refuse that format, so a call
    /// refused with it is asked once more without it before it is blamed.
    pub async fn transcribe(
        &self,
        request: &Request<'_>,
        file_name: &str,
        audio: Vec<u8>,
    ) -> Result<Heard, AsrError> {
        if request.api != Api::Openai {
            return self.ask(request, file_name, audio, false).await;
        }
        match self.ask(request, file_name, audio.clone(), true).await {
            Err(AsrError::Call(_)) => self.ask(request, file_name, audio, false).await,
            other => other,
        }
    }

    async fn ask(
        &self,
        request: &Request<'_>,
        file_name: &str,
        audio: Vec<u8>,
        verbose: bool,
    ) -> Result<Heard, AsrError> {
        let file = Part::bytes(audio)
            .file_name(file_name.to_string())
            .mime_str("audio/mpeg")
            .map_err(|error| AsrError::Audio(error.to_string()))?;
        let key = self.keys.get(request.api);
        if key.is_none() && request.api != Api::Openai {
            return Err(AsrError::Server(format!(
                "no key: set {}",
                request.api.key_variable()
            )));
        }
        let form = match request.api {
            Api::Openai | Api::AzureOpenai => {
                let mut form = Form::new()
                    .text("model", request.model.to_string())
                    .part("file", file);
                if let Some(language) = request.language {
                    form = form.text("language", language.to_string());
                }
                if let Some(prompt) = request.prompt {
                    form = form.text("prompt", prompt.to_string());
                }
                if verbose {
                    form = form.text("response_format", "verbose_json");
                }
                form
            }
            Api::AzureSpeech => Form::new()
                .part("audio", file)
                .text("definition", speech_definition(request).to_string()),
        };
        let mut post = self
            .http
            .post(request.url)
            .timeout(request.timeout)
            .multipart(form);
        if let Some(key) = key {
            post = match request.api {
                Api::Openai => post.bearer_auth(key),
                Api::AzureOpenai => post.header("api-key", key),
                Api::AzureSpeech => post.header("Ocp-Apim-Subscription-Key", key),
            };
        }
        let mut answer = post
            .send()
            .await
            .map_err(|error| AsrError::Server(describe(&error)))?;
        let status = answer.status();
        let mut body = Vec::new();
        while let Some(chunk) = answer
            .chunk()
            .await
            .map_err(|error| AsrError::Server(describe(&error)))?
        {
            if body.len() + chunk.len() > MAX_ANSWER_BYTES {
                return Err(AsrError::Server("an answer larger than 1 MiB".to_string()));
            }
            body.extend_from_slice(&chunk);
        }
        if status.is_client_error() && !servers_fault(status) {
            return Err(AsrError::Call(format!("{status}: {}", excerpt(&body))));
        }
        if !status.is_success() {
            return Err(AsrError::Server(format!("{status}: {}", excerpt(&body))));
        }
        let value = serde_json::from_slice::<serde_json::Value>(&body).ok();
        let text = value
            .as_ref()
            .and_then(|value| match request.api {
                Api::Openai | Api::AzureOpenai => value
                    .get("text")
                    .and_then(|t| t.as_str())
                    .map(str::to_string),
                Api::AzureSpeech => speech_text(value),
            })
            .ok_or_else(|| {
                AsrError::Server(format!("an answer without text: {}", excerpt(&body)))
            })?;
        let mut text = clean(&text);
        if text.len() > MAX_TEXT_BYTES {
            let mut at = MAX_TEXT_BYTES;
            while !text.is_char_boundary(at) {
                at -= 1;
            }
            text.truncate(at);
        }
        Ok(Heard {
            text: text.trim().to_string(),
            confidence: value.as_ref().and_then(confidence),
        })
    }
}

/// The mean `avg_logprob` of a `verbose_json` answer's segments, each weighted
/// by its length; `None` when no segment has one.
fn confidence(value: &serde_json::Value) -> Option<f32> {
    let (mut sum, mut weights) = (0.0, 0.0);
    for segment in value.get("segments")?.as_array()? {
        let number = |key: &str| segment.get(key).and_then(|v| v.as_f64());
        let Some(logprob) = number("avg_logprob") else {
            continue;
        };
        // A segment without a length still counts a little.
        let length = number("end").unwrap_or(0.0) - number("start").unwrap_or(0.0);
        let weight = length.max(0.01);
        sum += logprob * weight;
        weights += weight;
    }
    let mean = (sum / weights) as f32;
    mean.is_finite().then_some(mean)
}

/// Azure AI Speech's `definition` part: the locale and, when there are
/// terms, the phrase list.
fn speech_definition(request: &Request<'_>) -> serde_json::Value {
    let mut definition = serde_json::json!({
        "locales": [request.locale.unwrap_or(DEFAULT_LOCALE)],
    });
    let phrases: Vec<&str> = request
        .terms
        .iter()
        .map(|term| term.trim())
        .filter(|term| !term.is_empty())
        .collect();
    if !phrases.is_empty() {
        definition["phraseList"] = serde_json::json!({ "phrases": phrases });
    }
    definition
}

/// The locale sent to Azure AI Speech when the server names none.
pub const DEFAULT_LOCALE: &str = "en-US";

/// Azure AI Speech's text: its combined phrases, one per channel, joined.
/// An answer with no `combinedPhrases` field is not an answer; an empty list
/// is silence.
fn speech_text(value: &serde_json::Value) -> Option<String> {
    let phrases = value.get("combinedPhrases")?.as_array()?;
    let texts: Vec<&str> = phrases
        .iter()
        .filter_map(|phrase| phrase.get("text").and_then(|t| t.as_str()))
        .collect();
    Some(texts.join(" "))
}

/// `text` without NUL and the other control characters but `\n` and `\t`:
/// a server's answer is not trusted.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect()
}

/// A 4xx that says the server or its setup is wrong, not the call: a refused
/// key, a wrong path, a request timeout or a rate limit.
fn servers_fault(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 401 | 403 | 404 | 408 | 429)
}

/// An error of the connection, in words.
fn describe(error: &reqwest::Error) -> String {
    if error.is_timeout() {
        "the server did not answer in time".to_string()
    } else if error.is_connect() {
        format!("the server cannot be reached: {error}")
    } else {
        error.to_string()
    }
}

/// The start of an answer's body, for an error message.
fn excerpt(body: &[u8]) -> String {
    let text = clean(&String::from_utf8_lossy(body));
    let text = text.trim();
    match text.char_indices().nth(200) {
        Some((at, _)) => format!("{}...", &text[..at]),
        None => text.to_string(),
    }
}
