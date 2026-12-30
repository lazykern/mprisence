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
