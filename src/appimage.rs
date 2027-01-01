use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const LEAKED_ENV_VARS: [&str; 5] = [
    "APPIMAGE",
    "APPDIR",
    "OWD",
    "ARGV0",
    "APPIMAGE_EXTRACT_AND_RUN",
];

pub fn path() -> Option<PathBuf> {
    let current = env::current_exe().ok()?;
    path_for(
        env::var_os("APPIMAGE").as_deref().map(Path::new),
        env::var_os("APPDIR").as_deref().map(Path::new),
        &current,
    )
}

fn path_for(appimage: Option<&Path>, appdir: Option<&Path>, current_exe: &Path) -> Option<PathBuf> {
    let appimage = appimage?;
    let appdir = appdir?;
    if !appimage.is_absolute() || !appdir.is_absolute() || !appimage.is_file() {
        return None;
    }
    let real_appdir = fs::canonicalize(appdir).ok()?;
    let real_exe = fs::canonicalize(current_exe).ok()?;
    real_exe
        .starts_with(&real_appdir)
        .then(|| appimage.to_path_buf())
}

pub fn strip_env(command: &mut Command) {
    if path().is_none() {
        return;
    }
    for var in LEAKED_ENV_VARS {
        command.env_remove(var);
    }
}

/// Whether the process runs from the given AppImage, judged by the APPIMAGE
/// variable its runtime sets. A process we cannot read is not a match.
pub fn process_runs_from(pid: u32, appimage: &Path) -> bool {
    process_dir_runs_from(&PathBuf::from(format!("/proc/{pid}")), appimage)
}

fn process_dir_runs_from(process: &Path, appimage: &Path) -> bool {
    let Ok(environ) = fs::read(process.join("environ")) else {
        return false;
    };
    let Some(value) = environ
        .split(|byte| *byte == 0)
        .find_map(|entry| entry.strip_prefix(b"APPIMAGE="))
    else {
        return false;
    };
    let Ok(value) = std::str::from_utf8(value) else {
        return false;
    };
    let value = Path::new(value);
    value == appimage
        || match (fs::canonicalize(value), fs::canonicalize(appimage)) {
            (Ok(value), Ok(appimage)) => value == appimage,
            _ => false,
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn scratch_dir(label: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = env::temp_dir().join(format!(
            "mprisence-appimage-test-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn process_runs_from_reads_the_appimage_variable() {
        let dir = scratch_dir("environ");
        let appimage = dir.join("My App.AppImage");
        fs::write(&appimage, b"").unwrap();
        let process = dir.join("proc");
        fs::create_dir_all(&process).unwrap();
        fs::write(
            process.join("environ"),
            format!("APPIMAGE={}\0OTHER=1\0", appimage.display()).as_bytes(),
        )
        .unwrap();
        assert!(process_dir_runs_from(&process, &appimage));
        assert!(!process_dir_runs_from(
            &process,
            &dir.join("other.AppImage")
        ));

        fs::write(process.join("environ"), b"OTHER=1\0").unwrap();
        assert!(!process_dir_runs_from(&process, &appimage));
        fs::remove_file(process.join("environ")).unwrap();
        assert!(!process_dir_runs_from(&process, &appimage));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ignores_inherited_appimage_env_when_exe_is_outside_appdir() {
        let dir = scratch_dir("outside");
        let appdir = dir.join("mount");
        let other = dir.join("usr/bin");
        fs::create_dir_all(appdir.join("usr/bin")).unwrap();
        fs::create_dir_all(&other).unwrap();
        let appimage = dir.join("other.AppImage");
        let exe = other.join("mprisence");
        fs::write(&appimage, b"").unwrap();
        fs::write(&exe, b"").unwrap();

        assert_eq!(path_for(Some(&appimage), Some(&appdir), &exe), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn returns_appimage_when_exe_is_inside_appdir() {
        let dir = scratch_dir("inside");
        let appdir = dir.join("mount");
        let bin = appdir.join("usr/bin");
        fs::create_dir_all(&bin).unwrap();
        let appimage = dir.join("My App.AppImage");
        let exe = bin.join("mprisence");
        fs::write(&appimage, b"").unwrap();
        fs::write(&exe, b"").unwrap();

        assert_eq!(
            path_for(Some(&appimage), Some(&appdir), &exe),
            Some(appimage.clone())
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn requires_existing_absolute_appimage_file() {
        let dir = scratch_dir("invalid");
        let appdir = dir.join("mount");
        let bin = appdir.join("usr/bin");
        fs::create_dir_all(&bin).unwrap();
        let exe = bin.join("mprisence");
        fs::write(&exe, b"").unwrap();

        assert_eq!(
            path_for(Some(Path::new("relative.AppImage")), Some(&appdir), &exe),
            None
        );
        assert_eq!(
            path_for(Some(&dir.join("missing.AppImage")), Some(&appdir), &exe),
            None
        );
        assert_eq!(path_for(Some(&dir), Some(&appdir), &exe), None);
        assert_eq!(path_for(None, Some(&appdir), &exe), None);
        assert_eq!(path_for(Some(&exe), None, &exe), None);
        fs::remove_dir_all(dir).unwrap();
    }
}
