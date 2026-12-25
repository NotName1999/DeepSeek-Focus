use super::*;
use anyhow::ensure;
use auto_update_helper::{available_release, verify_setup};
use http_client::{AsyncBody, HttpRequestExt as _, RedirectPolicy, Request};

pub(super) fn installed() -> bool {
    !cfg!(debug_assertions)
        && env::current_exe()
            .ok()
            .and_then(|path| Some(path.parent()?.join("tools/focus-version.txt").is_file()))
            .unwrap_or(false)
}

impl AutoUpdater {
    pub fn restart_pending(&self) -> bool {
        self.staged_installer.is_some()
            && matches!(self.status, AutoUpdateStatus::Installing { .. })
    }

    pub fn postpone_restart(&mut self, cx: &mut Context<Self>) {
        if self.staged_installer.is_some()
            && let AutoUpdateStatus::Installing { version } = &self.status
        {
            self.status = AutoUpdateStatus::Updated {
                version: version.clone(),
            };
            cx.notify();
        }
    }
}

async fn fetch_small(
    client: &HttpClientWithUrl,
    request: http_client::Request<AsyncBody>,
    limit: u64,
) -> Result<Vec<u8>> {
    let mut response = client.send(request).await?;
    ensure!(
        response.status().is_success(),
        "Update service returned {}",
        response.status()
    );
    let mut body = Vec::new();
    response
        .body_mut()
        .take(limit + 1)
        .read_to_end(&mut body)
        .await?;
    ensure!(body.len() as u64 <= limit, "Update response is too large");
    Ok(body)
}

pub(super) async fn update(
    this: Entity<AutoUpdater>,
    mut current: Version,
    client: Arc<HttpClientWithUrl>,
    cx: &mut AsyncApp,
) -> Result<()> {
    current.build = semver::BuildMetadata::EMPTY;
    current.pre = semver::Prerelease::EMPTY;
    let policy = Request::builder()
        .uri(format!(
            "https://vncheater.com/api/ai/client-info?version={current}"
        ))
        .header("X-IDE-Version", current.to_string())
        .header("X-IDE-Client", "vncheater-ide")
        .header("Accept", "application/json")
        .timeout(Duration::from_secs(30))
        .body(AsyncBody::default())?;
    let body = fetch_small(&client, policy, 256 * 1024).await?;
    let release = match available_release(&body, &current) {
        Ok(release) => release,
        Err(error) => {
            this.update(cx, |updater, cx| {
                updater.status = AutoUpdateStatus::Errored {
                    error: Arc::new(error),
                };
                cx.notify();
            });
            return Ok(());
        }
    };
    let Some((version, url)) = release else {
        log::info!("DeepSeek Focus {current} is up to date");
        this.update(cx, |updater, cx| {
            updater.status = AutoUpdateStatus::Idle;
            if updater.update_check_type.is_manual() {
                cx.emit(AutoUpdateEvent::UpToDate);
            }
            cx.notify();
        });
        return Ok(());
    };
    this.update(cx, |updater, cx| {
        updater.status = AutoUpdateStatus::Downloading {
            version: version.clone(),
            progress: None,
        };
        cx.notify();
    });
    let signature = Request::builder()
        .uri(format!("{url}.sig"))
        .follow_redirects(RedirectPolicy::FollowAll)
        .timeout(Duration::from_secs(60))
        .body(AsyncBody::default())?;
    let signature = fetch_small(&client, signature, 64).await?;
    ensure!(
        signature.len() == 64,
        "Missing or incomplete update signature"
    );
    let executable = env::current_exe()?;
    let root = executable
        .parent()
        .context("No installation directory")?
        .to_owned();
    let updates = root.join("updates");
    fs::create_dir_all(&updates).await?;
    let directory = tempfile::Builder::new()
        .prefix("focus-")
        .tempdir_in(&updates)?;
    let setup = directory.path().join("Setup.exe");
    let mut progress_cx = cx.clone();
    download_release(
        &setup,
        ReleaseAsset {
            version: version.to_string(),
            url,
        },
        client,
        |fraction| {
            this.update(&mut progress_cx, |updater, cx| {
                if let AutoUpdateStatus::Downloading { progress, .. } = &mut updater.status {
                    *progress = fraction;
                    cx.notify();
                }
            })
        },
    )
    .await?;
    this.update(cx, |updater, cx| {
        updater.status = AutoUpdateStatus::Installing {
            version: version.clone(),
        };
        cx.notify();
    });
    let directory = cx
        .background_spawn({
            let version = version.clone();
            async move {
                verify_setup(&setup, &version, &signature)?;
                let staging = directory.path();
                std::fs::write(staging.join("Setup.exe.sig"), signature)?;
                std::fs::write(staging.join("version.txt"), version.to_string())?;
                // Setup replaces the helper too, so restart into a private copy outside tools.
                let helper = staging.join("auto_update_helper.exe");
                std::fs::copy(root.join("tools/auto_update_helper.exe"), &helper)?;
                anyhow::Ok(directory)
            }
        })
        .await?;
    this.update(cx, |updater, cx| {
        updater.staged_installer = Some(directory);
        if updater.update_check_type == UpdateCheckType::Automatic
            && !AutoUpdateSetting::get_global(cx).0
        {
            updater.postpone_restart(cx);
        }
        cx.notify();
    });
    cx.background_executor().timer(Duration::from_secs(6)).await;
    this.update(cx, |updater, cx| {
        if !updater.restart_pending() {
            return;
        }
        updater.status = AutoUpdateStatus::Updated { version };
        cx.notify();
        // Use the normal save/discard flow. A cancelled restart leaves the verified update ready.
        cx.defer(|cx| workspace::reload(cx));
    });
    Ok(())
}
