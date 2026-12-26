mod data;

use std::{
    sync::{Arc, Mutex, Weak},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, anyhow, ensure};
use futures::{AsyncReadExt as _, FutureExt as _, future::BoxFuture};
use gpui::{AnyView, App, AppContext, Context, Task, Window};
use http_client::{
    AsyncBody, HttpClient, HttpRequestExt as _, RedirectPolicy, Request, Response,
    http::HeaderValue,
};
use serde_json::Value;
use ui::prelude::*;
use url::Url;

use data::Line;
pub(super) use data::Service;

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone)]
struct Snapshot {
    lines: Vec<Line>,
    timestamp: u64,
}

impl Snapshot {
    fn new(lines: Vec<Line>) -> Result<Self> {
        ensure!(!lines.is_empty(), "No limits reported by this provider.");
        Ok(Self {
            lines,
            timestamp: now(),
        })
    }
}

async fn read(client: &dyn HttpClient, url: &str, key: &str) -> Result<Value> {
    let mut auth =
        HeaderValue::from_str(&format!("Bearer {}", key.trim())).context("Invalid API key.")?;
    auth.set_sensitive(true);
    let request = Request::builder()
        .uri(url)
        .header("Authorization", auth)
        .header("Accept", "application/json")
        .follow_redirects(RedirectPolicy::NoFollow)
        .timeout(Duration::from_secs(15))
        .body(AsyncBody::default())?;
    let response = client
        .send(request)
        .await
        .map_err(|_| anyhow!("Could not reach the provider."))?;
    ensure!(
        response.status().is_success(),
        "Usage unavailable (HTTP {}).",
        response.status().as_u16()
    );
    let mut bytes = Vec::new();
    response
        .into_body()
        .take(1024 * 1024)
        .read_to_end(&mut bytes)
        .await?;
    serde_json::from_slice(&bytes).context("Invalid usage response.")
}

pub(super) fn balance(
    service: Service,
    client: Arc<dyn HttpClient>,
    url: &'static str,
    key: &Arc<str>,
    cx: &mut App,
) -> gpui::Entity<QuotaPanel> {
    let key = Arc::downgrade(key);
    panel(
        "Spending & limits",
        None,
        move |_| {
            let key = key.upgrade();
            let client = client.clone();
            async move {
                let key = key.context("Reconnect your account.")?;
                let response = read(client.as_ref(), url, &key).await?;
                let mut lines = service.parse(&response);
                if matches!(service, Service::OpenRouter) {
                    // Standard keys can read their own budget without account billing access.
                    match read(
                        client.as_ref(),
                        "https://openrouter.ai/api/v1/credits",
                        &key,
                    )
                    .await
                    {
                        Ok(body) => lines.extend(data::account_balance(&body)),
                        Err(error) => {
                            log::debug!("OpenRouter balance unavailable: {error}");
                            lines.push(Line::new("Account balance", "Unavailable"));
                        }
                    }
                }
                Snapshot::new(lines)
            }
            .boxed_local()
        },
        cx,
    )
}

pub(super) fn dashboard(title: &'static str, url: &'static str, cx: &mut App) -> AnyView {
    cx.new(|_| Dashboard { title, url }).into()
}

struct Dashboard {
    title: &'static str,
    url: &'static str,
}

impl Render for Dashboard {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let url = self.url;
        v_flex()
            .p_2()
            .gap_2()
            .child(Label::new(self.title))
            .child(
                Label::new("Limits are managed on the provider's website.")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(
                Button::new("view-limits", "Open dashboard")
                    .style(ButtonStyle::Outlined)
                    .on_click(move |_, _, cx| cx.open_url(url)),
            )
    }
}

pub(super) fn chatgpt(
    state: gpui::Entity<openai_subscribed::State>,
    limits: Limits,
    cx: &mut App,
) -> gpui::Entity<QuotaPanel> {
    let panel = panel(
        "ChatGPT usage",
        Some("https://chatgpt.com/codex/settings/usage"),
        move |cx| {
            let request = state.update(cx, |state, cx| state.fetch_usage(cx));
            async move {
                let body = request.await?;
                Snapshot::new(data::chatgpt_usage(&body, now()))
            }
            .boxed_local()
        },
        cx,
    );
    panel.update(cx, |panel, _| panel.chat_limits = Some(limits));
    panel
}

pub(super) fn copilot(cx: &mut App) -> gpui::Entity<QuotaPanel> {
    panel(
        "GitHub Copilot",
        Some("https://github.com/settings/copilot"),
        |cx| {
            let request =
                copilot_chat::CopilotChat::global(cx).map(|chat| chat.read(cx).fetch_quota());
            async move {
                let body = request.context("Connect GitHub Copilot first.")?.await?;
                Snapshot::new(Service::Copilot.parse(&body))
            }
            .boxed_local()
        },
        cx,
    )
}

#[derive(Clone, Default)]
pub(super) struct Limits(Arc<Mutex<History>>);

#[derive(Default)]
struct History {
    session: Arc<()>,
    entries: Vec<Observation>,
}

struct Observation {
    model: String,
    key: Option<Weak<str>>,
    snapshot: Snapshot,
}

impl Limits {
    pub(super) fn track(
        &self,
        client: Arc<dyn HttpClient>,
        model: &str,
        key: Option<&Arc<str>>,
    ) -> Arc<dyn HttpClient> {
        Arc::new(ObservedClient {
            client,
            limits: self.clone(),
            model: model.into(),
            key: key.map(Arc::downgrade),
        })
    }

    pub(super) fn clear(&self) {
        if let Ok(mut history) = self.0.lock() {
            history.entries.clear();
            history.session = Arc::new(());
        }
    }

    fn with_snapshot<T>(
        &self,
        model: &str,
        key: Option<&Weak<str>>,
        read: impl FnOnce(&Snapshot) -> T,
    ) -> Option<T> {
        let history = self.0.lock().ok()?;
        history
            .entries
            .iter()
            .rev()
            .find(|entry| {
                (model.is_empty() || entry.model == model)
                    && match (&entry.key, key) {
                        (None, None) => true,
                        (Some(saved), Some(current)) => {
                            saved.strong_count() > 0 && saved.ptr_eq(current)
                        }
                        _ => false,
                    }
            })
            .map(|entry| read(&entry.snapshot))
    }

    pub(super) fn fraction_left(&self, model: &str, key: Option<&Arc<str>>) -> Option<f32> {
        self.with_snapshot(model, key.map(Arc::downgrade).as_ref(), |snapshot| {
            data::fraction_left(&snapshot.lines, now())
        })?
    }

    pub(super) fn view(&self, model: &str, key: Option<Arc<str>>, cx: &mut App) -> AnyView {
        self.view_with_dashboard(model, key, None, cx)
    }

    pub(super) fn view_with_dashboard(
        &self,
        model: &str,
        key: Option<Arc<str>>,
        dashboard: Option<&'static str>,
        cx: &mut App,
    ) -> AnyView {
        let limits = self.clone();
        let model = model.to_owned();
        let key = key.as_ref().map(Arc::downgrade);
        panel(
            "Last response limits",
            dashboard,
            move |_| {
                let result = limits
                    .with_snapshot(&model, key.as_ref(), Snapshot::clone)
                    .context("No limits reported yet. Check after a chat.");
                futures::future::ready(result).boxed_local()
            },
            cx,
        )
        .into()
    }
}

struct ObservedClient {
    client: Arc<dyn HttpClient>,
    limits: Limits,
    model: String,
    key: Option<Weak<str>>,
}

impl HttpClient for ObservedClient {
    fn user_agent(&self) -> Option<&HeaderValue> {
        self.client.user_agent()
    }
    fn proxy(&self) -> Option<&Url> {
        self.client.proxy()
    }

    fn send(&self, request: Request<AsyncBody>) -> BoxFuture<'static, Result<Response<AsyncBody>>> {
        if self.key.is_none() && !request.uri().path().ends_with("/responses") {
            return self.client.send(request);
        }
        let session = self
            .limits
            .0
            .lock()
            .ok()
            .map(|history| Arc::downgrade(&history.session));
        let pending = self.client.send(request);
        let limits = self.limits.clone();
        let model = self.model.clone();
        let key = self.key.clone();
        async move {
            let response = pending.await?;
            let lines = data::headers(|name| response.headers().get(name)?.to_str().ok(), now());
            if !lines.is_empty()
                && let Ok(mut history) = limits.0.lock()
                && session.and_then(|session| session.upgrade()).is_some()
            {
                let history = &mut history.entries;
                history.retain(|entry| entry.model != model);
                if history.len() >= 64 {
                    history.remove(0);
                }
                history.push(Observation {
                    model,
                    key,
                    snapshot: Snapshot {
                        lines,
                        timestamp: now(),
                    },
                });
            }
            Ok(response)
        }
        .boxed()
    }
}

type Loader = Box<dyn Fn(&mut App) -> futures::future::LocalBoxFuture<'static, Result<Snapshot>>>;

pub(super) struct QuotaPanel {
    chat_limits: Option<Limits>,
    requested_at: u64,
    title: &'static str,
    dashboard: Option<&'static str>,
    load: Loader,
    task: Option<Task<()>>,
    result: Option<Result<Snapshot>>,
}

fn panel(
    title: &'static str,
    dashboard: Option<&'static str>,
    load: impl Fn(&mut App) -> futures::future::LocalBoxFuture<'static, Result<Snapshot>> + 'static,
    cx: &mut App,
) -> gpui::Entity<QuotaPanel> {
    cx.new(|cx| {
        let mut view = QuotaPanel {
            chat_limits: None,
            requested_at: 0,
            title,
            dashboard,
            load: Box::new(load),
            task: None,
            result: None,
        };
        view.refresh(cx);
        view
    })
}

impl QuotaPanel {
    fn latest_chat(&self) -> Option<Snapshot> {
        let fetched = self.result.as_ref().and_then(|result| result.as_ref().ok());
        self.chat_limits
            .as_ref()?
            .with_snapshot("", None, |snapshot| {
                if fetched.is_none_or(|usage| usage.timestamp <= snapshot.timestamp)
                    && data::fraction_left(&snapshot.lines, now()).is_some()
                {
                    Some(snapshot.clone())
                } else {
                    None
                }
            })?
    }

    pub(super) fn fraction_left(panel: &gpui::Entity<Self>, cx: &mut App) -> Option<f32> {
        if now().saturating_sub(panel.read(cx).requested_at) >= 300 && panel.read(cx).task.is_none()
        {
            panel.update(cx, |panel, cx| panel.refresh(cx));
        }
        let view = panel.read(cx);
        let latest = view.latest_chat();
        let snapshot = latest
            .as_ref()
            .or_else(|| view.result.as_ref()?.as_ref().ok())?;
        data::fraction_left(&snapshot.lines, now())
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.requested_at = now();
        let request = (self.load)(cx);
        self.task = Some(cx.spawn(async move |this, cx| {
            let result = request.await;
            if let Err(error) = this.update(cx, |this, cx| {
                this.result = Some(result);
                this.task = None;
                cx.refresh_windows();
                cx.notify();
            }) {
                log::debug!("Closed quota panel: {error}");
            }
        }));
        cx.notify();
    }
}

impl Render for QuotaPanel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = v_flex().w(px(324.)).p_2().gap_2().child(
            h_flex()
                .justify_between()
                .child(Label::new(self.title))
                .child(
                    Button::new(
                        "refresh-limits",
                        if self.task.is_some() {
                            "Loading…"
                        } else {
                            "Refresh"
                        },
                    )
                    .label_size(LabelSize::Small)
                    .disabled(self.task.is_some())
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                ),
        );
        if let Some(url) = self.dashboard {
            body = body.child(
                Button::new("open-usage", "Open dashboard")
                    .label_size(LabelSize::Small)
                    .on_click(move |_, _, cx| cx.open_url(url)),
            );
        }
        let latest = self.latest_chat().map(Ok);
        let Some(result) = latest.as_ref().or(self.result.as_ref()) else {
            return body;
        };
        match result {
            Err(error) => body.child(
                Label::new(error.to_string())
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            ),
            Ok(snapshot) => {
                for line in &snapshot.lines {
                    let reset = line
                        .reset_at
                        .map(|at| {
                            let seconds = at.saturating_sub(now());
                            if seconds == 0 {
                                "Reset due · Check after next response".to_owned()
                            } else {
                                format!("Resets in {}", data::duration(seconds))
                            }
                        })
                        .or_else(|| line.reset.clone());
                    let color = match line.fraction_left {
                        Some(left) if left <= 0. => Color::Error,
                        Some(left) if left < 0.2 => Color::Warning,
                        _ => Color::Accent,
                    };
                    body = body.child(
                        v_flex()
                            .w_full()
                            .gap_1()
                            .child(
                                h_flex()
                                    .justify_between()
                                    .child(Label::new(line.label.clone()).size(LabelSize::Small))
                                    .child(
                                        Label::new(line.value.clone())
                                            .size(LabelSize::Small)
                                            .color(color),
                                    ),
                            )
                            .when_some(line.fraction_left, |this, left| {
                                this.child(
                                    div()
                                        .w_full()
                                        .h(px(4.))
                                        .rounded_full()
                                        .bg(cx.theme().colors().element_selected)
                                        .child(
                                            div()
                                                .h_full()
                                                .rounded_full()
                                                .w(gpui::relative(left))
                                                .bg(color.color(cx)),
                                        ),
                                )
                            })
                            .when_some(reset, |this, text| {
                                this.child(
                                    Label::new(text).size(LabelSize::XSmall).color(Color::Muted),
                                )
                            }),
                    );
                }
                let age = now().saturating_sub(snapshot.timestamp);
                body.child(
                    Label::new(format!("Updated {} ago", data::duration(age)))
                        .size(LabelSize::XSmall)
                        .color(Color::Muted),
                )
            }
        }
    }
}
