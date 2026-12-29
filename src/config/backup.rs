use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use crate::config::edit::acquire_config_lock;

const DEFAULT_RESET_CONTENT: &str =
    "# Using default mprisence settings. Your previous file was backed up beside this one.\n";

#[derive(Debug, Clone)]
pub struct RestoreUndo {
    pub backup_path: Option<PathBuf>,
    pub restored_hash: blake3::Hash,
    pub original_exists: bool,
}

#[derive(Debug, Clone)]
pub struct RestoreOutcome {
    pub backup_path: Option<PathBuf>,
    pub undo: RestoreUndo,
}

pub fn resolve_real_path(path: &Path) -> Result<PathBuf, String> {
    if fs::symlink_metadata(path).is_ok() {
        fs::canonicalize(path).map_err(|e| format!("Could not resolve config.toml link: {e}"))
    } else {
        Ok(path.to_path_buf())
    }
}

pub fn format_local_date() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: valid pointers to initialized stack values.
    let res = unsafe { libc::localtime_r(&now, &mut tm) };
    if res.is_null() {
        return "0000-00-00".to_string();
    }
    format!(
        "{:04}-{:02}-{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday
    )
}

fn create_unique_backup_file(
    target: &Path,
    date: &str,
    mode: u32,
) -> Result<(PathBuf, File), String> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let name = "config.toml";

    for index in 1u32..=9999 {
        let name = if index == 1 {
            format!("{name}.bak-{date}")
        } else {
            format!("{name}.bak-{date}-{index}")
        };
        let candidate = parent.join(name);
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(mode);
        }
        match opts.open(&candidate) {
            Ok(file) => return Ok((candidate, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(format!("Could not create backup file: {err}"));
            }
        }
    }
    Err("Could not pick a unique backup file name.".to_string())
}

fn backup_config_locked(target: &Path) -> Result<Option<PathBuf>, String> {
    if !target.exists() {
        return Ok(None);
    }
    let meta = fs::metadata(target).map_err(|e| format!("Could not read config.toml: {e}"))?;
    let original_bytes =
        fs::read(target).map_err(|e| format!("Could not read config.toml: {e}"))?;

    #[cfg(unix)]
    let backup_mode = {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o600
    };
    #[cfg(not(unix))]
    let backup_mode = 0o600;

    let date = format_local_date();
    let (backup_path, mut file) = create_unique_backup_file(target, &date, backup_mode)?;

    let write_res = (|| {
        file.write_all(&original_bytes)
            .map_err(|e| format!("Could not write backup file: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("Could not flush backup file: {e}"))?;
        drop(file);

        let verify =
            fs::read(&backup_path).map_err(|e| format!("Could not read back backup file: {e}"))?;
        if verify != original_bytes {
            return Err("Backup verification failed because the bytes did not match.".to_string());
        }
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&backup_path);
        return Err(err);
    }

    Ok(Some(backup_path))
}

pub fn backup_config(path: &Path) -> Result<Option<PathBuf>, String> {
    let target = resolve_real_path(path)?;
    let _lock = acquire_config_lock(&target)?;
    backup_config_locked(&target)
}

fn write_bytes_atomic(
    target: &Path,
    bytes: &[u8],
    perms: Option<fs::Permissions>,
    validate: bool,
) -> Result<(), String> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    if !parent.exists() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create config directory: {e}"))?;
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("config.toml");
    let tmp = parent.join(format!(".{name}.{}.{nanos}.tmp", std::process::id()));

    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        perms.as_ref().map(|p| p.mode() & 0o777).unwrap_or(0o600)
    };

    let res = (|| {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(mode);
        }
        let mut file = opts
            .open(&tmp)
            .map_err(|e| format!("Could not write config.toml (is the folder read-only?): {e}"))?;
        file.write_all(bytes)
            .map_err(|e| format!("Could not write config.toml: {e}"))?;
        file.sync_all()
            .map_err(|e| format!("Could not flush config.toml: {e}"))?;
        drop(file);

        if validate {
            super::load_config_from_file(&tmp)
                .map_err(|e| format!("Default config failed validation: {e}"))?;
        }
        if let Some(perms) = perms {
            fs::set_permissions(&tmp, perms)
                .map_err(|e| format!("Could not keep config.toml permissions: {e}"))?;
        }
        fs::rename(&tmp, target).map_err(|e| format!("Could not replace config.toml: {e}"))
    })();

    if res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    res
}

pub fn restore_defaults(path: &Path) -> Result<RestoreOutcome, String> {
    let target = resolve_real_path(path)?;
    let _lock = acquire_config_lock(&target)?;

    let (original_exists, perms) = if target.exists() {
        let meta = fs::metadata(&target).map_err(|e| format!("Could not read config.toml: {e}"))?;
        if meta.permissions().readonly() {
            return Err("config.toml is read-only and cannot be changed.".to_string());
        }
        (true, Some(meta.permissions()))
    } else {
        (false, None)
    };

    let backup_path = backup_config_locked(&target)?;
    let default_bytes = DEFAULT_RESET_CONTENT.as_bytes();
    write_bytes_atomic(&target, default_bytes, perms, true)?;
    let restored_hash = blake3::hash(default_bytes);

    Ok(RestoreOutcome {
        backup_path: backup_path.clone(),
        undo: RestoreUndo {
            backup_path,
            restored_hash,
            original_exists,
        },
    })
}

pub fn can_undo_restore(path: &Path, undo: &RestoreUndo) -> bool {
    let Ok(target) = resolve_real_path(path) else {
        return false;
    };
    let Ok(current) = fs::read(&target) else {
        return false;
    };
    if blake3::hash(&current) != undo.restored_hash {
        return false;
    }
    if undo.original_exists {
        return undo.backup_path.as_ref().is_some_and(|p| p.exists());
    }
    true
}

pub fn undo_restore_defaults(path: &Path, undo: &RestoreUndo) -> Result<(), String> {
    let target = resolve_real_path(path)?;
    let _lock = acquire_config_lock(&target)?;

    if !target.exists() {
        return Err(
            "Cannot undo because config.toml was removed since defaults were restored.".to_string(),
        );
    }
    let meta = fs::metadata(&target).map_err(|e| format!("Could not read config.toml: {e}"))?;
    if meta.permissions().readonly() {
        return Err("config.toml is read-only and cannot be changed.".to_string());
    }
    let current = fs::read(&target).map_err(|e| format!("Could not read config.toml: {e}"))?;
    if blake3::hash(&current) != undo.restored_hash {
        return Err(
            "Cannot undo because config.toml has changed since defaults were restored.".to_string(),
        );
    }

    if undo.original_exists {
        let Some(backup_path) = &undo.backup_path else {
            return Err("No backup file is available to undo.".to_string());
        };
        let bytes = fs::read(backup_path)
            .map_err(|e| format!("Could not read backup file to undo: {e}"))?;
        write_bytes_atomic(&target, &bytes, Some(meta.permissions()), false)?;
    } else {
        fs::remove_file(&target).map_err(|e| format!("Could not remove config.toml: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn backup_copies_exact_bytes_follows_symlink_and_caps_mode() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("mprisence-backup-test-{unique}"));
        fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real.toml");
        let link = dir.join("config.toml");
        let raw = b"broken = [toml\n# comment\r\n\xff";
        fs::write(&real, raw).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&real, &link).unwrap();

        let b1 = backup_config(&link).unwrap().unwrap();
        let b2 = backup_config(&link).unwrap().unwrap();
        assert_ne!(b1, b2);
        assert!(b2.file_name().unwrap().to_str().unwrap().ends_with("-2"));
        assert_eq!(fs::read(&b1).unwrap(), raw);
        assert_eq!(fs::read(&b2).unwrap(), raw);
        assert_eq!(
            fs::metadata(&b1).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn backup_never_widens_restrictive_permissions() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("mprisence-backup-mode-{unique}"));
        fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("config.toml");
        fs::write(&cfg, b"interval = 2000\n").unwrap();
        fs::set_permissions(&cfg, fs::Permissions::from_mode(0o400)).unwrap();

        let b1 = backup_config(&cfg).unwrap().unwrap();
        assert_eq!(
            fs::metadata(&b1).unwrap().permissions().mode() & 0o777,
            0o400
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restore_defaults_and_undo_checks_hash() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("mprisence-restore-test-{unique}"));
        fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("config.toml");
        let original = b"interval = 4567 # custom\n";
        fs::write(&cfg, original).unwrap();

        let outcome = restore_defaults(&cfg).unwrap();
        let backup_path = outcome.backup_path.unwrap();
        assert_eq!(fs::read(&backup_path).unwrap(), original);
        assert_ne!(fs::read(&cfg).unwrap(), original);
        assert!(can_undo_restore(&cfg, &outcome.undo));

        // Undo works when file is unchanged
        undo_restore_defaults(&cfg, &outcome.undo).unwrap();
        assert_eq!(fs::read(&cfg).unwrap(), original);

        // Undo fails if file changed after restore
        let outcome2 = restore_defaults(&cfg).unwrap();
        fs::write(&cfg, b"interval = 9999\n").unwrap();
        assert!(!can_undo_restore(&cfg, &outcome2.undo));
        let err = undo_restore_defaults(&cfg, &outcome2.undo).unwrap_err();
        assert!(err.contains("changed"), "{err}");

        let _ = fs::remove_dir_all(&dir);
    }
}
