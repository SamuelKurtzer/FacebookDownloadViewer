//! Full-size media viewing: an overlay above the graph with a filmstrip gallery, paging
//! through a thread's or a person's photos.

use eframe::egui;
use egui::{Color32, Key, Rect, Sense, Stroke, Vec2};
use std::path::{Path, PathBuf};

use crate::video;

use crate::graph::{Graph, MediaItem, MediaOwner};

/// Cap on how many items one lightbox session lists. Even the biggest thread here holds
/// ~5.5k photos, so this is generous, but it stops a pathological export stalling the open.
const MAX_ITEMS: usize = 20_000;

/// How many decoded textures to keep either side of the current item. egui's image cache
/// has no ceiling of its own and this export holds ~11GB of media, so anything outside
/// the window — and outside the visible filmstrip — is released.
const KEEP: usize = 4;

const STRIP_WIDTH: f32 = 168.0;
const STRIP_ROW: f32 = 96.0;

/// What the lightbox wants the app to do once the frame is over.
pub enum Outcome {
    Stay,
    Close,
    /// Jump to the message that carried the current item.
    JumpToMessage {
        thread: u32,
        message_id: i64,
        ts: i64,
    },
}

pub struct Lightbox {
    pub items: Vec<MediaItem>,
    pub index: usize,
    /// URIs currently held in egui's texture cache, so they can be released on move.
    loaded: Vec<String>,
    /// Filmstrip rows on screen this frame; their textures must not be released.
    strip_visible: std::ops::Range<usize>,
    /// The selection moved by keyboard or click, so the filmstrip should follow it.
    follow_selection: bool,
    /// Decoder for the current item, when it is a video.
    player: Option<video::Player>,
    /// Index the player belongs to, so moving off a video tears it down.
    player_for: Option<usize>,
    /// Texture the video frames are uploaded into, reused across frames.
    frame_tex: Option<egui::TextureHandle>,
    /// Set when a video failed to open, so the failure is shown rather than retried
    /// every frame.
    player_error: Option<String>,
    /// Export root, so item paths can be resolved without threading it through.
    root: PathBuf,
}

impl Lightbox {
    pub fn open(g: &Graph, owner: MediaOwner, start: Option<&str>, root: &Path) -> Option<Self> {
        let items = g.media_list(owner, MAX_ITEMS).ok()?;
        if items.is_empty() {
            return None;
        }
        let index =
            start.and_then(|p| items.iter().position(|i| i.path == p)).unwrap_or(items.len() - 1);
        Some(Lightbox {
            items,
            index,
            loaded: Vec::new(),
            strip_visible: 0..0,
            follow_selection: true,
            player: None,
            player_for: None,
            frame_tex: None,
            player_error: None,
            root: root.to_path_buf(),
        })
    }

    fn step(&mut self, delta: i64) {
        let n = self.items.len() as i64;
        self.index = (((self.index as i64 + delta) % n + n) % n) as usize;
        self.follow_selection = true;
    }

    /// Start or tear down the decoder so it always matches the selected item. Moving off
    /// a video kills its ffmpeg processes via `Player`'s drop.
    fn sync_player(&mut self) {
        if self.player_for == Some(self.index) {
            return;
        }
        self.player = None;
        self.player_for = Some(self.index);
        self.player_error = None;

        let item = &self.items[self.index];
        if item.kind != "video" {
            return;
        }
        if !video::available() {
            self.player_error = Some(
                "ffmpeg not found — release archives bundle it next to the executable, \
                 or install it and put it on PATH"
                    .into(),
            );
            return;
        }
        match video::Player::open(&self.root.join(&item.path)) {
            Ok(p) => self.player = Some(p),
            Err(e) => self.player_error = Some(e.to_string()),
        }
    }

    /// Draw the overlay. Returns false when it should close.
    ///
    /// `forget` collects textures that are no longer needed. They are *not* released
    /// here: egui has already queued draw commands referencing them this frame, and
    /// destroying a texture before `Queue::submit` is a wgpu validation error. The caller
    /// drains the queue at the top of the next frame instead.
    pub fn show(&mut self, ctx: &egui::Context, forget: &mut Vec<String>) -> Outcome {
        let media_root = &self.root.clone();
        let mut open = true;
        let mut outcome = Outcome::Stay;
        self.sync_player();

        // Keys are read before the panel so they work regardless of what has focus.
        ctx.input(|i| {
            if i.key_pressed(Key::Escape) {
                open = false;
            }
            let mut d = 0i64;
            if i.key_pressed(Key::ArrowRight) || i.key_pressed(Key::ArrowDown) {
                d += 1;
            }
            if i.key_pressed(Key::ArrowLeft) || i.key_pressed(Key::ArrowUp) {
                d -= 1;
            }
            if i.key_pressed(Key::Home) {
                self.index = 0;
                self.follow_selection = true;
            }
            if i.key_pressed(Key::End) {
                self.index = self.items.len() - 1;
                self.follow_selection = true;
            }
            if d != 0 {
                self.step(d);
            }
        });

        let screen = ctx.screen_rect();
        let has_strip = self.items.len() > 1;
        let strip_w = if has_strip { STRIP_WIDTH } else { 0.0 };
        let strip_rect = Rect::from_min_size(
            screen.right_top() - Vec2::new(strip_w, 0.0),
            Vec2::new(strip_w, screen.height()),
        );
        let stage = Rect::from_min_max(screen.min, screen.max - Vec2::new(strip_w, 0.0));

        egui::Area::new(egui::Id::new("lightbox"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::Pos2::ZERO)
            .show(ctx, |ui| {
                ui.allocate_new_ui(egui::UiBuilder::new().max_rect(screen), |ui| {
                    // Swallows clicks so they never reach the graph underneath; clicking
                    // the empty stage closes.
                    let backdrop = ui.allocate_rect(stage, Sense::click());
                    ui.painter().rect_filled(screen, 0.0, Color32::from_black_alpha(240));
                    if has_strip {
                        ui.painter().rect_filled(strip_rect, 0.0, Color32::from_black_alpha(120));
                    }

                    // Scrolling over the stage pages; over the filmstrip it scrolls the
                    // strip instead, which the ScrollArea handles itself.
                    let over_stage =
                        ctx.pointer_latest_pos().map(|p| stage.contains(p)).unwrap_or(false);
                    if over_stage {
                        let scroll = ctx.input(|i| i.smooth_scroll_delta.y);
                        if scroll.abs() > 8.0 {
                            self.step(if scroll < 0.0 { 1 } else { -1 });
                        }
                    }

                    let item = &self.items[self.index];
                    let path = media_root.join(&item.path);
                    let image_area = Rect::from_min_size(
                        stage.min + Vec2::new(12.0, 44.0),
                        Vec2::new(stage.width() - 24.0, stage.height() - 96.0),
                    );

                    if item.kind == "video" {
                        self.video_stage(ui, image_area, &path);
                    } else {
                        let uri = uri_for(media_root, &item.path);
                        egui::Image::new(&uri)
                            .maintain_aspect_ratio(true)
                            .paint_at(ui, fit(image_area, ui, &uri));
                        if !self.loaded.contains(&uri) {
                            self.loaded.push(uri);
                        }
                    }

                    self.chrome(ui, stage, &path, &mut open, &mut outcome);
                    if has_strip {
                        self.filmstrip(ui, strip_rect, media_root);
                    }

                    if backdrop.clicked() {
                        open = false;
                    }
                });
            });

        self.retire_distant(media_root, forget);
        if !open {
            // Closing: everything this session decoded can go, and the decoder with it.
            forget.append(&mut self.loaded);
            self.player = None;
            return Outcome::Close;
        }
        // A playing video needs a steady stream of frames; a still picture does not.
        if self.player.as_ref().is_some_and(|p| p.playing) {
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
        outcome
    }

    /// Draw the video: decoded frames when playing, a typed placeholder when the file
    /// cannot be decoded at all.
    fn video_stage(&mut self, ui: &mut egui::Ui, area: Rect, path: &Path) {
        let Some(player) = &mut self.player else {
            let msg = self.player_error.clone();
            video_placeholder(ui, area, path, msg.as_deref());
            return;
        };

        if player.pump() || self.frame_tex.is_none() {
            if let Some(frame) = &player.current {
                let image = egui::ColorImage::from_rgba_unmultiplied(frame.size, &frame.rgba);
                match &mut self.frame_tex {
                    // Reusing one handle avoids allocating a texture per frame; egui
                    // reallocates internally when the dimensions change.
                    Some(tex) => tex.set(image, egui::TextureOptions::LINEAR),
                    None => {
                        self.frame_tex = Some(ui.ctx().load_texture(
                            "video-frame",
                            image,
                            egui::TextureOptions::LINEAR,
                        ))
                    }
                }
            }
        }

        match &self.frame_tex {
            Some(tex) => {
                let size = tex.size_vec2();
                let scale = fit_scale(area.size(), size);
                ui.painter().image(
                    tex.id(),
                    Rect::from_center_size(area.center(), size * scale),
                    Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            None => {
                ui.painter().text(
                    area.center(),
                    egui::Align2::CENTER_CENTER,
                    "decoding…",
                    egui::FontId::proportional(15.0),
                    Color32::from_gray(150),
                );
            }
        }
    }

    /// The gallery column: a scrolling list of thumbnails with the current one ringed.
    ///
    /// Only the rows actually on screen are built, so a 5,500-photo thread costs the same
    /// as a 10-photo one.
    fn filmstrip(&mut self, ui: &mut egui::Ui, rect: Rect, media_root: &Path) {
        let mut jump = None;
        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(rect), |ui| {
            let mut area =
                egui::ScrollArea::vertical().id_salt("filmstrip").auto_shrink([false; 2]);

            // Centre the strip on the selection when it moved by key or click, but leave
            // it alone while the reader is scrolling the strip themselves.
            if self.follow_selection {
                let target =
                    (self.index as f32 * STRIP_ROW) - rect.height() * 0.5 + STRIP_ROW * 0.5;
                area = area.vertical_scroll_offset(target.max(0.0));
                self.follow_selection = false;
            }

            area.show_rows(ui, STRIP_ROW, self.items.len(), |ui, range| {
                self.strip_visible = range.clone();
                for i in range {
                    let item = &self.items[i];
                    let (cell, resp) = ui.allocate_exact_size(
                        Vec2::new(rect.width() - 14.0, STRIP_ROW - 6.0),
                        Sense::click(),
                    );
                    if item.kind == "video" {
                        ui.painter().rect_filled(cell, 4.0, Color32::from_gray(30));
                        ui.painter().text(
                            cell.center(),
                            egui::Align2::CENTER_CENTER,
                            "▶",
                            egui::FontId::proportional(20.0),
                            Color32::from_gray(170),
                        );
                    } else {
                        let uri = uri_for(media_root, &item.path);
                        egui::Image::new(&uri)
                            .maintain_aspect_ratio(true)
                            .paint_at(ui, fit(cell, ui, &uri));
                        if !self.loaded.contains(&uri) {
                            self.loaded.push(uri);
                        }
                    }
                    if i == self.index {
                        ui.painter().rect_stroke(
                            cell.expand(2.0),
                            4.0,
                            Stroke::new(2.0_f32, Color32::from_rgb(0xf0, 0xc8, 0x70)),
                        );
                    } else if resp.hovered() {
                        ui.painter().rect_stroke(
                            cell.expand(1.0),
                            4.0,
                            Stroke::new(1.0_f32, Color32::from_gray(120)),
                        );
                    }
                    if resp.clicked() {
                        jump = Some(i);
                    }
                }
            });
        });
        if let Some(i) = jump {
            self.index = i;
        }
    }

    /// Top caption and bottom controls.
    fn chrome(
        &mut self,
        ui: &mut egui::Ui,
        stage: Rect,
        path: &Path,
        open: &mut bool,
        outcome: &mut Outcome,
    ) {
        let item = &self.items[self.index];
        let caption = format!(
            "{}{}  ·  {} of {}",
            if item.context.is_empty() { String::new() } else { format!("{}  ·  ", item.context) },
            item.ts.map(crate::app::ymd).unwrap_or_default(),
            self.index + 1,
            self.items.len()
        );

        ui.painter().text(
            stage.center_top() + Vec2::new(0.0, 16.0),
            egui::Align2::CENTER_CENTER,
            caption,
            egui::FontId::proportional(13.0),
            Color32::from_gray(205),
        );

        // Transport row, only for video.
        if self.player.is_some() {
            let row = Rect::from_min_size(
                stage.left_bottom() - Vec2::new(0.0, 76.0),
                Vec2::new(stage.width(), 30.0),
            );
            ui.allocate_new_ui(egui::UiBuilder::new().max_rect(row), |ui| {
                ui.horizontal_centered(|ui| {
                    let player = self.player.as_mut().expect("checked above");
                    ui.add_space(14.0);
                    if ui.button(if player.playing { "⏸" } else { "▶" }).clicked() {
                        player.toggle_play();
                    }
                    if ui.button(if player.muted { "🔇" } else { "🔊" }).clicked() {
                        player.toggle_mute();
                    }
                    let dur = player.info.duration.max(0.001);
                    let mut at = player.position();
                    ui.label(
                        egui::RichText::new(format!("{}  /  {}", clock(at), clock(dur))).small(),
                    );
                    let slider =
                        ui.add(egui::Slider::new(&mut at, 0.0..=dur).show_value(false).text(""));
                    if slider.drag_stopped() || slider.lost_focus() {
                        player.seek(at);
                    }
                });
            });
        }

        let bar = Rect::from_min_size(
            stage.left_bottom() - Vec2::new(0.0, 42.0),
            Vec2::new(stage.width(), 42.0),
        );
        ui.allocate_new_ui(egui::UiBuilder::new().max_rect(bar), |ui| {
            ui.horizontal_centered(|ui| {
                ui.add_space(14.0);
                if ui.button("‹  prev").clicked() {
                    self.step(-1);
                }
                if ui.button("next  ›").clicked() {
                    self.step(1);
                }
                ui.add_space(10.0);

                // The backlink: every item that came from a message can point at it.
                let item = &self.items[self.index];
                match (item.thread_id, item.message_id, item.message_ts) {
                    (Some(thread), Some(message_id), Some(ts)) => {
                        if ui
                            .button("↩ show in chat")
                            .on_hover_text("open the conversation at this message")
                            .clicked()
                        {
                            *outcome = Outcome::JumpToMessage { thread, message_id, ts };
                        }
                    }
                    _ => {
                        ui.add_enabled(false, egui::Button::new("↩ show in chat"))
                            .on_disabled_hover_text("no message referenced this file");
                    }
                }

                ui.add_space(10.0);
                if ui.button("open externally ↗").clicked() {
                    open_externally(path);
                }
                ui.add_space(10.0);
                ui.label(
                    egui::RichText::new("← → or scroll to move  ·  Esc to close").small().weak(),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.add_space(14.0);
                    if ui.button("✕").clicked() {
                        *open = false;
                    }
                });
            });
        });
    }

    /// Hand back textures for items neither near the selection nor on the filmstrip, so
    /// the caller can release them once the current frame has been submitted.
    fn retire_distant(&mut self, media_root: &Path, forget: &mut Vec<String>) {
        if self.loaded.len() <= KEEP * 2 + 1 {
            return;
        }
        let last = self.items.len().saturating_sub(1);
        let mut keep: Vec<String> = (self.index.saturating_sub(KEEP)
            ..=(self.index + KEEP).min(last))
            .map(|i| uri_for(media_root, &self.items[i].path))
            .collect();
        // Anything drawn in the filmstrip this frame is live and must not be freed.
        for i in self.strip_visible.clone() {
            if let Some(item) = self.items.get(i) {
                keep.push(uri_for(media_root, &item.path));
            }
        }
        self.loaded.retain(|uri| {
            // Compared as whole URIs built the same way as when loaded, rather than by
            // suffix — two exports can share a relative path tail.
            let live = keep.contains(uri);
            if !live {
                forget.push(uri.clone());
            }
            live
        });
    }
}

/// egui cannot decode video, so a video entry gets a labelled placeholder and a handoff
/// to whatever the desktop uses.
fn video_placeholder(ui: &mut egui::Ui, area: Rect, path: &Path, error: Option<&str>) {
    let box_ = Rect::from_center_size(area.center(), Vec2::new(420.0, 160.0));
    ui.painter().rect_filled(box_, 6.0, Color32::from_gray(28));
    ui.painter().text(
        box_.center() - Vec2::new(0.0, 24.0),
        egui::Align2::CENTER_CENTER,
        if error.is_some() { "video — cannot decode" } else { "▶  video" },
        egui::FontId::proportional(22.0),
        Color32::from_gray(190),
    );
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    ui.painter().text(
        box_.center() + Vec2::new(0.0, 6.0),
        egui::Align2::CENTER_CENTER,
        crate::app::truncate(error.unwrap_or(&name), 60),
        egui::FontId::proportional(12.0),
        Color32::from_gray(140),
    );

    let btn = Rect::from_center_size(box_.center() + Vec2::new(0.0, 44.0), Vec2::new(200.0, 26.0));
    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(btn), |ui| {
        if ui.button("open in system player ↗").clicked() {
            open_externally(path);
        }
    });
}

/// Fit an image to `area`, preserving aspect ratio and **scaling up** when the source is
/// smaller than the space — most of this export is phone-camera and screenshot material
/// that would otherwise sit as a postage stamp in the middle of the screen.
fn fit(area: Rect, ui: &egui::Ui, uri: &str) -> Rect {
    let size =
        egui::Image::new(uri).load_for_size(ui.ctx(), area.size()).ok().and_then(|p| p.size());
    // Before the texture arrives there is no intrinsic size to work from; the loader
    // draws its own placeholder into whatever rect it is given.
    let Some(size) = size else { return area };
    Rect::from_center_size(area.center(), size * fit_scale(area.size(), size))
}

/// Scale that fits `size` inside `area`, growing as well as shrinking.
fn fit_scale(area: Vec2, size: Vec2) -> f32 {
    if size.x <= 0.0 || size.y <= 0.0 {
        return 1.0;
    }
    (area.x / size.x).min(area.y / size.y)
}

/// Seconds as `m:ss`, or `h:mm:ss` for anything over an hour.
fn clock(secs: f64) -> String {
    let s = secs.max(0.0).round() as u64;
    let (h, m, s) = (s / 3600, (s % 3600) / 60, s % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

/// The single place a media URI is constructed, so loads and evictions always agree.
pub fn uri_for(media_root: &Path, rel: &str) -> String {
    format!("file://{}", media_root.join(rel).display())
}

fn open_externally(path: &Path) {
    // Detached: the viewer must not block on whatever the desktop launches.
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn root() -> PathBuf {
        PathBuf::from("/export")
    }

    fn lightbox(n: usize, index: usize) -> Lightbox {
        let items = (0..n)
            .map(|i| MediaItem {
                path: format!("p{i}.jpg"),
                ts: None,
                kind: "image".into(),
                context: String::new(),
                message_id: Some(i as i64 + 1),
                thread_id: Some(7),
                message_ts: Some(1_000 + i as i64),
            })
            .collect();
        Lightbox {
            items,
            index,
            loaded: Vec::new(),
            strip_visible: 0..0,
            follow_selection: false,
            player: None,
            player_for: None,
            frame_tex: None,
            player_error: None,
            root: root(),
        }
    }

    /// Retiring a texture that is still on screen is what produced
    /// "Texture ... has been destroyed" at `Queue::submit`.
    #[test]
    fn never_retires_the_image_being_shown() {
        let mut lb = lightbox(200, 100);
        lb.loaded = (0..200).map(|i| uri_for(&root(), &format!("p{i}.jpg"))).collect();
        let mut forget = Vec::new();
        lb.retire_distant(&root(), &mut forget);

        let current = uri_for(&root(), "p100.jpg");
        assert!(!forget.contains(&current), "current image must stay live");
        assert!(lb.loaded.contains(&current));
        // Its immediate neighbours survive too, so paging does not re-decode.
        for i in 96..=104 {
            assert!(lb.loaded.contains(&uri_for(&root(), &format!("p{i}.jpg"))), "p{i}");
        }
    }

    #[test]
    fn never_retires_thumbnails_on_the_filmstrip() {
        let mut lb = lightbox(200, 5);
        // Reader has scrolled the strip far from the selection.
        lb.strip_visible = 150..160;
        lb.loaded = (0..200).map(|i| uri_for(&root(), &format!("p{i}.jpg"))).collect();
        let mut forget = Vec::new();
        lb.retire_distant(&root(), &mut forget);

        for i in 150..160 {
            let uri = uri_for(&root(), &format!("p{i}.jpg"));
            assert!(!forget.contains(&uri), "visible thumbnail p{i} must stay live");
        }
        // Something genuinely off screen is still released.
        assert!(forget.contains(&uri_for(&root(), "p80.jpg")));
    }

    #[test]
    fn retires_nothing_while_few_are_loaded() {
        let mut lb = lightbox(200, 100);
        lb.loaded = vec![uri_for(&root(), "p100.jpg")];
        let mut forget = Vec::new();
        lb.retire_distant(&root(), &mut forget);
        assert!(forget.is_empty());
    }

    /// Models flicking quickly through a thread: every frame loads whatever is on screen
    /// and then retires the rest. Nothing retired on a frame may still be in use on that
    /// frame — that is precisely the condition that crashed wgpu at submit time.
    #[test]
    fn flicking_never_retires_something_still_in_use() {
        let root = root();
        let mut lb = lightbox(600, 0);
        for frame in 0..2000 {
            // Alternate direction and occasionally jump, as a reader would.
            lb.step(if frame % 97 == 0 {
                37
            } else if frame % 3 == 0 {
                -1
            } else {
                1
            });

            // The filmstrip follows the selection, showing a window around it.
            let lo = lb.index.saturating_sub(5);
            let hi = (lb.index + 5).min(lb.items.len() - 1);
            lb.strip_visible = lo..hi + 1;

            // Everything on screen this frame gets decoded.
            let mut on_screen: Vec<String> = vec![uri_for(&root, &lb.items[lb.index].path)];
            for i in lb.strip_visible.clone() {
                on_screen.push(uri_for(&root, &lb.items[i].path));
            }
            for uri in &on_screen {
                if !lb.loaded.contains(uri) {
                    lb.loaded.push(uri.clone());
                }
            }

            let mut forget = Vec::new();
            lb.retire_distant(&root, &mut forget);

            for uri in &on_screen {
                assert!(
                    !forget.contains(uri),
                    "frame {frame}: retired {uri} while it was still on screen"
                );
            }
        }
        // And the cache stays bounded rather than growing to all 600 items.
        assert!(lb.loaded.len() < 40, "cache grew to {}", lb.loaded.len());
    }

    #[test]
    fn paging_wraps_in_both_directions() {
        let mut lb = lightbox(3, 0);
        lb.step(-1);
        assert_eq!(lb.index, 2);
        lb.step(1);
        assert_eq!(lb.index, 0);
    }

    #[test]
    fn small_images_are_scaled_up_to_fill_the_stage() {
        // A 400x300 phone screenshot on a 1600x1200 stage should fill it, not sit in the
        // middle at native size.
        let s = fit_scale(Vec2::new(1600.0, 1200.0), Vec2::new(400.0, 300.0));
        assert!((s - 4.0).abs() < 1e-6, "expected 4x upscale, got {s}");
    }

    #[test]
    fn large_images_are_scaled_down_to_the_tighter_axis() {
        // A wide panorama is limited by width, not height.
        let s = fit_scale(Vec2::new(1000.0, 1000.0), Vec2::new(4000.0, 1000.0));
        assert!((s - 0.25).abs() < 1e-6, "got {s}");
    }

    #[test]
    fn a_degenerate_size_does_not_divide_by_zero() {
        assert_eq!(fit_scale(Vec2::new(100.0, 100.0), Vec2::new(0.0, 0.0)), 1.0);
    }
}
