use std::time::{Duration, SystemTime};

use discord_sdk::{
    Discord, Subscriptions,
    activity::ActivityBuilder,
    wheel::{UserState, Wheel},
};
use gpui::{App, Global, Task, TaskExt as _, WindowHandle};
use gpui_tokio::Tokio;
use project::trusted_worktrees::TrustedWorktrees;
use settings::{Settings, SettingsStore};
use tokio::{
    sync::{oneshot, watch},
    time::{Instant, sleep_until, timeout},
};
use workspace::{MultiWorkspace, Workspace};

const APPLICATION_ID: i64 = 1_585_570_153_901_588_606;
const UPDATE_INTERVAL: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, settings::RegisterSetting)]
struct DiscordPresenceEnabled(bool);

impl Settings for DiscordPresenceEnabled {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        Self(content.discord_rich_presence.unwrap_or(false))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Presence {
    project: Option<String>,
    file: Option<String>,
}

fn public_name(value: &str) -> Option<String> {
    let name = value.trim();
    if name.is_empty()
        || name.starts_with('.')
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
    {
        return None;
    }
    Some(name[..name.floor_char_boundary(110)].to_owned())
}

impl Presence {
    fn for_workspace(workspace: &Workspace, cx: &App) -> Self {
        let project = workspace.project().read(cx);
        if !project.is_local()
            || TrustedWorktrees::has_restricted_worktrees(&project.worktree_store(), cx)
        {
            return Self::default();
        }

        let active = workspace
            .active_item(cx)
            .and_then(|item| item.project_path(cx));
        let worktree = match &active {
            Some(path) => project.worktree_for_id(path.worktree_id, cx),
            None => project.visible_worktrees(cx).next(),
        };
        let Some(worktree) = worktree else {
            return Self::default();
        };
        let worktree = worktree.read(cx);
        if !worktree.is_visible() || worktree.is_single_file() {
            return Self::default();
        }
        let Some(project_name) = public_name(worktree.root_name_str()) else {
            return Self::default();
        };

        let file = active
            .as_ref()
            .and_then(|path| project.entry_for_path(path, cx))
            .filter(|entry| {
                !entry.is_private && !entry.is_hidden && !entry.is_external && !entry.is_ignored
            })
            .and_then(|entry| entry.path.file_name())
            .and_then(public_name);
        Self {
            project: Some(project_name),
            file,
        }
    }

    fn activity(&self, started: SystemTime) -> ActivityBuilder {
        let details = self
            .project
            .as_ref()
            .map(|name| format!("Project · {name}"))
            .unwrap_or_else(|| "DeepSeek Focus".into());
        let state = self
            .file
            .as_ref()
            .map(|name| format!("Viewing {name}"))
            .unwrap_or_else(|| "Agent workspace".into());
        ActivityBuilder::new()
            .details(details)
            .state(state)
            .start_timestamp(started)
    }
}

struct PresenceSession {
    sampler: Task<()>,
    shutdown: oneshot::Sender<()>,
    worker: Task<anyhow::Result<()>>,
}

impl Global for PresenceSession {}

impl PresenceSession {
    fn stop(self) -> Task<anyhow::Result<()>> {
        // GPUI may not poll the cancelled sampler again before the quit deadline.
        drop(self.shutdown);
        drop(self.sampler);
        self.worker
    }
}

pub fn init(cx: &mut App) {
    if std::env::var_os("DEEPSEEK_DISABLE_DISCORD").is_some() {
        return;
    }
    apply_settings(cx);
    cx.observe_global::<SettingsStore>(apply_settings).detach();
    cx.on_app_quit(|cx| {
        let worker = cx
            .has_global::<PresenceSession>()
            .then(|| cx.remove_global::<PresenceSession>().stop());
        async move {
            if let Some(worker) = worker
                && let Err(error) = worker.await
            {
                log::warn!("Discord presence stopped: {error}");
            }
        }
    })
    .detach();
}

fn apply_settings(cx: &mut App) {
    let enabled = DiscordPresenceEnabled::get_global(cx).0;
    if enabled == cx.has_global::<PresenceSession>() {
        return;
    }
    if !enabled {
        cx.remove_global::<PresenceSession>()
            .stop()
            .detach_and_log_err(cx);
        return;
    }
    let (sender, receiver) = watch::channel(None);
    let (shutdown, stopped) = oneshot::channel();
    let worker = Tokio::spawn_result(cx, publish(receiver, stopped));
    let sampler = cx.spawn(async move |cx| {
        let mut last_window: Option<WindowHandle<MultiWorkspace>> = None;
        while !sender.is_closed() {
            let presence = cx.update(|cx| {
                if let Some(active) = cx.active_window().and_then(|window| window.downcast()) {
                    last_window = Some(active);
                }
                let window = last_window.as_ref()?.read(cx).ok()?;
                Some(Presence::for_workspace(window.workspace().read(cx), cx))
            });
            sender.send_if_modified(|previous| {
                if *previous == presence {
                    return false;
                }
                *previous = presence;
                true
            });
            cx.background_executor().timer(Duration::from_secs(1)).await;
        }
    });
    cx.set_global(PresenceSession {
        sampler,
        shutdown,
        worker,
    });
}

async fn publish(
    mut desired: watch::Receiver<Option<Presence>>,
    mut stopped: oneshot::Receiver<()>,
) -> anyhow::Result<()> {
    let started = SystemTime::now();
    tokio::select! {
        biased;
        _ = &mut stopped => return Ok(()),
        ready = desired.wait_for(Option::is_some) => {
            if ready.is_err() {
                return Ok(());
            }
        }
    }
    let (wheel, handler) = Wheel::new(Box::new(|error| log::debug!("Discord RPC: {error}")));
    let mut connection = wheel.user().0;
    let client = Discord::new(APPLICATION_ID, Subscriptions::empty(), Box::new(handler))?;
    let mut published = None;
    let mut retrying = false;
    let mut next_update = Instant::now();
    loop {
        let connected = matches!(*connection.borrow(), UserState::Connected(_));
        let current = desired.borrow_and_update().clone();
        // Discord may have applied a timed-out update even when we never saw its reply.
        let pending = connected && (retrying || current != published);
        let deadline = if current.is_none() && !retrying {
            Instant::now()
        } else {
            next_update
        };
        tokio::select! {
            biased;
            _ = &mut stopped => break,
            changed = desired.changed() => {
                if changed.is_err() {
                    break;
                }
            }
            changed = connection.changed() => {
                changed?;
                published = None;
                retrying = false;
            }
            _ = sleep_until(deadline), if pending => {
                let request = async {
                    match &current {
                        Some(presence) => client.update_activity(presence.activity(started)).await,
                        None => client.clear_activity().await,
                    }
                };
                let result = tokio::select! {
                    _ = &mut stopped => {
                        retrying = true;
                        break;
                    }
                    result = timeout(Duration::from_secs(2), request) => result,
                };
                next_update = Instant::now() + UPDATE_INTERVAL;
                retrying = !matches!(result, Ok(Ok(_)));
                match result {
                    Ok(Ok(_)) => published = current,
                    Ok(Err(error)) => log::debug!("Discord rejected the activity: {error}"),
                    Err(_) => log::debug!("Discord did not acknowledge the activity"),
                }
            }
        }
    }
    // Leave room for GPUI's other quit handlers inside its 200 ms budget.
    let budget = Duration::from_millis(50);
    if matches!(*connection.borrow(), UserState::Connected(_)) && (published.is_some() || retrying)
    {
        match timeout(budget, client.clear_activity()).await {
            Ok(Ok(_)) => {}
            Ok(Err(error)) => log::debug!("Discord rejected the final clear: {error}"),
            Err(_) => log::debug!("Discord did not acknowledge the final clear"),
        }
    }
    timeout(budget, client.disconnect()).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use discord_sdk::activity::ActivityArgs;
    use project::Project;
    use std::time::UNIX_EPOCH;
    use util::path;

    #[gpui::test]
    async fn active_editor_shares_only_the_basename(cx: &mut gpui::TestAppContext) {
        agent_ui::test_support::init_test(cx);
        let filesystem = fs::FakeFs::new(cx.executor());
        filesystem
            .insert_tree(
                path!("/FocusDemo"),
                serde_json::json!({"src": {"main.rs": ""}, ".env": ""}),
            )
            .await;
        let project = Project::test(filesystem, [path!("/FocusDemo").as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        for (path, file) in [
            (path!("/FocusDemo/src/main.rs"), Some("main.rs")),
            (path!("/FocusDemo/.env"), None),
        ] {
            workspace
                .update_in(cx, |workspace, window, cx| {
                    workspace.open_abs_path(
                        path.into(),
                        workspace::OpenOptions::default(),
                        window,
                        cx,
                    )
                })
                .await
                .expect("open the test file");
            let presence = workspace.read_with(cx, Presence::for_workspace);
            assert_eq!(presence.project.as_deref(), Some("FocusDemo"));
            assert_eq!(presence.file.as_deref(), file);
        }
    }

    #[gpui::test]
    async fn restricted_workspace_never_shares_names(cx: &mut gpui::TestAppContext) {
        agent_ui::test_support::init_test(cx);
        cx.update(|cx| project::trusted_worktrees::init(Default::default(), cx));
        let filesystem = fs::FakeFs::new(cx.executor());
        filesystem
            .insert_tree(path!("/Restricted"), serde_json::json!({}))
            .await;
        let project =
            Project::test_with_worktree_trust(filesystem, [path!("/Restricted").as_ref()], cx)
                .await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        assert_eq!(
            workspace.read_with(cx, Presence::for_workspace),
            Presence::default()
        );
    }

    #[test]
    fn filters_paths_and_private_names() {
        for name in [
            r"C:\Users\admin\app.rs",
            "../app.rs",
            ".env",
            "  ",
            "line\nbreak",
        ] {
            assert_eq!(public_name(name), None);
        }
        assert_eq!(public_name("lib.rs").as_deref(), Some("lib.rs"));
        assert!(public_name(&"界".repeat(100)).is_some_and(|name| name.len() <= 110));
    }

    #[test]
    fn workspace_activity_keeps_the_same_start_time() -> anyhow::Result<()> {
        let started = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let presence = Presence {
            project: public_name("FocusDemo"),
            file: public_name("main.rs"),
        };
        let first = serde_json::to_value(ActivityArgs::from(presence.activity(started)))?;
        let idle = serde_json::to_value(ActivityArgs::from(Presence::default().activity(started)))?;
        assert_eq!(first["activity"]["details"], "Project · FocusDemo");
        assert_eq!(first["activity"]["state"], "Viewing main.rs");
        assert_eq!(idle["activity"]["state"], "Agent workspace");
        assert!(first["activity"]["timestamps"]["start"].is_number());
        assert_eq!(
            first["activity"]["timestamps"],
            idle["activity"]["timestamps"]
        );
        Ok(())
    }

    #[tokio::test]
    async fn shutdown_does_not_wait_for_the_foreground_sampler() -> anyhow::Result<()> {
        let (sender, receiver) = watch::channel(None);
        let (shutdown, stopped) = oneshot::channel();
        let worker = tokio::spawn(publish(receiver, stopped));
        tokio::task::yield_now().await;
        drop(shutdown);
        timeout(Duration::from_millis(150), worker).await???;
        assert!(sender.is_closed());
        Ok(())
    }

    #[tokio::test]
    #[ignore = "Set DISCORD_INSTANCE_ID to a unique focus-test-... pipe name"]
    async fn isolated_discord_ipc() -> anyhow::Result<()> {
        use serde_json::{Value, json};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};

        async fn receive(pipe: &mut NamedPipeServer, opcode: u32) -> anyhow::Result<Value> {
            assert_eq!(pipe.read_u32_le().await?, opcode);
            let length = pipe.read_u32_le().await?;
            anyhow::ensure!(length < 65536);
            let mut bytes = vec![0; length as usize];
            pipe.read_exact(&mut bytes).await?;
            Ok(serde_json::from_slice(&bytes)?)
        }

        async fn reply(pipe: &mut NamedPipeServer, message: Value) -> anyhow::Result<()> {
            let bytes = serde_json::to_vec(&message)?;
            pipe.write_u32_le(1).await?;
            pipe.write_u32_le(u32::try_from(bytes.len())?).await?;
            pipe.write_all(&bytes).await?;
            Ok(())
        }

        async fn handshake(pipe: &mut NamedPipeServer) -> anyhow::Result<()> {
            pipe.connect().await?;
            let hello = receive(pipe, 0).await?;
            assert_eq!(hello["client_id"], "1585570153901588606");
            reply(pipe, json!({
                "cmd": "DISPATCH", "evt": "READY", "nonce": null,
                "data": {"v":1,"config":{"cdn_host":"localhost","api_endpoint":"localhost","environment":"production"},
                    "user":{"id":"1234","username":"tester","discriminator":"0","avatar":null,"bot":false}}
            })).await
        }

        let instance = std::env::var("DISCORD_INSTANCE_ID")?;
        anyhow::ensure!(instance.starts_with("focus-test-") && !instance.contains(['/', '\\']));
        let address = format!(r"\\.\pipe\discord-ipc-{instance}");
        let mut pipe = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&address)?;
        let (sender, receiver) = watch::channel(None);
        let (_shutdown, stopped) = oneshot::channel();
        let worker = tokio::spawn(publish(receiver, stopped));
        timeout(Duration::from_secs(25), async {
            assert!(timeout(Duration::from_millis(150), pipe.connect()).await.is_err());
            sender.send(Some(Presence {
                project: public_name("FocusDemo"),
                file: public_name("main.rs"),
            }))?;
            handshake(&mut pipe).await?;
            let mut timestamp = None;
            for name in ["main.rs", "lib.rs"] {
                let frame = receive(&mut pipe, 1).await?;
                assert_eq!(frame["cmd"], "SET_ACTIVITY");
                let activity = &frame["args"]["activity"];
                assert_eq!(activity["details"], "Project · FocusDemo");
                assert_eq!(activity["state"], format!("Viewing {name}"));
                let start = &activity["timestamps"]["start"];
                assert_eq!(timestamp.get_or_insert_with(|| start.clone()), start);
                reply(&mut pipe, json!({"cmd":"SET_ACTIVITY","data":null,"nonce":frame["nonce"]})).await?;
                if name == "main.rs" {
                    for file in ["temporary.rs", "lib.rs"] {
                        sender.send(Some(Presence { project: public_name("FocusDemo"), file: public_name(file) }))?;
                    }
                }
            }
            // A restarted Discord owns a new pipe, without pending reads from the old connection.
            let replacement = ServerOptions::new().create(&address)?;
            drop(pipe);
            let mut pipe = replacement;
            handshake(&mut pipe).await?;
            let restored = receive(&mut pipe, 1).await?;
            assert_eq!(restored["args"]["activity"]["state"], "Viewing lib.rs");
            assert_eq!(Some(&restored["args"]["activity"]["timestamps"]["start"]), timestamp.as_ref());
            reply(&mut pipe, json!({"cmd":"SET_ACTIVITY","data":null,"nonce":restored["nonce"]})).await?;
            sender.send(None)?;
            let clear = receive(&mut pipe, 1).await?;
            assert_eq!(clear["cmd"], "SET_ACTIVITY");
            assert!(clear["args"]["activity"].is_null());
            let failed_at = Instant::now();
            reply(&mut pipe, json!({
                "cmd":"SET_ACTIVITY","evt":"ERROR","data":{"code":4000,"message":"Retry later"},"nonce":clear["nonce"]
            })).await?;
            let retry = receive(&mut pipe, 1).await?;
            assert!(failed_at.elapsed() >= UPDATE_INTERVAL);
            assert!(retry["args"]["activity"].is_null());
            reply(&mut pipe, json!({"cmd":"SET_ACTIVITY","data":null,"nonce":retry["nonce"]})).await?;
            drop(sender);
            worker.await?
        }).await?
    }
}
