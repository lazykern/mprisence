use log::{Level, LevelFilter, Log, Metadata, Record};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::io::AsRawFd;

pub const MAX_BYTES: u64 = 512 * 1024;
const LEGACY_BRIDGE_LOG: &str = "/tmp/bridge-stderr.log";
/// Browser hosts pass the bridge's stderr on, often into the system journal,
/// so the default stays at warn: debug records can name songs and page URLs.
const BRIDGE_DEFAULT_FILTER: &str = "warn";

#[derive(Clone)]
pub struct LogFile {
    path: PathBuf,
    lock: Arc<Mutex<()>>,
}

impl LogFile {
    pub fn new(path: PathBuf) -> Self {
        Self {
            path,
            lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn service() -> Self {
        Self::new(state_dir().join("service.log"))
    }

    pub fn bridge() -> Self {
        Self::new(state_dir().join("bridge.log"))
    }

    pub fn append(&self, level: Level, message: &str) {
        if !is_file_level(level) {
            return;
        }
        let message = message.replace(['\r', '\n'], " ");
        let line = format!("{} {} {}\n", utc_timestamp(), level, message);
        self.append_line(line.as_bytes());
    }

    fn append_line(&self, line: &[u8]) {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.ensure_parent().is_err() {
            return;
        }
        for _ in 0..2 {
            let Ok(mut file) = self.open() else {
                return;
            };
            lock_file(&file);
            if !same_file(&file, &self.path) {
                // Another writer rotated the log between our open() and the
                // lock, so this descriptor points at the previous inode.
                // Reopen to append to the current log instead.
                unlock_file(&file);
                continue;
            }
            let len = file.metadata().map(|m| m.len()).unwrap_or(0);
            if len > 0 && len.saturating_add(line.len() as u64) > MAX_BYTES {
                // Rename while still holding the lock. Writers that already
                // hold the old inode open notice the mismatch above and
                // reopen, so the fresh .old file is never rotated away.
                let _ = fs::rename(&self.path, old_path(&self.path));
                unlock_file(&file);
                continue;
            }
            let _ = file.write_all(line);
            let _ = file.flush();
            unlock_file(&file);
            return;
        }
    }

    fn ensure_parent(&self) -> std::io::Result<()> {
        let Some(parent) = self.path.parent() else {
            return Ok(());
        };
        ensure_dir(parent)
    }

    fn open(&self) -> std::io::Result<File> {
        let mut options = OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        options.mode(0o600);
        let file = options.open(&self.path)?;
        #[cfg(unix)]
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
        Ok(file)
    }
}

fn old_path(path: &Path) -> PathBuf {
    let mut old = path.as_os_str().to_os_string();
    old.push(".old");
    PathBuf::from(old)
}

/// Whether the open descriptor still points at the file currently at `path`.
#[cfg(unix)]
fn same_file(file: &File, path: &Path) -> bool {
    let Ok(on_disk) = fs::metadata(path) else {
        return false;
    };
    let Ok(open) = file.metadata() else {
        return false;
    };
    open.dev() == on_disk.dev() && open.ino() == on_disk.ino()
}

#[cfg(not(unix))]
fn same_file(_file: &File, _path: &Path) -> bool {
    true
}

/// Creates `dir` and any missing parent directories, setting `dir` to mode 0700 on Unix.
pub fn ensure_dir(dir: &Path) -> std::io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(())
}

pub fn state_dir() -> PathBuf {
    std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|home| home.join(".local/state"))
        })
        .unwrap_or_else(|| PathBuf::from(".local/state"))
        .join("mprisence")
}

/// Writes an error line directly to `service.log` without emitting to stderr,
/// for callers that already print the message themselves.
pub fn record_service_error(message: &str) {
    LogFile::service().append(Level::Error, message);
}

pub fn init_daemon() {
    let mut builder = env_logger::Builder::from_env(env_logger::Env::default());
    init(&mut builder, LogFile::service());
}

pub fn init_bridge() {
    remove_legacy_bridge_log();
    let mut builder = env_logger::Builder::from_env(bridge_env());
    builder.target(env_logger::Target::Stderr);
    init(&mut builder, LogFile::bridge());
}

fn bridge_env() -> env_logger::Env<'static> {
    env_logger::Env::default().default_filter_or(BRIDGE_DEFAULT_FILTER)
}

fn init(builder: &mut env_logger::Builder, file: LogFile) {
    let inner = builder.build();
    let max_level = match inner.filter() {
        LevelFilter::Off | LevelFilter::Error => LevelFilter::Warn,
        other => other,
    };
    let panic_file = file.clone();
    if log::set_boxed_logger(Box::new(CombinedLogger { inner, file })).is_ok() {
        log::set_max_level(max_level);
    }
    install_panic_hook(panic_file);
}

struct CombinedLogger {
    inner: env_logger::Logger,
    file: LogFile,
}

impl Log for CombinedLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        self.inner.enabled(metadata) || is_file_level(metadata.level())
    }

    fn log(&self, record: &Record<'_>) {
        self.inner.log(record);
        if is_file_level(record.level()) {
            self.file.append(record.level(), &record.args().to_string());
        }
    }

    fn flush(&self) {
        self.inner.flush();
    }
}

fn is_file_level(level: Level) -> bool {
    matches!(level, Level::Error | Level::Warn)
}

fn install_panic_hook(file: LogFile) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| (*s).to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "unknown panic".to_string());
        let location = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_else(|| "unknown location".to_string());
        file.append(Level::Error, &format!("panic: {payload} at {location}"));
        previous(info);
    }));
}

fn remove_legacy_bridge_log() {
    remove_legacy_file(Path::new(LEGACY_BRIDGE_LOG));
}

fn remove_legacy_file(path: &Path) {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return;
    };
    if !metadata.file_type().is_file() {
        return;
    }
    #[cfg(unix)]
    {
        // SAFETY: geteuid has no arguments and cannot invalidate memory.
        if metadata.uid() != unsafe { libc::geteuid() } {
            return;
        }
    }
    let _ = fs::remove_file(path);
}

#[cfg(unix)]
fn lock_file(file: &File) {
    // SAFETY: the descriptor is open for the duration of the call.
    unsafe {
        libc::flock(file.as_raw_fd(), libc::LOCK_EX);
    }
}

#[cfg(unix)]
fn unlock_file(file: &File) {
    // SAFETY: the descriptor is open for the duration of the call.
    unsafe {
        libc::flock(file.as_raw_fd(), libc::LOCK_UN);
    }
}

#[cfg(not(unix))]
fn lock_file(_file: &File) {}

#[cfg(not(unix))]
fn unlock_file(_file: &File) {}

fn utc_timestamp() -> String {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let days = seconds.div_euclid(86_400);
    let day_seconds = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        day_seconds / 3_600,
        (day_seconds % 3_600) / 60,
        day_seconds % 60
    )
}

fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 }.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    (year + if month <= 2 { 1 } else { 0 }, month, day)
}

#[cfg(test)]
pub(crate) mod test_support {
    //! Process-wide logger that copies warnings and errors into one file,
    //! the same sink the daemon uses, so tests can assert on log content.
    use super::*;
    use std::sync::OnceLock;

    static FILE: OnceLock<LogFile> = OnceLock::new();

    struct FileLogger;

    impl Log for FileLogger {
        fn enabled(&self, metadata: &Metadata<'_>) -> bool {
            is_file_level(metadata.level())
        }

        fn log(&self, record: &Record<'_>) {
            if is_file_level(record.level()) {
                if let Some(file) = FILE.get() {
                    file.append(record.level(), &record.args().to_string());
                }
            }
        }

        fn flush(&self) {}
    }

    /// Installs the process-wide test logger on first call and returns the
    /// file it writes warnings and errors to.
    pub(crate) fn install_file_logger() -> PathBuf {
        FILE.get_or_init(|| {
            let dir =
                std::env::temp_dir().join(format!("mprisence-test-log-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join("service.log");
            let _ = log::set_boxed_logger(Box::new(FileLogger));
            log::set_max_level(LevelFilter::Trace);
            LogFile::new(path)
        });
        FILE.get().unwrap().path.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(label: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "mprisence-logfile-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn writes_only_warnings_and_errors_with_private_permissions() {
        let dir = temp_dir("permissions");
        let path = dir.join("state/mprisence/bridge.log");
        let file = LogFile::new(path.clone());
        file.append(Level::Info, "info message");
        file.append(Level::Warn, "warning message");
        file.append(Level::Error, "error message");
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("info message"));
        assert!(text.contains(" WARN warning message"));
        assert!(text.contains(" ERROR error message"));
        assert!(text.starts_with("20"));
        #[cfg(unix)]
        {
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                fs::metadata(path.parent().unwrap())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn file_filter_is_independent_of_the_stderr_filter() {
        let dir = temp_dir("filter");
        let path = dir.join("bridge.log");
        let inner =
            env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("off"))
                .build();
        let logger = CombinedLogger {
            inner,
            file: LogFile::new(path.clone()),
        };
        for (level, message) in [
            (Level::Debug, "debug detail"),
            (Level::Info, "info detail"),
            (Level::Warn, "warning"),
            (Level::Error, "error"),
        ] {
            logger.log(
                &Record::builder()
                    .level(level)
                    .args(format_args!("{message}"))
                    .build(),
            );
        }
        let text = fs::read_to_string(path).unwrap();
        assert!(!text.contains("debug detail"));
        assert!(!text.contains("info detail"));
        assert!(text.contains("warning"));
        assert!(text.contains("error"));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rotates_before_exceeding_the_cap() {
        let dir = temp_dir("rotation");
        let path = dir.join("service.log");
        let file = LogFile::new(path.clone());
        let line = "x".repeat(1024);
        for _ in 0..(MAX_BYTES as usize / 1024 + 2) {
            file.append(Level::Warn, &line);
        }
        assert!(path.with_file_name("service.log.old").is_file());
        assert!(fs::metadata(&path).unwrap().len() <= MAX_BYTES);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_unwritable_path_is_ignored() {
        let dir = temp_dir("unwritable");
        let parent = dir.join("not-a-directory");
        fs::write(&parent, b"file").unwrap();
        let file = LogFile::new(parent.join("bridge.log"));
        file.append(Level::Error, "must not panic");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_symlink_is_not_followed() {
        let dir = temp_dir("legacy");
        let target = dir.join("target");
        let link = dir.join("link");
        fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        remove_legacy_file(&link);
        assert_eq!(fs::read(&target).unwrap(), b"keep");
        assert!(link.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn bridge_default_filter_is_warn_and_the_env_can_raise_it() {
        assert_eq!(BRIDGE_DEFAULT_FILTER, "warn");
        let env =
            env_logger::Env::new().filter_or("MPRISENCE_TEST_UNSET_FILTER", BRIDGE_DEFAULT_FILTER);
        assert_eq!(
            env_logger::Builder::from_env(env).build().filter(),
            LevelFilter::Warn
        );
        std::env::set_var("MPRISENCE_TEST_FILTER", "debug");
        let env = env_logger::Env::new().filter_or("MPRISENCE_TEST_FILTER", BRIDGE_DEFAULT_FILTER);
        assert_eq!(
            env_logger::Builder::from_env(env).build().filter(),
            LevelFilter::Debug
        );
        std::env::remove_var("MPRISENCE_TEST_FILTER");
    }

    #[test]
    fn concurrent_writers_keep_the_rotated_old_file() {
        let dir = temp_dir("concurrent-rotation");
        let path = dir.join("bridge.log");
        let filler = vec![b'y'; (MAX_BYTES - 100) as usize];
        fs::write(&path, &filler).unwrap();

        let mut workers = Vec::new();
        for _ in 0..4 {
            let path = path.clone();
            workers.push(std::thread::spawn(move || {
                let file = LogFile::new(path);
                for _ in 0..10 {
                    file.append(Level::Warn, &"x".repeat(1000));
                }
            }));
        }
        for worker in workers {
            worker.join().unwrap();
        }

        let old = old_path(&path);
        assert_eq!(fs::metadata(&old).unwrap().len(), filler.len() as u64);
        let current = fs::read_to_string(&path).unwrap();
        assert_eq!(current.matches(" WARN ").count(), 40);
        assert!(fs::metadata(&path).unwrap().len() <= MAX_BYTES);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ensure_dir_creates_missing_directory_with_private_permissions() {
        let dir = temp_dir("ensure-dir");
        let target = dir.join("state/mprisence");
        ensure_dir(&target).unwrap();
        assert!(target.is_dir());
        #[cfg(unix)]
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o700
        );

        #[cfg(unix)]
        {
            fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
            ensure_dir(&target).unwrap();
            assert_eq!(
                fs::metadata(&target).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }

        let file = dir.join("not-a-directory");
        fs::write(&file, b"file").unwrap();
        assert!(ensure_dir(&file).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn utc_epoch_is_formatted_correctly() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_723), (2024, 1, 1));
    }
}
