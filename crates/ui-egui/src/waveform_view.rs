//! The Waveform window: an Audition-style editor for one audio file.
//!
//! The document is the scratch session `waveform.open` built (one audio track,
//! one clip at zero). Every interaction goes through ordinary engine commands,
//! so undo, scripting and the control channel cover the window for free.
//! Phase 1 scope: ruler, zoom/scroll, waveform drawing, transport, click-to-seek.

use crate::SoundApp;
use crate::edit_window::{COLUMN_W, RULER_H, sample_at, x_of};
use crate::theme::{Tokens, mono, regular};
use egui::{Align2, Pos2, Rect, Sense, Stroke, pos2, vec2};
use serde_json::{Value, json};
use soundcraft_model::{Clip, ClipContent, Session, SourceAudio, TrackKind};
use soundcraft_time::{Samples, TimeFormat};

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
    /// All clips on the scratch track (edits split the original clip).
    clips: Vec<Clip>,
    sample_rate: u32,
    /// The scratch session's one audio track (for `edit.select`).
    track: u64,
}

fn doc(app: &SoundApp) -> Option<Doc> {
    let s = app.engine.session();
    let track = s.tracks.iter().find(|t| matches!(t.kind, TrackKind::Audio))?;
    let clips = track.clips().to_vec();
    if clips.is_empty() {
        return None;
    }
    Some(Doc { name: s.name.clone(), clips, sample_rate: s.sample_rate.hz(), track: track.id.0 })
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

    // Draw: ruler, all clips' waveforms, selection, playhead.
    let playhead_at = app.position();
    {
        let s = app.engine.session();
        draw_ruler(ui, s, ruler);
        let wave = t.text;
        for clip in &doc.clips {
            let ClipContent::Audio { source, .. } = &clip.content else { continue };
            let Some(audio) = s.pool.get(*source) else { continue };
            let x0 = x_of(s, tl, clip.start).max(lane.min.x);
            let x1 = x_of(s, tl, clip.start.saturating_add(clip.length)).min(lane.max.x);
            if x1 <= lane.min.x || x0 >= lane.max.x {
                continue;
            }
            let body = Rect::from_min_max(pos2(x0, lane.min.y + 3.0), pos2(x1, lane.max.y - 3.0));
            crate::waveform::draw(
                crate::waveform::Canvas { painter: &ui.painter().with_clip_rect(lane), s, tl },
                clip,
                audio,
                crate::waveform::lanes(audio),
                body,
                wave,
            );
            draw_clip_fades(ui, s, tl, clip, x0, x1, lane);
        }
        draw_selection(ui, s, tl, ruler, lane, t.accent);
        let x = x_of(s, tl, playhead_at);
        if x >= ruler.min.x && x <= lane.max.x {
            ui.painter().line_segment([pos2(x, ruler.min.y), pos2(x, lane.max.y)], Stroke::new(1.0, t.accent));
            ui.painter().circle_filled(pos2(x, ruler.center().y), 2.5, t.accent);
        }
    }

    // Interactions: click seeks; drag selects (shift: snap to zero crossings); wheel scrolls;
    // cmd-wheel zooms at the pointer.
    let timeline = ruler.union(lane);
    let resp = ui.interact(timeline, ui.scope_id().with("waveform_timeline"), Sense::click_and_drag());
    let anchor_key = ui.scope_id().with("waveform_sel_anchor");
    if resp.drag_started()
        && let Some(p) = resp.interact_pointer_pos()
    {
        let at = sample_at(app.engine.session(), tl, p.x).max(0);
        ui.ctx().memory_mut(|m| m.data.insert_temp(anchor_key, at));
    }
    if resp.dragged()
        && let Some(p) = resp.interact_pointer_pos()
    {
        let s = app.engine.session();
        let at = sample_at(s, tl, p.x).max(0);
        let shift = ui.ctx().input(|i| i.modifiers.shift);
        let anchor = ui.ctx().memory(|m| m.data.get_temp::<Samples>(anchor_key)).unwrap_or(at);
        let (mut start, mut end) = (anchor.min(at), anchor.max(at));
        if shift && start != end {
            let spp = s.edit.zoom.samples_per_px;
            let window = ((spp * 10.0) as Samples + 32).max(2);
            start = snap_edge(s, &doc, start, window);
            end = snap_edge(s, &doc, end, window);
        }
        let _ = app.run("edit.select", json!({"tracks": [doc.track], "start": start, "end": end}));
    }
    if resp.drag_stopped() {
        ui.ctx().memory_mut(|m| m.data.remove::<Samples>(anchor_key));
    }
    if resp.clicked()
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
fn header_column(app: &mut SoundApp, ui: &mut egui::Ui, r: Rect, doc: &Doc) {
    let t = Tokens::current();
    let p = ui.painter();
    p.rect_filled(r, 0.0, t.panel_bg);
    let mut y = r.min.y + 8.0;
    let back = ui.interact(Rect::from_min_size(pos2(r.min.x + 8.0, y), vec2(60.0, 20.0)), ui.scope_id().with("waveform_back"), Sense::click());
    p.rect(back.rect, 3.0, t.button_border, Stroke::new(1.0, t.button_border), egui::StrokeKind::Inside);
    p.text(back.rect.center(), Align2::CENTER_CENTER, crate::localization::text("◀ Edit"), regular(10.0), t.text);
    if back.clicked() {
        let _ = app.run("window.edit", json!({}));
    }
    let save = ui.interact(Rect::from_min_size(pos2(r.min.x + 72.0, y), vec2(32.0, 20.0)), ui.scope_id().with("waveform_save"), Sense::click());
    p.rect(save.rect, 3.0, t.button_border, Stroke::new(1.0, t.button_border), egui::StrokeKind::Inside);
    p.text(save.rect.center(), Align2::CENTER_CENTER, crate::localization::text("Save"), regular(10.0), t.text);
    if save.clicked() {
        let _ = app.run("waveform.save", json!({}));
    }
    y += 28.0;
    p.text(pos2(r.min.x + 8.0, y), Align2::LEFT_TOP, &doc.name, crate::theme::bold(12.0), t.text);
    y += 28.0;
    let (channels, length) = {
        let s = app.engine.session();
        let channels = doc
            .clips
            .first()
            .and_then(|c| match &c.content {
                ClipContent::Audio { source, .. } => s.pool.get(*source).map(|a| a.buffer.channels.len()),
                _ => None,
            })
            .unwrap_or(0);
        (channels, s.content_end())
    };
    let info = format!("{channels} ch · {} Hz · {}", doc.sample_rate, app.engine.session().format_position(length, TimeFormat::MinSecs));
    let info = crate::localization::text(&info);
    p.text(pos2(r.min.x + 8.0, y), Align2::LEFT_TOP, info, mono(9.5), t.text_dim);
    y += 28.0;
    for line in [
        "drag: select",
        "shift+drag: zero crossing",
        "click: seek",
        "wheel: scroll",
        "cmd+wheel: zoom",
        "cmd+x/c/v: cut/copy/paste",
        "delete: clear",
        "cmd+e: separate",
    ] {
        p.text(pos2(r.min.x + 8.0, y), Align2::LEFT_TOP, crate::localization::text(line), mono(9.0), t.text_dim);
        y += 13.0;
    }
    y += 6.0;
    p.text(pos2(r.min.x + 8.0, y), Align2::LEFT_TOP, crate::localization::text("SELECTION"), crate::theme::bold(9.5), t.text_dim);
    y += 13.0;
    let sel_active = !app.engine.session().edit.selection.is_empty();
    let bx = r.min.x + 8.0;
    for (id, label, cmd) in [
        ("wf_silence", "Silence", json!({"process": "silence"})),
        ("wf_amp_down", "Amp −6 dB", json!({"process": "gain", "db": -6.0})),
        ("wf_amp_up", "Amp +6 dB", json!({"process": "gain", "db": 6.0})),
        ("wf_reverse", "Reverse", json!({"process": "reverse"})),
    ] {
        let btn = Rect::from_min_size(pos2(bx, y), vec2(96.0, 18.0));
        let resp = ui.interact(btn, ui.scope_id().with(id), Sense::click());
        p.rect_filled(btn, 3.0, if sel_active && resp.hovered() { t.button_hi } else { t.button });
        if resp.hovered() && sel_active {
            p.rect_stroke(btn, 3.0, Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
        }
        p.text(btn.center(), Align2::CENTER_CENTER, crate::localization::text(label), regular(9.5), if sel_active { t.text } else { t.text_dim });
        if sel_active && resp.clicked() {
            let _ = app.run("waveform.process", cmd);
        }
        y += 21.0;
    }
    for (id, label, side) in [("wf_fade_in", "Fade In", "in"), ("wf_fade_out", "Fade Out", "out")] {
        let btn = Rect::from_min_size(pos2(bx, y), vec2(96.0, 18.0));
        let resp = ui.interact(btn, ui.scope_id().with(id), Sense::click());
        p.rect_filled(btn, 3.0, if sel_active && resp.hovered() { t.button_hi } else { t.button });
        if resp.hovered() && sel_active {
            p.rect_stroke(btn, 3.0, Stroke::new(1.0, t.accent), egui::StrokeKind::Inside);
        }
        p.text(btn.center(), Align2::CENTER_CENTER, crate::localization::text(label), regular(9.5), if sel_active { t.text } else { t.text_dim });
        if sel_active && resp.clicked() {
            selection_fade(app, doc, side);
        }
        y += 21.0;
    }
    y += 10.0;
    p.text(pos2(r.min.x + 8.0, y), Align2::LEFT_TOP, crate::localization::text("EFFECTS"), crate::theme::bold(9.5), t.text_dim);
    y += 14.0;
    let fx = Rect::from_min_max(pos2(r.min.x + 4.0, y), pos2(r.max.x - 4.0, r.max.y - 4.0));
    ui.put(fx, |ui: &mut egui::Ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        egui::ScrollArea::vertical().id_salt("wf_fx_scroll").show(ui, |ui| fx_section(app, ui, doc));
        ui.allocate_rect(fx, Sense::hover())
    });
}

/// The preview panel: pick a built-in plugin, hear it live on the track while the selection
/// loops, adjust its parameters, then Apply to bake it into the selection (or Remove to drop it).
fn fx_section(app: &mut SoundApp, ui: &mut egui::Ui, doc: &Doc) {
    // The built-in plugin list, fetched once and cached in egui temp memory.
    let plugins_key = ui.scope_id().with("wf_fx_plugins");
    let plugins: Vec<(String, String)> = ui.ctx().memory(|m| m.data.get_temp(plugins_key)).unwrap_or_else(|| {
        let list = app
            .run("engine.plugins", json!({}))
            .ok()
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|p| {
                let id = p.get("id")?.as_str()?.to_string();
                let name = p.get("name")?.as_str()?.to_string();
                (!p.get("instrument").and_then(Value::as_bool).unwrap_or(false)).then_some((id, name))
            })
            .collect::<Vec<_>>();
        ui.ctx().memory_mut(|m| m.data.insert_temp(plugins_key, list.clone()));
        list
    });
    let preview: Option<(String, bool, Vec<(String, f32)>)> = {
        let s = app.engine.session();
        s.tracks
            .iter()
            .find(|t| t.id.0 == doc.track)
            .and_then(|t| t.mixer.inserts.first())
            .and_then(Option::as_ref)
            .map(|ins| (ins.plugin.clone(), ins.bypass, ins.params.iter().map(|(k, v)| (k.clone(), *v)).collect()))
    };
    let chosen_key = ui.scope_id().with("wf_fx_chosen");
    let mut chosen: Option<String> = ui.ctx().memory(|m| m.data.get_temp(chosen_key)).flatten();
    let current = preview.as_ref().map(|(p, _, _)| p.clone());
    let shown = chosen.clone().or_else(|| current.clone()).unwrap_or_default();
    let mut pick: Option<String> = None;
    egui::ComboBox::from_id_salt("wf_fx_picker")
        .selected_text(if shown.is_empty() { "Choose effect…".to_string() } else { shown.clone() })
        .width(96.0)
        .show_ui(ui, |ui| {
            for (id, name) in &plugins {
                if ui.selectable_label(chosen.as_ref() == Some(id), name).clicked() {
                    pick = Some(id.clone());
                }
            }
        });
    if let Some(id) = pick {
        chosen = Some(id.clone());
        ui.ctx().memory_mut(|m| m.data.insert_temp(chosen_key, Some(id.clone())));
        let _ = app.run("mix.insert", json!({"track": doc.track, "slot": 0, "plugin": id}));
        return;
    }
    let Some((plugin, bypass, params)) = preview else {
        if chosen.is_some() {
            // The picker holds a choice the session lost (e.g. after Apply): offer it again.
            if ui.button("Preview").clicked() {
                let id = chosen.clone().unwrap_or_default();
                let _ = app.run("mix.insert", json!({"track": doc.track, "slot": 0, "plugin": id}));
            }
        }
        return;
    };
    let mut changes: Vec<(String, f32)> = Vec::new();
    if let Some(info) = soundcraft_dsp::plugin_info(&plugin) {
        for p in info.params {
            let v = params.iter().find(|(k, _)| *k == p.id).map_or(p.default, |(_, v)| *v);
            let mut wide = v as f64;
            let resp = crate::widgets::FineSlider::new(&mut wide, p.min as f64..=p.max as f64)
                .text(p.name)
                .show_value(true)
                .default_value(p.default as f64)
                .show(ui);
            if resp.changed() {
                changes.push((p.id.to_string(), wide as f32));
            }
        }
    }
    for (param, value) in changes {
        let _ = app.run("mix.insert_param", json!({"track": doc.track, "slot": 0, "param": param, "value": value}));
    }
    ui.horizontal(|ui| {
        if ui.button(if bypass { "Unbypass" } else { "Bypass" }).clicked() {
            let _ = app.run("mix.insert_bypass", json!({"track": doc.track, "slot": 0}));
        }
        if ui.button("Apply").clicked() {
            let _ = app.run("waveform.commit_preview", json!({}));
        }
        if ui.button("Remove").clicked() {
            let _ = app.run("mix.insert_remove", json!({"track": doc.track, "slot": 0}));
        }
    });
}

/// Apply a fade at one selection edge: separate the clip at both edges, then fade the middle
/// clip's matching side (equal power, at most a quarter of the selection or 100 ms).
fn selection_fade(app: &mut SoundApp, doc: &Doc, side: &str) {
    let (start, end, sr) = {
        let s = app.engine.session();
        (s.edit.selection.start, s.edit.selection.end, s.sample_rate.hz())
    };
    if start >= end {
        return;
    }
    let _ = app.run("edit.separate", json!({"tracks": [doc.track], "start": start, "end": end}));
    let middle = {
        let s = app.engine.session();
        s.tracks
            .iter()
            .find(|t| t.id.0 == doc.track)
            .and_then(|t| {
                t.clips().iter().find(|c| match side {
                    // Fade in: the clip beginning at the selection start.
                    "in" => c.start == start,
                    // Fade out: the clip ending at the selection end.
                    _ => c.start.saturating_add(c.length) == end,
                })
            })
            .map(|c| c.id.0)
    };
    let Some(clip) = middle else { return };
    let length = ((end - start) / 4).max(1).min(i64::from(sr) / 10);
    let _ = app.run("edit.fades_create", json!({"clip": clip, "side": side, "length": length, "shape": "equal power"}));
}

/// The clip's fade envelopes, drawn over its waveform as the Edit window draws them.
fn draw_clip_fades(ui: &egui::Ui, s: &Session, tl: Rect, clip: &Clip, x0: f32, x1: f32, lane: Rect) {
    let body = Rect::from_min_max(pos2(x0, lane.min.y + 3.0), pos2(x1, lane.max.y - 3.0));
    let col = egui::Color32::from_rgba_unmultiplied(255, 255, 255, 90);
    let ppp = ui.ctx().pixels_per_point();
    for (side, fade) in [(true, clip.fade_in), (false, clip.fade_out)] {
        if fade.len <= 0 {
            continue;
        }
        let (a, b) =
            if side { (x0, x_of(s, tl, clip.start.saturating_add(fade.len))) } else { (x_of(s, tl, clip.end().saturating_sub(fade.len)), x1) };
        let pts = fade_curve(fade, side, a, b, body, ppp);
        ui.painter().with_clip_rect(lane).add(egui::Shape::line(pts, Stroke::new(1.2, col)));
    }
}

/// The fade curve from `a` to `b` in pixels, sampled at physical-pixel resolution (as the Edit window does).
fn fade_curve(fade: soundcraft_model::Fade, fade_in: bool, a: f32, b: f32, body: Rect, pixels_per_point: f32) -> Vec<Pos2> {
    let scale = if pixels_per_point.is_finite() { pixels_per_point.clamp(0.5, 4.0) } else { 1.0 };
    let extent = (b - a).abs().max(body.height().abs()) * scale;
    let extent = if extent.is_finite() { extent.clamp(64.0, 4096.0) } else { 64.0 };
    let narrow = ((b - a).abs() * scale * 4.0).ceil() + 1.0;
    let segments = (extent.min(narrow).max(2.0).ceil() as usize).div_ceil(2) * 2;
    (0..=segments)
        .map(|i| {
            let k = i as f32 / segments as f32;
            pos2(a + (b - a) * k, body.max.y - body.height() * fade.gain(if fade_in { k } else { 1.0 - k }))
        })
        .collect()
}

/// The edit selection over the waveform: translucent fill, marker strip in the ruler, edge lines.
fn draw_selection(ui: &egui::Ui, s: &Session, tl: Rect, ruler: Rect, lane: Rect, accent: egui::Color32) {
    let sel = s.edit.selection;
    if sel.is_empty() {
        return;
    }
    let (x0, x1) = (x_of(s, tl, sel.start).max(tl.min.x), x_of(s, tl, sel.end).min(tl.max.x));
    if x1 <= x0 {
        return;
    }
    let p = ui.painter();
    p.rect_filled(Rect::from_min_max(pos2(x0, lane.min.y), pos2(x1, lane.max.y)), 0.0, accent.gamma_multiply(0.16));
    p.rect_filled(Rect::from_min_max(pos2(x0, ruler.min.y + 2.0), pos2(x1, ruler.max.y - 2.0)), 2.0, accent);
    for x in [x0, x1] {
        p.line_segment([pos2(x, ruler.min.y), pos2(x, lane.max.y)], Stroke::new(1.0, accent));
    }
}

/// The sample nearest to `at` where the audio under it crosses zero, within `window` samples.
/// Uses the clip containing `at`; returns `at` unchanged when there is none or it is flat.
fn snap_edge(s: &Session, doc: &Doc, at: Samples, window: Samples) -> Samples {
    let Some(clip) = doc.clips.iter().find(|c| at >= c.start && at < c.start.saturating_add(c.length)) else {
        return at;
    };
    let ClipContent::Audio { source, .. } = &clip.content else { return at };
    let Some(audio) = s.pool.get(*source) else { return at };
    snap_to_zero_crossing(audio, at - clip.start, window).saturating_add(clip.start)
}

/// The sample nearest to `at` where the waveform crosses zero, within `window` samples.
/// Works on the first channel; returns `at` unchanged when the audio is streamed or flat.
fn snap_to_zero_crossing(audio: &SourceAudio, at: Samples, window: Samples) -> Samples {
    let Some(ch0) = audio.buffer.channels.first() else { return at };
    let len = ch0.len() as Samples;
    if len < 2 {
        return at;
    }
    let lo = (at - window).max(0);
    let hi = (at + window).min(len - 2);
    let mut best: Option<(Samples, Samples)> = None;
    for i in lo..=hi {
        let (a, b) = (ch0[i as usize], ch0[(i + 1) as usize]);
        if (a <= 0.0 && b >= 0.0) || (a >= 0.0 && b <= 0.0) {
            let d = (i - at).abs();
            if best.is_none_or(|(bd, _)| d < bd) {
                best = Some((d, i));
            }
        }
    }
    best.map_or(at, |(_, i)| i + 1)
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
    let mut text = format!(
        "{} · {} / {} · 1 px = {:.1} samples",
        s.name,
        s.format_position(pos, TimeFormat::MinSecs),
        s.format_position(s.content_end(), TimeFormat::MinSecs),
        s.edit.zoom.samples_per_px
    );
    let sel = s.edit.selection;
    if !sel.is_empty() {
        text.push_str(&format!(
            " · Sel {}–{} ({})",
            s.format_position(sel.start, TimeFormat::MinSecs),
            s.format_position(sel.end, TimeFormat::MinSecs),
            s.format_position(sel.len(), TimeFormat::MinSecs)
        ));
    }
    p.text(pos2(r.min.x + 8.0, r.center().y), Align2::LEFT_CENTER, text, mono(9.5), t.text_dim);
}

#[cfg(test)]
mod tests {
    use super::snap_to_zero_crossing;
    use soundcraft_model::SourceAudio;

    /// A 1 kHz sine at 48 kHz: one cycle every 48 samples, crossings every 24.
    fn sine(frames: usize) -> SourceAudio {
        let mut b = craft_audio::AudioBuffer::new(48_000, 1, frames);
        for (i, s) in b.channels[0].iter_mut().enumerate() {
            *s = (std::f32::consts::TAU * i as f32 / 48.0).sin();
        }
        SourceAudio::new(b)
    }

    #[test]
    fn snaps_to_the_nearest_zero_crossing() {
        let audio = sine(1000);
        // Crossings sit at pairs (23,24), (47,48), ... Nearest to 50 is (47,48) -> 48.
        assert_eq!(snap_to_zero_crossing(&audio, 50, 20), 48);
        assert_eq!(snap_to_zero_crossing(&audio, 47, 20), 48);
    }

    #[test]
    fn leaves_the_edge_alone_without_a_crossing() {
        let audio = sine(1000);
        // First crossing pair is (23,24); the window reaches it, so it snaps.
        assert_eq!(snap_to_zero_crossing(&audio, 30, 10), 24);
        // A window too small to reach a crossing returns the sample unchanged.
        assert_eq!(snap_to_zero_crossing(&audio, 30, 5), 30);
    }

    #[test]
    fn flat_or_missing_audio_does_not_move() {
        let mut b = craft_audio::AudioBuffer::new(48_000, 1, 100);
        b.channels[0].fill(0.5);
        assert_eq!(snap_to_zero_crossing(&SourceAudio::new(b), 40, 100), 40);
        let empty = SourceAudio::new(craft_audio::AudioBuffer::new(48_000, 0, 0));
        assert_eq!(snap_to_zero_crossing(&empty, 40, 100), 40);
    }
}
