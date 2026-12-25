use auto_update::{AutoUpdater, release_notes_url};
use db::kvp::Dismissable;
use editor::{Editor, MultiBuffer};
use gpui::{
    App, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable, TaskExt, Window, actions,
    prelude::*,
};
use markdown_preview::markdown_preview_view::{MarkdownPreviewMode, MarkdownPreviewView};
use project::DisableAiSettings;
use release_channel::{AppVersion, ReleaseChannel};
use semver::Version;
use serde::Deserialize;
use settings::Settings as _;
use smol::io::AsyncReadExt;
use ui::{AnnouncementToast, DeltaIllustration, ListBulletItem, prelude::*};
use util::{ResultExt as _, maybe};
use workspace::{
    Workspace,
    notifications::{
        Notification, NotificationId, SuppressEvent, show_app_notification,
        simple_message_notification::MessageNotification,
    },
    workspace_error::{ErrorAction, ErrorSeverity, WorkspaceError},
};
use zed_actions::ShowUpdateNotification;

actions!(
    auto_update,
    [
        /// Opens the release notes for the current version in a new tab.
        ViewReleaseNotesLocally
    ]
);

pub fn init(cx: &mut App) {
    #[cfg(windows)]
    if let Some(updater) = AutoUpdater::get(cx) {
        UpdateProgress::observe(&updater, cx);
    }
    notify_if_app_was_updated(cx);
    cx.observe_new(|workspace: &mut Workspace, _window, cx| {
        workspace.register_action(|workspace, _: &ViewReleaseNotesLocally, window, cx| {
            view_release_notes_locally(workspace, window, cx);
        });

        if matches!(
            ReleaseChannel::global(cx),
            ReleaseChannel::Nightly | ReleaseChannel::Dev
        ) {
            workspace.register_action(|_workspace, _: &ShowUpdateNotification, _window, cx| {
                show_update_notification(cx);
            });
        }
    })
    .detach();
}

#[cfg(windows)]
struct UpdateProgress {
    focus_handle: FocusHandle,
    updater: Entity<AutoUpdater>,
}

#[cfg(windows)]
impl UpdateProgress {
    fn observe(updater: &Entity<AutoUpdater>, cx: &mut App) {
        use auto_update::AutoUpdateStatus;
        let mut shown = false;
        cx.observe(updater, move |updater, cx| {
            let visible = !matches!(
                updater.read(cx).status(),
                AutoUpdateStatus::Idle | AutoUpdateStatus::Checking
            );
            if shown == visible {
                return;
            }
            shown = visible;
            let id = NotificationId::unique::<Self>();
            if !visible {
                workspace::notifications::dismiss_app_notification(&id, cx);
                return;
            }
            show_app_notification(id, cx, move |cx| {
                cx.new(|cx: &mut Context<Self>| {
                    cx.observe(&updater, |_, _, cx| cx.notify()).detach();
                    Self {
                        focus_handle: cx.focus_handle(),
                        updater: updater.clone(),
                    }
                })
            });
        })
        .detach();
    }
}

#[cfg(windows)]
impl Focusable for UpdateProgress {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[cfg(windows)]
impl EventEmitter<DismissEvent> for UpdateProgress {}
#[cfg(windows)]
impl EventEmitter<SuppressEvent> for UpdateProgress {}
#[cfg(windows)]
impl Notification for UpdateProgress {}

#[cfg(windows)]
impl Render for UpdateProgress {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        use auto_update::{AutoUpdateStatus, UpdateCheckType};
        let updater = self.updater.read(cx);
        let status = updater.status();
        let pending = updater.restart_pending();
        let failed = matches!(status, AutoUpdateStatus::Errored { .. });
        let ready = status.is_updated();
        let (title, detail, progress) = match status {
            AutoUpdateStatus::Downloading { version, progress } => (
                format!("Downloading DeepSeek Focus {version}"),
                "Setup will open automatically after verification. You can keep working."
                    .to_owned(),
                progress,
            ),
            AutoUpdateStatus::Installing { version } if pending => (
                format!("DeepSeek Focus {version} is ready"),
                "Restarting shortly. Setup will show installation progress and reopen the app."
                    .to_owned(),
                None,
            ),
            AutoUpdateStatus::Installing { version } => (
                format!("Verifying DeepSeek Focus {version}"),
                "Checking the installer signature and preparing Setup…".to_owned(),
                None,
            ),
            AutoUpdateStatus::Updated { version } => (
                format!("Install DeepSeek Focus {version}"),
                "The download is verified. Restart to finish installing this update.".to_owned(),
                None,
            ),
            AutoUpdateStatus::Errored { error } => {
                ("Update failed".to_owned(), error.to_string(), None)
            }
            AutoUpdateStatus::Idle | AutoUpdateStatus::Checking => {
                return gpui::Empty.into_any_element();
            }
        };
        v_flex()
            .id("focus-update-progress")
            .occlude()
            .self_end()
            .w(rems_from_px(384_f32))
            .max_w((window.viewport_size().width - window.rem_size() * 1.5).max(px(0.)))
            .elevation_3(cx)
            .p_3()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Icon::new(if failed {
                            IconName::Warning
                        } else {
                            IconName::Download
                        })
                        .color(if failed {
                            Color::Error
                        } else {
                            Color::Accent
                        }),
                    )
                    .child(div().flex_1().child(Label::new(title)))
                    .when_some(progress, |row, fraction| {
                        row.child(
                            Label::new(format!("{:.0}%", (fraction * 100.).floor()))
                                .color(Color::Accent),
                        )
                    })
                    .when(failed || ready, |row| {
                        row.child(
                            IconButton::new("hide-update", IconName::Close)
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(DismissEvent))),
                        )
                    }),
            )
            .when_some(progress, |column, fraction| {
                column.child(ui::ProgressBar::new("setup-download", fraction, 1., cx))
            })
            .child(
                Label::new(detail)
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .when(pending, |column| {
                column.child(
                    Button::new("postpone-update", "Restart Later")
                        .full_width()
                        .style(ButtonStyle::OutlinedGhost)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.updater
                                .update(cx, |updater, cx| updater.postpone_restart(cx))
                        })),
                )
            })
            .when(failed || ready, |column| {
                column.child(
                    Button::new(
                        "resume-update",
                        if failed {
                            "Retry"
                        } else {
                            "Restart and Install"
                        },
                    )
                    .full_width()
                    .style(ButtonStyle::Tinted(ui::TintColor::Accent))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.updater
                            .update(cx, |updater, cx| updater.poll(UpdateCheckType::Manual, cx))
                    })),
                )
            })
            .into_any_element()
    }
}

#[derive(Deserialize)]
struct ReleaseNotesBody {
    title: String,
    release_notes: String,
}

fn notify_release_notes_failed_to_show(
    workspace: &mut Workspace,
    _window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let url = release_notes_url(cx);

    struct ReleaseNotesError {
        url: Option<String>,
    }

    impl WorkspaceError for ReleaseNotesError {
        fn primary_message(&self) -> SharedString {
            "Couldn't load release notes".into()
        }
        fn severity(&self) -> ErrorSeverity {
            ErrorSeverity::Error
        }
        fn primary_action(&self) -> ErrorAction {
            self.url
                .clone()
                .map(|url| ErrorAction::link("View in Browser", url))
                .unwrap_or_else(ErrorAction::dismiss)
        }
    }

    workspace.show_error(ReleaseNotesError { url }, cx);
}

fn view_release_notes_locally(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let release_channel = ReleaseChannel::global(cx);

    if matches!(
        release_channel,
        ReleaseChannel::Nightly | ReleaseChannel::Dev
    ) {
        if let Some(url) = release_notes_url(cx) {
            cx.open_url(&url);
        }
        return;
    }

    let version = AppVersion::global(cx).to_string();

    let client = client::Client::global(cx).http_client();
    let url = client.build_url(&format!(
        "/api/release_notes/v2/{}/{}",
        release_channel.dev_name(),
        version
    ));

    let markdown = workspace
        .app_state()
        .languages
        .language_for_name("Markdown");

    cx.spawn_in(window, async move |workspace, cx| {
        let markdown = markdown.await.log_err();
        let response = client.get(&url, Default::default(), true).await;
        let Some(mut response) = response.log_err() else {
            workspace
                .update_in(cx, notify_release_notes_failed_to_show)
                .log_err();
            return;
        };

        let mut body = Vec::new();
        response.body_mut().read_to_end(&mut body).await.ok();

        let body: serde_json::Result<ReleaseNotesBody> = serde_json::from_slice(body.as_slice());

        let res: Option<()> = maybe!(async {
            let body = body.ok()?;
            let project = workspace
                .read_with(cx, |workspace, _| workspace.project().clone())
                .ok()?;
            let (language_registry, buffer) = project.update(cx, |project, cx| {
                (
                    project.languages().clone(),
                    project.create_buffer(markdown, false, cx),
                )
            });
            let buffer = buffer.await.ok()?;
            buffer.update(cx, |buffer, cx| {
                buffer.edit([(0..0, body.release_notes)], None, cx)
            });

            let buffer = cx.new(|cx| MultiBuffer::singleton(buffer, cx).with_title(body.title));

            let ws_handle = workspace.clone();
            workspace
                .update_in(cx, |workspace, window, cx| {
                    let editor =
                        cx.new(|cx| Editor::for_multibuffer(buffer, Some(project), window, cx));
                    let markdown_preview: Entity<MarkdownPreviewView> = MarkdownPreviewView::new(
                        MarkdownPreviewMode::Default,
                        editor,
                        ws_handle,
                        language_registry,
                        window,
                        cx,
                    );
                    workspace.add_item_to_active_pane(
                        Box::new(markdown_preview),
                        None,
                        true,
                        window,
                        cx,
                    );
                    cx.notify();
                })
                .ok()
        })
        .await;
        if res.is_none() {
            workspace
                .update_in(cx, notify_release_notes_failed_to_show)
                .log_err();
        }
    })
    .detach();
}

#[derive(Clone)]
struct AnnouncementContent {
    heading: SharedString,
    description: SharedString,
    bullet_items: Vec<SharedString>,
    primary_action_label: SharedString,
    secondary_action_label: SharedString,
    primary_action_url: SharedString,
    secondary_action_url: SharedString,
}

struct DeltaAnnouncement;

impl Dismissable for DeltaAnnouncement {
    const KEY: &'static str = "delta_announcement_dismissed";
}

fn announcement_for_version(version: &Version, cx: &App) -> Option<AnnouncementContent> {
    let version_with_delta = Version::new(1, 22, 0);
    if *version < version_with_delta
        || DisableAiSettings::get_global(cx).disable_ai
        || DeltaAnnouncement::dismissed(cx)
    {
        return None;
    }

    Some(AnnouncementContent {
        heading: "Introducing Delta".into(),
        description:
            "Built on DeltaDB, so your threads and code stay in sync across machines and teammates."
                .into(),
        bullet_items: vec![
            "Made by the Zed team, with the same quality and performance".into(),
            "Work with teammates and agents in the same thread, live or later".into(),
            "Pick up your thread on the web or your phone, without committing or pushing".into(),
        ],
        primary_action_label: "Try Delta".into(),
        secondary_action_label: "Learn More".into(),
        primary_action_url: "https://delta.dev/".into(),
        secondary_action_url: "https://delta.dev/docs/getting-started".into(),
    })
}

struct AnnouncementToastNotification {
    focus_handle: FocusHandle,
    content: AnnouncementContent,
}

impl AnnouncementToastNotification {
    fn new(content: AnnouncementContent, cx: &mut App) -> Self {
        Self {
            focus_handle: cx.focus_handle(),
            content,
        }
    }

    fn dismiss(&mut self, cx: &mut Context<Self>) {
        cx.emit(DismissEvent);
        DeltaAnnouncement::set_dismissed(true, cx);
    }
}

impl Focusable for AnnouncementToastNotification {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<DismissEvent> for AnnouncementToastNotification {}
impl EventEmitter<SuppressEvent> for AnnouncementToastNotification {}
impl Notification for AnnouncementToastNotification {}

impl Render for AnnouncementToastNotification {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let toast = AnnouncementToast::new()
            .illustration(DeltaIllustration::new())
            .heading(self.content.heading.clone())
            .description(self.content.description.clone())
            .bullet_items(
                self.content
                    .bullet_items
                    .iter()
                    .map(|item| ListBulletItem::new(item.clone())),
            )
            .primary_action_label(self.content.primary_action_label.clone())
            .secondary_action_label(self.content.secondary_action_label.clone())
            .primary_on_click(cx.listener({
                let url = self.content.primary_action_url.clone();
                move |this, _, _window, cx| {
                    telemetry::event!("Delta Announcement Main Click");
                    cx.open_url(&url);
                    this.dismiss(cx);
                }
            }))
            .secondary_on_click(cx.listener({
                let url = self.content.secondary_action_url.clone();
                move |_, _, _window, cx| {
                    telemetry::event!("Delta Announcement Secondary Click");
                    cx.open_url(&url);
                }
            }))
            .dismiss_on_click(cx.listener(|this, _, _window, cx| {
                telemetry::event!("Delta Announcement Dismiss");
                this.dismiss(cx);
            }));

        div()
            .self_end()
            .flex_none()
            .w(rems_from_px(400_f32))
            .max_w((window.viewport_size().width - window.rem_size() * 1.5).max(px(0.)))
            .child(toast)
    }
}

struct UpdateNotification;

fn show_update_notification(cx: &mut App) {
    let Some(updater) = AutoUpdater::get(cx) else {
        return;
    };

    let mut version = updater.read(cx).current_version();
    version.pre = semver::Prerelease::EMPTY;
    version.build = semver::BuildMetadata::EMPTY;
    let app_name = ReleaseChannel::global(cx).display_name();

    if let Some(content) = announcement_for_version(&version, cx) {
        show_app_notification(
            NotificationId::unique::<UpdateNotification>(),
            cx,
            move |cx| cx.new(|cx| AnnouncementToastNotification::new(content.clone(), cx)),
        );
    } else {
        show_app_notification(
            NotificationId::unique::<UpdateNotification>(),
            cx,
            move |cx| {
                let workspace_handle = cx.entity().downgrade();
                cx.new(|cx| {
                    MessageNotification::new(format!("Updated to {app_name} {}", version), cx)
                        .primary_message("View Release Notes")
                        .primary_on_click(move |window, cx| {
                            if let Some(workspace) = workspace_handle.upgrade() {
                                workspace.update(cx, |workspace, cx| {
                                    crate::view_release_notes_locally(workspace, window, cx);
                                })
                            }
                            cx.emit(DismissEvent);
                        })
                        .show_suppress_button(false)
                })
            },
        );
    }
}

/// Shows a notification across all workspaces if an update was previously automatically installed
/// and this notification had not yet been shown.
pub fn notify_if_app_was_updated(cx: &mut App) {
    let Some(updater) = AutoUpdater::get(cx) else {
        return;
    };

    if let ReleaseChannel::Nightly = ReleaseChannel::global(cx) {
        return;
    }

    let should_show_notification = updater.read(cx).should_show_update_notification(cx);

    cx.spawn(async move |cx| {
        let should_show_notification = should_show_notification.await?;

        if should_show_notification {
            cx.update(|cx| {
                show_update_notification(cx);
                updater.update(cx, |updater, cx| {
                    updater
                        .set_should_show_update_notification(false, cx)
                        .detach_and_log_err(cx);
                });
            });
        }
        anyhow::Ok(())
    })
    .detach();
}
