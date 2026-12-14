//! Waveform window commands: single-file editing through a scratch session.
//!
//! The Waveform window (Audition-style single-file editing, upstream request
//! [soundcraft#81]) represents the opened file as a scratch session with one
//! audio track and one clip at zero. Every edit is therefore an ordinary
//! engine command: undo, scripting, MCP control and playback work unchanged.
//! Saving writes the rendered session back to the original file (Phase 5).

use super::{CommandSpec, always, bad, str_param};
use crate::{Engine, Result, cmd};
use serde_json::Value;
use soundcraft_model::{ChannelFormat, Session, TrackKind};
use soundcraft_time::SampleRate;

/// The session flag that marks a Waveform-window scratch document.
pub const WAVEFORM_DOC_FLAG: &str = "waveform.doc";

/// Zoom bounds used when fitting a file to the window.
const MIN_SPP: f64 = 1.0;
const MAX_SPP: f64 = 1_048_576.0;

/// The timeline width (px) a freshly opened file is fit into.
const FIT_WIDTH: f64 = 1400.0;

pub fn specs() -> Vec<CommandSpec> {
    vec![cmd!(
        noundo "waveform.open",
        "Open Waveform...",
        ["File"],
        Some("Cmd+Shift+O"),
        "{path}",
        always,
        open_waveform
    )]
}

/// Whether the current session is a Waveform-window scratch document.
pub fn is_waveform_doc(s: &Session) -> bool {
    s.edit.flag(WAVEFORM_DOC_FLAG)
}

/// Open an audio file as the Waveform window's scratch session: one audio
/// track, one clip at zero, zoomed to fit the whole file.
fn open_waveform(e: &mut Engine, p: &Value) -> Result<Value> {
    let path = str_param(p, "path").ok_or_else(|| bad("waveform.open", "`path` required"))?.to_string();
    crate::file_access::check_read(std::path::Path::new(&path)).map_err(crate::EngineError::Io)?;
    let name = std::path::Path::new(&path).file_name().and_then(std::ffi::OsStr::to_str).unwrap_or("Waveform").to_string();
    let mut s = Session::new(name.clone(), SampleRate::HZ_48000);
    crate::new_session_view(&mut s);
    s.edit.set_flag(WAVEFORM_DOC_FLAG, true);
    e.replace_session(s);
    e.path = None;
    let track = e.session_mut().add_track(TrackKind::Audio, ChannelFormat::Mono, Some(&name));
    crate::no_input::assign_first_input(e.session_mut(), track);
    let bytes = crate::io::read_file(&path)?;
    let placed = crate::io::import_audio_bytes(e, &name, &bytes, Some(&path), Some(track), 0)?;
    // Fit the whole file into the window: one clip width over the default view width.
    let len = e.session().content_end();
    let z = e.zoom_mut();
    z.samples_per_px = (len as f64 / FIT_WIDTH).clamp(MIN_SPP, MAX_SPP);
    z.scroll = 0;
    Ok(placed)
}
