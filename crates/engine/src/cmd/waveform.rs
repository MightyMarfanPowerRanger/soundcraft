//! Waveform window commands: single-file editing through a scratch session.
//!
//! The Waveform window (Audition-style single-file editing, upstream request
//! [soundcraft#81]) represents the opened file as a scratch session with one
//! audio track and one clip at zero. Every edit is therefore an ordinary
//! engine command: undo, scripting, MCP control and playback work unchanged.
//! Saving writes the rendered session back to the original file (Phase 5).
//!
//! The scratch session runs in Shuffle mode, so the engine's own range
//! commands give the destructive semantics single-file editors expect: Cut and
//! Clear close the gap, Paste inserts with displacement, and Separate + Fades
//! work on the selection edges. `waveform.process` bakes selection-level
//! sample edits (gain, silence, reverse) into a new source.

use super::{CommandSpec, always, bad, has_selection, str_param};
use crate::{Engine, Result, cmd};
use serde_json::{Value, json};
use soundcraft_model::{ChannelFormat, Clip, ClipContent, EditMode, FileFormat, Session, TrackKind};
use soundcraft_time::SampleRate;

/// The session flag that marks a Waveform-window scratch document.
pub const WAVEFORM_DOC_FLAG: &str = "waveform.doc";

/// Zoom bounds used when fitting a file to the window.
const MIN_SPP: f64 = 1.0;
const MAX_SPP: f64 = 1_048_576.0;

/// The timeline width (px) a freshly opened file is fit into.
const FIT_WIDTH: f64 = 1400.0;

pub fn specs() -> Vec<CommandSpec> {
    vec![
        cmd!(
            noundo "waveform.open",
            "Open Waveform...",
            ["File"],
            Some("Cmd+Shift+O"),
            "{path}",
            always,
            open_waveform
        ),
        cmd!(
            "waveform.process",
            "Process Selection",
            [],
            None,
            "{process: gain|silence|reverse, db?: gain amount in dB (gain only)}",
            has_selection,
            process_selection
        ),
        cmd!(
            "waveform.commit_preview",
            "Commit Preview",
            [],
            None,
            "{slot?: insert slot holding the preview plugin (default 0)}",
            has_selection,
            commit_preview
        ),
    ]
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
    // Destructive-editing semantics: the engine's range commands (Cut, Clear, Paste, Separate)
    // close gaps and displace material in Shuffle mode, and the track is selected so
    // shortcut-driven commands with `{}` params find it.
    let s = e.session_mut();
    s.edit.edit_mode = EditMode::Shuffle;
    s.edit.selected_tracks = vec![track];
    // Fit the whole file into the window: one clip width over the default view width.
    let len = e.session().content_end();
    let z = e.zoom_mut();
    z.samples_per_px = (len as f64 / FIT_WIDTH).clamp(MIN_SPP, MAX_SPP);
    z.scroll = 0;
    Ok(placed)
}

/// Bake a selection-level edit into new source audio: gain (dB), silence or reverse,
/// applied only to the samples inside the selection on the Waveform document's track.
fn process_selection(e: &mut Engine, p: &Value) -> Result<Value> {
    let process = str_param(p, "process").ok_or_else(|| bad("waveform.process", "`process` required"))?.to_string();
    let db = f64_or(p, "db", 0.0).clamp(-120.0, 120.0) as f32;
    let gain = 10f32.powf(db / 20.0);
    let tracks = super::tracks_required(e, "waveform.process", p)?;
    let sel = e.session().edit.selection;
    if sel.is_empty() {
        return Err(bad("waveform.process", "selection is empty"));
    }
    let sr = e.session().sample_rate;
    let mut done = 0;
    for t in &tracks {
        // Clips overlapping the selection, with their overlap in clip-relative samples.
        let overlaps: Vec<(u64, i64, i64)> = {
            let s = e.session();
            let Some(track) = s.track(*t) else { continue };
            track
                .clips()
                .iter()
                .filter(|c| c.is_audio() && c.start < sel.end && c.start.saturating_add(c.length) > sel.start)
                .map(|c| (c.id.0, (sel.start - c.start).max(0), (sel.end - c.start).min(c.length)))
                .collect()
        };
        for (id, lo, hi) in overlaps {
            let (track, clip) = e
                .session()
                .find_clip(soundcraft_model::ClipId(id))
                .map(|(t, c)| (t, c.clone()))
                .ok_or_else(|| bad("waveform.process", "clip not found"))?;
            // Render a copy without fades and gain, as AudioSuite does, so the edit bakes pure audio.
            let mut tmp = e.session().clone();
            if let Some(c) = tmp.find_clip_mut(soundcraft_model::ClipId(id)) {
                c.fade_in = Default::default();
                c.fade_out = Default::default();
                c.gain_db = 0.0;
                c.gain_env.clear();
            }
            let render_session = if let Some(pl) = tmp.track_mut(track).and_then(|t| t.playlist_mut()) {
                pl.clips.retain(|c| c.id == soundcraft_model::ClipId(id));
                &tmp
            } else {
                e.session()
            };
            let mut audio = crate::io::render_track_checked(render_session, track, clip.range(), &clip.name, soundcraft_mix::render_clips)?;
            let (lo, hi) = (lo.max(0) as usize, hi.max(0) as usize);
            for ch in &mut audio {
                let end = hi.min(ch.len());
                if lo >= end {
                    continue;
                }
                match process.as_str() {
                    "gain" => {
                        for s in &mut ch[lo..end] {
                            *s *= gain
                        }
                    }
                    "silence" => {
                        for s in &mut ch[lo..end] {
                            *s = 0.0
                        }
                    }
                    "reverse" => ch[lo..end].reverse(),
                    _ => return Err(bad("waveform.process", "process must be gain|silence|reverse")),
                }
            }
            let buf = craft_audio::AudioBuffer { sample_rate: sr.hz(), channels: audio };
            let new_name = format!("{}-{}", clip.name, short_name(&process));
            let s = e.session_mut();
            let src = crate::io::add_source(s, &new_name, buf, None, FileFormat::Wav);
            let mut nc: soundcraft_model::Clip = clip;
            nc.name = new_name;
            nc.content = ClipContent::Audio { source: src, offset: 0 };
            super::more_util::replace_clip(s, track, soundcraft_model::ClipId(id), nc);
            done += 1;
        }
    }
    Ok(json!({"processed": done, "process": process}))
}

/// A short name for the process, for the rendered source's file name.
fn short_name(process: &str) -> String {
    match process {
        "gain" => "gain".to_string(),
        "silence" => "silence".to_string(),
        "reverse" => "reverse".to_string(),
        other => other.chars().take(12).collect(),
    }
}

/// `p["key"]` as a finite f64, or 0.
fn f64_or(p: &Value, key: &str, default: f64) -> f64 {
    p.get(key).and_then(Value::as_f64).filter(|v| v.is_finite()).unwrap_or(default)
}

/// Bake the preview insert into the selection: render the track strip (clips through the
/// insert, pre-fader) over the selection, replace the selection with the rendered clip, and
/// remove the preview insert. One undo step for the whole commit.
fn commit_preview(e: &mut Engine, p: &Value) -> Result<Value> {
    let sel = e.session().edit.selection;
    if sel.is_empty() {
        return Err(bad("waveform.commit_preview", "selection is empty"));
    }
    let slot = p.get("slot").and_then(Value::as_u64).unwrap_or(0) as usize;
    let track = *e.session().edit.selected_tracks.first().ok_or_else(|| bad("waveform.commit_preview", "select the Waveform track first"))?;
    let plugin = {
        let s = e.session();
        s.track(track)
            .and_then(|t| t.mixer.inserts.get(slot))
            .and_then(Option::as_ref)
            .map(|ins| ins.plugin.clone())
            .ok_or_else(|| bad("waveform.commit_preview", "no preview insert in that slot"))?
    };
    let name = e.session().track(track).map_or("preview".to_string(), |t| format!("{}-{}", t.name, plugin));
    // The track strip pre-fader: clips, inserts, plugin automation, no fader or pan.
    let audio = soundcraft_mix::render_track_pre_fader(e.session(), track, sel);
    let frames = audio.first().map_or(0, Vec::len);
    if frames == 0 || audio.iter().any(|ch| ch.len() as i64 != sel.len()) {
        return Err(bad("waveform.commit_preview", "the preview rendered nothing for the selection"));
    }
    let s = e.session_mut();
    let src = crate::io::add_source(s, &name, craft_audio::AudioBuffer { sample_rate: s.sample_rate.hz(), channels: audio }, None, FileFormat::Wav);
    let cid = s.new_clip_id();
    crate::edit::place_clip(s, track, Clip::audio(cid, name, src, 0, sel.start, sel.len()));
    if let Some(tr) = s.track_mut(track)
        && let Some(ins) = tr.mixer.inserts.get_mut(slot)
    {
        *ins = None;
    }
    Ok(json!({"rendered": frames, "plugin": plugin}))
}
