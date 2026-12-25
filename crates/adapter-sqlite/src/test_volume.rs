//! Test-only process boundary for scenarios that use the device ledger.
//! Libtest still schedules the entire suite in the parent. Like the RP05
//! download probe, run the body in a child with its own data home. Nested
//! workers, including other test entry points, inherit the same home.

use std::{env, path::Path, process::Command};

pub(crate) const GROUP: &str = "RD_TEST_CAPACITY_HOME";

pub(crate) fn home() -> tempfile::TempDir {
    private_dir_in(env::temp_dir())
}

pub(crate) fn private_dir_in(parent: impl AsRef<Path>) -> tempfile::TempDir {
    use std::os::unix::fs::PermissionsExt;
    tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)
        .unwrap()
}

pub(crate) fn child() -> bool {
    if let Some(home) = env::var_os(GROUP) {
        assert_eq!(env::var_os("XDG_DATA_HOME"), Some(home));
        return true;
    }
    let home = home();
    run(home.path());
    false
}

pub(crate) fn run(home: &Path) {
    let thread = std::thread::current();
    let name = thread.name().expect("named libtest case");
    assert!(home.is_absolute());
    let output = Command::new(env::current_exe().unwrap())
        .args(["--exact", name, "--format", "pretty", "--color", "never"])
        .env(GROUP, home)
        .env("XDG_DATA_HOME", home)
        .output()
        .unwrap();
    let report = String::from_utf8_lossy(&output.stdout);
    let ok = format!("test {name} ... ok");
    assert!(
        output.status.success()
            && report.lines().filter(|line| *line == ok).count() == 1
            && report.contains("test result: ok. 1 passed; 0 failed; 0 ignored;"),
        "isolated {name} failed ({}) {}",
        output.status,
        report
            .lines()
            .find(|line| line.contains("panicked at "))
            .unwrap_or("missing successful result")
    );
}

macro_rules! private_volume {
    () => {
        if !$crate::test_volume::child() {
            return;
        }
    };
}
