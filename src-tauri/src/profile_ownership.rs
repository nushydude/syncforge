use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use tauri::{Manager, Runtime};

const GUARD_NAME: &str = ".syncforge-profile.lock";

// Tauri may drop managed state while detached workers are still finishing. Static
// values are not dropped during normal process shutdown, so the OS closes this
// handle only when the process exits.
static PROCESS_GUARD: OnceLock<File> = OnceLock::new();

pub(crate) struct AdmittedProfile(pub PathBuf);

#[derive(Debug, thiserror::Error)]
pub(crate) enum AdmissionFailure {
    #[error("profile is already owned")]
    Busy,
    #[error("profile {stage} failed ({kind:?})")]
    Io { stage: &'static str, kind: io::ErrorKind },
}

fn io_failure(stage: &'static str, error: io::Error) -> AdmissionFailure {
    AdmissionFailure::Io { stage, kind: error.kind() }
}

fn acquire(data_dir: &Path) -> Result<File, AdmissionFailure> {
    fs::create_dir_all(data_dir).map_err(|e| io_failure("directory creation", e))?;
    let path = data_dir.join(GUARD_NAME);
    // Reject an existing symlink before opening. On Windows OPEN_REPARSE_POINT
    // also ensures a replacement cannot redirect the open between these calls.
    match fs::symlink_metadata(&path) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
            return Err(io_failure("guard identity", io::ErrorKind::InvalidData.into()));
        }
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(io_failure("guard inspection", e)),
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(&path).map_err(|e| io_failure("guard open", e))?;
    let metadata = file.metadata().map_err(|e| io_failure("guard inspection", e))?;
    if !metadata.is_file() {
        return Err(io_failure("guard identity", io::ErrorKind::InvalidData.into()));
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io_failure("guard identity", io::ErrorKind::InvalidData.into()));
        }
    }
    // Briefly retry on WouldBlock so a relaunched instance (e.g. after auto-update)
    // does not lose the race while the exiting parent process releases its handle.
    const RETRY_ATTEMPTS: usize = 24;
    const RETRY_DELAY: std::time::Duration = std::time::Duration::from_millis(50);
    for attempt in 0..=RETRY_ATTEMPTS {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            Err(TryLockError::WouldBlock) if attempt < RETRY_ATTEMPTS => {
                std::thread::sleep(RETRY_DELAY);
            }
            Err(TryLockError::WouldBlock) => return Err(AdmissionFailure::Busy),
            Err(TryLockError::Error(e)) => return Err(io_failure("guard lock", e)),
        }
    }
    Err(AdmissionFailure::Busy)
}

fn admit<T>(data_dir: &Path, bootstrap: impl FnOnce(File) -> T) -> Result<T, AdmissionFailure> {
    let guard = acquire(data_dir)?;
    Ok(bootstrap(guard))
}

pub(crate) fn plugin<R: Runtime>(
    failure: Arc<Mutex<Option<AdmissionFailure>>>,
) -> tauri::plugin::TauriPlugin<R> {
    tauri::plugin::Builder::new("profile-ownership")
        .setup(move |app, _| {
            let admitted = (|| {
                let data_dir = app.path().app_data_dir().map_err(|_| AdmissionFailure::Io {
                    stage: "directory resolution",
                    kind: io::ErrorKind::Other,
                })?;
                admit(&data_dir, |guard| {
                    PROCESS_GUARD.set(guard).map_err(|_| AdmissionFailure::Io {
                        stage: "guard retention",
                        kind: io::ErrorKind::AlreadyExists,
                    })?;
                    app.manage(AdmittedProfile(data_dir.clone()));
                    Ok::<(), AdmissionFailure>(())
                })??;
                Ok::<(), AdmissionFailure>(())
            })();
            if let Err(error) = admitted {
                *failure.lock().expect("admission failure lock") = Some(error);
                return Err("profile admission failed".into());
            }
            Ok(())
        })
        .build()
}

pub(crate) fn report_failure(failure: &AdmissionFailure, development: bool) {
    eprintln!("SyncForge startup: {failure}");
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_OK};
        let title = if development { "SyncForge (Development)" } else { "SyncForge" };
        let message = match failure {
            AdmissionFailure::Busy => "SyncForge is already running or starting.\nIf its window is hidden, choose Show SyncForge from the system tray in the Windows session where it's running.",
            AdmissionFailure::Io { .. } => "SyncForge couldn’t start. Check that the app data folder is available and that you have access, then try again.",
        };
        let title: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        let message: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
        unsafe {
            MessageBoxW(std::ptr::null_mut(), message.as_ptr(), title.as_ptr(), MB_OK);
        }
    }
    #[cfg(not(windows))]
    let _ = development;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        process::{Child, Command, Stdio},
        thread,
        time::{Duration, Instant},
    };
    use tempfile::TempDir;

    // The test harness starts this exact test in a separate process. Its marker
    // represents the first bootstrap action, which only follows acquisition.
    #[test]
    fn fixture_process() {
        let Some(dir) = std::env::var_os("SYNCFORGE_TEST_PROFILE") else { return };
        let result = admit(Path::new(&dir), |guard| {
            fs::write(std::env::var_os("SYNCFORGE_TEST_BOOTSTRAP").unwrap(), b"entered").unwrap();
            fs::write(std::env::var_os("SYNCFORGE_TEST_RESULT").unwrap(), b"admitted").unwrap();
            if std::env::var_os("SYNCFORGE_TEST_HOLD").is_some() {
                use std::io::Read;
                let _ = std::io::stdin().read(&mut [0]);
            }
            drop(guard);
        });
        let status = match result {
            Ok(()) => return,
            Err(AdmissionFailure::Busy) => b"busy".as_slice(),
            Err(_) => b"error".as_slice(),
        };
        fs::write(std::env::var_os("SYNCFORGE_TEST_RESULT").unwrap(), status).unwrap();
    }

    fn spawn_fixture(profile: &Path, result: &Path, bootstrap: &Path, hold: bool) -> Child {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.args(["--exact", "profile_ownership::tests::fixture_process", "--nocapture"])
            .env("SYNCFORGE_TEST_PROFILE", profile)
            .env("SYNCFORGE_TEST_RESULT", result)
            .env("SYNCFORGE_TEST_BOOTSTRAP", bootstrap)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if hold {
            cmd.env("SYNCFORGE_TEST_HOLD", "1");
        }
        cmd.spawn().unwrap()
    }

    fn wait_result(path: &Path, child: &mut Child) -> String {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Ok(value) = fs::read_to_string(path) {
                if matches!(value.as_str(), "admitted" | "busy" | "error") {
                    return value;
                }
            }
            if let Some(status) = child.try_wait().unwrap() {
                let result = fs::read_to_string(path);
                if let Ok(value) = &result {
                    if matches!(value.as_str(), "admitted" | "busy" | "error") {
                        return value.clone();
                    }
                }
                panic!("fixture exited with {status} and absent or invalid result: {result:?}");
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("fixture timed out");
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    fn wait_success(child: &mut Child) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success());
                return;
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("fixture did not exit");
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn subprocess_contention_separation_and_abrupt_exit() {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path();
        let profile = root.join("profile");
        let mut owner =
            spawn_fixture(&profile, &root.join("owner-result"), &root.join("owner-start"), true);
        assert_eq!(wait_result(&root.join("owner-result"), &mut owner), "admitted");

        let mut contender =
            spawn_fixture(&profile, &root.join("busy-result"), &root.join("busy-start"), false);
        assert_eq!(wait_result(&root.join("busy-result"), &mut contender), "busy");
        wait_success(&mut contender);
        assert!(!root.join("busy-start").exists());

        let mut other = spawn_fixture(
            &root.join("other"),
            &root.join("other-result"),
            &root.join("other-start"),
            false,
        );
        assert_eq!(wait_result(&root.join("other-result"), &mut other), "admitted");
        wait_success(&mut other);
        owner.kill().unwrap();
        owner.wait().unwrap();

        let mut retry =
            spawn_fixture(&profile, &root.join("retry-result"), &root.join("retry-start"), false);
        assert_eq!(wait_result(&root.join("retry-result"), &mut retry), "admitted");
        wait_success(&mut retry);
        assert!(root.join("retry-start").exists());
    }

    #[test]
    fn guard_is_not_truncated_and_invalid_guard_is_rejected() {
        let tmp = TempDir::new().unwrap();
        let guard_path = tmp.path().join(GUARD_NAME);
        fs::write(&guard_path, b"existing").unwrap();
        let guard = acquire(tmp.path()).unwrap();
        drop(guard);
        assert_eq!(fs::read(&guard_path).unwrap(), b"existing");
        fs::remove_file(&guard_path).unwrap();
        fs::create_dir(&guard_path).unwrap();
        assert!(matches!(
            acquire(tmp.path()),
            Err(AdmissionFailure::Io { stage: "guard identity", .. })
        ));
    }

    #[test]
    fn unavailable_profile_reports_io_and_can_be_retried() {
        let tmp = TempDir::new().unwrap();
        let profile = tmp.path().join("profile");
        fs::write(&profile, b"not a directory").unwrap();
        assert!(matches!(
            acquire(&profile),
            Err(AdmissionFailure::Io { stage: "directory creation", .. })
        ));
        fs::remove_file(&profile).unwrap();
        assert!(acquire(&profile).is_ok());
    }
}
