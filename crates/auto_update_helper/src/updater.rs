use std::{
    ffi::OsString,
    fs, io,
    mem::DropGuard,
    os::windows::ffi::OsStrExt,
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result};
use windows::{
    Win32::{
        Foundation::ERROR_MORE_DATA,
        System::RestartManager::{
            CCH_RM_SESSION_KEY, RmEndSession, RmGetList, RmRegisterResources, RmShutdown,
            RmStartSession,
        },
    },
    core::{PCWSTR, PWSTR},
};

#[derive(Debug)]
pub(crate) enum Job {
    CreateDir(&'static str),
    CreateDirIfStaged(&'static str),
    Move(&'static str, &'static str),
    MoveIfExists(&'static str, &'static str),
}

pub(crate) const JOBS: &[Job] = &[
    Job::CreateDir("old"),
    Job::Move("DeepSeek.exe", r"old\DeepSeek.exe"),
    Job::CreateDir(r"old\bin"),
    Job::Move(r"bin\DeepSeek.exe", r"old\bin\DeepSeek.exe"),
    Job::Move(r"bin\deepseek", r"old\bin\deepseek"),
    // ConPTY prefers a legacy host next to conpty.dll over the architecture-specific one.
    Job::MoveIfExists("OpenConsole.exe", r"old\OpenConsole.exe"),
    Job::CreateDir(r"old\x64"),
    Job::CreateDir(r"old\arm64"),
    Job::MoveIfExists(r"x64\OpenConsole.exe", r"old\x64\OpenConsole.exe"),
    Job::MoveIfExists(r"arm64\OpenConsole.exe", r"old\arm64\OpenConsole.exe"),
    Job::Move("conpty.dll", r"old\conpty.dll"),
    Job::Move(r"install\DeepSeek.exe", "DeepSeek.exe"),
    Job::Move(r"install\bin\DeepSeek.exe", r"bin\DeepSeek.exe"),
    Job::Move(r"install\bin\deepseek", r"bin\deepseek"),
    Job::CreateDirIfStaged("x64"),
    Job::CreateDirIfStaged("arm64"),
    Job::MoveIfExists(r"install\x64\OpenConsole.exe", r"x64\OpenConsole.exe"),
    Job::MoveIfExists(r"install\arm64\OpenConsole.exe", r"arm64\OpenConsole.exe"),
    Job::Move(r"install\conpty.dll", "conpty.dll"),
];

impl Job {
    // Only roll back changes we made. Pre-existing directories must still be
    // there when the original console hosts are moved back into them.
    fn apply(&self, app_dir: &Path) -> io::Result<bool> {
        match self {
            Self::CreateDirIfStaged(name)
                if !app_dir.join("install").join(name).try_exists()? =>
            {
                return Ok(false);
            }
            Self::CreateDir(name) | Self::CreateDirIfStaged(name) => {
                let directory = app_dir.join(name);
                if directory.is_dir() {
                    return Ok(false);
                }
                fs::create_dir(directory)?;
            }
            Self::MoveIfExists(from, _) if !app_dir.join(from).try_exists()? => return Ok(false),
            Self::Move(from, to) | Self::MoveIfExists(from, to) => {
                fs::rename(app_dir.join(from), app_dir.join(to))?;
            }
        }
        Ok(true)
    }

    fn rollback(&self, app_dir: &Path) -> io::Result<()> {
        match self {
            Self::CreateDir(name) | Self::CreateDirIfStaged(name) => {
                fs::remove_dir(app_dir.join(name))
            }
            Self::Move(from, to) | Self::MoveIfExists(from, to) => {
                fs::rename(app_dir.join(to), app_dir.join(from))
            }
        }
    }

    fn apply_with_retry(&self, app_dir: &Path) -> io::Result<bool> {
        let start = Instant::now();
        loop {
            match self.apply(app_dir) {
                Err(error)
                    if error.kind() != io::ErrorKind::NotFound
                        && start.elapsed() < Duration::from_secs(3) =>
                {
                    log::warn!("{self:?} failed, retrying: {error}");
                    std::thread::sleep(Duration::from_millis(50));
                }
                result => return result,
            }
        }
    }
}

fn replace_files(app_dir: &Path, mut on_progress: impl FnMut()) -> Result<()> {
    let mut applied = Vec::new();
    for job in JOBS {
        log::info!("Applying {job:?}");
        match job.apply_with_retry(app_dir) {
            Ok(true) => applied.push(job),
            Ok(false) => {}
            Err(error) => {
                let mut rollback_failed = false;
                for previous in applied.into_iter().rev() {
                    if let Err(rollback_error) = previous.rollback(app_dir) {
                        log::error!("Failed to roll back {previous:?}: {rollback_error}");
                        rollback_failed = true;
                    }
                }
                let status = if rollback_failed {
                    "rollback incomplete"
                } else {
                    "no changes retained"
                };
                return Err(error).with_context(|| format!("Update failed at {job:?}, {status}"));
            }
        }
        on_progress();
    }

    // Only delete the backups once every replacement succeeded.
    for name in ["updates", "install", "old"] {
        let directory = app_dir.join(name);
        if let Err(error) = fs::remove_dir_all(&directory)
            && error.kind() != io::ErrorKind::NotFound
        {
            log::warn!("Failed to remove {}: {error}", directory.display());
        }
    }
    Ok(())
}

/// Attempts to use Windows Restart Manager to release file handles held by other processes
/// (e.g., Explorer.exe) on the files we need to move during the update.
///
/// This is a best-effort operation - if it fails, we'll still try the update and rely on
/// the retry logic.
fn release_file_handles(app_dir: &Path) -> Result<()> {
    let files_to_release = [
        app_dir.join("DeepSeek.exe"),
        app_dir.join("bin\\DeepSeek.exe"),
        app_dir.join("bin\\deepseek"),
        app_dir.join("conpty.dll"),
    ];

    log::info!("Attempting to release file handles using Restart Manager...");

    let mut session: u32 = 0;
    let mut session_key = [0u16; CCH_RM_SESSION_KEY as usize + 1];

    let err = unsafe {
        RmStartSession(
            &mut session,
            Some(0),
            PWSTR::from_raw(session_key.as_mut_ptr()),
        )
    };
    if err.is_err() {
        anyhow::bail!("RmStartSession failed: {err:?}");
    }

    let _session_guard = DropGuard::new(session, |session| {
        let error = unsafe { RmEndSession(session) };
        if error.is_err() {
            log::warn!("RmEndSession failed: {error:?}");
        }
    });

    let wide_paths: Vec<Vec<u16>> = files_to_release
        .iter()
        .filter(|path| path.exists())
        .map(|path| {
            path.as_os_str()
                .encode_wide()
                .chain(std::iter::once(0))
                .collect()
        })
        .collect();

    if wide_paths.is_empty() {
        return Ok(());
    }

    let pcwstr_paths: Vec<PCWSTR> = wide_paths
        .iter()
        .map(|path| PCWSTR::from_raw(path.as_ptr()))
        .collect();

    let err = unsafe { RmRegisterResources(session, Some(&pcwstr_paths), None, None) };
    if err.is_err() {
        anyhow::bail!("RmRegisterResources failed: {err:?}");
    }

    let mut needed: u32 = 0;
    let mut count: u32 = 0;
    let mut reboot_reasons: u32 = 0;
    let err = unsafe { RmGetList(session, &mut needed, &mut count, None, &mut reboot_reasons) };
    // We only need the count, so a nonempty list won't fit in the supplied buffer.
    if err.is_err() && err != ERROR_MORE_DATA {
        anyhow::bail!("RmGetList failed: {err:?}");
    }
    if needed == 0 {
        log::info!("No processes are holding handles to the files");
        return Ok(());
    }

    log::info!(
        "{} process(es) are holding handles to the files, requesting release...",
        needed
    );

    let err = unsafe { RmShutdown(session, 0, None) };
    if err.is_err() {
        anyhow::bail!("RmShutdown failed: {:?}", err);
    }

    log::info!("Successfully requested handle release");
    Ok(())
}

#[allow(clippy::disallowed_methods, reason = "doesn't run in the main binary")]
fn launch_command(app_dir: &Path, launch_arguments: &[OsString]) -> std::process::Command {
    let mut command = std::process::Command::new(app_dir.join("DeepSeek.exe"));
    command.args(launch_arguments);
    command
}

#[allow(
    clippy::disallowed_methods,
    reason = "the detached helper runs outside GPUI"
)]
pub(crate) fn run_focus_setup(
    app_dir: &Path,
    staging: &Path,
    launch: bool,
    arguments: &[OsString],
) -> Result<()> {
    use semver::Version;
    use std::os::windows::fs::OpenOptionsExt as _;

    let installed_path = app_dir.join("tools/focus-version.txt");
    let current = Version::parse(fs::read_to_string(&installed_path)?.trim())?;
    let next = Version::parse(fs::read_to_string(staging.join("version.txt"))?.trim())?;
    anyhow::ensure!(
        next.pre.is_empty() && next.build.is_empty() && next.cmp_precedence(&current).is_gt(),
        "A stable update newer than {current} is required"
    );
    let setup = staging.join("Setup.exe");
    // Keep the verified bytes read-only until Windows has finished running Setup.
    let guard = fs::File::options().read(true).share_mode(1).open(&setup)?;
    let signature = fs::read(staging.join("Setup.exe.sig"))?;
    auto_update_helper::verify_setup(&setup, &next, &signature)?;
    log::info!("Installing DeepSeek Focus {next} over {current}");
    let mut installer = std::process::Command::new(&setup);
    installer
        .current_dir(staging)
        .args([
            "/SP-",
            "/VERYSILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
            "/NOCLOSEAPPLICATIONS",
        ])
        .arg(format!("/DIR={}", app_dir.display()))
        .arg(format!("/LOG={}", staging.join("setup.log").display()));
    if !app_dir.join("unins000.exe").is_file() {
        installer.arg("/REGISTER=0");
    }
    let status = installer
        .status()
        .context("Could not run DeepSeek Focus Setup")?;
    drop(guard);
    anyhow::ensure!(
        status.success(),
        "Setup failed ({status}). See {}",
        staging.join("setup.log").display()
    );
    anyhow::ensure!(
        fs::read_to_string(installed_path)?.trim() == next.to_string(),
        "Setup did not install {next}"
    );
    if let Err(error) = fs::remove_file(&setup) {
        log::warn!("Could not remove the completed download: {error}");
    }
    if launch {
        launch_command(app_dir, arguments)
            .current_dir(app_dir)
            .spawn()
            .context("Failed to reopen DeepSeek Focus")?;
    }
    log::info!("Successfully installed DeepSeek Focus {next}");
    Ok(())
}

pub(crate) fn perform_update(
    app_dir: &Path,
    launch: bool,
    launch_arguments: &[OsString],
    on_progress: impl FnMut(),
) -> Result<()> {
    if let Err(e) = release_file_handles(app_dir) {
        log::warn!("Restart Manager failed (will continue anyway): {}", e);
    }

    replace_files(app_dir, on_progress)?;

    if launch {
        #[allow(clippy::disallowed_methods, reason = "doesn't run in the main binary")]
        let _child = launch_command(app_dir, launch_arguments)
            .spawn()
            .context("Failed to launch DeepSeek after update")?;
    }
    log::info!("Update completed successfully");
    Ok(())
}

#[cfg(test)]
mod test {
    use std::{ffi::OsString, fs, path::Path};

    use super::{JOBS, launch_command, replace_files};

    #[test]
    fn test_launch_command_preserves_arguments() {
        let arguments = vec![
            OsString::from("--user-data-dir"),
            OsString::from(r"C:\DeepSeek Data"),
        ];
        let command = launch_command(Path::new(r"C:\Program Files\DeepSeek"), &arguments);

        assert_eq!(
            command.get_program(),
            Path::new(r"C:\Program Files\DeepSeek\DeepSeek.exe").as_os_str()
        );
        assert_eq!(
            command.get_args().collect::<Vec<_>>(),
            arguments
                .iter()
                .map(OsString::as_os_str)
                .collect::<Vec<_>>()
        );
    }

    const REQUIRED: [&str; 4] = [
        "DeepSeek.exe",
        "bin/DeepSeek.exe",
        "bin/deepseek",
        "conpty.dll",
    ];

    fn write_installation(directory: &Path, version: &str, hosts: &[&str]) -> anyhow::Result<()> {
        fs::create_dir_all(directory.join("bin"))?;
        for file in REQUIRED {
            fs::write(directory.join(file), version)?;
        }
        for host in hosts {
            let folder = directory.join(host);
            fs::create_dir_all(&folder)?;
            fs::write(folder.join("OpenConsole.exe"), version)?;
        }
        Ok(())
    }

    #[test]
    fn applies_staged_files_and_cleans_up() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let app = directory.path();
        write_installation(app, "old", &["arm64"])?;
        fs::write(app.join("OpenConsole.exe"), "legacy")?;
        write_installation(&app.join("install"), "new", &["x64", "arm64"])?;
        fs::create_dir(app.join("updates"))?;

        let mut progress = 0;
        replace_files(app, || progress += 1)?;
        assert_eq!(progress, JOBS.len());
        assert!(!app.join("OpenConsole.exe").try_exists()?);
        for file in REQUIRED
            .into_iter()
            .chain(["x64/OpenConsole.exe", "arm64/OpenConsole.exe"])
        {
            assert_eq!(fs::read_to_string(app.join(file))?, "new");
        }
        for folder in ["old", "install", "updates"] {
            assert!(!app.join(folder).exists());
        }
        Ok(())
    }

    #[test]
    fn missing_executable_leaves_existing_backups_alone() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let app = directory.path();
        write_installation(&app.join("old"), "backup", &["arm64"])?;
        write_installation(&app.join("install"), "new", &["arm64"])?;

        assert!(replace_files(app, || {}).is_err());
        assert_eq!(fs::read_to_string(app.join("old/DeepSeek.exe"))?, "backup");
        assert_eq!(fs::read_to_string(app.join("install/DeepSeek.exe"))?, "new");
        Ok(())
    }

    #[test]
    fn late_failure_restores_existing_directories_and_staged_files() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let app = directory.path();
        let staged = app.join("install");
        write_installation(app, "old", &["x64", "arm64"])?;
        fs::write(app.join("OpenConsole.exe"), "legacy")?;
        write_installation(&staged, "new", &["arm64"])?;
        fs::write(app.join("x64/keep"), "untouched")?;
        fs::remove_file(staged.join("conpty.dll"))?;

        assert!(replace_files(app, || {}).is_err());
        assert_eq!(fs::read_to_string(app.join("OpenConsole.exe"))?, "legacy");
        for file in REQUIRED
            .into_iter()
            .chain(["x64/OpenConsole.exe", "arm64/OpenConsole.exe"])
        {
            assert_eq!(fs::read_to_string(app.join(file))?, "old");
        }
        assert_eq!(fs::read_to_string(app.join("x64/keep"))?, "untouched");
        for file in [
            "DeepSeek.exe",
            "bin/DeepSeek.exe",
            "bin/deepseek",
            "arm64/OpenConsole.exe",
        ] {
            assert_eq!(fs::read_to_string(staged.join(file))?, "new");
        }
        assert!(!app.join("old").exists());
        Ok(())
    }
}
