use super::{CancelWriter, Cancelled, is_cancelled};
use anyhow::Context;
use std::io::Write;
use std::sync::atomic::{AtomicBool, Ordering};

#[test]
fn cancellation_is_recognized_through_wrapping_and_failures_are_not() {
    assert!(is_cancelled(&anyhow::Error::new(Cancelled)));
    assert!(is_cancelled(&anyhow::Error::from(Cancelled::io_error())));
    let wrapped: anyhow::Result<()> = Err(Cancelled::io_error()).context("Could not write PNG");
    assert!(is_cancelled(&wrapped.unwrap_err()));
    // A genuine failure that merely reads like a cancellation is still a failure.
    assert!(!is_cancelled(&anyhow::anyhow!("Export cancelled")));
    assert!(!is_cancelled(&anyhow::Error::from(std::io::Error::other(
        "disk full"
    ))));
}

#[test]
fn cancel_writer_fails_with_cancelled_only_once_requested() {
    let cancel = AtomicBool::new(false);
    let mut output = Vec::new();
    let mut writer = CancelWriter::new(&mut output, &cancel);
    writer.write_all(b"ok").unwrap();
    cancel.store(true, Ordering::Relaxed);
    let error = writer.write_all(b"late").unwrap_err();
    assert!(Cancelled::matches(&error));
    assert!(Cancelled::matches(&writer.flush().unwrap_err()));
    assert_eq!(output, b"ok");
}
