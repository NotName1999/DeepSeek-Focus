use super::*;
use anyhow::{Context as _, Result, ensure};
use db::kvp::KeyValueStore;
use futures::future::{BoxFuture, LocalBoxFuture};
use gpui::{AsyncApp, Global, SharedString, Task, TaskExt as _, WeakEntity};
use language_model::{
    AuthenticateError, CompactionResult, FastModeConfirmation, IconOrSvg, LanguageModel,
    LanguageModelClient, LanguageModelCompletionError, LanguageModelCompletionStream,
    LanguageModelId, LanguageModelProvider, LanguageModelProviderName, LanguageModelProviderState,
    LanguageModelRequest, ProviderSettingsView,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

const STORE: &str = "focus.account.profiles.v1";
const PREFIX: &str = "focus-account-";

#[derive(Clone, Serialize, Deserialize)]
struct Profile {
    service: String,
    nickname: String,
    extra: Option<u64>,
}

type Profiles = BTreeMap<String, Profile>;

impl Profile {
    fn display_name(&self, original: &str) -> String {
        if self.service == "openai-subscribed" {
            format!("ChatGPT ({})", self.nickname)
        } else {
            format!("{original} · {}", self.nickname)
        }
    }
}

#[derive(Clone)]
struct Manager {
    client: Arc<Client>,
    profiles: Rc<RefCell<Profiles>>,
    sessions: Rc<RefCell<BTreeMap<String, WeakEntity<openai_subscribed::State>>>>,
    writes: Rc<futures::lock::Mutex<()>>,
    load_failed: bool,
}

impl Global for Manager {}

pub(crate) fn init(client: Arc<Client>, cx: &mut App) {
    let result = read_profiles(cx);
    let load_failed = result.is_err();
    let profiles = result.unwrap_or_else(|error| {
        log::error!("Cannot read account profiles: {error}");
        Profiles::default()
    });
    cx.set_global(Manager {
        client,
        profiles: Rc::new(RefCell::new(profiles)),
        sessions: Default::default(),
        writes: Default::default(),
        load_failed,
    });
}

fn read_profiles(cx: &App) -> Result<Profiles> {
    let db = cx
        .try_global::<db::AppDatabase>()
        .context("App database unavailable")?;
    let data = KeyValueStore::from_app_db(db).read_kvp(STORE)?;
    let Some(data) = data else {
        return Ok(Profiles::default());
    };
    Ok(serde_json::from_str(&data)?)
}

pub fn service(id: &LanguageModelProviderId, cx: &App) -> Option<String> {
    let manager = cx.try_global::<Manager>()?;
    let profiles = manager.profiles.borrow();
    let base = profiles
        .get(id.0.as_str())
        .map_or(id.0.as_str(), |entry| &entry.service);
    match base {
        "openai-subscribed" | "openai-subscribed-2" => Some("openai-subscribed".into()),
        "openai" | "anthropic" | "deepseek" | "google" | "mistral" | "openrouter"
        | "vercel_ai_gateway" | "x_ai" | "opencode" => Some(base.into()),
        "vncheater" | "ollama" | "lmstudio" | "llama.cpp" | "amazon-bedrock" | "copilot_chat"
        | "x_ai_subscribed" => None,
        _ => CompatibleProviders::from_settings(cx)
            .0
            .contains_key(base)
            .then(|| base.to_owned()),
    }
}

pub fn nickname(id: &LanguageModelProviderId, cx: &App) -> Option<String> {
    cx.try_global::<Manager>()?
        .profiles
        .borrow()
        .get(id.0.as_str())
        .map(|entry| entry.nickname.clone())
}

pub fn extra_api(id: &LanguageModelProviderId, cx: &App) -> bool {
    id.0.starts_with(PREFIX) && service(id, cx).is_some_and(|base| base != "openai-subscribed")
}

pub fn save(
    id: LanguageModelProviderId,
    nickname: String,
    add: bool,
    cx: &mut App,
) -> Task<Result<LanguageModelProviderId>> {
    let manager = cx.global::<Manager>().clone();
    cx.spawn(async move |cx| {
        let _guard = manager.writes.lock().await;
        ensure!(
            !manager.load_failed,
            "Account storage is unavailable. Restart the app and try again."
        );
        let nickname = nickname.trim().to_owned();
        ensure!(
            !nickname.is_empty()
                && nickname.chars().count() <= 40
                && !nickname.chars().any(char::is_control),
            "Enter a nickname of 1 to 40 characters."
        );
        let service = cx
            .update(|cx| service(&id, cx))
            .context("Provider unavailable")?;
        let mut profiles = manager.profiles.borrow().clone();
        ensure!(
            !id.0.starts_with(PREFIX) || profiles.contains_key(id.0.as_str()),
            "Account no longer exists."
        );
        let extra = if add {
            Some(rand::random::<u64>())
        } else {
            profiles.get(id.0.as_str()).and_then(|p| p.extra)
        };
        let key = extra.map_or_else(
            || id.0.to_string(),
            |number| format!("{PREFIX}{number:016x}"),
        );
        ensure!(
            !add || !profiles.contains_key(&key),
            "Account already exists. Try again."
        );
        ensure!(
            !profiles.iter().any(|(other, p)| other != &key
                && p.service == service
                && p.nickname.to_lowercase() == nickname.to_lowercase()),
            "This nickname is already in use for this service."
        );
        let profile = Profile {
            service,
            nickname,
            extra,
        };
        profiles.insert(key.clone(), profile.clone());
        let store = cx.update(|cx| KeyValueStore::global(cx));
        store
            .write_kvp(STORE.into(), serde_json::to_string(&profiles)?)
            .await?;
        manager.profiles.replace(profiles);
        let target = LanguageModelProviderId(key.into());
        cx.update(|cx| {
            LanguageModelRegistry::global(cx).update(cx, |registry, cx| {
                if add {
                    register_extra(registry, &manager, &profile, cx);
                }
                cx.emit(language_model::Event::ProviderStateChanged(target.clone()));
            });
            cx.refresh_windows();
        });
        Ok(target)
    })
}

pub fn remove(id: LanguageModelProviderId, cx: &mut App) -> Task<Result<()>> {
    let manager = cx.global::<Manager>().clone();
    cx.spawn(async move |cx| {
        let _guard = manager.writes.lock().await;
        ensure!(!manager.load_failed, "Account storage unavailable.");
        let mut profiles = manager.profiles.borrow().clone();
        let saved = profiles.remove(id.0.as_str());
        let chat = cx.update(|cx| service(&id, cx)).as_deref() == Some("openai-subscribed");
        ensure!(chat || saved.is_some(), "Account no longer exists.");
        let clear = cx.update(|cx| -> Result<_> {
            let provider = LanguageModelRegistry::read_global(cx)
                .provider(&id)
                .context("Account unavailable.")?;
            if chat {
                let state = manager
                    .sessions
                    .borrow()
                    .get(id.0.as_str())
                    .and_then(|session| session.upgrade())
                    .context("ChatGPT session unavailable.")?;
                ensure!(
                    state.read(cx).load_task().is_none() && !state.read(cx).is_signing_in(),
                    "Wait for ChatGPT to finish connecting or cancel sign-in."
                );
                if state.read(cx).is_authenticated() {
                    return Ok(state.update(cx, |state, cx| state.sign_out(cx)));
                }
            } else if provider.is_authenticated(cx) {
                return Ok(provider.set_api_key(None, cx));
            }
            Ok(Task::ready(Ok(())))
        })?;
        clear.await.context("Could not remove saved credentials")?;
        if saved.is_some() {
            let store = cx.update(|cx| KeyValueStore::global(cx));
            store
                .write_kvp(STORE.into(), serde_json::to_string(&profiles)?)
                .await
                .context("Could not remove the profile. Retry removal.")?;
            manager.profiles.replace(profiles);
        }
        cx.update(|cx| {
            LanguageModelRegistry::global(cx).update(cx, |registry, cx| {
                if id.0.starts_with(PREFIX) || id.0.as_str() == "openai-subscribed-2" {
                    manager.sessions.borrow_mut().remove(id.0.as_str());
                    registry.unregister_provider(id, cx);
                } else {
                    cx.emit(language_model::Event::ProviderStateChanged(id));
                }
            });
            cx.refresh_windows();
        });
        Ok(())
    })
}

pub(crate) fn restore(
    registry: &mut LanguageModelRegistry,
    cx: &mut Context<LanguageModelRegistry>,
) {
    let Some(manager) = cx.try_global::<Manager>().cloned() else {
        return;
    };
    let profiles = manager.profiles.borrow().clone();
    for (key, profile) in profiles {
        if let Some(number) = profile.extra
            && key == format!("{PREFIX}{number:016x}")
        {
            let id = LanguageModelProviderId(key.into());
            let base = LanguageModelProviderId(profile.service.clone().into());
            if registry.provider(&base).is_none() {
                if registry.provider(&id).is_some() {
                    registry.unregister_provider(id, cx);
                }
            } else if registry.provider(&id).is_none() {
                register_extra(registry, &manager, &profile, cx);
            }
        }
    }
}

pub(crate) fn restore_legacy_chat(
    registry: &mut LanguageModelRegistry,
    provider: OpenAiSubscribedProvider,
    cx: &mut Context<LanguageModelRegistry>,
) {
    if nickname(&provider.id(), cx).is_some() || provider.is_authenticated(cx) {
        register_chat(registry, provider, cx);
        return;
    }
    // Older builds stored the second session in the keychain without a profile.
    let Some(load) = provider
        .observable_entity()
        .and_then(|state| state.read(cx).load_task())
    else {
        return;
    };
    cx.spawn(async move |registry, cx| {
        load.await.map_err(|error| anyhow::anyhow!("{error:#}"))?;
        registry.update(cx, |registry, cx| {
            if provider.is_authenticated(cx) {
                register_chat(registry, provider, cx);
            }
        })?;
        anyhow::Ok(())
    })
    .detach_and_log_err(cx);
}

pub(crate) fn register_chat(
    registry: &mut LanguageModelRegistry,
    provider: OpenAiSubscribedProvider,
    cx: &mut Context<LanguageModelRegistry>,
) {
    if let Some(state) = provider.observable_entity() {
        let sessions = cx.global::<Manager>().sessions.clone();
        let mut sessions = sessions.borrow_mut();
        sessions.retain(|_, peer| peer.upgrade().is_some());
        for peer in sessions.values().filter_map(|peer| peer.upgrade()) {
            state.update(cx, |state, _| state.link_workspace(&peer));
            peer.update(cx, |peer, _| peer.link_workspace(&state));
        }
        sessions.insert(provider.id().0.to_string(), state.downgrade());
    }
    register(registry, Arc::new(provider), cx);
}

fn register_extra(
    registry: &mut LanguageModelRegistry,
    manager: &Manager,
    profile: &Profile,
    cx: &mut Context<LanguageModelRegistry>,
) {
    let Some(number) = profile.extra else { return };
    let client = manager.client.http_client();
    let credentials = manager.client.credentials_provider();
    if profile.service == "openai-subscribed" {
        let provider = OpenAiSubscribedProvider::extra(number, client, credentials, cx);
        register_chat(registry, provider, cx);
        return;
    }
    let id = LanguageModelProviderId(format!("{PREFIX}{number:016x}").into());
    let store: Arc<dyn CredentialsProvider> = Arc::new(AccountCredentials {
        number,
        inner: credentials,
    });
    let variable =
        language_model::EnvVar::new(format!("FOCUS_ACCOUNT_{number:016X}_API_KEY").into());
    macro_rules! install {
        ($provider:expr) => {{
            let provider = $provider;
            provider.use_account_key(variable, cx);
            registry.register_provider(
                Arc::new(Account {
                    inner: provider,
                    id,
                    profiles: manager.profiles.clone(),
                }),
                cx,
            );
        }};
    }
    match profile.service.as_str() {
        "openai" => install!(Arc::new(OpenAiLanguageModelProvider::new(
            client, store, cx
        ))),
        "anthropic" => install!(Arc::new(AnthropicLanguageModelProvider::new(
            client, store, cx
        ))),
        "deepseek" => install!(Arc::new(DeepSeekLanguageModelProvider::new(
            client, store, cx
        ))),
        "google" => install!(Arc::new(GoogleLanguageModelProvider::new(
            client, store, cx
        ))),
        "mistral" => install!(MistralLanguageModelProvider::independent(client, store, cx)),
        "openrouter" => install!(Arc::new(OpenRouterLanguageModelProvider::new(
            client, store, cx
        ))),
        "vercel_ai_gateway" => install!(Arc::new(VercelAiGatewayLanguageModelProvider::new(
            client, store, cx
        ))),
        "x_ai" => install!(Arc::new(XAiLanguageModelProvider::new(client, store, cx))),
        "opencode" => install!(Arc::new(OpenCodeLanguageModelProvider::new(
            client, store, cx
        ))),
        other => match CompatibleProviders::from_settings(cx).0.get(other) {
            Some(CompatibleProviderKind::OpenAi) => install!(Arc::new(
                OpenAiCompatibleLanguageModelProvider::new(other.into(), client, store, cx)
            )),
            Some(CompatibleProviderKind::Anthropic) => install!(Arc::new(
                AnthropicCompatibleLanguageModelProvider::new(other.into(), client, store, cx)
            )),
            None => log::warn!("Account provider is no longer configured"),
        },
    }
}

struct AccountCredentials {
    number: u64,
    inner: Arc<dyn CredentialsProvider>,
}

fn credential_key(number: u64, url: &str) -> String {
    format!(
        "deepseek-focus/account/{number:016x}/{:x}",
        Sha256::digest(url.as_bytes())
    )
}

impl CredentialsProvider for AccountCredentials {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        cx: &'a AsyncApp,
    ) -> LocalBoxFuture<'a, Result<Option<(String, Vec<u8>)>>> {
        Box::pin(async move {
            self.inner
                .read_credentials(&credential_key(self.number, url), cx)
                .await
        })
    }
    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a [u8],
        cx: &'a AsyncApp,
    ) -> LocalBoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.inner
                .write_credentials(&credential_key(self.number, url), username, password, cx)
                .await
        })
    }
    fn delete_credentials<'a>(
        &'a self,
        url: &'a str,
        cx: &'a AsyncApp,
    ) -> LocalBoxFuture<'a, Result<()>> {
        Box::pin(async move {
            self.inner
                .delete_credentials(&credential_key(self.number, url), cx)
                .await
        })
    }
}

pub(crate) fn register<P: LanguageModelProvider + LanguageModelProviderState>(
    registry: &mut LanguageModelRegistry,
    inner: Arc<P>,
    cx: &mut Context<LanguageModelRegistry>,
) {
    let Some(manager) = cx.try_global::<Manager>() else {
        registry.register_provider(inner, cx);
        return;
    };
    let profiles = manager.profiles.clone();
    registry.register_provider(
        Arc::new(Account {
            id: inner.id(),
            inner,
            profiles,
        }),
        cx,
    )
}

struct Account<P> {
    id: LanguageModelProviderId,
    inner: Arc<P>,
    profiles: Rc<RefCell<Profiles>>,
}

impl<P: LanguageModelProviderState> LanguageModelProviderState for Account<P> {
    type ObservableEntity = P::ObservableEntity;
    fn observable_entity(&self) -> Option<Entity<Self::ObservableEntity>> {
        self.inner.observable_entity()
    }
}

impl<P: LanguageModelProvider> Account<P> {
    fn label_model(&self, mut model: LanguageModel) -> LanguageModel {
        model.provider_id = self.id();
        model.provider_name = self.name();
        model
    }
}

impl<P: LanguageModelProvider> LanguageModelProvider for Account<P> {
    fn id(&self) -> LanguageModelProviderId {
        self.id.clone()
    }
    fn name(&self) -> LanguageModelProviderName {
        let original = self.inner.name();
        match self.profiles.borrow().get(self.id.0.as_str()) {
            Some(profile) => LanguageModelProviderName(profile.display_name(&original.0).into()),
            None => original,
        }
    }
    fn icon(&self) -> IconOrSvg {
        self.inner.icon()
    }
    fn default_model(&self, cx: &App) -> Option<LanguageModel> {
        self.inner.default_model(cx).map(|m| self.label_model(m))
    }
    fn default_fast_model(&self, cx: &App) -> Option<LanguageModel> {
        self.inner
            .default_fast_model(cx)
            .map(|m| self.label_model(m))
    }
    fn provided_models(&self, cx: &App) -> Vec<LanguageModel> {
        self.inner
            .provided_models(cx)
            .into_iter()
            .map(|m| self.label_model(m))
            .collect()
    }
    fn recommended_models(&self, cx: &App) -> Vec<LanguageModel> {
        self.inner
            .recommended_models(cx)
            .into_iter()
            .map(|m| self.label_model(m))
            .collect()
    }
    fn is_authenticated(&self, cx: &App) -> bool {
        self.inner.is_authenticated(cx)
    }
    fn authenticate(&self, cx: &mut App) -> Task<Result<(), AuthenticateError>> {
        self.inner.authenticate(cx)
    }
    fn refresh_models(&self, cx: &mut App) {
        self.inner.refresh_models(cx)
    }
    fn supports_quota(&self, cx: &App) -> bool {
        self.inner.supports_quota(cx)
    }
    fn quota_fraction_left(&self, model: &LanguageModelId, cx: &mut App) -> Option<f32> {
        self.inner.quota_fraction_left(model, cx)
    }
    fn quota_view(&self, model: &LanguageModelId, cx: &mut App) -> Option<gpui::AnyView> {
        self.inner.quota_view(model, cx)
    }
    fn settings_view(&self, cx: &mut App) -> Option<ProviderSettingsView> {
        self.inner.settings_view(cx)
    }
    fn set_api_key(&self, key: Option<String>, cx: &mut App) -> Task<Result<()>> {
        self.inner.set_api_key(key, cx)
    }
    fn authentication_error_message(&self) -> SharedString {
        self.inner.authentication_error_message()
    }
    fn missing_credentials_error_message(&self) -> SharedString {
        self.inner.missing_credentials_error_message()
    }
    fn fast_mode_confirmation(&self, cx: &App) -> Option<FastModeConfirmation> {
        self.inner.fast_mode_confirmation(cx)
    }
}

impl<P: LanguageModelProvider> LanguageModelClient for Account<P> {
    fn stream_completion(
        &self,
        model: &LanguageModel,
        request: LanguageModelRequest,
        cx: &AsyncApp,
    ) -> BoxFuture<'static, Result<LanguageModelCompletionStream, LanguageModelCompletionError>>
    {
        self.inner.stream_completion(model, request, cx)
    }
    fn count_input_tokens(
        &self,
        model: &LanguageModel,
        request: LanguageModelRequest,
        cx: &AsyncApp,
    ) -> BoxFuture<'static, Result<Option<u64>, LanguageModelCompletionError>> {
        self.inner.count_input_tokens(model, request, cx)
    }
    fn compact(
        &self,
        model: &LanguageModel,
        request: LanguageModelRequest,
        cx: &AsyncApp,
    ) -> BoxFuture<'static, Result<CompactionResult, LanguageModelCompletionError>> {
        self.inner.compact(model, request, cx)
    }
    fn api_key(&self, model: &LanguageModel, cx: &App) -> Option<String> {
        self.inner.api_key(model, cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chatgpt_nickname_replaces_workspace_name() {
        let mut profile = Profile {
            service: "openai-subscribed".into(),
            nickname: "sky".into(),
            extra: Some(3),
        };
        assert_eq!(profile.display_name("ChatGPT (nguyen)"), "ChatGPT (sky)");
        profile.service = "openai".into();
        assert_eq!(profile.display_name("OpenAI"), "OpenAI · sky");
    }

    #[test]
    fn account_credentials_are_scoped_to_account_and_endpoint() {
        let endpoint = "https://example.test/v1";
        let first = credential_key(1, endpoint);
        assert_ne!(first, endpoint);
        assert_ne!(first, credential_key(2, endpoint));
        assert_ne!(first, credential_key(1, "https://other.test/v1"));
    }

    #[test]
    fn nickname_changes_preserve_account_identity() -> anyhow::Result<()> {
        let number = u64::MAX;
        let id = format!("{PREFIX}{number:016x}");
        let mut profiles = Profiles::new();
        let profile = profiles.entry(id.clone()).or_insert(Profile {
            service: "openai".into(),
            nickname: "Work".into(),
            extra: Some(number),
        });
        profile.nickname = "Office".into();
        let restored: Profiles = serde_json::from_str(&serde_json::to_string(&profiles)?)?;
        let account = restored.get(&id).context("missing account")?;
        assert_eq!(account.extra, Some(number));
        assert_eq!(account.nickname, "Office");
        assert_eq!(account.service, "openai");
        Ok(())
    }
}
