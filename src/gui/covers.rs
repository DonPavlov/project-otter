//! Cover images and the cards and rows both stores draw their titles with: one size everywhere.

use super::theme::Palette;
use super::worker::{Command, cover_cache_path};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

pub const CARD_COVER: egui::Vec2 = egui::vec2(112.0, 112.0);
pub const ROW_COVER: egui::Vec2 = egui::vec2(64.0, 64.0);
const PAD: f32 = 14.0;
const FOOTER_H: f32 = 26.0;
pub const CARD_H: f32 = PAD * 2.0 + CARD_COVER.y + 8.0 + FOOTER_H;
pub const CARD_MIN_W: f32 = 330.0;
pub const ROW_H: f32 = ROW_COVER.y + 16.0;
const GAP: f32 = 12.0;

pub struct Covers {
    tex: HashMap<String, egui::TextureHandle>,
    requested: HashSet<String>,
    cmd_tx: tokio::sync::mpsc::UnboundedSender<Command>,
}

impl Covers {
    pub fn new(cmd_tx: tokio::sync::mpsc::UnboundedSender<Command>) -> Self {
        Covers {
            tex: HashMap::new(),
            requested: HashSet::new(),
            cmd_tx,
        }
    }

    /// Loads a cover once: from the local cache, else `local_path`, else `url`.
    pub fn request(&mut self, key: &str, local_path: Option<PathBuf>, url: Option<String>) {
        if key.is_empty() || self.tex.contains_key(key) || self.requested.contains(key) {
            return;
        }
        if local_path.is_none() && url.is_none() && !cover_cache_path(key).is_file() {
            return;
        }
        self.requested.insert(key.to_string());
        let _ = self.cmd_tx.send(Command::LoadCover {
            key: key.to_string(),
            local_path,
            url,
        });
    }

    #[cfg(test)]
    pub fn loaded(&self, key: &str) -> bool {
        self.tex.contains_key(key)
    }

    pub fn ready(&mut self, ctx: &egui::Context, key: String, rgba: &[u8], size: [usize; 2]) {
        let img = egui::ColorImage::from_rgba_unmultiplied(size, rgba);
        let tex = ctx.load_texture(format!("cover_{key}"), img, egui::TextureOptions::LINEAR);
        self.tex.insert(key, tex);
    }

    /// The cover fitted into `rect` (aspect kept), or a placeholder tile.
    fn paint(&self, ui: &egui::Ui, p: &Palette, key: &str, rect: egui::Rect) {
        let Some(tex) = self.tex.get(key) else {
            ui.painter().rect_filled(rect, 8.0, p.surface_alt);
            ui.painter().text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                "♪",
                egui::FontId::proportional(rect.height() * 0.3),
                p.muted,
            );
            return;
        };
        let t = tex.size_vec2();
        let scale = (rect.width() / t.x).min(rect.height() / t.y);
        let fit = egui::Rect::from_center_size(rect.center(), t * scale);
        egui::Image::new(tex).corner_radius(6.0).paint_at(ui, fit);
    }
}

fn panel(ui: &egui::Ui, p: &Palette, rect: egui::Rect) {
    ui.painter().rect(
        rect,
        10.0,
        p.surface,
        egui::Stroke::new(1.0_f32, p.border),
        egui::StrokeKind::Inside,
    );
}

/// A child UI confined (and clipped) to `rect`.
fn area(ui: &mut egui::Ui, rect: egui::Rect, layout: egui::Layout) -> egui::Ui {
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(layout));
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    child
}

fn columns(width: f32) -> (usize, f32) {
    let avail = (width - 16.0).max(CARD_MIN_W);
    let cols = ((avail + GAP) / (CARD_MIN_W + GAP)).floor().clamp(1.0, 4.0) as usize;
    let w = ((avail - GAP * (cols as f32 - 1.0)) / cols as f32).floor();
    (cols, w)
}

/// Scrolling grid of cards; only the rows on screen are drawn.
pub fn grid<T>(ui: &mut egui::Ui, items: &[T], mut card: impl FnMut(&mut egui::Ui, &T, f32)) {
    let (cols, w) = columns(ui.available_width());
    let rows = items.len().div_ceil(cols);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = GAP;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, CARD_H, rows, |ui, range| {
                for r in range {
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = GAP;
                        for it in &items[r * cols..((r + 1) * cols).min(items.len())] {
                            card(ui, it, w);
                        }
                    });
                }
            });
    });
}

/// Scrolling list of rows; only the rows on screen are drawn.
pub fn list<T>(ui: &mut egui::Ui, items: &[T], mut row: impl FnMut(&mut egui::Ui, &T)) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show_rows(ui, ROW_H, items.len(), |ui, range| {
                for it in &items[range] {
                    row(ui, it);
                }
            });
    });
}

/// Card of `card_w` × `CARD_H`: cover, title and subtitle, then `footer` (pills, buttons).
pub fn card(
    ui: &mut egui::Ui,
    p: &Palette,
    covers: &Covers,
    key: &str,
    (title, subtitle): (&str, &str),
    card_w: f32,
    footer: impl FnOnce(&mut egui::Ui),
) {
    let (rect, _) = ui.allocate_exact_size(egui::vec2(card_w, CARD_H), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    panel(ui, p, rect);
    let inner = rect.shrink(PAD);
    let cover = egui::Rect::from_min_size(inner.min, CARD_COVER);
    covers.paint(ui, p, key, cover);
    let text = egui::Rect::from_min_max(
        egui::pos2(cover.max.x + 12.0, inner.min.y),
        egui::pos2(inner.max.x, cover.max.y),
    );
    let mut t = area(ui, text, egui::Layout::top_down(egui::Align::LEFT));
    t.add(egui::Label::new(egui::RichText::new(title).strong().size(14.0).color(p.text)).wrap());
    t.add_space(2.0);
    t.add(egui::Label::new(egui::RichText::new(subtitle).size(11.5).color(p.muted)).wrap());
    let foot = egui::Rect::from_min_max(egui::pos2(inner.min.x, inner.max.y - FOOTER_H), inner.max);
    let mut f = area(ui, foot, egui::Layout::left_to_right(egui::Align::Center));
    footer(&mut f);
}

/// Row of full width × `ROW_H`: small cover, title over `detail`, `right` at the right edge.
pub fn row(
    ui: &mut egui::Ui,
    p: &Palette,
    covers: &Covers,
    key: &str,
    title: &str,
    detail: impl FnOnce(&mut egui::Ui),
    right: impl FnOnce(&mut egui::Ui),
) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(egui::vec2(w, ROW_H), egui::Sense::hover());
    if !ui.is_rect_visible(rect) {
        return;
    }
    panel(ui, p, rect);
    let inner = rect.shrink2(egui::vec2(12.0, 8.0));
    let cover = egui::Rect::from_min_size(inner.min, ROW_COVER);
    covers.paint(ui, p, key, cover);
    let right_w = 240.0_f32.min(inner.width() * 0.4);
    let actions = egui::Rect::from_min_max(egui::pos2(inner.max.x - right_w, inner.min.y), inner.max);
    let mut r = area(ui, actions, egui::Layout::right_to_left(egui::Align::Center));
    right(&mut r);
    let text = egui::Rect::from_min_max(
        egui::pos2(cover.max.x + 12.0, inner.min.y),
        egui::pos2(actions.min.x - 8.0, inner.max.y),
    );
    let mut t = area(ui, text, egui::Layout::top_down(egui::Align::LEFT));
    t.add(egui::Label::new(egui::RichText::new(title).strong().size(13.5).color(p.text)).truncate());
    t.horizontal_wrapped(detail);
}
