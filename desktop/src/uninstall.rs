use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use dbus::blocking::Connection;
use mprisence::{appimage, appmenu, autostart, service, web_bridge};

use crate::system;

const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const PORTAL_IFACE: &str = "org.freedesktop.portal.Trash";
const TRASH_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Closed,
    Failed {
        reasons: Vec<String>,
        nothing_deleted: bool,
    },
    TrashFailed {
        reason: String,
        path: PathBuf,
    },
}

impl Outcome {
    pub fn closes_app(&self) -> bool {
        matches!(self, Self::Closed)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct StepOutcome {
    removed: bool,
    keep_unit: bool,
    errors: Vec<String>,
}

impl StepOutcome {
    fn error(error: String) -> Self {
        Self {
            removed: false,
            keep_unit: false,
            errors: vec![error],
        }
    }
}

trait Operations {
    fn login_and_service(&mut self) -> StepOutcome;
    fn units(&mut self, keep_unit: bool) -> StepOutcome;
    fn tray(&mut self) -> StepOutcome;
    fn app_menu(&mut self) -> StepOutcome;
    fn browser(&mut self) -> StepOutcome;
    fn trash(&mut self, path: &Path) -> Result<(), String>;
}

pub fn run(conn: Option<&Connection>) -> Outcome {
    let Some(path) = appimage::path() else {
        return Outcome::Failed {
            reasons: vec!["not running from an AppImage".to_string()],
            nothing_deleted: true,
        };
    };
    run_with(&path, &mut SystemOperations { conn })
}

fn run_with(path: &Path, operations: &mut dyn Operations) -> Outcome {
    let login = operations.login_and_service();
    let units = operations.units(login.keep_unit);
    let steps = [
        login,
        units,
        operations.tray(),
        operations.app_menu(),
        operations.browser(),
    ];
    let mut reasons = Vec::new();
    let mut removed = false;
    for step in steps {
        removed |= step.removed;
        reasons.extend(step.errors);
    }
    if !reasons.is_empty() {
        return Outcome::Failed {
            reasons,
            nothing_deleted: !removed,
        };
    }
    match operations.trash(path) {
        Ok(()) => Outcome::Closed,
        Err(reason) => Outcome::TrashFailed {
            reason,
            path: path.to_path_buf(),
        },
    }
}

struct SystemOperations<'a> {
    conn: Option<&'a Connection>,
}

impl Operations for SystemOperations<'_> {
    fn login_and_service(&mut self) -> StepOutcome {
        let report = autostart::disable_managed_for_uninstall();
        let mut outcome = StepOutcome {
            removed: report.removed,
            keep_unit: report.keep_unit,
            errors: report.errors,
        };
        if let Err(error) = service::stop_for_uninstall() {
            outcome.errors.push(error);
        }
        outcome
    }

    fn units(&mut self, keep_unit: bool) -> StepOutcome {
        let report = autostart::remove_appimage_entries_for_uninstall(keep_unit);
        StepOutcome {
            removed: report.removed,
            keep_unit: false,
            errors: report.errors,
        }
    }

    fn tray(&mut self) -> StepOutcome {
        let mut outcome = StepOutcome::default();
        match system::remove_tray_entry_for_uninstall() {
            Ok(removed) => outcome.removed = removed,
            Err(error) => outcome.errors.push(error),
        }
        if let Err(error) = system::stop_tray_for_uninstall(self.conn) {
            outcome.errors.push(error);
        }
        outcome
    }

    fn app_menu(&mut self) -> StepOutcome {
        match appmenu::remove_if_managed() {
            Ok(removed) => StepOutcome {
                removed,
                ..Default::default()
            },
            Err(error) => StepOutcome::error(error),
        }
    }

    fn browser(&mut self) -> StepOutcome {
        let report = web_bridge::uninstall_appimage_blocking();
        StepOutcome {
            removed: !report.removed.is_empty() || report.wrapper_removed.is_some(),
            errors: report.errors,
            ..Default::default()
        }
    }

    fn trash(&mut self, path: &Path) -> Result<(), String> {
        trash_appimage(self.conn, path)
    }
}

fn trash_appimage(conn: Option<&Connection>, path: &Path) -> Result<(), String> {
    // The runtime resolves APPIMAGE before setting it, so this is the real
    // file, never a symlink to it.
    let file = fs::canonicalize(path)
        .map_err(|error| format!("could not resolve {}: {error}", path.display()))?;
    trash_file_with(&file, |file| trash_portal(conn, file), trash_gio)
}

fn trash_file_with(
    path: &Path,
    portal: impl FnOnce(&Path) -> Result<(), String>,
    gio: impl FnOnce(&Path) -> Result<(), String>,
) -> Result<(), String> {
    match portal(path) {
        Ok(()) => Ok(()),
        Err(portal_error) => match gio(path) {
            Ok(()) => Ok(()),
            Err(gio_error) => Err(format!("{portal_error}; {gio_error}")),
        },
    }
}

/// Opens the file for the trash portal. A running AppImage cannot be opened
/// for writing (ETXTBSY) and a read-only one refuses O_RDWR (EACCES), so
/// those fall back to an O_PATH descriptor, which the portal accepts from
/// host applications.
fn open_for_trash(path: &Path) -> Result<fs::File, String> {
    let error = match fs::OpenOptions::new().read(true).write(true).open(path) {
        Ok(file) => return Ok(file),
        Err(error) => error,
    };
    if !matches!(
        error.raw_os_error(),
        Some(libc::ETXTBSY) | Some(libc::EACCES)
    ) {
        return Err(format!(
            "could not open {} for the trash portal: {error}",
            path.display()
        ));
    }
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_CLOEXEC)
        .open(path)
        .map_err(|fallback| {
            format!(
                "could not open {} for the trash portal: {error} (O_PATH: {fallback})",
                path.display()
            )
        })
}

fn trash_portal(conn: Option<&Connection>, path: &Path) -> Result<(), String> {
    let file = open_for_trash(path)?;
    let connection;
    let conn = match conn {
        Some(conn) => conn,
        None => {
            connection = Connection::new_session()
                .map_err(|error| format!("could not connect to the trash portal: {error}"))?;
            &connection
        }
    };
    let proxy = conn.with_proxy(PORTAL_DEST, PORTAL_PATH, TRASH_TIMEOUT);
    let (result,): (u32,) = proxy
        .method_call(PORTAL_IFACE, "TrashFile", (file,))
        .map_err(|error| format!("the trash portal failed: {error}"))?;
    if result == 1 {
        Ok(())
    } else {
        Err(format!("the trash portal returned {result}"))
    }
}

fn trash_gio(path: &Path) -> Result<(), String> {
    let mut command = Command::new("gio");
    command.arg("trash").arg(path);
    appimage::strip_env(&mut command);
    let output = command
        .output()
        .map_err(|error| format!("could not run gio trash: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let message = if !stderr.trim().is_empty() {
        stderr.trim()
    } else if !stdout.trim().is_empty() {
        stdout.trim()
    } else {
        "gio trash failed"
    };
    Err(format!("gio trash: {message}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::collections::VecDeque;

    struct FakeOperations {
        steps: VecDeque<StepOutcome>,
        trash_result: Result<(), String>,
        calls: usize,
        trash_calls: usize,
    }

    impl FakeOperations {
        fn new(steps: Vec<StepOutcome>, trash_result: Result<(), String>) -> Self {
            Self {
                steps: steps.into(),
                trash_result,
                calls: 0,
                trash_calls: 0,
            }
        }

        fn next(&mut self) -> StepOutcome {
            self.calls += 1;
            self.steps.pop_front().unwrap_or_default()
        }
    }

    impl Operations for FakeOperations {
        fn login_and_service(&mut self) -> StepOutcome {
            self.next()
        }
        fn units(&mut self, _keep_unit: bool) -> StepOutcome {
            self.next()
        }
        fn tray(&mut self) -> StepOutcome {
            self.next()
        }
        fn app_menu(&mut self) -> StepOutcome {
            self.next()
        }
        fn browser(&mut self) -> StepOutcome {
            self.next()
        }
        fn trash(&mut self, _path: &Path) -> Result<(), String> {
            self.trash_calls += 1;
            self.trash_result.clone()
        }
    }

    fn success() -> StepOutcome {
        StepOutcome::default()
    }

    #[test]
    fn all_steps_run_before_a_successful_trash() {
        let mut operations = FakeOperations::new(vec![success(); 5], Ok(()));
        assert_eq!(
            run_with(Path::new("/tmp/mprisence.AppImage"), &mut operations),
            Outcome::Closed
        );
        assert_eq!(operations.calls, 5);
        assert_eq!(operations.trash_calls, 1);
    }

    #[test]
    fn a_failed_step_keeps_the_file_and_does_not_stop_the_others() {
        let mut operations = FakeOperations::new(
            vec![
                StepOutcome::error("first failed".into()),
                success(),
                StepOutcome::error("third failed".into()),
                success(),
                success(),
            ],
            Ok(()),
        );
        assert_eq!(
            run_with(Path::new("/tmp/mprisence.AppImage"), &mut operations),
            Outcome::Failed {
                reasons: vec!["first failed".into(), "third failed".into()],
                nothing_deleted: true,
            }
        );
        assert_eq!(operations.calls, 5);
        assert_eq!(operations.trash_calls, 0);
    }

    #[test]
    fn partial_removal_is_not_reported_as_nothing_deleted() {
        let mut operations = FakeOperations::new(
            vec![
                StepOutcome {
                    removed: true,
                    keep_unit: false,
                    errors: vec!["later failed".into()],
                },
                success(),
                success(),
                success(),
                success(),
            ],
            Ok(()),
        );
        assert_eq!(
            run_with(Path::new("/tmp/mprisence.AppImage"), &mut operations),
            Outcome::Failed {
                reasons: vec!["later failed".into()],
                nothing_deleted: false,
            }
        );
    }

    #[test]
    fn a_failed_step_can_be_retried() {
        let path = Path::new("/tmp/mprisence.AppImage");
        let mut first = FakeOperations::new(
            vec![
                StepOutcome::error("stop failed".into()),
                success(),
                success(),
                success(),
                success(),
            ],
            Ok(()),
        );
        assert!(matches!(run_with(path, &mut first), Outcome::Failed { .. }));
        assert_eq!(first.calls, 5);
        assert_eq!(first.trash_calls, 0);

        let mut second = FakeOperations::new(vec![success(); 5], Ok(()));
        assert_eq!(run_with(path, &mut second), Outcome::Closed);
        assert_eq!(second.calls, 5);
        assert_eq!(second.trash_calls, 1);
    }

    #[test]
    fn a_trash_failure_has_its_own_result_and_a_retry_can_succeed() {
        let path = Path::new("/tmp/mprisence.AppImage");
        let mut first = FakeOperations::new(vec![success(); 5], Err("gio failed".into()));
        assert_eq!(
            run_with(path, &mut first),
            Outcome::TrashFailed {
                reason: "gio failed".into(),
                path: path.to_path_buf(),
            }
        );
        let mut second = FakeOperations::new(vec![success(); 5], Ok(()));
        assert_eq!(run_with(path, &mut second), Outcome::Closed);
    }

    #[test]
    fn portal_failure_falls_back_to_gio_and_reports_the_last_error() {
        let path = Path::new("/tmp/mprisence.AppImage");
        let gio_called = Cell::new(false);
        let result = trash_file_with(
            path,
            |_| Ok(()),
            |_| {
                gio_called.set(true);
                Err("gio should not run".into())
            },
        );
        assert_eq!(result, Ok(()));
        assert!(!gio_called.get());

        let result = trash_file_with(
            path,
            |_| Err("portal missing".into()),
            |_| {
                gio_called.set(true);
                Ok(())
            },
        );
        assert_eq!(result, Ok(()));
        assert!(gio_called.get());

        let result = trash_file_with(
            path,
            |_| Err("portal missing".into()),
            |_| Err("gio refused".into()),
        );
        assert_eq!(result, Err("portal missing; gio refused".into()));
    }

    #[test]
    fn a_running_program_is_opened_through_o_path() {
        let root = std::env::temp_dir().join(format!(
            "mprisence-uninstall-running-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let program = root.join("sleep");
        fs::copy("/bin/sleep", &program).unwrap();

        let mut child = Command::new(&program)
            .arg("30")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // Opening a running binary for writing fails with ETXTBSY.
        let direct = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&program)
            .unwrap_err();
        assert_eq!(direct.raw_os_error(), Some(libc::ETXTBSY));
        // The portal open falls back to O_PATH and succeeds.
        assert!(open_for_trash(&program).is_ok());
        child.kill().unwrap();
        child.wait().unwrap();

        // A read-only file refuses O_RDWR and also falls back to O_PATH.
        let readonly = root.join("readonly");
        fs::write(&readonly, b"x").unwrap();
        let mut permissions = fs::metadata(&readonly).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&readonly, permissions).unwrap();
        assert!(open_for_trash(&readonly).is_ok());
        fs::remove_dir_all(root).unwrap();
    }
}
