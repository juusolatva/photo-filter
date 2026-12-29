//! Side-panel sections, viewport overlays and shared widgets.
pub mod channel_ui;
pub mod clipping;
pub mod compare;
pub mod curve_ui;
pub mod export_ui;
pub mod eyedropper;
pub mod grading_ui;
pub mod histogram_ui;
pub mod lut_ui;
pub mod mixer_ui;
pub mod preset_ui;
pub mod probe_ui;
pub mod slider;
pub mod vignette_ui;

/// Longest error text shown, in characters. Most messages are short; this
/// bounds those that quote file content or a long OS error.
const MAX_STATUS_CHARS: usize = 300;

/// `error` shortened to what a status line shows.
pub fn status_text(error: &str) -> String {
    let mut text: String = error.chars().take(MAX_STATUS_CHARS).collect();
    if text.len() < error.len() {
        text.push('…');
    }
    text
}
