//! Runs the built binary with options that print and exit without a window.
use std::process::Command;

/// Runs `filter-app` with one option; returns its standard output.
fn stdout_of(option: &str) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_filter-app"))
        .arg(option)
        .output()
        .expect("filter-app should run");
    assert!(output.status.success(), "{option}: {output:?}");
    String::from_utf8(output.stdout).expect("output should be UTF-8")
}

#[test]
fn version_prints_the_package_version() {
    // The release workflow compares this line with Cargo.toml.
    let expected = concat!("filter-app ", env!("CARGO_PKG_VERSION"), "\n");
    assert_eq!(stdout_of("--version"), expected);
    assert_eq!(stdout_of("-V"), expected);
}

#[test]
fn help_lists_the_options() {
    let help = stdout_of("--help");
    assert!(help.contains("--software-gpu"), "{help}");
    assert!(help.contains("--version"), "{help}");
}
