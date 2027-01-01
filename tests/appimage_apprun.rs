use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

fn scratch_dir() -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
        "mprisence apprun test {}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[cfg(unix)]
fn executable(path: &Path, contents: &str) {
    fs::write(path, contents).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[cfg(unix)]
fn expected(program: &str, args: &[&str]) -> String {
    let mut output = format!("program={program}\n");
    for arg in args {
        output.push_str(&format!("arg=<{arg}>\n"));
    }
    output
}

#[cfg(unix)]
fn check(apprun: &Path, result: &Path, args: &[&str], program: &str, expected_args: &[&str]) {
    let output = Command::new(apprun)
        .args(args)
        .env("APPRUN_RESULT", result)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        fs::read_to_string(result).unwrap(),
        expected(program, expected_args),
        "{args:?}"
    );
}

#[cfg(unix)]
#[test]
fn apprun_selects_programs_from_arguments_not_its_name() {
    let root = scratch_dir();
    let appdir = root.join("AppDir with spaces");
    let bin = appdir.join("usr/bin");
    fs::create_dir_all(&bin).unwrap();
    let apprun = appdir.join("AppRun");
    executable(&apprun, include_str!("../packaging/appimage/AppRun"));
    for program in ["mprisence", "mprisenced", "mprisence-desktop"] {
        executable(
            &bin.join(program),
            "#!/bin/sh\n{\n  printf 'program=%s\\n' \"${0##*/}\"\n  for arg in \"$@\"; do\n    printf 'arg=<%s>\\n' \"$arg\"\n  done\n} > \"$APPRUN_RESULT\"\n",
        );
    }
    let result = root.join("result");

    check(&apprun, &result, &[], "mprisence-desktop", &[]);
    for first in ["--tray", "--message", "--size"] {
        let args = [first, "two words"];
        check(&apprun, &result, &args, "mprisence-desktop", &args);
    }
    check(
        &apprun,
        &result,
        &["mprisence", "web", "install", "two words"],
        "mprisence",
        &["web", "install", "two words"],
    );
    check(
        &apprun,
        &result,
        &["mprisenced", "--flag", "two words"],
        "mprisenced",
        &["--flag", "two words"],
    );
    for args in [
        vec!["--help"],
        vec!["--version"],
        vec!["web", "install", "two words"],
        vec![""],
    ] {
        check(&apprun, &result, &args, "mprisence", &args);
    }

    let misleading_link = root.join("mprisenced");
    std::os::unix::fs::symlink(&apprun, &misleading_link).unwrap();
    check(&misleading_link, &result, &[], "mprisence-desktop", &[]);
    check(
        &misleading_link,
        &result,
        &["web", "install"],
        "mprisence",
        &["web", "install"],
    );

    fs::remove_dir_all(root).unwrap();
}
