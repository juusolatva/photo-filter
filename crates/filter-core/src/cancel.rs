//! A typed cancellation error shared by GPU rendering and file encoding, so
//! callers can tell a requested cancellation from a genuine failure.

/// Work stopped because cancellation was requested.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Export cancelled")
    }
}
impl std::error::Error for Cancelled {}

impl Cancelled {
    /// Whether `error` is a cancellation: [`Cancelled`] itself, or an
    /// `io::Error` wrapping it (as a cancelling writer reports it).
    pub fn matches(error: &(dyn std::error::Error + 'static)) -> bool {
        error.is::<Self>()
            || error
                .downcast_ref::<std::io::Error>()
                .and_then(std::io::Error::get_ref)
                .is_some_and(<dyn std::error::Error + Send + Sync>::is::<Self>)
    }
    /// An `io::Error` carrying this cancellation, for `Read`/`Write` adapters.
    pub fn io_error() -> std::io::Error {
        std::io::Error::other(Self)
    }
}
