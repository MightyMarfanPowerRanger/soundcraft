//! The Waveform window: an Audition-style editor for one audio file.
//!
//! The document is the scratch session `waveform.open` built (one audio track,
//! one clip at zero). Every interaction goes through ordinary engine commands,
//! so undo, scripting and the control channel cover the window for free.
//! Phase 1 scope: ruler, zoom/scroll, waveform drawing, transport, click-to-seek.

use crate::SoundApp;
use crate::edit_window::{COLUMN_W, RULER_H, sample_at, x_of};
use crate::theme::{Tokens, mono, regular};
use egui::{Align2, Rect, Sense, Stroke, pos2, vec2};
use serde_json::json;
use soundcraft_model::{Clip, ClipContent, Session, SourceAudio, TrackKind};
use soundcraft_time::{Samples, TimeFormat};
use std::sync::Arc;

/// The window: toolbar on top (shared with the Edit window), a status strip, and the document.
pub fn show(app: &mut SoundApp, ui: &mut egui::Ui) {
    let t = Tokens::current();
    egui::Panel::top("waveform_toolbar").exact_size(crate::toolbar::HEIGHT).frame(egui::Frame::NONE.fill(t.toolbar_bg)).show(ui, |ui| {
        crate::toolbar::show(app, ui);
    });
    egui::Panel::bottom("waveform_status").exact_size(22.0).frame(egui::Frame::NONE.fill(t.toolbar_bg)).show(ui, |ui| status_bar(app, ui));
    central(app, ui);
}

/// One opened file: the scratch session's single clip and its decoded audio.
struct Doc {
    name: String,
    clip: Clip,
    audio: Arc<SourceAudio>,
    sample_rate: u32,
}

fn doc(app: &SoundApp) -> Option<Doc> {
    let s = app.engine.session();
    let track = s.tracks.iter().find(|t| matches!(t.kind, TrackKind::Audio))?;
    let clip = track.clips().first()?.clone();
    let ClipContent::Audio { source, .. } = &clip.content else { return None };
    let audio = s.pool.get(*source)?.clone();
    Some(Doc { name: s.name.clone(), clip, audio, sample_rate: s.sample_rate.hz() })
}

fn central(app: &mut SoundApp, ui: &mut egui::Ui) {
    let Some(doc) = doc(app) else {
        ui.centered_and_justified(|ui| {
            ui.label(crate::localization::text("No waveform document. File › Open Waveform… (Cmd+Shift+O) opens one audio file here."));
        });
        return;
    };
    let t = Tokens::current();
    let full = ui.max_rect();
    let tl = Rect::from_min_max(pos2(full.min.x + COLUMN_W, full.min.y), full.max);
    let ruler = Rect::from_min_max(tl.min, pos2(tl.max.x, tl.min.y + RULER_H));
    let lane = Rect::from_min_max(pos2(tl.min.x, tl.min.y + RULER_H), tl.max);
    let header = Rect::from_min_max(full.min, pos2(full.min.x + COLUMN_W, full.max.y));
    header_column(app, ui, header, &doc);

    // Draw: ruler, waveform, playhead.
    let playhead_at = app.position();
    {
        let s = app.engine.session();
        draw_ruler(ui, s, ruler);
        let body = lane.shrink(3.0);
        let wave = t.text;
        crate::waveform::draw(
            crate::waveform::Canvas { painter: &ui.painter().with_clip_rect(lane), s, tl },
            &doc.clip,
            &doc.audio,
            crate::waveform::lanes(&doc.audio),
            body,
            wave,
        );
        let x = x_of(s, tl, playhead_at);
        if x >= ruler.min.x && x <= lane.max.x {
            ui.painter().line_segment([pos2(x, ruler.min.y), pos2(x, lane.max.y)], Stroke::new(1.0, t.accent));
            ui.painter().circle_filled(pos2(x, ruler.center().y), 2.5, t.accent);
        }
    }

    // Interactions: click/drag seeks; wheel scrolls; cmd-wheel zooms at the pointer.
    let timeline = ruler.union(lane);
    let resp = ui.interact(timeline, ui.scope_id().with("waveform_timeline"), Sense::click_and_drag());
    if (resp.clicked() || resp.dragged())
        && let Some(p) = resp.interact_pointer_pos()
    {
        let at = sample_at(app.engine.session(), tl, p.x).max(0);
        let _ = app.run("transport.locate", json!({"at": at}));
    }
    let hover = ui.ctx().input(|i| i.pointer.hover_pos()).filter(|h| timeline.contains(*h));
    if let Some(h) = hover {
        let (dx, dy, cmd) = ui.ctx().input(|i| (i.smooth_scroll_delta.x, i.smooth_scroll_delta.y, i.modifiers.command));
        if cmd && dy != 0.0 {
            let factor = if dy > 0.0 { 0.8 } else { 1.25 };
            let _ = app.run("view.zoom_by", json!({"factor": factor, "x": f64::from(h.x - tl.min.x)}));
        } else if dy != 0.0 || dx != 0.0 {
            let _ = app.run("view.scroll", json!({"by_px": f64::from(dy + dx)}));
        }
    }
}

/// The left column: file identity and the way back to the Edit window.
fn header_column(app: &mut SoundApp, ui: &egui::Ui, r: Rect, doc: &Doc) {
    let t = Tokens::current();
    let p = ui.painter();
    p.rect_filled(r, 0.0, t.panel_bg);
    let mut y = r.min.y + 8.0;
    let back = ui.interact(Rect::from_min_size(pos2(r.min.x + 8.0, y), vec2(96.0, 20.0)), ui.scope_id().with("waveform_back"), Sense::click());
    p.rect(back.rect, 3.0, t.button_border, Stroke::new(1.0, t.button_border), egui::StrokeKind::Inside);
    p.text(back.rect.center(), Align2::CENTER_CENTER, crate::localization::text("◀ Edit Window"), regular(10.0), t.text);
    if back.clicked() {
        let _ = app.run("window.edit", json!({}));
    }
    y += 28.0;
    p.text(pos2(r.min.x + 8.0, y), Align2::LEFT_TOP, &doc.name, crate::theme::bold(12.0), t.text);
    y += 18.0;
    let info = format!(
        "{} ch · {} Hz · {}",
        doc.audio.buffer.channels.len(),
        doc.sample_rate,
        app.engine.session().format_position(doc.clip.length, TimeFormat::MinSecs)
    );
    let info = crate::localization::text(&info);
    p.text(pos2(r.min.x + 8.0, y), Align2::LEFT_TOP, info, mono(9.5), t.text_dim);
    y += 28.0;
    for line in ["drag: seek", "wheel: scroll", "cmd+wheel: zoom", "cmd+]: zoom in", "cmd+[: zoom out"] {
        p.text(pos2(r.min.x + 8.0, y), Align2::LEFT_TOP, crate::localization::text(line), mono(9.0), t.text_dim);
        y += 13.0;
    }
}

/// The time ruler over the waveform: ticks at a 1/2/5×10ⁿ step that keeps labels readable.
fn draw_ruler(ui: &egui::Ui, s: &Session, ruler: Rect) {
    let t = Tokens::current();
    let p = ui.painter();
    p.rect_filled(ruler, 0.0, t.ruler_bg);
    let spp = s.edit.zoom.samples_per_px.max(0.01);
    let step = nice_step(spp * 150.0);
    let end = s.edit.zoom.scroll + soundcraft_time::to_samples(f64::from(ruler.width()) * spp);
    let mut at = ((s.edit.zoom.scroll as f64 / step).floor() * step) as Samples;
    while at <= end {
        let x = x_of(s, ruler, at);
        p.line_segment([pos2(x, ruler.min.y), pos2(x, ruler.max.y)], Stroke::new(1.0, t.ruler_tick));
        p.text(pos2(x + 3.0, ruler.center().y), Align2::LEFT_CENTER, s.format_position(at, TimeFormat::MinSecs), regular(9.0), t.ruler_text);
        at += step as Samples;
    }
    p.line_segment([pos2(ruler.min.x, ruler.max.y), pos2(ruler.max.x, ruler.max.y)], Stroke::new(1.0, t.border));
}

/// The smallest 1/2/5×10ⁿ step at or above `min` (samples per tick).
fn nice_step(min: f64) -> f64 {
    let pow = 10f64.powf(min.max(1.0).log10().floor());
    for m in [1.0, 2.0, 5.0] {
        if m * pow >= min {
            return m * pow;
        }
    }
    10.0 * pow
}

/// The bottom strip: file name, position, length and zoom.
fn status_bar(app: &mut SoundApp, ui: &egui::Ui) {
    let t = Tokens::current();
    let p = ui.painter();
    let r = ui.max_rect();
    p.rect_filled(r, 0.0, t.toolbar_bg);
    let s = app.engine.session();
    let pos = app.position();
    let text = format!(
        "{} · {} / {} · 1 px = {:.1} samples",
        s.name,
        s.format_position(pos, TimeFormat::MinSecs),
        s.format_position(s.content_end(), TimeFormat::MinSecs),
        s.edit.zoom.samples_per_px
    );
    p.text(pos2(r.min.x + 8.0, r.center().y), Align2::LEFT_CENTER, text, mono(9.5), t.text_dim);
}
