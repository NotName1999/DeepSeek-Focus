use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use collections::HashMap;
use credentials_provider::CredentialsProvider;
use futures::{
    AsyncReadExt as _, FutureExt as _, StreamExt as _,
    channel::{mpsc, oneshot},
    future::{BoxFuture, Shared},
    stream,
};
use gpui::{App, AppContext, AsyncApp, Context, Entity, SharedString, Task, Window};
use http_client::{
    AsyncBody, CustomHeaders, HttpClient, HttpRequestExt as _, Request, http::HeaderValue,
};
use language_model::{
    AuthenticateError, IconOrSvg, InlineDescription, InlineProviderSettings, LanguageModel,
    LanguageModelClient, LanguageModelCompletionError, LanguageModelCompletionStream,
    LanguageModelEffortLevel, LanguageModelId, LanguageModelName, LanguageModelProvider,
    LanguageModelProviderId, LanguageModelProviderName, LanguageModelProviderState,
    LanguageModelRequest, LanguageModelToolChoiceSupport, ModelRateLimiters,
    PromptCompactionStrategy, ProviderErrorCategory, ProviderSettingsView, VNC_PROVIDER_ID,
    VNC_PROVIDER_NAME, chat_completion::ChatCompletionEventMapper, unavailable_error,
};
use oauth_callback_server::OAuthCallbackParams;
use open_ai::completion::{ChatCompletionMaxTokensParameter, into_open_ai};
use rand::{TryRngCore as _, rngs::OsRng};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use ui::prelude::*;
use url::Url;

const API: &str = "https://vncheater.com/api/ai";
const IDE_VERSION: &str = match option_env!("RELEASE_VERSION") {
    Some(version) => version,
    None => "1.0.2",
};
const CLIENT_ID: &str = "vncheater-ide";
const SESSION_ENDED: &str = "Your VNCheater session is no longer valid. Please sign in again.";
static CREDENTIAL: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    let profile = Sha256::digest(paths::config_dir().as_os_str().as_encoded_bytes());
    format!(
        "deepseek-focus://vncheater/oauth/{}",
        URL_SAFE_NO_PAD.encode(profile)
    )
});

struct Login {
    verifier: String,
    state: String,
}

impl Login {
    fn new() -> Result<Self> {
        let mut verifier = [0; 64];
        let mut state = [0; 32];
        OsRng.try_fill_bytes(&mut verifier)?;
        OsRng.try_fill_bytes(&mut state)?;
        Ok(Self {
            verifier: URL_SAFE_NO_PAD.encode(verifier),
            state: URL_SAFE_NO_PAD.encode(state),
        })
    }

    fn authorize_url(&self, redirect_uri: &str) -> Result<Url> {
        let mut url = Url::parse("https://vncheater.com/oauth/ai/authorize")?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(self.verifier.as_bytes()));
        url.query_pairs_mut()
            .append_pair("client_id", CLIENT_ID)
            .append_pair("ide_version", IDE_VERSION)
            .append_pair("response_type", "code")
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("scope", "ai:models ai:chat")
            .append_pair("state", &self.state)
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair(
                "device_name",
                &format!("DeepSeek Focus ({})", std::env::consts::OS),
            );
        Ok(url)
    }

    async fn exchange(
        self,
        client: &dyn HttpClient,
        redirect_uri: &str,
        callback: OAuthCallbackParams,
    ) -> Result<Arc<str>> {
        ensure!(
            callback.state == self.state,
            "VNCheater sign-in state mismatch. Please try again."
        );
        ensure!(!callback.code.is_empty(), "Missing authorization code.");
        let body = json!({
            "grant_type": "authorization_code",
            "client_id": CLIENT_ID,
            "ide_version": IDE_VERSION,
            "code": callback.code,
            "code_verifier": self.verifier,
            "redirect_uri": redirect_uri,
        });
        let response = request(client, "oauth/token", None, Some(body)).await?;
        let token = response["access_token"]
            .as_str()
            .context("Missing VNCheater session token.")?;
        validate_token(token)?;
        Ok(token.into())
    }
}

fn validate_token(token: &str) -> Result<()> {
    ensure!(
        token.starts_with("vnc_ais_")
            && token.len() > 8
            && token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')),
        "Invalid VNCheater session. Please sign in again."
    );
    Ok(())
}

#[derive(Debug)]
struct ApiError {
    status: u16,
    revoked: bool,
    suspended: bool,
    invalid_input: bool,
    download_url: Option<Url>,
    retry_after: Option<std::time::Duration>,
    message: String,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ApiError {}

impl ApiError {
    fn new(status: u16, body: &[u8], retry_after: Option<&HeaderValue>) -> Self {
        let envelope = serde_json::from_slice::<Value>(body).unwrap_or_default();
        let code = envelope["error"]["code"].as_str().unwrap_or_default();
        let revoked = (status == 401
            && matches!(
                code,
                "session_expired" | "session_revoked" | "invalid_api_key"
            ))
            || (status == 403
                && matches!(
                    code,
                    "ai_access_revoked"
                        | "account_inactive"
                        | "session_revoked"
                        | "session_expired"
                ));
        let retry_after = retry_after.and_then(|value| value.to_str().ok()?.parse::<u64>().ok());
        let invalid_image = matches!(status, 400 | 422)
            && matches!(
                code,
                "unsupported_image"
                    | "unsupported_image_input"
                    | "vision_not_supported"
                    | "image_not_supported"
            );
        let invalid_effort = status == 400 && code == "reasoning_effort_not_allowed";
        let message = match status {
            _ if invalid_image => "This model rejected the image. Select a model with image support and retry.".into(),
            _ if invalid_effort => "This model no longer accepts the selected Thinking Effort. Refresh VNCheater models in Settings and choose an available level.".into(),
            400 if code == "invalid_grant" => "Authorization expired. Please sign in again.".into(),
            401 if revoked => SESSION_ENDED.into(),
            401 => "VNCheater could not verify your session (HTTP 401). Refresh your account in Settings.".into(),
            402 => {
                let scope = if code.starts_with("model_") {
                    "Model"
                } else {
                    "Account"
                };
                let reset = retry_after
                    .map(|seconds| format!(" Resets in {seconds} seconds."))
                    .unwrap_or_default();
                format!(
                    "{scope} spending limit reached.{reset} Open Quota next to the model selector for details."
                )
            }
            426 => version_message(&envelope["error"]),
            403 if code == "ai_suspended" => "VNCheater AI access is suspended.".into(),
            403 => "VNCheater AI access denied. Check your account permissions.".into(),
            429 => match retry_after {
                Some(seconds) => format!("Too many requests. Retry in {seconds} seconds."),
                None => "Too many requests. Please retry later.".into(),
            },
            502 | 503 => "VNCheater is temporarily unavailable. Please retry later.".into(),
            _ => format!("VNCheater request failed (HTTP {status})."),
        };
        Self {
            status,
            revoked,
            suspended: status == 403 && code == "ai_suspended",
            invalid_input: invalid_image || invalid_effort,
            download_url: download_url(&envelope["error"]),
            retry_after: retry_after
                .filter(|_| matches!(status, 429 | 502 | 503))
                .map(std::time::Duration::from_secs),
            message,
        }
    }
}

async fn request(
    client: &dyn HttpClient,
    path: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> Result<Value> {
    let mut builder = Request::builder()
        .method(if body.is_some() { "POST" } else { "GET" })
        .uri(format!("{API}/{path}"))
        .header("Accept", "application/json")
        .header("X-IDE-Client", CLIENT_ID)
        .header("X-IDE-Version", IDE_VERSION)
        .timeout(std::time::Duration::from_secs(30));
    if let Some(token) = token {
        let mut value = HeaderValue::from_str(&format!("Bearer {token}"))?;
        value.set_sensitive(true);
        builder = builder.header("Authorization", value);
    }
    let body = if let Some(body) = body {
        builder = builder.header("Content-Type", "application/json");
        AsyncBody::from(serde_json::to_vec(&body)?)
    } else {
        AsyncBody::default()
    };
    let mut response = client
        .send(builder.body(body)?)
        .await
        .context("Cannot reach VNCheater.")?;
    let mut bytes = Vec::new();
    response
        .body_mut()
        .take(8 * 1024 * 1024)
        .read_to_end(&mut bytes)
        .await?;
    if !response.status().is_success() {
        if response.status().as_u16() == 401 {
            match path {
                "oauth/me" | "oauth/revoke" => {}
                "oauth/token" => {
                    anyhow::bail!("VNCheater rejected the sign-in request. Please try again.")
                }
                _ => anyhow::bail!(
                    "VNCheater rejected the request (HTTP 401). Refresh your account in Settings."
                ),
            }
        }
        return Err(ApiError::new(
            response.status().as_u16(),
            &bytes,
            response.headers().get("retry-after"),
        )
        .into());
    }
    serde_json::from_slice(&bytes).context("Unexpected VNCheater response.")
}

async fn account_profile(client: &dyn HttpClient, token: &str) -> Result<Value> {
    let profile = request(client, "oauth/me", Some(token), None).await?;
    ensure!(
        profile.is_object(),
        "Invalid VNCheater account information."
    );
    if profile["account"]["is_suspended"] == true || profile["usage"]["is_suspended"] == true {
        return Err(ApiError::new(403, br#"{"error":{"code":"ai_suspended"}}"#, None).into());
    }
    Ok(profile)
}

// A model upstream can return its own 401, including for background title requests.
// Only the account endpoint can confirm that the IDE session itself was revoked.
async fn verify_chat_rejection(
    client: &dyn HttpClient,
    token: &str,
    model: &str,
    mut rejection: ApiError,
) -> ApiError {
    rejection.revoked = false;
    rejection.message = match account_profile(client, token).await {
        Ok(_) => format!(
            "VNCheater rejected the request for {model} (HTTP 401). Your session is active. Retry later or choose another model."
        ),
        Err(error) => {
            if let Ok(account_error) = error.downcast::<ApiError>()
                && (account_error.revoked || account_error.suspended || account_error.status == 426)
            {
                return account_error;
            }
            "VNCheater rejected the request (HTTP 401). Your session could not be verified. Refresh your account in Settings and retry.".into()
        }
    };
    rejection
}

#[derive(Clone)]
struct Model {
    quota: Option<Value>,
    language_model: LanguageModel,
    parallel_tools: bool,
}

fn limit(metadata: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|key| {
        [metadata, &metadata["limits"], &metadata["capabilities"]]
            .iter()
            .find_map(|source| {
                source[key]
                    .as_u64()
                    .or_else(|| source[key].as_str()?.parse().ok())
                    .filter(|value| *value > 0)
            })
    })
}

const CONTEXT_KEYS: &[&str] = &[
    "context_window",
    "context_length",
    "max_context_tokens",
    "max_token_count",
    "max_tokens",
    "max_input_tokens",
    "input_token_limit",
];
const OUTPUT_KEYS: &[&str] = &[
    "max_output_tokens",
    "max_completion_tokens",
    "output_token_limit",
];

fn input_limit(metadata: &Value) -> Option<u64> {
    limit(&metadata["context"], &["input_tokens"])
        .or_else(|| limit(metadata, &["max_input_tokens", "input_token_limit"]))
}

fn context_limit(metadata: &Value) -> Option<u64> {
    limit(&metadata["context"], &["window"])
        .or_else(|| limit(metadata, CONTEXT_KEYS))
        .or_else(|| input_limit(metadata))
}

fn output_limit(metadata: &Value) -> Option<u64> {
    limit(&metadata["context"], &["output_tokens"]).or_else(|| limit(metadata, OUTPUT_KEYS))
}

fn effort_value(level: &Value) -> Option<&str> {
    level
        .as_str()
        .or_else(|| level["effort"].as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("ultra"))
}

fn reasoning_levels(metadata: &Value) -> Option<&[Value]> {
    let sources = [metadata, &metadata["capabilities"]];
    if metadata["thinking"]["supported"] == false
        || sources.iter().any(|source| {
            ["supports_reasoning", "reasoning", "supports_thinking"]
                .iter()
                .any(|key| source[key] == false)
        })
    {
        return Some(&[]);
    }
    let thinking = &metadata["thinking"];
    if let Some(levels) = thinking["levels"]
        .as_array()
        .or_else(|| thinking["efforts"].as_array())
    {
        return Some(levels);
    }
    sources.into_iter().find_map(|source| {
        source["supported_reasoning_levels"]
            .as_array()
            .or_else(|| source["supported_reasoning_efforts"].as_array())
            .or_else(|| source["reasoning_efforts"].as_array())
            .map(Vec::as_slice)
    })
}

fn default_effort(metadata: &Value) -> Option<&str> {
    if let Some(default) = metadata["thinking"].get("default_effort") {
        return effort_value(default);
    }
    [metadata, &metadata["capabilities"]]
        .into_iter()
        .find_map(|source| {
            effort_value(&source["default_reasoning_level"])
                .or_else(|| effort_value(&source["default_reasoning_effort"]))
        })
}

fn effort_levels(metadata: &Value) -> Vec<LanguageModelEffortLevel> {
    let levels = reasoning_levels(metadata).unwrap_or_default();
    let default = default_effort(metadata).or_else(|| {
        levels
            .iter()
            .filter(|level| level["is_default"] == true)
            .find_map(effort_value)
    });
    let mut seen = collections::HashSet::default();
    levels
        .iter()
        .filter_map(|level| {
            let value = effort_value(level)?;
            if !seen.insert(value) {
                return None;
            }
            let label = level["label"]
                .as_str()
                .or_else(|| level["name"].as_str())
                .filter(|name| !name.trim().is_empty())
                .unwrap_or(value);
            Some(LanguageModelEffortLevel {
                name: label.to_owned().into(),
                value: value.to_owned().into(),
                description: level["description"]
                    .as_str()
                    .filter(|text| !text.trim().is_empty() && *text != label)
                    .map(|text| text.to_owned().into()),
                is_default: Some(value) == default,
                supports_disabling_thinking: None,
            })
        })
        .collect()
}

impl Model {
    fn parse(id: &str, metadata: &Value) -> Self {
        let known = open_ai::Model::from_id(id).ok();
        let context = context_limit(metadata)
            .or_else(|| known.as_ref().map(open_ai::Model::max_token_count))
            .unwrap_or(32_768);
        let input = input_limit(metadata).unwrap_or(context).min(context);
        let output = output_limit(metadata)
            .or_else(|| known.as_ref().and_then(open_ai::Model::max_output_tokens))
            .map(|size| size.min(context));
        let capability = |keys: &[&str]| {
            keys.iter().find_map(|key| {
                metadata[key]
                    .as_bool()
                    .or_else(|| metadata["capabilities"][key].as_bool())
            })
        };
        let tools =
            capability(&["supports_tools", "tools", "supports_function_calling"]).unwrap_or(true);
        let images = capability(&[
            "supports_images",
            "images",
            "vision",
            "supports_vision",
            "supports_image_input",
            "image_input",
            "multimodal",
        ])
        .or_else(|| {
            [
                &metadata["input_modalities"],
                &metadata["capabilities"]["input_modalities"],
                &metadata["architecture"]["input_modalities"],
                &metadata["modalities"]["input"],
            ]
            .into_iter()
            .find_map(|value| value.as_array())
            .map(|values| {
                values
                    .iter()
                    .any(|value| matches!(value.as_str(), Some("image" | "images")))
            })
        })
        .unwrap_or_else(|| {
            let name = id.rsplit('/').next().unwrap_or(id).to_ascii_lowercase();
            known.is_some()
                || [
                    "gpt-4o",
                    "gpt-4.1",
                    "gpt-5",
                    "gpt-6",
                    "claude-3",
                    "claude-sonnet-4",
                    "claude-opus-4",
                    "gemini-2",
                    "gemini-3",
                ]
                .iter()
                .any(|prefix| name.starts_with(prefix))
        });
        let effort_levels = effort_levels(metadata);
        let display = metadata["display_name"]
            .as_str()
            .or_else(|| metadata["name"].as_str())
            .unwrap_or(id);
        Self {
            quota: metadata
                .get("user_quota")
                .filter(|quota| quota.is_object())
                .cloned(),
            parallel_tools: tools
                && capability(&["parallel_tool_calls", "supports_parallel_tool_calls"])
                    .unwrap_or(false),
            language_model: LanguageModel {
                supports_tools: tools,
                supports_images: images,
                supports_streaming_tools: tools,
                supports_split_token_display: true,
                supports_thinking: !effort_levels.is_empty(),
                supported_effort_levels: effort_levels.into(),
                tool_choice_support: LanguageModelToolChoiceSupport {
                    auto: tools,
                    any: tools,
                    none: true,
                },
                prompt_compaction_strategy: PromptCompactionStrategy::RebuildPrompt,
                max_context_window: limit(&metadata["context"], &["max_window"])
                    .or_else(|| limit(metadata, &["max_context_window"]))
                    .filter(|maximum| *maximum > context),
                max_input_tokens: input,
                max_output_tokens: output,
                ..LanguageModel::new(
                    LanguageModelId::from(id.to_owned()),
                    LanguageModelName::from(display.to_owned()),
                    VNC_PROVIDER_ID,
                    VNC_PROVIDER_NAME,
                    format!("vncheater/{id}"),
                    context,
                )
            },
        }
    }

    fn chat_request(&self, mut request: LanguageModelRequest) -> Result<open_ai::Request> {
        let model = &self.language_model;
        let effort = if request.thinking_allowed {
            model
                .supported_effort_levels
                .iter()
                .find(|level| Some(level.value.as_ref()) == request.thinking_effort.as_deref())
                .or_else(|| {
                    model
                        .supported_effort_levels
                        .iter()
                        .find(|level| level.is_default)
                })
                .map(|level| level.value.to_string())
        } else {
            None
        };
        request.speed = None;
        let mut completion = into_open_ai(
            request,
            &model.id.0,
            self.parallel_tools,
            true,
            model.max_output_tokens,
            ChatCompletionMaxTokensParameter::MaxCompletionTokens,
            None,
            false,
        )?;
        completion.reasoning_effort = effort;
        Ok(completion)
    }
}

async fn model_details(
    client: &dyn HttpClient,
    token: &str,
    id: String,
    mut metadata: Value,
) -> Result<Model> {
    let listed_levels = reasoning_levels(&metadata);
    let explicitly_disabled = matches!(listed_levels, Some([]));
    if (context_limit(&metadata).is_none()
        || output_limit(&metadata).is_none()
        || listed_levels.is_none()
        || (!explicitly_disabled
            && metadata["thinking"].get("default_effort").is_none()
            && default_effort(&metadata).is_none()))
        && !id
            .split('/')
            .any(|segment| matches!(segment, "" | "." | ".."))
    {
        let mut url = Url::parse(&format!("{API}/v1/models"))?;
        url.path_segments_mut()
            .map_err(|_| anyhow!("Invalid model URL."))?
            .extend(id.split('/'));
        let path = url
            .as_str()
            .strip_prefix(API)
            .context("Invalid model path.")?
            .trim_start_matches('/');
        match request(client, path, Some(token), None).await {
            Ok(details) => {
                let details = if details["data"].is_object() {
                    &details["data"]
                } else if details["model"].is_object() {
                    &details["model"]
                } else {
                    &details
                };
                if let (Some(metadata), Some(fields)) =
                    (metadata.as_object_mut(), details.as_object())
                {
                    let disabled =
                        explicitly_disabled || matches!(reasoning_levels(details), Some([]));
                    for (key, value) in fields {
                        if value.is_null() {
                            continue;
                        }
                        if let Some(previous) = metadata.get_mut(key).and_then(Value::as_object_mut)
                            && let Some(fields) = value.as_object()
                        {
                            previous.extend(fields.clone());
                        } else {
                            metadata.insert(key.clone(), value.clone());
                        }
                    }
                    let levels = if disabled {
                        Some(&[][..])
                    } else {
                        reasoning_levels(details)
                    };
                    if let Some(levels) = levels {
                        if let Some(thinking) =
                            metadata.get_mut("thinking").and_then(Value::as_object_mut)
                        {
                            thinking.insert("levels".into(), json!(levels));
                        } else {
                            metadata.insert("supported_reasoning_levels".into(), json!(levels));
                        }
                    }
                    if let Some(default) = default_effort(details) {
                        if let Some(thinking) =
                            metadata.get_mut("thinking").and_then(Value::as_object_mut)
                        {
                            thinking.insert("default_effort".into(), json!(default));
                        } else {
                            metadata.insert("default_reasoning_level".into(), json!(default));
                        }
                    }
                }
            }
            Err(error)
                if error
                    .downcast_ref::<ApiError>()
                    .is_some_and(|error| matches!(error.status, 401 | 403 | 426)) =>
            {
                return Err(error);
            }
            Err(error) => {
                log::debug!("VNCheater model details unavailable, using catalog metadata: {error}");
            }
        }
    }
    Ok(Model::parse(&id, &metadata))
}

async fn catalog(client: &dyn HttpClient, token: &str, refresh: bool) -> Result<Vec<Model>> {
    let mut entries = Vec::new();
    let mut ids = collections::HashSet::default();
    let mut path = if refresh {
        "v1/models?refresh=1"
    } else {
        "v1/models"
    }
    .to_owned();
    let mut preferred = None;
    loop {
        let page = request(client, &path, Some(token), None).await?;
        let items = page["data"]
            .as_array()
            .or_else(|| page["models"].as_array())
            .or_else(|| page.as_array())
            .context("Invalid VNCheater model list.")?;
        preferred = preferred.or_else(|| page["default_model"].as_str().map(str::to_owned));
        let previous_count = entries.len();
        for item in items {
            let Some(id) = item["id"]
                .as_str()
                .or_else(|| item["slug"].as_str())
                .or_else(|| item.as_str())
                .filter(|id| !id.trim().is_empty())
            else {
                continue;
            };
            if ids.insert(id.to_owned()) {
                if item["is_default"] == true && preferred.is_none() {
                    preferred = Some(id.to_owned());
                }
                entries.push((
                    id.to_owned(),
                    if item.is_object() {
                        item.clone()
                    } else {
                        json!({})
                    },
                ));
            }
        }
        if page["has_more"] != true {
            break;
        }
        ensure!(
            entries.len() > previous_count,
            "VNCheater returned a repeated page of models."
        );
        let cursor = page["last_id"]
            .as_str()
            .or_else(|| entries.last().map(|(id, _)| id.as_str()))
            .context("Missing model page cursor.")?;
        path = format!(
            "v1/models?{}{}",
            if refresh { "refresh=1&" } else { "" },
            url::form_urlencoded::Serializer::new(String::new())
                .append_pair("after", cursor)
                .finish()
        );
    }
    let mut models: Vec<Model> = futures::TryStreamExt::try_collect(
        stream::iter(entries)
            .map(|(id, metadata)| model_details(client, token, id, metadata))
            .buffered(4),
    )
    .await?;
    models.sort_by_key(|model| {
        (
            Some(model.language_model.id.0.as_ref()) != preferred.as_deref(),
            !model.language_model.supports_tools,
        )
    });
    Ok(models)
}

fn usd_amount(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.parse().ok())
        .filter(|amount| amount.is_finite() && *amount >= 0.)
}

fn format_usd(amount: f64) -> String {
    if amount > 0. && amount < 0.000001 {
        return "<$0.000001".into();
    }
    let mut formatted = format!("${amount:.6}");
    for _ in 0..4 {
        if !formatted.ends_with('0') {
            break;
        }
        formatted.pop();
    }
    formatted
}

#[derive(Default)]
struct QuotaSnapshot {
    limits: Value,
    today: Option<f64>,
    month: Option<f64>,
    total: Option<f64>,
    rules: HashMap<String, Value>,
    model_totals: HashMap<String, f64>,
    usage_failed: bool,
}

impl QuotaSnapshot {
    fn from_profile(profile: &Value) -> Self {
        let usage = &profile["usage"];
        let limits = &profile["quotas"];
        let mut snapshot = Self {
            limits: limits.clone(),
            today: usd_amount(&usage["today_usd"]),
            month: usd_amount(&usage["monthly_usd"])
                .or_else(|| usd_amount(&limits["monthly"]["spent_usd"])),
            total: usd_amount(&usage["total_usd"])
                .or_else(|| usd_amount(&limits["total"]["spent_usd"])),
            ..Self::default()
        };
        if let Some(rules) = profile["model_access"]["rules"].as_array() {
            for rule in rules {
                if let Some(id) = rule["model_id"].as_str() {
                    snapshot.rules.insert(id.to_owned(), rule.clone());
                    if let Some(amount) = usd_amount(&rule["total_usd"]) {
                        snapshot.model_totals.insert(id.to_owned(), amount);
                    }
                }
            }
        }
        snapshot
    }

    fn model_quota<'a>(&'a self, model: &'a Model) -> Option<&'a Value> {
        self.rules
            .get(model.language_model.id.0.as_ref())
            .or(model.quota.as_ref())
    }

    fn model_total(&self, model: &Model) -> Option<f64> {
        self.model_totals
            .get(model.language_model.id.0.as_ref())
            .copied()
            .or_else(|| usd_amount(&model.quota.as_ref()?["total_usd"]))
    }

    async fn fill_missing(
        &mut self,
        client: &dyn HttpClient,
        token: &str,
        model: &LanguageModelId,
    ) {
        let periods = [
            (
                "all",
                self.total.is_none() || !self.model_totals.contains_key(model.0.as_ref()),
            ),
            ("today", self.today.is_none()),
            ("month", self.month.is_none()),
        ];
        let responses =
            futures::future::join_all(periods.into_iter().filter(|(_, missing)| *missing).map(
                |(period, _)| async move {
                    let path = format!("oauth/usage?period={period}&limit=0");
                    (period, request(client, &path, Some(token), None).await)
                },
            ))
            .await;
        for (period, response) in responses {
            let usage = match response {
                Ok(usage)
                    if usage["period"]
                        .as_str()
                        .is_none_or(|actual| actual == period) =>
                {
                    usage
                }
                Ok(_) => {
                    self.usage_failed = true;
                    continue;
                }
                Err(error) => {
                    log::warn!("Could not refresh VNCheater {period} spending: {error}");
                    self.usage_failed = true;
                    continue;
                }
            };
            let amount = usd_amount(&usage["summary"]["cost_total_usd"]);
            match period {
                "today" => self.today = amount,
                "month" => self.month = amount,
                _ => {
                    self.total = self.total.or(amount);
                    if let Some(rows) = usage["by_model"].as_array() {
                        for row in rows {
                            if let Some(id) = row["model"].as_str()
                                && let Some(amount) = usd_amount(&row["cost_total_usd"])
                            {
                                self.model_totals.entry(id.to_owned()).or_insert(amount);
                            }
                        }
                    }
                }
            }
        }
    }
}

fn account_summary(profile: &Value) -> String {
    let user = &profile["user"];
    let name = user["display_name"]
        .as_str()
        .or_else(|| user["username"].as_str())
        .unwrap_or("VNCheater");
    let usage = &profile["usage"];
    let mut summary = name.to_string();
    if let Some(tokens) = usage["monthly_tokens"].as_u64() {
        summary.push_str(&format!(" · {tokens} tokens this month"));
    }
    if let Some(cost) = usd_amount(&usage["monthly_usd"]) {
        summary.push_str(&format!(" · {}", format_usd(cost)));
        if let Some(limit) = usage["monthly_limit_usd"].as_f64() {
            summary.push_str(&format!(" / ${limit:.2}"));
        }
    }
    summary
}

#[derive(Clone, Copy, PartialEq)]
enum Operation {
    Restore,
    Login,
    Refresh,
    Quota,
    Logout,
    Expired,
    Suspended,
}

enum SessionEvent {
    Update(Operation),
    UpgradeRequired(String, Option<Url>),
}

struct AccountTask {
    // Waiters must not keep a cancelled browser flow or stale refresh alive.
    _task: Task<()>,
    finished: Shared<oneshot::Receiver<()>>,
}

pub struct State {
    client: Arc<dyn HttpClient>,
    credentials: Arc<dyn CredentialsProvider>,
    session: Option<Arc<str>>,
    models: Vec<Model>,
    account: Option<SharedString>,
    quota: QuotaSnapshot,
    version_warning: Option<SharedString>,
    download_url: Option<Url>,
    error: Option<SharedString>,
    operation: Option<Operation>,
    waiting_for_browser: bool,
    task: Option<AccountTask>,
}

impl State {
    fn clear(&mut self) {
        self.session = None;
        self.models.clear();
        self.account = None;
        self.quota = QuotaSnapshot::default();
    }

    fn require_upgrade(
        &mut self,
        warning: String,
        download_url: Option<Url>,
        cx: &mut Context<Self>,
    ) {
        if download_url.is_some() {
            self.download_url = download_url;
        }
        if self.version_warning.as_deref() == Some(warning.as_str()) {
            cx.notify();
            return;
        }
        self.version_warning = Some(warning.clone().into());
        cx.notify();
        if let Some(check) = cx.try_global::<release_channel::RequestUpdateCheck>() {
            let check = check.0;
            cx.defer(check);
        }
        if let Some(window) = cx.active_window()
            && let Err(error) = window.update(cx, |_, window, cx| {
                let download_url = self.download_url.clone();
                let actions: &[&str] = if download_url.is_some() {
                    &["Close", "Open Download Page"]
                } else {
                    &["Close"]
                };
                let response = window.prompt(
                    gpui::PromptLevel::Warning,
                    "DeepSeek Focus update required",
                    Some(&warning),
                    actions,
                    cx,
                );
                cx.spawn(async move |cx| {
                    if response.await == Ok(1)
                        && let Some(url) = download_url
                    {
                        cx.update(|cx| cx.open_url(url.as_str()));
                    }
                })
                .detach();
            })
        {
            log::warn!("Could not display the version notice: {error}");
        }
    }

    fn run(&mut self, operation: Operation, cx: &mut Context<Self>) {
        self.run_for_model(operation, None, cx);
    }

    fn run_for_model(
        &mut self,
        operation: Operation,
        model: Option<LanguageModelId>,
        cx: &mut Context<Self>,
    ) {
        if let Some(pending) = self.operation
            && !(matches!(pending, Operation::Refresh | Operation::Quota)
                && matches!(
                    operation,
                    Operation::Expired | Operation::Suspended | Operation::Logout
                ))
        {
            return;
        }
        let client = self.client.clone();
        let credentials = self.credentials.clone();
        let current = self.session.clone();
        if matches!(operation, Operation::Logout | Operation::Expired) {
            self.clear();
        }
        self.error = None;
        self.operation = Some(operation);
        self.waiting_for_browser = operation == Operation::Login;
        let (finished, receiver) = oneshot::channel();
        let task = cx.spawn(async move |this, cx| {
            let result: Result<()> = async {
                let token = match operation {
                    Operation::Login => {
                        let login = Login::new()?;
                        let (redirect_uri, callback) = oauth_callback_server::start_oauth_callback_server_with_state(login.state.clone())?;
                        let url = login.authorize_url(&redirect_uri)?;
                        cx.update(|cx| cx.open_url(url.as_str()));
                        let callback = callback.await.context("Sign-in timed out. Please try again.")?
                            .map_err(|_| anyhow!("VNCheater authorization was cancelled or rejected."))?;
                        this.update(cx, |state, cx| {
                            state.waiting_for_browser = false;
                            cx.notify();
                        })?;
                        let token = login.exchange(client.as_ref(), &redirect_uri, callback).await?;
                        if credentials.write_credentials(&CREDENTIAL, CLIENT_ID, token.as_bytes(), cx).await.is_err() {
                            request(client.as_ref(), "oauth/revoke", Some(&token), Some(json!({}))).await
                                .context("Could not store or revoke the new session. Revoke it in your VNCheater account.")?;
                            anyhow::bail!("Cannot save the VNCheater session in system credentials.");
                        }
                        token
                    }
                    Operation::Restore => {
                        let Some((_, bytes)) = language_model::read_credentials(credentials.as_ref(), &CREDENTIAL, cx).await? else {
                            return Ok(());
                        };
                        let token = std::str::from_utf8(&bytes).context("Invalid stored session.")?;
                        validate_token(token)?;
                        Arc::from(token)
                    }
                    Operation::Refresh | Operation::Quota => current.context("Sign in to VNCheater first.")?,
                    Operation::Logout => {
                        let token = current.context("No VNCheater session.")?;
                        let result = request(client.as_ref(), "oauth/revoke", Some(&token), Some(json!({}))).await;
                        credentials.delete_credentials(&CREDENTIAL, cx).await.context("Cannot remove saved VNCheater credentials.")?;
                        match result {
                            Ok(response) => ensure!(response["revoked"] == true || response["ok"] == true, "Remote sign-out was not confirmed. Check your VNCheater sessions."),
                            Err(error) if is_revoked(&error) => {}
                            Err(_) => anyhow::bail!("Signed out locally. Remote revocation failed. Check your VNCheater sessions."),
                        }
                        return Ok(());
                    }
                    Operation::Expired => anyhow::bail!(SESSION_ENDED),
                    Operation::Suspended => return Err(ApiError::new(403, br#"{"error":{"code":"ai_suspended"}}"#, None).into()),
                };
                this.update(cx, |state, _| state.session = Some(token.clone()))?;
                let profile = account_profile(client.as_ref(), &token).await?;
                let account = account_summary(&profile);
                let mut quota = QuotaSnapshot::from_profile(&profile);
                if let Some(model) = model {
                    quota.fill_missing(client.as_ref(), &token, &model).await;
                }
                let models = if operation == Operation::Quota {
                    None
                } else {
                    Some(catalog(client.as_ref(), &token, operation == Operation::Refresh).await?)
                };
                let empty = models.as_ref().is_some_and(Vec::is_empty);
                this.update(cx, |state, _| {
                    state.account = Some(account.into());
                    state.quota = quota;
                    if let Some(models) = models {
                        state.models = models;
                    }
                })?;
                ensure!(!empty, "No models are available for this VNCheater account.");
                Ok(())
            }.await;
            let upgrade_required = result.as_ref().err()
                .and_then(|error| error.downcast_ref::<ApiError>())
                .filter(|error| error.status == 426)
                .map(|error| error.download_url.clone());
            let mut error = result.err().map(|error| {
                let revoked = operation == Operation::Expired || is_revoked(&error);
                let blocked = revoked || error.downcast_ref::<ApiError>().is_some_and(|error| error.status == 403);
                (revoked, blocked, error.to_string())
            });
            if let Some((true, _, message)) = &mut error {
                if credentials.delete_credentials(&CREDENTIAL, cx).await.is_err() {
                    message.push_str(" Failed to clear saved credentials.");
                }
            }
            if let Err(error) = this.update(cx, |state, cx| {
                if let Some((revoked, blocked, message)) = error {
                    if revoked {
                        state.clear();
                    } else if blocked {
                        state.models.clear();
                    }
                    if let Some(download_url) = upgrade_required {
                        state.require_upgrade(message.clone(), download_url, cx);
                    }
                    state.error = Some(message.into());
                }
                state.task = None;
                state.operation = None;
                state.waiting_for_browser = false;
                cx.notify();
            }) {
                log::debug!("VNCheater account view closed: {error}");
            }
            if finished.send(()).is_err() {
                log::trace!("No pending VNCheater authentication waiters");
            }
        });
        self.task = Some(AccountTask {
            _task: task,
            finished: receiver.shared(),
        });
        cx.notify();
    }

    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.waiting_for_browser {
            self.task = None;
            self.operation = None;
            self.waiting_for_browser = false;
            cx.notify();
        }
    }
}

fn is_revoked(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<ApiError>()
        .is_some_and(|error| error.revoked)
}

pub struct VncProvider {
    state: Entity<State>,
    invalidated: mpsc::UnboundedSender<(Arc<str>, SessionEvent)>,
    request_limiters: ModelRateLimiters,
}

impl VncProvider {
    pub fn check_version(self, cx: &mut App) -> Self {
        let client = self.state.read(cx).client.clone();
        let state = self.state.downgrade();
        cx.spawn(async move |cx| {
            let info = request(
                client.as_ref(),
                &format!("client-info?version={IDE_VERSION}"),
                None,
                None,
            )
            .await?;
            let version = &info["client_version"];
            if version["is_allowed"] == false {
                state.update(cx, |state, cx| {
                    state.require_upgrade(version_message(version), download_url(version), cx)
                })?;
            }
            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
        self
    }

    #[cfg(feature = "test-support")]
    pub fn test(client: Arc<dyn HttpClient>, cx: &mut App) -> Self {
        let credentials =
            Arc::new(credentials_provider::test_support::FakeCredentialsProvider::default());
        credentials
            .state
            .lock()
            .keys
            .insert(CREDENTIAL.to_string(), b"vnc_ais_test_session".to_vec());
        Self::new(client, credentials, cx)
    }

    pub fn new(
        client: Arc<dyn HttpClient>,
        credentials: Arc<dyn CredentialsProvider>,
        cx: &mut App,
    ) -> Self {
        let (invalidated, mut receiver) = mpsc::unbounded::<(Arc<str>, SessionEvent)>();
        let state = cx.new(|cx: &mut Context<State>| {
            cx.spawn(async move |state, cx| {
                while let Some((token, event)) = receiver.next().await {
                    if state
                        .update(cx, |state, cx| {
                            if state
                                .session
                                .as_ref()
                                .is_some_and(|session| Arc::ptr_eq(&token, session))
                            {
                                match event {
                                    SessionEvent::Update(operation) => state.run(operation, cx),
                                    SessionEvent::UpgradeRequired(warning, download_url) => {
                                        state.require_upgrade(warning, download_url, cx)
                                    }
                                }
                            }
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
            State {
                client,
                credentials,
                session: None,
                models: Vec::new(),
                account: None,
                quota: QuotaSnapshot::default(),
                version_warning: None,
                download_url: None,
                error: None,
                operation: None,
                waiting_for_browser: false,
                task: None,
            }
        });
        state.update(cx, |state, cx| state.run(Operation::Restore, cx));
        Self {
            state,
            invalidated,
            request_limiters: ModelRateLimiters::default(),
        }
    }
}

impl LanguageModelProviderState for VncProvider {
    type ObservableEntity = State;
    fn observable_entity(&self) -> Option<Entity<State>> {
        Some(self.state.clone())
    }
}

impl LanguageModelProvider for VncProvider {
    fn id(&self) -> LanguageModelProviderId {
        VNC_PROVIDER_ID
    }
    fn name(&self) -> LanguageModelProviderName {
        VNC_PROVIDER_NAME
    }
    fn icon(&self) -> IconOrSvg {
        IconOrSvg::Icon(IconName::AiDeepSeek)
    }
    fn default_model(&self, cx: &App) -> Option<LanguageModel> {
        self.state
            .read(cx)
            .models
            .first()
            .map(|model| model.language_model.clone())
    }
    fn default_fast_model(&self, _cx: &App) -> Option<LanguageModel> {
        None
    }
    fn provided_models(&self, cx: &App) -> Vec<LanguageModel> {
        self.state
            .read(cx)
            .models
            .iter()
            .map(|model| model.language_model.clone())
            .collect()
    }
    fn is_authenticated(&self, cx: &App) -> bool {
        let state = self.state.read(cx);
        state.session.is_some() && !state.models.is_empty()
    }
    fn authenticate(&self, cx: &mut App) -> Task<Result<(), AuthenticateError>> {
        let state = self.state.clone();
        let pending = state
            .read(cx)
            .task
            .as_ref()
            .map(|task| task.finished.clone());
        cx.spawn(async move |cx| {
            if let Some(finished) = pending
                && finished.await.is_err()
            {
                return Err(AuthenticateError::CredentialsNotFound);
            }
            state.read_with(cx, |state, _| {
                if !state.models.is_empty() {
                    Ok(())
                } else if let Some(error) = &state.error {
                    Err(AuthenticateError::Other(anyhow!("{error}")))
                } else {
                    Err(AuthenticateError::CredentialsNotFound)
                }
            })
        })
    }
    fn refresh_models(&self, cx: &mut App) {
        self.state.update(cx, |state, cx| {
            if state.session.is_some() {
                state.run(Operation::Refresh, cx);
            }
        });
    }
    fn quota_view(&self, model: &LanguageModelId, cx: &mut App) -> Option<gpui::AnyView> {
        self.state.update(cx, |state, cx| {
            if state.session.is_some() {
                state.run_for_model(Operation::Quota, Some(model.clone()), cx);
            }
        });
        Some(
            cx.new(|cx| {
                cx.observe(&self.state, |_, _, cx| cx.notify()).detach();
                QuotaView {
                    state: self.state.clone(),
                    model: model.clone(),
                }
            })
            .into(),
        )
    }
    fn settings_view(&self, _: &mut App) -> Option<ProviderSettingsView> {
        let state = self.state.clone();
        Some(ProviderSettingsView::Inline(InlineProviderSettings {
            title: Some("DeepSeek Focus".into()),
            description: Some(InlineDescription::Text(
                "Sign in through your browser to sync models and usage.".into(),
            )),
            create_view: Arc::new(move |_, cx| {
                cx.new(|cx| {
                    cx.observe(&state, |_, _, cx| cx.notify()).detach();
                    AccountView {
                        state: state.clone(),
                    }
                })
                .into()
            }),
        }))
    }
    fn authentication_error_message(&self) -> SharedString {
        "Sign in again under Settings > AI > LLM Providers > VNCheater.".into()
    }
    fn missing_credentials_error_message(&self) -> SharedString {
        self.authentication_error_message()
    }
}

impl LanguageModelClient for VncProvider {
    fn stream_completion(
        &self,
        model: &LanguageModel,
        request: LanguageModelRequest,
        cx: &AsyncApp,
    ) -> BoxFuture<'static, Result<LanguageModelCompletionStream, LanguageModelCompletionError>>
    {
        let config =
            self.state.read_with(cx, |state, _| {
                if let Some(warning) = &state.version_warning {
                    return Err(LanguageModelCompletionError::from_provider_response(
                        VNC_PROVIDER_NAME,
                        Some(http_client::http::StatusCode::UPGRADE_REQUIRED),
                        None,
                        warning.to_string(),
                        None,
                        ProviderErrorCategory::InvalidRequest,
                    ));
                }
                let token = state.session.clone().ok_or_else(|| {
                    LanguageModelCompletionError::NoApiKey {
                        provider: VNC_PROVIDER_NAME,
                    }
                })?;
                let config = state
                    .models
                    .iter()
                    .find(|item| item.language_model.id == model.id)
                    .ok_or_else(|| unavailable_error(model))?;
                let mut headers = vec![
                    (
                        http_client::http::HeaderName::from_static("x-ide-version"),
                        HeaderValue::from_static(IDE_VERSION),
                    ),
                    (
                        http_client::http::HeaderName::from_static("x-ide-client"),
                        HeaderValue::from_static(CLIENT_ID),
                    ),
                ];
                if let Some(thread_id) = request.thread_id.as_deref().filter(|id| !id.is_empty()) {
                    let mut digest = Sha256::new();
                    digest.update(b"deepseek-focus-vnc-session-v1\0");
                    digest.update(thread_id.as_bytes());
                    let session_id = HeaderValue::from_str(&format!("{:x}", digest.finalize()))
                        .context("Cannot create the VNCheater conversation ID.")?;
                    headers.push((
                        http_client::http::HeaderName::from_static("session-id"),
                        session_id,
                    ));
                }
                Ok::<_, LanguageModelCompletionError>((
                    state.client.clone(),
                    token,
                    config.chat_request(request)?,
                    CustomHeaders::new(headers),
                    config.language_model.name.0.clone(),
                ))
            });
        let invalidated = self.invalidated.clone();
        let executor = cx.background_executor().clone();
        let future = self
            .request_limiters
            .for_model(&model.id)
            .stream(async move {
                let (client, token, request, headers, model_name) = config?;
                let response = open_ai::stream_completion(
                    client.as_ref(),
                    "VNCheater",
                    &format!("{API}/v1"),
                    &token,
                    request,
                    &headers,
                )
                .await;
                if let Err(open_ai::RequestError::HttpResponseError {
                    status_code,
                    body,
                    headers,
                    ..
                }) = &response
                {
                    let error = ApiError::new(
                        status_code.as_u16(),
                        body.as_bytes(),
                        headers.get("retry-after"),
                    );
                    let error = if error.status == 401 {
                        verify_chat_rejection(client.as_ref(), &token, &model_name, error).await
                    } else {
                        error
                    };
                    let invalidation = if error.revoked {
                        Some(SessionEvent::Update(Operation::Expired))
                    } else if error.status == 426 {
                        Some(SessionEvent::UpgradeRequired(
                            error.message.clone(),
                            error.download_url.clone(),
                        ))
                    } else if error.status == 402 {
                        Some(SessionEvent::Update(Operation::Quota))
                    } else if error.suspended {
                        Some(SessionEvent::Update(Operation::Suspended))
                    } else {
                        None
                    };
                    if let Some(operation) = invalidation
                        && invalidated.unbounded_send((token, operation)).is_err()
                    {
                        log::debug!("VNCheater session already closed");
                    }
                    if matches!(error.status, 401..=403 | 426 | 429 | 502 | 503)
                        || error.invalid_input
                    {
                        let category = match error.status {
                            401 if error.revoked => ProviderErrorCategory::Authentication,
                            401 => ProviderErrorCategory::Other,
                            402 => ProviderErrorCategory::PaymentRequired,
                            403 => ProviderErrorCategory::Permission,
                            400 | 422 | 426 => ProviderErrorCategory::InvalidRequest,
                            429 => ProviderErrorCategory::RateLimit,
                            _ => ProviderErrorCategory::Overloaded,
                        };
                        return Err(LanguageModelCompletionError::from_provider_response(
                            VNC_PROVIDER_NAME,
                            http_client::http::StatusCode::from_u16(error.status).ok(),
                            None,
                            error.message,
                            error.retry_after,
                            category,
                        ));
                    }
                }
                Ok(response?)
            });
        async move {
            let mapper = ChatCompletionEventMapper::new();
            Ok(language_model::stream_in_background(
                mapper.map_stream(future.await?.boxed()).boxed(),
                executor,
            ))
        }
        .boxed()
    }
}

fn download_url(details: &Value) -> Option<Url> {
    let url = Url::parse(details["download_url"].as_str()?).ok()?;
    let github = details["latest_version"].as_str().is_some_and(|version| {
        url.as_str() == format!("https://github.com/NotName1999/DeepSeek-Focus/releases/download/v{version}/Setup.exe")
            && !version.is_empty()
            && version.bytes().all(|byte| byte.is_ascii_digit() || byte == b'.')
    });
    (url.scheme() == "https"
        && (url.host_str() == Some("vncheater.com") || github)
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none())
    .then_some(url)
}

fn version_message(details: &Value) -> String {
    let version = details["latest_version"]
        .as_str()
        .or_else(|| details["min_version"].as_str())
        .or_else(|| details["required_versions"].as_array()?.first()?.as_str())
        .unwrap_or("the required version");
    format!(
        "VNCheater requires a compatible IDE. Update DeepSeek Focus {IDE_VERSION} to {version}. Your session is saved."
    )
}

struct QuotaView {
    state: Entity<State>,
    model: LanguageModelId,
}

struct QuotaLine {
    title: String,
    remaining: f64,
    limit: f64,
    reset: Option<String>,
}

impl QuotaLine {
    fn parse(title: &str, value: &Value, prefix: &str) -> Option<Self> {
        let get = |key: &str| value.get(format!("{prefix}{key}"));
        if get("enabled") == Some(&Value::Bool(false)) {
            return None;
        }
        let limit = usd_amount(get("limit_usd")?).filter(|limit| *limit > 0.)?;
        let remaining = get("remaining_usd").and_then(usd_amount).or_else(|| {
            let key = if prefix.is_empty() {
                "spent_usd"
            } else {
                "usd"
            };
            Some(limit - usd_amount(get(key)?)?)
        })?;
        let title = if let Some(hours) = get("hours").and_then(Value::as_f64) {
            format!("{title} · {hours}h")
        } else {
            title.to_owned()
        };
        let reset = get("reset_at")
            .or_else(|| get("resets_at"))
            .and_then(Value::as_str)
            .map(|time| format!("Resets {}", time.replace('T', " ").replace('Z', " UTC")))
            .or_else(|| {
                get("seconds_remaining")?
                    .as_u64()
                    .map(|seconds| format!("Resets in {}m", seconds.div_ceil(60)))
            });
        Some(Self {
            title,
            limit,
            remaining: remaining.clamp(0., limit),
            reset,
        })
    }

    fn render(self, cx: &App) -> impl IntoElement {
        let used = (1. - self.remaining / self.limit).clamp(0., 1.) as f32;
        let color = if used >= 1. {
            Color::Error
        } else if used >= 0.8 {
            Color::Warning
        } else {
            Color::Accent
        };
        v_flex()
            .gap_1()
            .w_full()
            .child(
                h_flex()
                    .justify_between()
                    .child(Label::new(self.title).size(LabelSize::Small))
                    .child(
                        Label::new(format!(
                            "{} / {} used",
                            format_usd(self.limit - self.remaining),
                            format_usd(self.limit)
                        ))
                        .size(LabelSize::Small)
                        .color(color),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .h(px(4.))
                    .rounded_full()
                    .bg(cx.theme().colors().element_selected)
                    .child(
                        div()
                            .h_full()
                            .rounded_full()
                            .w(gpui::relative(used))
                            .bg(color.color(cx)),
                    ),
            )
            .child(
                Label::new(match self.reset {
                    Some(reset) => format!("{} left · {reset}", format_usd(self.remaining)),
                    None => format!("{} left", format_usd(self.remaining)),
                })
                .size(LabelSize::XSmall)
                .color(Color::Muted),
            )
    }
}

impl QuotaView {
    fn section(title: SharedString, unlimited: bool, cx: &App) -> Div {
        v_flex()
            .w_full()
            .gap_1()
            .p_2()
            .rounded_lg()
            .border_1()
            .border_color(cx.theme().colors().border_variant)
            .bg(cx.theme().colors().element_background.opacity(0.4))
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .justify_between()
                    .child(Label::new(title).truncate())
                    .when(unlimited, |header| {
                        header.child(
                            div()
                                .flex_none()
                                .rounded_full()
                                .px_1p5()
                                .bg(Color::Accent.color(cx).opacity(0.12))
                                .child(
                                    Label::new("Unlimited")
                                        .size(LabelSize::XSmall)
                                        .color(Color::Accent),
                                ),
                        )
                    }),
            )
    }

    fn spending(title: &'static str, amount: Option<f64>) -> Div {
        let value = amount
            .map(format_usd)
            .unwrap_or_else(|| "Unavailable".into());
        h_flex()
            .debug_selector(|| format!("quota-{title}-{value}"))
            .w_full()
            .justify_between()
            .child(Label::new(title).size(LabelSize::Small).color(Color::Muted))
            .child(
                Label::new(value)
                    .size(LabelSize::Small)
                    .color(if amount.is_some() {
                        Color::Default
                    } else {
                        Color::Muted
                    }),
            )
    }
}

impl Render for QuotaView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.read(cx);
        let selected = state
            .models
            .iter()
            .find(|item| item.language_model.id == self.model);
        let refresh = self.state.clone();
        let model_id = self.model.clone();
        let muted =
            |text: &'static str| Label::new(text).size(LabelSize::Small).color(Color::Muted);
        let mut body = v_flex()
            .debug_selector(|| "vnc-quota".into())
            .w(px(324.))
            .p_2()
            .gap_2()
            .child(
                h_flex()
                    .justify_between()
                    .child(Label::new("Spending & limits"))
                    .child(
                        Button::new(
                            "quota-refresh",
                            if state.operation.is_some() {
                                "Loading…"
                            } else {
                                "Refresh"
                            },
                        )
                        .label_size(LabelSize::Small)
                        .disabled(state.operation.is_some() || state.session.is_none())
                        .on_click(move |_, _, cx| {
                            refresh.update(cx, |state, cx| {
                                state.run_for_model(Operation::Quota, Some(model_id.clone()), cx)
                            })
                        }),
                    ),
            );
        if let Some(error) = state
            .version_warning
            .clone()
            .or_else(|| state.error.clone())
        {
            body = body.child(Label::new(error).size(LabelSize::Small).color(Color::Error));
            if state.account.is_some() {
                body = body.child(muted("Showing the last successful check."));
            }
        }
        if state.session.is_none() {
            return body.child(muted("Sign in to VNCheater in Settings to check quota."));
        }
        let quota = &state.quota;
        if quota.usage_failed {
            body = body.child(muted("Some spending data could not be refreshed."));
        }
        if let Some(model) = selected {
            let limits = quota.model_quota(model);
            let unlimited = limits.is_some_and(|value| value["unlimited"] == true);
            let mut section = Self::section(model.language_model.name.0.clone(), unlimited, cx)
                .child(Self::spending("Model total", quota.model_total(model)));
            if !unlimited {
                let mut found = false;
                for (prefix, title) in [("window_", "Rolling"), ("total_", "Total")] {
                    if let Some(line) =
                        limits.and_then(|limits| QuotaLine::parse(title, limits, prefix))
                    {
                        found = true;
                        section = section.child(line.render(cx));
                    }
                }
                if !found {
                    section = section.child(muted("No separate model limit reported"));
                }
            }
            body = body.child(section);
        } else {
            body = body.child(muted("Model unavailable"));
        }
        let unlimited = ["window", "monthly", "total"]
            .iter()
            .all(|key| quota.limits[*key]["enabled"] == false);
        let mut account = Self::section("Account · All models".into(), unlimited, cx)
            .child(Self::spending("Account total", quota.total))
            .child(Self::spending("Today", quota.today))
            .child(Self::spending("This month", quota.month));
        let mut found = false;
        for (key, title) in [
            ("window", "Rolling"),
            ("monthly", "Monthly"),
            ("total", "Total"),
        ] {
            if let Some(line) = QuotaLine::parse(title, &quota.limits[key], "") {
                found = true;
                account = account.child(line.render(cx));
            }
        }
        body.child(account.when(!found && !unlimited, |column| {
            column.child(muted("Account limits unavailable"))
        }))
    }
}

struct AccountView {
    state: Entity<State>,
}

impl Render for AccountView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.read(cx);
        let button = |id: &'static str, label: &'static str, operation| {
            let state = self.state.clone();
            Button::new(id, label)
                .style(ButtonStyle::Outlined)
                .on_click(move |_, _, cx| {
                    state.update(cx, |state, cx| state.run(operation, cx));
                })
        };
        v_flex()
            .debug_selector(|| "vnc-account".into())
            .min_w_0()
            .gap_2()
            .when_some(
                state
                    .version_warning
                    .clone()
                    .filter(|warning| Some(warning) != state.error.as_ref()),
                |column, warning| column.child(Label::new(warning).color(Color::Warning)),
            )
            .when_some(state.download_url.clone(), |column, url| {
                column.child(
                    Button::new("vnc-update-page", "Open Download Page")
                        .on_click(move |_, _, cx| cx.open_url(url.as_str())),
                )
            })
            .when_some(state.account.clone(), |column, summary| {
                column
                    .child(Label::new(summary).size(LabelSize::Small))
                    .child(
                        Label::new(format!("{} models available", state.models.len()))
                            .color(Color::Muted)
                            .size(LabelSize::Small),
                    )
            })
            .child(h_flex().flex_wrap().gap_2().map(|row| {
                if let Some(operation) = state.operation {
                    row.child(Label::new(match operation {
                        Operation::Login if state.waiting_for_browser => "Waiting for browser…",
                        Operation::Logout | Operation::Expired => "Signing out…",
                        Operation::Suspended | Operation::Quota => "Checking account…",
                        _ => "Syncing models…",
                    }))
                    .when(state.waiting_for_browser, |row| {
                        let state = self.state.clone();
                        row.child(
                            Button::new("vnc-cancel", "Cancel").on_click(move |_, _, cx| {
                                state.update(cx, |state, cx| state.cancel(cx));
                            }),
                        )
                    })
                    .when(
                        matches!(operation, Operation::Refresh | Operation::Quota),
                        |row| row.child(button("vnc-logout", "Sign Out", Operation::Logout)),
                    )
                } else if state.session.is_some() {
                    row.child(button("vnc-refresh", "Refresh", Operation::Refresh))
                        .child(button("vnc-logout", "Sign Out", Operation::Logout))
                } else {
                    row.child(button(
                        "vnc-login",
                        "Sign in with VNCheater",
                        Operation::Login,
                    ))
                }
            }))
            .when_some(state.error.clone(), |column, error| {
                column.child(Label::new(error).color(Color::Error).size(LabelSize::Small))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use credentials_provider::test_support::FakeCredentialsProvider;
    use gpui::TestAppContext;
    use http_client::{FakeHttpClient, Response};
    use language_model::LanguageModelCompletionEvent;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    const TOKEN: &str = "vnc_ais_test_session";
    const CALLBACK: &str = "http://127.0.0.1:41321/callback";

    fn saved_session() -> Arc<FakeCredentialsProvider> {
        let credentials = Arc::new(FakeCredentialsProvider::default());
        credentials
            .state
            .lock()
            .keys
            .insert(CREDENTIAL.to_string(), TOKEN.as_bytes().to_vec());
        credentials
    }

    #[test]
    fn vnc_pkce_uses_fresh_state_and_s256() -> Result<()> {
        let login = Login::new()?;
        let other = Login::new()?;
        assert_ne!(login.verifier, other.verifier);
        assert_ne!(login.state, other.state);
        let url = login.authorize_url(CALLBACK)?;
        assert_eq!(url.host_str(), Some("vncheater.com"));
        assert_eq!(url.path(), "/oauth/ai/authorize");
        assert!(!url.as_str().contains(&login.verifier));
        let query = url
            .query_pairs()
            .into_owned()
            .collect::<collections::HashMap<_, _>>();
        assert_eq!(
            query.get("scope").map(String::as_str),
            Some("ai:models ai:chat")
        );
        assert_eq!(
            query.get("redirect_uri").map(String::as_str),
            Some(CALLBACK)
        );
        assert_eq!(query.get("state"), Some(&login.state));
        assert_eq!(
            query.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        assert_eq!(
            query.get("code_challenge"),
            Some(&URL_SAFE_NO_PAD.encode(Sha256::digest(login.verifier.as_bytes())))
        );
        Ok(())
    }

    #[gpui::test]
    async fn vnc_browser_callback_authenticates_and_syncs_models(cx: &mut TestAppContext) {
        use std::io::{Read as _, Write as _};
        use std::net::TcpStream;

        let credentials = Arc::new(FakeCredentialsProvider::default());
        let client = FakeHttpClient::create(|mut request| async move {
            let body = match request.uri().path() {
                "/api/ai/oauth/token" => {
                    let mut bytes = Vec::new();
                    request.body_mut().read_to_end(&mut bytes).await?;
                    let body = serde_json::from_slice::<Value>(&bytes)?;
                    assert_eq!(body["code"], "single-use-code");
                    assert_eq!(body["client_id"], CLIENT_ID);
                    assert_eq!(body["ide_version"], IDE_VERSION);
                    assert!(
                        body["redirect_uri"]
                            .as_str()
                            .is_some_and(|url| url.starts_with("http://127.0.0.1:"))
                    );
                    json!({"access_token": TOKEN})
                }
                "/api/ai/oauth/me" => json!({"user":{"username":"member"}}),
                "/api/ai/v1/models" => {
                    json!({"data":[{"id":"fast","max_tokens":8192,"max_output_tokens":1024},{"id":"custom"}]})
                }
                "/api/ai/v1/models/custom" => {
                    return Ok(Response::builder().status(503).body(AsyncBody::default())?);
                }
                _ => anyhow::bail!("Unexpected OAuth request"),
            };
            Ok(Response::builder().body(AsyncBody::from(body.to_string()))?)
        });
        let provider = cx.update(|cx| VncProvider::new(client, credentials.clone(), cx));
        cx.run_until_parked();
        assert!(cx.opened_url().is_none());
        // The real loopback listener can wake the GPUI task as soon as the browser connects.
        cx.executor().allow_parking();
        provider
            .state
            .update(cx, |state, cx| state.run(Operation::Login, cx));
        cx.run_until_parked();
        let url = Url::parse(&cx.opened_url().expect("browser URL")).expect("authorize URL");
        let parameters = url
            .query_pairs()
            .into_owned()
            .collect::<collections::HashMap<_, _>>();
        let redirect =
            Url::parse(parameters.get("redirect_uri").expect("redirect")).expect("loopback URL");
        assert_eq!(redirect.host_str(), Some("127.0.0.1"));
        assert_eq!(redirect.path(), "/callback");
        let state = parameters.get("state").expect("state");
        let port = redirect.port().expect("ephemeral port");
        for path in [
            "/favicon.ico".to_owned(),
            "/callback?code=unrelated&state=wrong".to_owned(),
            format!("/callback?code=duplicate&state={state}&state=wrong"),
        ] {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect loopback");
            stream
                .set_read_timeout(Some(std::time::Duration::from_secs(5)))
                .expect("read timeout");
            write!(
                stream,
                "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
            )
            .expect("send unrelated request");
            let mut response = String::new();
            stream.read_to_string(&mut response).expect("rejection");
            assert!(response.starts_with("HTTP/1.1 400"));
        }
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect loopback");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .expect("read timeout");
        write!(stream,"GET /callback?code=single-use-code&state={state} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").expect("send callback");
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .expect("callback response");
        assert!(response.starts_with("HTTP/1.1 200") && !response.contains(TOKEN));
        cx.update(|cx| provider.authenticate(cx))
            .await
            .expect("authentication");
        assert_eq!(
            credentials
                .state
                .lock()
                .keys
                .get(CREDENTIAL.as_str())
                .map(Vec::as_slice),
            Some(TOKEN.as_bytes())
        );
        cx.read(|cx| {
            let models = provider.provided_models(cx);
            assert_eq!(models.len(), 2);
            assert_eq!(
                models.last().map(|model| model.max_token_count),
                Some(32_768)
            );
            assert!(provider.is_authenticated(cx));
        });
    }

    #[gpui::test]
    async fn vnc_cancel_login_releases_authentication_waiters(cx: &mut TestAppContext) {
        let credentials = Arc::new(FakeCredentialsProvider::default());
        let client =
            FakeHttpClient::create(|_| async { anyhow::bail!("Cancelled sign-in sent a request") });
        let provider = cx.update(|cx| VncProvider::new(client, credentials.clone(), cx));
        cx.run_until_parked();
        provider
            .state
            .update(cx, |state, cx| state.run(Operation::Login, cx));
        cx.run_until_parked();
        let waiting = cx.update(|cx| provider.authenticate(cx));
        provider.state.update(cx, |state, cx| state.cancel(cx));
        cx.run_until_parked();
        assert!(matches!(
            waiting.await,
            Err(AuthenticateError::CredentialsNotFound)
        ));
        assert!(credentials.state.lock().keys.is_empty());
        assert!(
            provider
                .state
                .read_with(cx, |state, _| state.operation.is_none())
        );
    }

    #[gpui::test]
    async fn vnc_oauth_exchange_validates_state_before_post() {
        let invalid = Login::new().expect("login");
        let unused =
            FakeHttpClient::create(|_| async { panic!("state mismatch must not send the code") });
        let result = invalid
            .exchange(
                unused.as_ref(),
                CALLBACK,
                OAuthCallbackParams {
                    code: "one-use".into(),
                    state: "wrong".into(),
                },
            )
            .await;
        assert!(result.is_err());
        let login = Login::new().expect("login");
        let state = login.state.clone();
        let verifier = login.verifier.clone();
        let client = FakeHttpClient::create(move |mut request| {
            let verifier = verifier.clone();
            async move {
                assert_eq!(request.uri().to_string(), format!("{API}/oauth/token"));
                assert_eq!(request.method(), "POST");
                assert!(!request.headers().contains_key("authorization"));
                let mut body = Vec::new();
                request.body_mut().read_to_end(&mut body).await?;
                assert_eq!(
                    serde_json::from_slice::<Value>(&body)?,
                    json!({
                        "grant_type":"authorization_code", "client_id":CLIENT_ID, "code":"one-use",
                        "code_verifier":verifier, "redirect_uri":CALLBACK, "ide_version":IDE_VERSION
                    })
                );
                Ok(Response::builder().body(AsyncBody::from(
                    json!({"access_token": TOKEN, "api_base_url": "https://ignore.invalid/"})
                        .to_string(),
                ))?)
            }
        });
        let token = login
            .exchange(
                client.as_ref(),
                CALLBACK,
                OAuthCallbackParams {
                    code: "one-use".into(),
                    state,
                },
            )
            .await
            .expect("exchange");
        assert_eq!(&*token, TOKEN);
        assert!(validate_token("invalid").is_err());
    }

    #[test]
    fn vnc_effort_never_infers_options_from_a_model_id() -> Result<()> {
        for id in [
            "deepseek/deepseek-v4-pro",
            "gpt-6.3-astra",
            "gpt-5",
            "custom",
        ] {
            for metadata in [
                json!({}),
                json!({"supports_reasoning": true}),
                json!({"supports_thinking": false, "supported_reasoning_levels": ["high"]}),
                json!({"supported_reasoning_levels": []}),
                json!({"capabilities":{"supports_reasoning":false, "supported_reasoning_efforts":["max"]}}),
                json!({"supported_reasoning_levels":[null, {}, "   ", {"effort":42}]}),
            ] {
                let model = Model::parse(id, &metadata);
                assert!(!model.language_model.supports_thinking);
                let request = model.chat_request(LanguageModelRequest {
                    thinking_allowed: true,
                    thinking_effort: Some("high".into()),
                    ..Default::default()
                })?;
                assert!(
                    serde_json::to_value(request)?
                        .get("reasoning_effort")
                        .is_none()
                );
            }
        }
        Ok(())
    }

    #[test]
    fn vnc_effort_preserves_server_order_descriptions_and_values() -> Result<()> {
        let model = Model::parse(
            "gpt-6.3-astra",
            &json!({
                "default_reasoning_level": "low",
                "supported_reasoning_levels": [
                    {"effort":"adaptive-v2","label":"Adaptive","description":"Adjusts to the task"},
                    {"effort":"low","description":"Fast responses with lighter reasoning"},
                    {"effort":"adaptive-v2","label":"Duplicate"}, "xhigh", "max"
                ]
            }),
        );
        let levels = &model.language_model.supported_effort_levels;
        assert_eq!(
            levels
                .iter()
                .map(|level| level.value.as_str())
                .collect::<Vec<_>>(),
            ["adaptive-v2", "low", "xhigh", "max"]
        );
        let first = levels.first().context("missing adaptive effort")?;
        assert_eq!(first.name.as_str(), "Adaptive");
        assert_eq!(
            first.description.as_ref().map(|text| text.as_str()),
            Some("Adjusts to the task")
        );
        assert_eq!(
            model
                .language_model
                .default_effort_level()
                .context("default")?
                .value
                .as_str(),
            "low"
        );

        for (enabled, selected, expected) in [
            (true, Some("adaptive-v2"), Some("adaptive-v2")),
            (true, Some("stale"), Some("low")),
            (true, None, Some("low")),
            (false, Some("xhigh"), None),
        ] {
            let request = model.chat_request(LanguageModelRequest {
                thinking_allowed: enabled,
                thinking_effort: selected.map(str::to_owned),
                ..Default::default()
            })?;
            let body = serde_json::to_value(request)?;
            assert_eq!(
                body.get("reasoning_effort").and_then(Value::as_str),
                expected
            );
            assert_eq!(body.get("reasoning_effort").is_some(), expected.is_some());
        }
        let switched = Model::parse(
            "other",
            &json!({
                "capabilities":{"supported_reasoning_efforts":["balanced",{"effort":"deep"}],"default_reasoning_effort":"old"}
            }),
        );
        assert!(switched.language_model.default_effort_level().is_none());
        let request = switched.chat_request(LanguageModelRequest {
            thinking_allowed: true,
            thinking_effort: Some("adaptive-v2".into()),
            ..Default::default()
        })?;
        assert!(request.reasoning_effort.is_none());
        Ok(())
    }

    #[gpui::test]
    async fn vnc_refresh_resolves_missing_efforts_and_drops_stale_choices(cx: &mut TestAppContext) {
        let client = FakeHttpClient::create(|request| async move {
            let body = match request.uri().path() {
                "/api/ai/oauth/me" => json!({}),
                "/api/ai/v1/models" => {
                    let levels = if request.uri().query() == Some("refresh=1") {
                        json!({"supported_reasoning_levels":[]})
                    } else {
                        json!({})
                    };
                    json!({"data":[
                        {"id":"team/model:free","max_tokens":8192,"max_output_tokens":512,"capabilities":levels},
                        {"id":"disabled","max_tokens":8192,"max_output_tokens":512,"supports_reasoning":false},
                        {"id":"plain","max_tokens":8192,"max_output_tokens":512,"supported_reasoning_levels":[]}
                    ]})
                }
                "/api/ai/v1/models/team/model:free" => json!({"data":{
                    "id":"team/model:free","supported_reasoning_levels":["precise","fast"],
                    "default_reasoning_level":"precise"
                }}),
                _ => anyhow::bail!("Unexpected metadata route {}", request.uri().path()),
            };
            Ok(Response::builder().body(AsyncBody::from(body.to_string()))?)
        });
        let provider = cx.update(|cx| VncProvider::new(client, saved_session(), cx));
        cx.run_until_parked();
        let original = cx
            .read(|cx| provider.default_model(cx))
            .expect("initial model");
        assert_eq!(
            original
                .default_effort_level()
                .expect("detail default")
                .value
                .as_str(),
            "precise"
        );
        cx.update(|cx| provider.refresh_models(cx));
        cx.run_until_parked();
        let refreshed = cx
            .read(|cx| provider.default_model(cx))
            .expect("refreshed model");
        assert_eq!(original.id, refreshed.id);
        assert!(!refreshed.supports_thinking);
        assert!(refreshed.supported_effort_levels.is_empty());
    }

    #[test]
    fn vnc_nested_context_and_thinking_override_legacy_fields() -> Result<()> {
        let model = Model::parse(
            "team/model",
            &json!({
                "context_window": 4096, "max_input_tokens": 4096, "max_output_tokens": 512,
                "context": {"window": 400000, "max_window": 872000, "input_tokens": 272000, "output_tokens": "128000"},
                "supported_reasoning_levels": ["stale"], "default_reasoning_level": "stale",
                "thinking": {"supported": true, "levels": [
                    {"effort": "deep", "label": "Deep", "description": "More time"},
                    {"effort": "quick"}, {"effort": "ultra"}], "default_effort": "quick"}
            }),
        );
        let info = &model.language_model;
        assert_eq!(info.max_token_count(), 400000);
        assert_eq!(info.max_input_tokens(), 272000);
        assert_eq!(info.max_output_tokens(), Some(128000));
        assert_eq!(info.max_context_window, Some(872000));
        assert_eq!(info.supported_effort_levels.len(), 2);
        let first = info
            .supported_effort_levels
            .first()
            .context("Missing level")?;
        assert_eq!(first.name.as_ref(), "Deep");
        assert_eq!(first.description.as_deref(), Some("More time"));
        for (allowed, selected, expected) in [
            (true, "deep", Some("deep")),
            (true, "ultra", Some("quick")),
            (true, "stale", Some("quick")),
            (false, "quick", None),
        ] {
            let request = model.chat_request(LanguageModelRequest {
                thinking_allowed: allowed,
                thinking_effort: Some(selected.into()),
                max_output_tokens: Some(200000),
                ..Default::default()
            })?;
            assert_eq!(request.reasoning_effort.as_deref(), expected);
            assert_eq!(request.max_completion_tokens, Some(128000));
        }
        for thinking in [
            json!({"supported":false,"levels":["high"]}),
            json!({"levels":[]}),
            json!({"efforts":["ultra"]}),
        ] {
            let disabled = Model::parse(
                "disabled",
                &json!({"thinking":thinking,"supported_reasoning_levels":["stale"]}),
            );
            assert!(!disabled.language_model.supports_thinking);
        }
        Ok(())
    }

    #[test]
    fn vnc_request_uses_metadata_and_preserves_new_efforts() -> Result<()> {
        let config = Model::parse(
            "custom",
            &json!({
                "limits":{"context_window":64000,"max_input_tokens":60000,"max_output_tokens":4000},
                "capabilities":{"tools":true, "images":true},
                "supported_reasoning_levels":["low", {"effort":"medium"}, "adaptive-v3", "ultra"]
            }),
        );
        let model = &config.language_model;
        assert!(
            model.supports_tools && model.supports_images && model.supports_split_token_display
        );
        assert_eq!(
            (
                model.max_token_count,
                model.max_input_tokens,
                model.max_output_tokens
            ),
            (64000, 60000, Some(4000))
        );
        assert_eq!(model.supported_effort_levels.len(), 3);
        let request = config.chat_request(LanguageModelRequest {
            thread_id: Some("thread-1".into()),
            thinking_allowed: true,
            thinking_effort: Some("adaptive-v3".into()),
            max_output_tokens: Some(99000),
            ..Default::default()
        })?;
        assert_eq!(request.max_completion_tokens, Some(4000));
        assert_eq!(request.prompt_cache_key.as_deref(), Some("thread-1"));
        assert!(
            request.stream
                && request
                    .stream_options
                    .is_some_and(|options| options.include_usage)
        );
        assert_eq!(request.reasoning_effort.as_deref(), Some("adaptive-v3"));
        let plain = Model::parse(
            "plain",
            &json!({"supports_tools":false,"supported_reasoning_levels":[]}),
        );
        assert!(!plain.language_model.supports_tools && !plain.language_model.supports_thinking);
        assert_eq!(plain.language_model.max_output_tokens, None);
        Ok(())
    }

    #[gpui::test]
    async fn vnc_restores_pages_streams_usage_and_revokes(cx: &mut TestAppContext) {
        let credentials = saved_session();
        let revoked = Arc::new(AtomicBool::new(false));
        let client = FakeHttpClient::create({
            let revoked = revoked.clone();
            move |mut request| {
                let revoked = revoked.clone();
                async move {
                    assert_eq!(request.uri().host(), Some("vncheater.com"));
                    assert_eq!(
                        request
                            .headers()
                            .get("x-ide-version")
                            .and_then(|value| value.to_str().ok()),
                        Some(IDE_VERSION)
                    );
                    assert_eq!(
                        request
                            .headers()
                            .get("authorization")
                            .and_then(|value| value.to_str().ok()),
                        Some("Bearer vnc_ais_test_session")
                    );
                    let body = match request.uri().path() {
                        "/api/ai/oauth/me" => {
                            json!({"user":{"username":"member"},"usage":{"monthly_tokens":120,"monthly_usd":0.25}})
                        }
                        "/api/ai/v1/models" if request.uri().query() == Some("after=fast") => {
                            json!({"data":[{"id":"main"},{"id":"fast"}]})
                        }
                        "/api/ai/v1/models" => {
                            json!({"default_model":"main","data":[{"id":"fast","context_window":8192,"max_output_tokens":2048}],"has_more":true})
                        }
                        "/api/ai/v1/models/main" => {
                            json!({"max_input_tokens":128000,"max_output_tokens":16000,
                                "supported_reasoning_levels":[{"effort":"dynamic-v2"}]})
                        }
                        "/api/ai/oauth/revoke" => {
                            assert_eq!(request.method(), "POST");
                            revoked.store(true, Ordering::SeqCst);
                            json!({"ok":true,"revoked":true})
                        }
                        "/api/ai/v1/chat/completions" => {
                            let mut bytes = Vec::new();
                            request.body_mut().read_to_end(&mut bytes).await?;
                            assert_eq!(
                                serde_json::from_slice::<Value>(&bytes)?["reasoning_effort"],
                                "dynamic-v2"
                            );
                            return Ok(Response::builder().header("Content-Type","text/event-stream").body(AsyncBody::from(
                                "data: {\"choices\":[{\"delta\":{\"content\":\"OK\"},\"finish_reason\":\"stop\"}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":80,\"completion_tokens\":20,\"prompt_tokens_details\":{\"cached_tokens\":50},\"completion_tokens_details\":{\"reasoning_tokens\":6}}}\n\ndata: [DONE]\n\n"
                            ))?);
                        }
                        _ => anyhow::bail!("unexpected route"),
                    };
                    Ok(Response::builder().body(AsyncBody::from(body.to_string()))?)
                }
            }
        });
        let provider = cx.update(|cx| VncProvider::new(client, credentials.clone(), cx));
        let load = cx.update(|cx| provider.authenticate(cx));
        cx.run_until_parked();
        load.await.expect("restore VNCheater session");
        let model = cx.update(|cx| {
            assert_eq!(provider.provided_models(cx).len(), 2);
            assert!(
                provider
                    .state
                    .read(cx)
                    .account
                    .as_ref()
                    .is_some_and(|value| value.contains("120 tokens"))
            );
            provider.default_model(cx).expect("default model")
        });
        assert_eq!(model.id.0.as_str(), "main");
        assert_eq!(model.max_output_tokens, Some(16000));
        let response = provider
            .stream_completion(
                &model,
                LanguageModelRequest {
                    thinking_allowed: true,
                    thinking_effort: Some("dynamic-v2".into()),
                    ..Default::default()
                },
                &cx.to_async(),
            )
            .await
            .expect("stream");
        let events = response.collect::<Vec<_>>().await;
        assert!(events.iter().any(|event| matches!(event, Ok(LanguageModelCompletionEvent::UsageUpdate(usage)) if usage.input_tokens == 30 && usage.cache_read_input_tokens == 50 && usage.output_tokens == 20)));
        cx.update(|cx| {
            provider
                .state
                .update(cx, |state, cx| state.run(Operation::Logout, cx))
        });
        cx.run_until_parked();
        assert!(revoked.load(Ordering::SeqCst));
        assert!(credentials.state.lock().keys.is_empty());
        assert!(!cx.update(|cx| provider.is_authenticated(cx)));
    }

    #[gpui::test]
    async fn vnc_chat_401_checks_the_account_before_signing_out(cx: &mut TestAppContext) {
        use language_model::CompletionIntent;
        for (check_status, check_code, should_sign_out) in [
            (200, "", false),
            (401, "session_expired", true),
            (401, "session_revoked", true),
            (401, "invalid_api_key", true),
            (401, "unknown", false),
            (503, "upstream_timeout", false),
        ] {
            let credentials = saved_session();
            let account_calls = Arc::new(AtomicUsize::new(0));
            let chat_calls = Arc::new(AtomicUsize::new(0));
            let client = FakeHttpClient::create({
                let account_calls = account_calls.clone();
                let chat_calls = chat_calls.clone();
                move |request| {
                    let account_calls = account_calls.clone();
                    let chat_calls = chat_calls.clone();
                    async move {
                        assert_eq!(
                            request
                                .headers()
                                .get("x-ide-client")
                                .and_then(|value| value.to_str().ok()),
                            Some(CLIENT_ID)
                        );
                        assert_eq!(
                            request
                                .headers()
                                .get("x-ide-version")
                                .and_then(|value| value.to_str().ok()),
                            Some(IDE_VERSION)
                        );
                        assert_eq!(
                            request
                                .headers()
                                .get("authorization")
                                .and_then(|value| value.to_str().ok()),
                            Some("Bearer vnc_ais_test_session")
                        );
                        let (status, body) = match request.uri().path() {
                            "/api/ai/oauth/me" => {
                                assert_eq!(request.method(), "GET");
                                if account_calls.fetch_add(1, Ordering::SeqCst) == 0
                                    || check_status == 200
                                {
                                    (200, json!({"user":{"username":"member"}}))
                                } else {
                                    (check_status, json!({"error":{"code":check_code}}))
                                }
                            }
                            "/api/ai/v1/models" => (
                                200,
                                json!({"data":[{"id":"main","context_window":8192,"max_output_tokens":512}]}),
                            ),
                            "/api/ai/v1/chat/completions" => {
                                let session = request
                                    .headers()
                                    .get("session-id")
                                    .context("Missing session header")?
                                    .to_str()?;
                                assert_eq!(session.len(), 64);
                                assert!(!session.contains("private-thread"));
                                if chat_calls.fetch_add(1, Ordering::SeqCst) == 0 {
                                    (
                                        401,
                                        json!({"error":{"code":"invalid_api_key","message":"private upstream diagnostic"}}),
                                    )
                                } else {
                                    return Ok(Response::builder().header("Content-Type", "text/event-stream").body(AsyncBody::from(
                                        "data: {\"choices\":[{\"delta\":{\"content\":\"OK\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
                                    ))?);
                                }
                            }
                            _ => anyhow::bail!("Unexpected request"),
                        };
                        Ok(Response::builder()
                            .status(status)
                            .body(AsyncBody::from(body.to_string()))?)
                    }
                }
            });
            let provider = cx.update(|cx| VncProvider::new(client, credentials.clone(), cx));
            cx.run_until_parked();
            let model = cx.read(|cx| provider.default_model(cx)).expect("model");
            let request = |intent| LanguageModelRequest {
                thread_id: Some("private-thread".into()),
                intent: Some(intent),
                ..Default::default()
            };
            let intent = if check_status == 200 {
                CompletionIntent::ThreadSummarization
            } else {
                CompletionIntent::UserPrompt
            };
            let Err(error) = provider
                .stream_completion(&model, request(intent), &cx.to_async())
                .await
            else {
                panic!("The model declined the first request");
            };
            assert_eq!(error.retry_delay(1), None);
            let LanguageModelCompletionError::ProviderRejection {
                category, message, ..
            } = error
            else {
                panic!("Expected a provider error");
            };
            assert!(!message.contains("private upstream diagnostic"));
            assert_eq!(
                category,
                if should_sign_out {
                    ProviderErrorCategory::Authentication
                } else {
                    ProviderErrorCategory::Other
                }
            );
            if check_status == 200 {
                assert!(message.contains("session is active"));
            } else if !should_sign_out {
                assert!(message.contains("could not be verified"));
            }
            cx.run_until_parked();
            assert_eq!(chat_calls.load(Ordering::SeqCst), 1);
            assert_eq!(account_calls.load(Ordering::SeqCst), 2);
            assert_eq!(
                cx.read(|cx| provider.is_authenticated(cx)),
                !should_sign_out
            );
            assert_eq!(
                credentials
                    .state
                    .lock()
                    .keys
                    .contains_key(CREDENTIAL.as_str()),
                !should_sign_out
            );
            if !should_sign_out {
                let stream = provider
                    .stream_completion(
                        &model,
                        request(CompletionIntent::UserPrompt),
                        &cx.to_async(),
                    )
                    .await
                    .expect("manual retry");
                let events = stream.collect::<Vec<_>>().await;
                assert!(events.iter().any(|event| matches!(event, Ok(LanguageModelCompletionEvent::Text(text)) if text == "OK")));
                assert_eq!(chat_calls.load(Ordering::SeqCst), 2);
                assert_eq!(account_calls.load(Ordering::SeqCst), 2);
            }
        }
    }

    #[gpui::test]
    async fn vnc_model_metadata_401_keeps_the_verified_session(cx: &mut TestAppContext) {
        let credentials = saved_session();
        let client = FakeHttpClient::create(|request| async move {
            let (status, body) = match request.uri().path() {
                "/api/ai/oauth/me" => (200, json!({"user":{"username":"member"}})),
                "/api/ai/v1/models" => (200, json!({"data":[{"id":"main"}]})),
                "/api/ai/v1/models/main" => (401, json!({"error":{"code":"invalid_api_key"}})),
                _ => anyhow::bail!("Unexpected request"),
            };
            Ok(Response::builder()
                .status(status)
                .body(AsyncBody::from(body.to_string()))?)
        });
        let provider = cx.update(|cx| VncProvider::new(client, credentials.clone(), cx));
        cx.run_until_parked();
        assert!(cx.read(|cx| provider.is_authenticated(cx)));
        assert!(
            credentials
                .state
                .lock()
                .keys
                .contains_key(CREDENTIAL.as_str())
        );
    }

    #[gpui::test]
    async fn vnc_chat_errors_invalidate_only_the_affected_session(cx: &mut TestAppContext) {
        use ProviderErrorCategory::*;
        for (status, code, category, retry) in [
            (400, "reasoning_effort_not_allowed", InvalidRequest, None),
            (403, "ai_access_revoked", Permission, None),
            (403, "ai_suspended", Permission, None),
            (402, "budget_exceeded", PaymentRequired, None),
            (426, "ide_version_mismatch", InvalidRequest, None),
            (422, "unsupported_image", InvalidRequest, None),
            (429, "rate_limit_exceeded", RateLimit, Some(17)),
            (503, "upstream_timeout", Overloaded, Some(5)),
        ] {
            let credentials = saved_session();
            let client = FakeHttpClient::create(move |request| async move {
                let body = match request.uri().path() {
                    "/api/ai/oauth/me" => json!({"user":{"username":"member"}}),
                    "/api/ai/v1/models" => {
                        json!({"data":[{"id":"main","max_tokens":8192,"max_output_tokens":512}]})
                    }
                    "/api/ai/v1/chat/completions" => {
                        let mut response = Response::builder().status(status);
                        if status == 429 {
                            response = response.header("Retry-After", "17");
                        }
                        let body = json!({"error":{"code":code,"message":"Rejected"}});
                        return Ok(response.body(AsyncBody::from(body.to_string()))?);
                    }
                    _ => anyhow::bail!("Unexpected request"),
                };
                Ok(Response::builder().body(AsyncBody::from(body.to_string()))?)
            });
            let provider = cx.update(|cx| VncProvider::new(client, credentials.clone(), cx));
            cx.run_until_parked();
            let model = cx.read(|cx| provider.default_model(cx)).expect("model");
            let Err(error) = provider
                .stream_completion(&model, LanguageModelRequest::default(), &cx.to_async())
                .await
            else {
                panic!("The gateway returned {status}, expected a provider error");
            };
            assert_eq!(
                error.retry_delay(1),
                retry.map(std::time::Duration::from_secs),
                "{code}"
            );
            assert!(
                matches!(error, LanguageModelCompletionError::ProviderRejection {
                category: actual, status: Some(http_status), ..
            } if actual == category && http_status.as_u16() == status),
                "{code}"
            );
            cx.run_until_parked();
            let revoked = code == "ai_access_revoked";
            assert_eq!(
                credentials
                    .state
                    .lock()
                    .keys
                    .contains_key(CREDENTIAL.as_str()),
                !revoked
            );
            assert_eq!(
                cx.read(|cx| provider.is_authenticated(cx)),
                !revoked && code != "ai_suspended"
            );
            assert_eq!(
                provider
                    .state
                    .read_with(cx, |state, _| state.version_warning.is_some()),
                status == 426
            );
            if code == "ai_suspended" {
                cx.update(|cx| provider.refresh_models(cx));
                cx.run_until_parked();
                assert!(cx.read(|cx| provider.is_authenticated(cx)));
            }
        }
    }

    #[gpui::test]
    async fn vnc_late_revocation_cannot_clear_a_new_session(cx: &mut TestAppContext) {
        let credentials = saved_session();
        let client = FakeHttpClient::create(|request| async move {
            let body = match request.uri().path() {
                "/api/ai/oauth/me" => json!({"user":{"username":"member"}}),
                "/api/ai/v1/models" => {
                    json!({"data":[{"id":"main","max_tokens":8192,"max_output_tokens":1024}]})
                }
                "/api/ai/oauth/revoke" => json!({"revoked":true}),
                _ => anyhow::bail!("Unexpected request"),
            };
            Ok(Response::builder().body(AsyncBody::from(body.to_string()))?)
        });
        let provider = cx.update(|cx| VncProvider::new(client, credentials.clone(), cx));
        cx.run_until_parked();
        let old_session = provider
            .state
            .read_with(cx, |state, _| state.session.clone())
            .expect("restored session");
        provider
            .state
            .update(cx, |state, cx| state.run(Operation::Logout, cx));
        cx.run_until_parked();
        assert!(credentials.state.lock().keys.is_empty());
        let new_token = b"vnc_ais_second_session";
        credentials
            .state
            .lock()
            .keys
            .insert(CREDENTIAL.to_string(), new_token.to_vec());
        provider
            .state
            .update(cx, |state, cx| state.run(Operation::Restore, cx));
        cx.run_until_parked();
        for operation in [Operation::Expired, Operation::Suspended] {
            assert!(
                provider
                    .invalidated
                    .unbounded_send((old_session.clone(), SessionEvent::Update(operation)))
                    .is_ok()
            );
            cx.run_until_parked();
            assert!(cx.read(|cx| provider.is_authenticated(cx)));
            assert_eq!(
                credentials
                    .state
                    .lock()
                    .keys
                    .get(CREDENTIAL.as_str())
                    .map(Vec::as_slice),
                Some(new_token.as_slice())
            );
        }
    }

    #[gpui::test]
    async fn vnc_browser_denial_does_not_exchange_or_store_a_code(cx: &mut TestAppContext) {
        use std::io::{Read as _, Write as _};
        use std::net::TcpStream;
        let credentials = Arc::new(FakeCredentialsProvider::default());
        let client =
            FakeHttpClient::create(|_| async { panic!("Denied access must not reach the API") });
        let provider = cx.update(|cx| VncProvider::new(client, credentials.clone(), cx));
        cx.run_until_parked();
        cx.executor().allow_parking();
        provider
            .state
            .update(cx, |state, cx| state.run(Operation::Login, cx));
        cx.run_until_parked();
        let url = Url::parse(&cx.opened_url().expect("browser URL")).expect("authorize URL");
        let parameters = url
            .query_pairs()
            .into_owned()
            .collect::<collections::HashMap<_, _>>();
        let redirect =
            Url::parse(parameters.get("redirect_uri").expect("redirect")).expect("loopback URL");
        let port = redirect.port().expect("ephemeral port");
        let state = parameters.get("state").expect("state");
        let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect loopback");
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(5)))
            .expect("read timeout");
        write!(stream,"GET /callback?error=access_denied&state={state} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").expect("send denial");
        let mut response = String::new();
        stream
            .read_to_string(&mut response)
            .expect("denial response");
        assert!(response.starts_with("HTTP/1.1 400"));
        assert!(cx.update(|cx| provider.authenticate(cx)).await.is_err());
        assert!(!cx.read(|cx| provider.is_authenticated(cx)));
        assert!(credentials.state.lock().keys.is_empty());
    }

    #[gpui::test]
    async fn vnc_refresh_removes_unavailable_models_and_can_be_cancelled_by_logout(
        cx: &mut TestAppContext,
    ) {
        let credentials = saved_session();
        let requests = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let client = FakeHttpClient::create({
            let requests = requests.clone();
            move |request| {
                let requests = requests.clone();
                async move {
                    let body = match request.uri().path() {
                        "/api/ai/oauth/me" => json!({"user":{"username":"member"}}),
                        "/api/ai/v1/models" => match requests.fetch_add(1, Ordering::SeqCst) {
                            0 => {
                                json!({"data":[{"id":"main","max_tokens":8192,"max_output_tokens":512}]})
                            }
                            1 => json!({"data":[]}),
                            _ => futures::future::pending().await,
                        },
                        "/api/ai/oauth/revoke" => json!({"revoked":true}),
                        _ => anyhow::bail!("Unexpected request"),
                    };
                    Ok(Response::builder().body(AsyncBody::from(body.to_string()))?)
                }
            }
        });
        let provider = cx.update(|cx| VncProvider::new(client, credentials.clone(), cx));
        cx.run_until_parked();
        assert!(cx.read(|cx| provider.is_authenticated(cx)));
        cx.update(|cx| provider.refresh_models(cx));
        cx.run_until_parked();
        assert!(cx.read(|cx| provider.provided_models(cx)).is_empty());
        assert!(
            provider
                .state
                .read_with(cx, |state, _| state.error.is_some())
        );
        cx.update(|cx| provider.refresh_models(cx));
        cx.run_until_parked();
        assert_eq!(requests.load(Ordering::SeqCst), 3);
        let waiting = cx.update(|cx| provider.authenticate(cx));
        provider
            .state
            .update(cx, |state, cx| state.run(Operation::Logout, cx));
        cx.run_until_parked();
        assert!(matches!(
            waiting.await,
            Err(AuthenticateError::CredentialsNotFound)
        ));
        assert!(credentials.state.lock().keys.is_empty());
        assert!(
            provider
                .state
                .read_with(cx, |state, _| state.session.is_none()
                    && state.operation.is_none()
                    && state.error.is_none())
        );
    }

    #[gpui::test]
    async fn vnc_expired_session_clears_only_vnc_credentials(cx: &mut TestAppContext) {
        let credentials = saved_session();
        credentials.state.lock().keys.insert("VNC".into(), vec![1]);
        let client = FakeHttpClient::create(|_| async {
            Ok(Response::builder()
                .status(401)
                .body(AsyncBody::from(r#"{"error":{"code":"session_revoked"}}"#))?)
        });
        let provider = cx.update(|cx| VncProvider::new(client, credentials.clone(), cx));
        cx.run_until_parked();
        assert!(!cx.update(|cx| provider.is_authenticated(cx)));
        let storage = credentials.state.lock();
        assert!(!storage.keys.contains_key(CREDENTIAL.as_str()));
        assert!(storage.keys.contains_key("VNC"));
    }

    #[gpui::test]
    async fn vnc_version_notice_preserves_session_and_stops_incompatible_requests(
        cx: &mut TestAppContext,
    ) {
        let credentials = saved_session();
        let client = FakeHttpClient::create(move |request| async move {
            let body = match request.uri().path() {
                "/api/ai/oauth/me" => json!({}),
                "/api/ai/v1/models" => {
                    json!({"data":[{"id":"main","max_tokens":8192,"max_output_tokens":512}]})
                }
                "/api/ai/client-info" => {
                    assert!(request.headers().get("Authorization").is_none());
                    json!({"client_version":{"is_allowed":false,"latest_version":"1.1.0","download_url":"https://vncheater.com/downloads/ide"}})
                }
                _ => anyhow::bail!("Unexpected request"),
            };
            Ok(Response::builder().body(AsyncBody::from(body.to_string()))?)
        });
        let provider =
            cx.update(|cx| VncProvider::new(client, credentials.clone(), cx).check_version(cx));
        cx.run_until_parked();
        let model = cx.read(|cx| provider.default_model(cx)).expect("model");
        let result = provider
            .stream_completion(&model, LanguageModelRequest::default(), &cx.to_async())
            .await;
        assert!(matches!(
            result,
            Err(LanguageModelCompletionError::ProviderRejection {
                status: Some(http_client::http::StatusCode::UPGRADE_REQUIRED),
                ..
            })
        ));
        assert!(
            credentials
                .state
                .lock()
                .keys
                .contains_key(CREDENTIAL.as_str())
        );
        assert!(
            provider
                .state
                .read_with(cx, |state, _| state.download_url.is_some())
        );
        assert!(download_url(&json!({"download_url":"file:///test"})).is_none());
    }

    #[test]
    fn vnc_unlimited_spending_keeps_zero_and_missing_totals_distinct() {
        let profile = json!({
            "quotas":{"total":{"enabled":false,"spent_usd":"42.56"},
                "monthly":{"enabled":false,"spent_usd":0}},
            "usage":{"today_usd":0.000051},
            "model_access":{"rules":[
                {"model_id":"first","unlimited":true,"total_usd":0},
                {"model_id":"deepseek/first","unlimited":true,"total_usd":8.6}
            ]}
        });
        let quota = QuotaSnapshot::from_profile(&profile);
        assert_eq!(quota.total, Some(42.56));
        assert_eq!(quota.month, Some(0.));
        assert_eq!(quota.today.map(format_usd).as_deref(), Some("$0.000051"));
        assert_eq!(format_usd(0.), "$0.00");
        assert_eq!(format_usd(0.0000001), "<$0.000001");
        assert_eq!(format_usd(7.9), "$7.90");
        assert_eq!(
            quota.model_total(&Model::parse("first", &json!({}))),
            Some(0.)
        );
        assert_eq!(
            quota.model_total(&Model::parse("deepseek/first", &json!({}))),
            Some(8.6)
        );
        assert_eq!(
            quota.model_total(&Model::parse("missing", &json!({}))),
            None
        );
        let missing =
            QuotaSnapshot::from_profile(&json!({"usage":{"monthly_usd":null,"total_usd":"NaN"}}));
        assert_eq!(
            (missing.total, missing.month, missing.today),
            (None, None, None)
        );
    }

    #[gpui::test]
    async fn vnc_usage_failure_preserves_dashboard_and_catalog_totals(_cx: &mut TestAppContext) {
        let client = FakeHttpClient::create(|request| async move {
            assert_eq!(request.uri().query(), Some("period=all&limit=0"));
            Ok(Response::builder().status(401).body(AsyncBody::default())?)
        });
        let mut quota = QuotaSnapshot::from_profile(&json!({
            "usage":{"today_usd":0, "monthly_usd":1.2, "total_usd":6.8}
        }));
        let model = Model::parse(
            "main",
            &json!({"user_quota":{"unlimited":true, "total_usd":0.07}}),
        );
        quota
            .fill_missing(client.as_ref(), TOKEN, &model.language_model.id)
            .await;
        assert!(quota.usage_failed);
        assert_eq!(quota.total, Some(6.8));
        assert_eq!(quota.model_total(&model), Some(0.07));
    }

    #[gpui::test]
    async fn vnc_quota_fetches_missing_periods_without_overwriting_reported_costs(
        cx: &mut TestAppContext,
    ) {
        let requests = Arc::new(AtomicUsize::new(0));
        let client = FakeHttpClient::create({
            let requests = requests.clone();
            move |request| {
                let requests = requests.clone();
                async move {
                    let data = match request.uri().path() {
                        "/api/ai/oauth/me" => json!({
                            "usage":{"today_usd":0},
                            "model_access":{"rules":[{"model_id":"other","total_usd":3.5}]}
                        }),
                        "/api/ai/v1/models" => json!({"data":[
                            {"id":"main","max_tokens":8192,"max_output_tokens":512,
                            "user_quota":{"unlimited":true,"total_usd":1.}}
                        ]}),
                        "/api/ai/oauth/usage" => {
                            requests.fetch_add(1, Ordering::SeqCst);
                            match request.uri().query() {
                                Some("period=all&limit=0") => json!({
                                    "period":"all", "summary":{"cost_total_usd":29.},
                                    "by_model":[
                                        {"model":"other","cost_total_usd":4.},
                                        {"model":"main","cost_total_usd":2.55}
                                    ]
                                }),
                                Some("period=month&limit=0") => {
                                    json!({"period":"month","summary":{"cost_total_usd":7.5}})
                                }
                                _ => anyhow::bail!("Unexpected usage period"),
                            }
                        }
                        "/api/ai/oauth/revoke" => json!({"revoked":true}),
                        _ => anyhow::bail!("Unexpected request"),
                    };
                    Ok(Response::builder().body(AsyncBody::from(data.to_string()))?)
                }
            }
        });
        let provider = cx.update(|cx| VncProvider::new(client, saved_session(), cx));
        cx.run_until_parked();
        assert_eq!(requests.load(Ordering::SeqCst), 0);
        let model = LanguageModelId("main".into());
        let _view = cx.update(|cx| provider.quota_view(&model, cx));
        cx.run_until_parked();
        assert_eq!(requests.load(Ordering::SeqCst), 2);
        provider.state.read_with(cx, |state, _| {
            let quota = &state.quota;
            assert!(!quota.usage_failed);
            assert_eq!(
                (quota.total, quota.month, quota.today),
                (Some(29.), Some(7.5), Some(0.))
            );
            let selected = state.models.first().expect("selected model");
            assert_eq!(quota.model_total(selected), Some(2.55));
            assert_eq!(quota.model_totals.get("other"), Some(&3.5));
            assert!(
                quota
                    .model_quota(selected)
                    .is_some_and(|limits| limits["unlimited"] == true)
            );
        });
        provider
            .state
            .update(cx, |state, cx| state.run(Operation::Logout, cx));
        cx.run_until_parked();
        provider.state.read_with(cx, |state, _| {
            assert!(state.session.is_none() && state.models.is_empty());
            assert!(state.quota.total.is_none() && state.quota.model_totals.is_empty());
        });
    }

    #[gpui::test]
    async fn vnc_quota_refresh_uses_dashboard_rules(cx: &mut TestAppContext) {
        let loaded = Arc::new(AtomicBool::new(false));
        let client = FakeHttpClient::create(move |request| {
            let loaded = loaded.clone();
            async move {
                let body = match request.uri().path() {
                    "/api/ai/oauth/me" => json!({
                        "usage":{"today_usd":0.08,"monthly_usd":5.,"total_usd":60.},
                        "quotas":{"monthly":{"limit_usd":20.,"remaining_usd":15.}},
                        "model_access":{"rules":[{"model_id":"main","total_remaining_usd":3.,
                            "total_usd":if loaded.load(Ordering::SeqCst) { 12. } else { 10. }}]}
                    }),
                    "/api/ai/v1/models" => {
                        assert!(!loaded.swap(true, Ordering::SeqCst));
                        json!({"data":[{"id":"main","max_tokens":8192,"max_output_tokens":512}]})
                    }
                    _ => anyhow::bail!("Unexpected route"),
                };
                Ok(Response::builder().body(AsyncBody::from(body.to_string()))?)
            }
        });
        let provider = cx.update(|cx| VncProvider::new(client, saved_session(), cx));
        cx.run_until_parked();
        assert_eq!(
            provider
                .state
                .read_with(cx, |state, _| state.quota.model_totals.get("main").copied()),
            Some(10.)
        );
        let _view = cx.update(|cx| provider.quota_view(&LanguageModelId("main".into()), cx));
        cx.run_until_parked();
        provider.state.read_with(cx, |state, _| {
            assert!(state.error.is_none());
            assert!(!state.quota.usage_failed);
            assert_eq!(state.quota.model_totals.get("main"), Some(&12.));
            assert_eq!(state.quota.limits["monthly"]["remaining_usd"], 15.);
            let quota = state
                .models
                .first()
                .and_then(|model| state.quota.model_quota(model));
            assert_eq!(
                quota.and_then(|quota| quota["total_remaining_usd"].as_f64()),
                Some(3.)
            );
        });
    }

    #[test]
    fn vnc_sends_image_parts() -> Result<()> {
        use language_model::{
            LanguageModelImage, LanguageModelRequestMessage, MessageContent, Role,
        };
        let image = LanguageModelImage {
            source: "aGVsbG8=".into(),
        };
        let expected = image.to_base64_url();
        let model = Model::parse("vision", &json!({"input_modalities":["image","text"]}));
        let request = model.chat_request(LanguageModelRequest {
            messages: vec![LanguageModelRequestMessage {
                role: Role::User,
                content: vec![
                    MessageContent::Text("Describe this".into()),
                    MessageContent::Image(image),
                ],
                cache: false,
                reasoning_details: None,
            }],
            ..Default::default()
        })?;
        let messages = serde_json::to_value(request.messages)?;
        assert_eq!(messages[0]["content"][1]["image_url"]["url"], expected);
        Ok(())
    }

    #[test]
    fn vnc_sends_read_file_images() -> Result<()> {
        use language_model::{
            LanguageModelImage, LanguageModelRequestMessage, LanguageModelToolResult,
            LanguageModelToolResultContent, MessageContent, Role,
        };
        let image = LanguageModelImage {
            source: "AP8=".into(),
        };
        let expected = image.to_base64_url();
        let model = Model::parse("vision", &json!({"supports_images":true}));
        let request = model.chat_request(LanguageModelRequest {
            messages: vec![LanguageModelRequestMessage {
                role: Role::User,
                content: vec![MessageContent::ToolResult(LanguageModelToolResult {
                    tool_use_id: "file".into(),
                    tool_name: "read_file".into(),
                    is_error: false,
                    content: vec![LanguageModelToolResultContent::Image(image)],
                    output: None,
                    loaded_tools: Vec::new(),
                })],
                cache: false,
                reasoning_details: None,
            }],
            ..Default::default()
        })?;
        let messages = serde_json::to_value(request.messages)?;
        assert_eq!(messages[0]["tool_call_id"], "file");
        assert_eq!(messages[0]["content"][0]["image_url"]["url"], expected);
        Ok(())
    }

    #[test]
    fn quota_scopes_and_model_overrides() -> Result<()> {
        let account =
            json!({"limit_usd": 5.0, "spent_usd": 1.25, "resets_at":"2027-01-01T00:00:00Z"});
        let line = QuotaLine::parse("Monthly", &account, "").context("missing account quota")?;
        assert_eq!(line.remaining, 3.75);
        assert!(line.reset.is_some());
        let model = json!({"window_limit_usd": 2.0, "window_remaining_usd": 0.0});
        assert_eq!(
            QuotaLine::parse("Rolling", &model, "window_")
                .context("missing window")?
                .remaining,
            0.
        );
        assert!(QuotaLine::parse("Total", &model, "total_").is_none());
        assert!(!ApiError::new(426, b"", None).revoked);
        assert!(
            Model::parse("GPT-6.1-Sol", &json!({}))
                .language_model
                .supports_images
        );
        assert!(
            !Model::parse("GPT-6.1-Sol", &json!({"supports_vision":false}))
                .language_model
                .supports_images
        );
        Ok(())
    }

    #[test]
    fn vnc_suspension_and_rate_limit_are_not_revocations() {
        assert!(ApiError::new(403, br#"{"error":{"code":"ai_access_revoked"}}"#, None).revoked);
        assert!(!ApiError::new(403, br#"{"error":{"code":"ai_suspended"}}"#, None).revoked);
        let rate = ApiError::new(429, b"", Some(&HeaderValue::from_static("34")));
        assert!(!rate.revoked && rate.message.contains("34"));
        assert!(
            ApiError::new(402, b"", None)
                .message
                .contains("spending limit")
        );
        assert!(!ApiError::new(503, b"", None).revoked);
    }
}
