use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use egui::{vec2, Color32, CornerRadius, FontId, Frame, Margin, RichText, Sense, TextStyle, Ui};

use crate::discover::{self, Found};
use crate::theme::{self, Theme, ACCENT_SWATCHES, PRESETS};
use crate::tv::{
    connect_plain, pair_grant, pair_request, resolve_quick_apps, validate_host, App, Cmd, Config,
    Favorites, PairSession, Tv,
};

const QUICK_APPS: usize = 3;
const RED_BASE: [u8; 3] = [0xE5, 0x2E, 0x2E];
const GREEN_BASE: [u8; 3] = [0x61, 0xD8, 0x36];
const YELLOW_BASE: [u8; 3] = [0xFA, 0xCC, 0x15];

// Fallback safe-area margins; on Android we query real WindowInsets via JNI.
#[cfg(target_os = "android")]
const TOP_SAFE: i8 = 30;
#[cfg(not(target_os = "android"))]
const TOP_SAFE: i8 = 14;

#[cfg(target_os = "android")]
const BOTTOM_SAFE: i8 = 46;
#[cfg(not(target_os = "android"))]
const BOTTOM_SAFE: i8 = 14;

#[cfg(target_os = "android")]
fn safe_insets() -> (i8, i8) {
    crate::android_safe_insets()
        .map(|(t, b)| (t.saturating_add(4), b.saturating_add(4)))
        .unwrap_or((TOP_SAFE, BOTTOM_SAFE))
}

#[cfg(not(target_os = "android"))]
fn safe_insets() -> (i8, i8) {
    (TOP_SAFE, BOTTOM_SAFE)
}

#[derive(Clone, Copy)]
struct Pal {
    panel_fill: Color32,
    btn: Color32,
    accent: Color32,
    red: Color32,
    green: Color32,
    yellow: Color32,
    disabled_fill: Color32,
}

impl Pal {
    fn from_theme(t: &Theme, has_bg: bool) -> Self {
        let with_a =
            |rgb: [u8; 3], a: u8| Color32::from_rgba_unmultiplied(rgb[0], rgb[1], rgb[2], a);
        let bg = t.bg_color();
        if !has_bg {
            return Self {
                panel_fill: bg,
                btn: t.btn_color(),
                accent: t.accent_color(),
                red: Color32::from_rgb(RED_BASE[0], RED_BASE[1], RED_BASE[2]),
                green: Color32::from_rgb(GREEN_BASE[0], GREEN_BASE[1], GREEN_BASE[2]),
                yellow: Color32::from_rgb(YELLOW_BASE[0], YELLOW_BASE[1], YELLOW_BASE[2]),
                disabled_fill: bg,
            };
        }
        let a_btn = (t.btn_opacity.clamp(0.35, 1.0) * 255.0).round() as u8;
        let a_hi = ((t.btn_opacity.clamp(0.35, 1.0) + 0.14).min(1.0) * 255.0).round() as u8;
        Self {
            panel_fill: Color32::TRANSPARENT,
            btn: with_a(t.btn, a_btn),
            accent: with_a(t.accent, a_hi),
            red: with_a(RED_BASE, a_hi),
            green: with_a(GREEN_BASE, a_hi),
            yellow: with_a(YELLOW_BASE, a_hi),
            disabled_fill: with_a(t.bg, (a_btn / 2).max(55)),
        }
    }
}

// ───────────────────── Centralized Design Tokens ─────────────────────
const RADIUS_CARD: u8 = 16;
const RADIUS_CONTROL: u8 = 12;
const RADIUS_NAV: u8 = 18;
const TEXT_SECONDARY: Color32 = Color32::from_gray(175);
const TEXT_MUTED: Color32 = Color32::from_gray(155);
const TEXT_ERROR: Color32 = Color32::from_rgb(0xF8, 0x71, 0x71);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn lighten(c: Color32, d: u8) -> Color32 {
    let [r, g, b, a] = c.to_srgba_unmultiplied();
    Color32::from_rgba_unmultiplied(
        r.saturating_add(d),
        g.saturating_add(d),
        b.saturating_add(d),
        a,
    )
}

fn text_on(fill: Color32) -> Color32 {
    let [r, g, b, _] = fill.to_srgba_unmultiplied();
    let lum = 0.299 * r as f32 + 0.587 * g as f32 + 0.114 * b as f32;
    if lum > 165.0 {
        Color32::from_rgb(0x14, 0x17, 0x1F)
    } else {
        Color32::WHITE
    }
}

fn back_pressed(ctx: &egui::Context) -> bool {
    ctx.input(|i| i.key_pressed(egui::Key::Escape)) || crate::android_consume_back()
}

/// Lays out single-line text scaled to fit `max_w` in at most two shaping passes.
fn layout_fit(
    p: &egui::Painter,
    text: &str,
    max_font: f32,
    min_font: f32,
    max_w: f32,
    color: Color32,
) -> Arc<egui::Galley> {
    let galley = p.layout_no_wrap(text.to_owned(), FontId::proportional(max_font), color);
    let w = galley.size().x;
    if w <= max_w || max_w <= 1.0 || max_font <= min_font {
        return galley;
    }
    let scaled = (max_font * (max_w / w)).clamp(min_font, max_font);
    p.layout_no_wrap(text.to_owned(), FontId::proportional(scaled), color)
}

/// Rounded button with press feedback. Painted by hand so the fill can react to touch.
fn pill_ex(
    ui: &mut Ui,
    pal: Pal,
    label: &str,
    fill: Color32,
    h: f32,
    font: f32,
    enabled: bool,
) -> egui::Response {
    let size = vec2(ui.available_width(), h);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    let mut f = fill;
    let mut text = text_on(fill);
    if !enabled {
        f = pal.disabled_fill;
        text = Color32::from_gray(110);
    } else if resp.is_pointer_button_down_on() {
        f = lighten(fill, 45);
    } else if resp.hovered() {
        f = lighten(fill, 12);
    }
    let ppp = ui.ctx().pixels_per_point();
    let snap = |v: f32| (v * ppp).round() / ppp;
    let p = ui.painter_at(rect);
    p.rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), f);
    match label {
        "⏶" | "⏷" | "⏴" | "⏵" => {
            let c = rect.center();
            let r = rect.height().min(rect.width()) * 0.2;
            let pts = match label {
                "⏶" => [
                    c + vec2(0.0, -r),
                    c + vec2(r * 1.15, r * 0.8),
                    c + vec2(-r * 1.15, r * 0.8),
                ],
                "⏷" => [
                    c + vec2(0.0, r),
                    c + vec2(r * 1.15, -r * 0.8),
                    c + vec2(-r * 1.15, -r * 0.8),
                ],
                "⏴" => [
                    c + vec2(-r, 0.0),
                    c + vec2(r * 0.8, r * 1.15),
                    c + vec2(r * 0.8, -r * 1.15),
                ],
                _ => [
                    c + vec2(r, 0.0),
                    c + vec2(-r * 0.8, r * 1.15),
                    c + vec2(-r * 0.8, -r * 1.15),
                ],
            };
            p.add(egui::Shape::convex_polygon(
                pts.to_vec(),
                text,
                egui::Stroke::NONE,
            ));
        }
        "" => {}
        _ => {
            let max_w = (rect.width() - 12.0).max(8.0);
            let galley = layout_fit(&p, label, font, 10.0, max_w, text);
            let pos = rect.center() - galley.size() / 2.0;
            p.galley(egui::pos2(snap(pos.x), snap(pos.y)), galley, text);
        }
    }
    if enabled && resp.clicked() {
        crate::haptic_tap();
    }
    resp
}

/// App launcher tile: icon (if the TV served one) above the name, clipped cleanly to the tile.
fn app_tile(ui: &mut Ui, pal: Pal, app: &App, h: f32) -> egui::Response {
    app_tile_ex(ui, pal, app, h, None)
}

/// App tile with optional corner badge (e.g. "#1" in the Quick Apps picker).
fn app_tile_ex(ui: &mut Ui, pal: Pal, app: &App, h: f32, badge: Option<&str>) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    let base = if badge.is_some() {
        lighten(pal.btn, 14)
    } else {
        pal.btn
    };
    let fill = if resp.is_pointer_button_down_on() {
        lighten(base, 45)
    } else if resp.hovered() {
        lighten(base, 12)
    } else {
        base
    };
    let ppp = ui.ctx().pixels_per_point();
    let snap = |v: f32| (v * ppp).round() / ppp;
    let p = ui.painter_at(rect);
    p.rect_filled(rect, CornerRadius::same(12), fill);
    if badge.is_some() {
        p.rect_stroke(
            rect.shrink(1.0),
            CornerRadius::same(12),
            egui::Stroke::new(2.0_f32, pal.accent),
            egui::StrokeKind::Inside,
        );
    }

    let side = (h * 0.44).clamp(28.0, 40.0);
    let top = rect.center().y - (side + 5.0 + 16.0) / 2.0;
    let icon = egui::Rect::from_center_size(
        egui::pos2(rect.center().x, top + side / 2.0),
        vec2(side, side),
    );
    match &app.icon {
        Some(tex) => {
            p.image(
                tex.id(),
                icon,
                egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        None => {
            // TV has no icon for this app: coloured badge with its initial, stable per name
            let hue = app
                .label
                .bytes()
                .fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32))
                % 360;
            let col: Color32 = egui::ecolor::Hsva::new(hue as f32 / 360.0, 0.55, 0.78, 1.0).into();
            p.rect_filled(icon, CornerRadius::same(9), col);
            let initial: String = app
                .label
                .chars()
                .next()
                .map(|c| c.to_uppercase().collect())
                .unwrap_or_default();
            let g = p.layout_no_wrap(initial, FontId::proportional(side * 0.58), Color32::WHITE);
            p.galley(
                egui::pos2(
                    snap(icon.center().x - g.size().x / 2.0),
                    snap(icon.center().y - g.size().y / 2.0),
                ),
                g,
                Color32::WHITE,
            );
        }
    }
    // Single-line auto-fitted label, clipped inside the tile rect so long names never overflow
    let max_w = (rect.width() - 10.0).max(8.0);
    let galley = layout_fit(&p, &app.label, 13.0, 9.5, max_w, Color32::WHITE);
    let tx = (rect.center().x - galley.size().x / 2.0).max(rect.left() + 5.0);
    p.galley(
        egui::pos2(snap(tx), snap(icon.bottom() + 5.0)),
        galley,
        Color32::WHITE,
    );

    if let Some(tag) = badge {
        let bg = egui::Rect::from_min_size(
            egui::pos2(rect.right() - 26.0, rect.top() + 4.0),
            vec2(22.0, 16.0),
        );
        p.rect_filled(bg, CornerRadius::same(5), pal.accent);
        let g = p.layout_no_wrap(
            tag.to_owned(),
            FontId::proportional(11.0),
            text_on(pal.accent),
        );
        p.galley(
            egui::pos2(
                snap(bg.center().x - g.size().x / 2.0),
                snap(bg.center().y - g.size().y / 2.0),
            ),
            g,
            text_on(pal.accent),
        );
    }
    if resp.clicked() {
        crate::haptic_tap();
    }
    resp
}

#[derive(Default)]
struct Hold {
    /// Currently held repeatable button id (prevents sliding onto another button from firing it)
    active: Option<egui::Id>,
    /// Set for one frame when a held button is released (prevents double-fire on `resp.clicked()`)
    just_released: Option<egui::Id>,
    start: f64,
    last: f64,
}

/// Sends keys; owns the hold-to-repeat state.
struct Keys<'a> {
    tv: &'a Tv,
    hold: &'a mut Hold,
    pal: Pal,
}

impl Keys<'_> {
    fn send(&self, key: &str) {
        self.tv.send(Cmd::Key(key.to_owned()));
    }

    /// `repeat`: fires on press and keeps firing while held (volume, channels, arrows).
    /// Also handles single-frame fast taps without dropping or double-firing.
    fn key(&mut self, ui: &mut Ui, label: &str, key: &str, fill: Color32, h: f32, repeat: bool) {
        let font = if label.len() == 1 && label.as_bytes()[0].is_ascii_digit() {
            (h * 0.48).clamp(18.0, 26.0)
        } else {
            16.0
        };
        let resp = pill_ex(ui, self.pal, label, fill, h, font, true);
        if !repeat {
            if resp.clicked() {
                self.send(key);
            }
            return;
        }
        let now = ui.input(|i| i.time);
        if resp.is_pointer_button_down_on() {
            if self.hold.active.is_none() {
                self.hold.active = Some(resp.id);
                self.hold.start = now;
                self.hold.last = now;
                self.send(key);
            } else if self.hold.active == Some(resp.id)
                && now - self.hold.start > 0.45
                && now - self.hold.last > 0.15
                && self.tv.pending() == 0
            {
                self.hold.last = now;
                self.send(key);
            }
            ui.ctx().request_repaint_after(Duration::from_millis(50));
        } else if resp.clicked() && self.hold.just_released != Some(resp.id) {
            // Fast single-frame tap where press + release arrived together
            self.send(key);
        }
    }
}

fn status_line(ui: &mut Ui, pal: Pal, tv: &Tv) {
    let (connected, status, status_ok) = {
        let s = lock(&tv.shared);
        (s.connected, s.status.clone(), s.status_ok)
    };
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 7.0;
        let (rect, _) = ui.allocate_exact_size(vec2(14.0, 16.0), Sense::hover());
        let (col, text) = match connected {
            Some(true) => (pal.green, "Connected"),
            Some(false) => (pal.red, "Disconnected"),
            None => (pal.yellow, "Connecting..."),
        };
        let [r, g, b, _] = col.to_srgba_unmultiplied();
        ui.painter().circle_filled(
            rect.center(),
            6.5,
            Color32::from_rgba_unmultiplied(r, g, b, 42),
        );
        ui.painter().circle_filled(rect.center(), 4.0, col);
        ui.label(
            RichText::new(text)
                .size(14.0)
                .strong()
                .color(Color32::WHITE),
        );
        if !status.is_empty() {
            let msg_col = if status_ok {
                TEXT_SECONDARY
            } else {
                TEXT_ERROR
            };
            ui.add(egui::Label::new(RichText::new(status).size(12.5).color(msg_col)).truncate());
        }
    });
    ui.add_space(2.0);
}

// ───────────────────────────── Remote ─────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
enum RemoteTab {
    Main,
    Apps,
    Media,
    Settings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsView {
    Main,
    QuickApps,
    Appearance,
    Legal,
}

struct ThemeCtrl<'a> {
    theme: &'a mut Theme,
    has_bg: bool,
    bg_dirty: &'a mut bool,
    watch_bg_until: &'a mut Option<Instant>,
}

struct RemoteState {
    tv: Tv,
    cfg: Config,
    hold: Hold,
    tab: RemoteTab,
    prev_tab: RemoteTab,
    apps_page: usize,
    apps_swipe: Option<egui::Pos2>,
    /// User-chosen Top 3 Quick Apps (`None` = not customized yet, use sensible defaults)
    favorites: Option<Favorites>,
    settings_view: SettingsView,
    favs_page: usize,
    /// Cached app snapshots synced only when `Shared::apps_ver` changes (no per-frame cloning)
    apps_ver: u64,
    apps_cache: Vec<App>,
    favs_cache: Vec<App>,
    /// Volume while the slider is being dragged, and the last value sent to the TV
    vol_drag: Option<u32>,
    vol_sent: Option<u32>,
}

impl RemoteState {
    fn rebuild_favs_cache(&mut self) {
        self.favs_cache = resolve_quick_apps(&self.apps_cache, self.favorites.as_ref(), QUICK_APPS);
    }

    fn sync_apps_cache(&mut self) {
        let s = lock(&self.tv.shared);
        if s.apps_ver == self.apps_ver {
            return;
        }
        self.apps_ver = s.apps_ver;
        self.apps_cache = s.apps.clone();
        drop(s);
        self.rebuild_favs_cache();
    }

    fn save_favorites(&mut self, favs: Option<Favorites>) {
        self.favorites = favs;
        if let Some(f) = &self.favorites {
            if let Err(e) = f.save() {
                let mut s = lock(&self.tv.shared);
                s.status = format!("Couldn't save quick apps: {e}");
                s.status_ok = false;
            }
        }
        self.rebuild_favs_cache();
    }
}

fn paint_tab_icon(p: &egui::Painter, c: egui::Pos2, tab: RemoteTab, col: Color32) {
    let st = egui::Stroke::new(1.6_f32, col);
    match tab {
        RemoteTab::Main => {
            let body = egui::Rect::from_center_size(c, vec2(11.0, 16.5));
            p.rect_stroke(body, CornerRadius::same(3), st, egui::StrokeKind::Inside);
            p.circle_filled(c + vec2(0.0, -3.5), 1.7, col);
            p.line_segment([c + vec2(-2.2, 2.5), c + vec2(2.2, 2.5)], st);
            p.line_segment([c + vec2(0.0, 0.3), c + vec2(0.0, 4.7)], st);
        }
        RemoteTab::Apps => {
            for (dx, dy) in [(-3.4, -3.4), (3.4, -3.4), (-3.4, 3.4), (3.4, 3.4)] {
                let sq = egui::Rect::from_center_size(c + vec2(dx, dy), vec2(5.0, 5.0));
                p.rect_stroke(sq, CornerRadius::same(1), st, egui::StrokeKind::Inside);
            }
        }
        RemoteTab::Media => {
            p.circle_stroke(c, 7.2, st);
            let tri = vec![
                c + vec2(-2.0, -3.4),
                c + vec2(3.6, 0.0),
                c + vec2(-2.0, 3.4),
            ];
            p.add(egui::Shape::convex_polygon(tri, col, egui::Stroke::NONE));
        }
        RemoteTab::Settings => {
            p.line_segment([c + vec2(-6.8, -3.5), c + vec2(6.8, -3.5)], st);
            p.circle_filled(c + vec2(-2.2, -3.5), 2.1, col);
            p.line_segment([c + vec2(-6.8, 3.5), c + vec2(6.8, 3.5)], st);
            p.circle_filled(c + vec2(2.4, 3.5), 2.1, col);
        }
    }
}

fn tab_bar(ctx: &egui::Context, pal: Pal, tab: &mut RemoteTab) {
    egui::TopBottomPanel::bottom("tabs")
        .frame(Frame::new().fill(pal.panel_fill).inner_margin(Margin {
            left: 14,
            right: 14,
            top: 6,
            bottom: safe_insets().1,
        }))
        .show_separator_line(false)
        .show(ctx, |ui| {
            Frame::new()
                .fill(settings_surface(pal))
                .corner_radius(CornerRadius::same(RADIUS_NAV))
                .inner_margin(Margin::symmetric(6, 5))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.spacing_mut().item_spacing.x = 4.0;
                    let ppp = ui.ctx().pixels_per_point();
                    let snap = |v: f32| (v * ppp).round() / ppp;

                    ui.columns(4, |c| {
                        for (i, (t, label)) in [
                            (RemoteTab::Main, "Remote"),
                            (RemoteTab::Apps, "Apps"),
                            (RemoteTab::Media, "Media"),
                            (RemoteTab::Settings, "Settings"),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            let active = *tab == t;
                            let (rect, resp) = c[i].allocate_exact_size(
                                vec2(c[i].available_width(), 46.0),
                                Sense::click(),
                            );
                            let p = c[i].painter_at(rect);
                            if active {
                                let [ar, ag, ab, _] = pal.accent.to_srgba_unmultiplied();
                                p.rect_filled(
                                    rect,
                                    CornerRadius::same(13),
                                    Color32::from_rgba_unmultiplied(ar, ag, ab, 46),
                                );
                            } else if resp.is_pointer_button_down_on() {
                                p.rect_filled(
                                    rect,
                                    CornerRadius::same(13),
                                    Color32::from_rgba_unmultiplied(255, 255, 255, 20),
                                );
                            } else if resp.hovered() {
                                p.rect_filled(
                                    rect,
                                    CornerRadius::same(13),
                                    Color32::from_rgba_unmultiplied(255, 255, 255, 10),
                                );
                            }
                            let fg = if active {
                                lighten(pal.accent, 45)
                            } else {
                                TEXT_SECONDARY
                            };
                            paint_tab_icon(
                                &p,
                                egui::pos2(rect.center().x, rect.top() + 15.0),
                                t,
                                fg,
                            );
                            let g = layout_fit(&p, label, 11.5, 9.5, rect.width() - 6.0, fg);
                            let tx = rect.center().x - g.size().x / 2.0;
                            let ty = rect.bottom() - g.size().y - 4.0;
                            p.galley(egui::pos2(snap(tx), snap(ty)), g, fg);
                            if resp.clicked() {
                                crate::haptic_tap();
                                *tab = t;
                            }
                        }
                    });
                });
        });
}

/// All-in-one Main remote (no scrolling, no mode toggle): Power, Top 3 Apps, D-pad, Nav, and 0–9 numpad.
fn main_tab(ui: &mut Ui, k: &mut Keys, apps: &[App]) {
    let pal = k.pal;
    ui.spacing_mut().item_spacing = vec2(8.0, 7.0);
    let gap = ui.spacing().item_spacing.y;
    let section_gap = 4.0;
    // 10 rows: power(0.78) + apps(1.22) + dpad(3*0.95) + nav(0.78) + numpad(4*0.82) = 8.91
    let u = ((ui.available_height() - gap * 9.0 - section_gap * 3.0) / 8.91).clamp(40.0, 74.0);
    let util_h = (u * 0.78).round();
    let app_h = (u * 1.22).round();
    let dpad_h = (u * 0.95).round();
    let num_h = (u * 0.82).round();

    ui.columns(3, |c| {
        k.key(&mut c[0], "Power", "Standby", pal.red, util_h, false);
        k.key(&mut c[1], "Source", "Source", pal.btn, util_h, false);
        k.key(&mut c[2], "Mute", "Mute", pal.btn, util_h, false);
    });
    ui.add_space(section_gap);

    if apps.is_empty() {
        ui.allocate_space(vec2(ui.available_width(), app_h));
    } else {
        ui.columns(3, |c| {
            for (i, a) in apps.iter().take(QUICK_APPS).enumerate() {
                if app_tile(&mut c[i], pal, a, app_h).clicked() {
                    k.tv.send(Cmd::Launch(a.intent.clone()));
                }
            }
        });
    }
    ui.add_space(section_gap);

    ui.columns(3, |c| {
        k.key(&mut c[0], "Vol +", "VolumeUp", pal.btn, dpad_h, true);
        k.key(&mut c[1], "⏶", "CursorUp", pal.btn, dpad_h, true);
        k.key(&mut c[2], "Ch +", "ChannelStepUp", pal.btn, dpad_h, true);
    });
    ui.columns(3, |c| {
        k.key(&mut c[0], "⏴", "CursorLeft", pal.btn, dpad_h, true);
        k.key(&mut c[1], "OK", "Confirm", pal.accent, dpad_h, false);
        k.key(&mut c[2], "⏵", "CursorRight", pal.btn, dpad_h, true);
    });
    ui.columns(3, |c| {
        k.key(&mut c[0], "Vol −", "VolumeDown", pal.btn, dpad_h, true);
        k.key(&mut c[1], "⏷", "CursorDown", pal.btn, dpad_h, true);
        k.key(&mut c[2], "Ch −", "ChannelStepDown", pal.btn, dpad_h, true);
    });
    ui.columns(3, |c| {
        k.key(&mut c[0], "Back", "Back", pal.btn, util_h, false);
        k.key(&mut c[1], "Home", "Home", pal.btn, util_h, false);
        k.key(&mut c[2], "Options", "Options", pal.btn, util_h, false);
    });
    ui.add_space(section_gap);

    for row in [["1", "2", "3"], ["4", "5", "6"], ["7", "8", "9"]] {
        ui.columns(3, |c| {
            for (i, d) in row.iter().enumerate() {
                k.key(&mut c[i], d, &format!("Digit{d}"), pal.btn, num_h, false);
            }
        });
    }
    ui.columns(3, |c| {
        k.key(&mut c[0], "TV", "WatchTV", pal.btn, num_h, false);
        k.key(&mut c[1], "0", "Digit0", pal.btn, num_h, false);
        k.key(&mut c[2], "Guide", "Find", pal.btn, num_h, false);
    });
}

/// Classifies a pointer gesture: `+1` = swipe left (next page), `-1` = swipe right (prev page), `0` = none.
fn classify_horizontal_swipe(start: egui::Pos2, end: egui::Pos2) -> i32 {
    let dx = end.x - start.x;
    let dy = end.y - start.y;
    if dx.abs() >= 48.0 && dx.abs() > dy.abs() * 1.25 {
        if dx < 0.0 {
            1
        } else {
            -1
        }
    } else {
        0
    }
}

/// Compact reload button with vector refresh icon for the Apps header.
fn apps_reload_button(ui: &mut Ui, pal: Pal, enabled: bool) -> bool {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(94.0, 32.0), sense);
    let p = ui.painter_at(rect);
    let fill = if !enabled {
        pal.disabled_fill
    } else if resp.is_pointer_button_down_on() {
        lighten(pal.btn, 36)
    } else if resp.hovered() {
        lighten(pal.btn, 14)
    } else {
        settings_surface(pal)
    };
    p.rect_filled(rect, CornerRadius::same(RADIUS_CONTROL), fill);
    let fg = if enabled {
        Color32::WHITE
    } else {
        Color32::from_gray(115)
    };
    paint_settings_icon(
        &p,
        egui::Rect::from_center_size(
            egui::pos2(rect.left() + 18.0, rect.center().y),
            vec2(15.0, 15.0),
        ),
        SettingsIcon::Refresh,
        if enabled { lighten(pal.accent, 35) } else { fg },
    );
    let g = layout_fit(&p, "Reload", 13.0, 10.5, rect.width() - 36.0, fg);
    p.galley(
        egui::pos2(rect.left() + 32.0, rect.center().y - g.size().y / 2.0),
        g,
        fg,
    );
    if enabled && resp.clicked() {
        crate::haptic_tap();
        return true;
    }
    false
}

/// All apps the TV reports, paged with Prev/Next buttons and horizontal swipe navigation.
fn apps_tab(
    ui: &mut Ui,
    pal: Pal,
    tv: &Tv,
    apps: &[App],
    page: &mut usize,
    swipe_start: &mut Option<egui::Pos2>,
) {
    let supported = lock(&tv.shared).apps_supported;
    if !supported || apps.is_empty() {
        ui.add_space(16.0);
        Frame::new()
            .fill(settings_surface(pal))
            .corner_radius(CornerRadius::same(RADIUS_CARD))
            .inner_margin(Margin::symmetric(20, 24))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.vertical_centered(|ui| {
                    let (icon_r, _) = ui.allocate_exact_size(vec2(44.0, 44.0), Sense::hover());
                    let [ar, ag, ab, _] = pal.accent.to_srgba_unmultiplied();
                    ui.painter().circle_filled(
                        icon_r.center(),
                        22.0,
                        Color32::from_rgba_unmultiplied(ar, ag, ab, 36),
                    );
                    paint_settings_icon(
                        ui.painter(),
                        egui::Rect::from_center_size(icon_r.center(), vec2(20.0, 20.0)),
                        SettingsIcon::Apps,
                        lighten(pal.accent, 35),
                    );
                    ui.add_space(8.0);
                    let (title, sub) = if !supported {
                        (
                            "Apps unavailable",
                            "This TV model does not expose an app launcher over JointSpace.",
                        )
                    } else {
                        (
                            "Loading TV apps...",
                            "Make sure your TV is awake on the same Wi-Fi network.",
                        )
                    };
                    ui.label(
                        RichText::new(title)
                            .size(16.0)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    ui.add_space(2.0);
                    ui.label(RichText::new(sub).size(13.0).color(TEXT_SECONDARY));
                    if supported {
                        ui.add_space(10.0);
                        if apps_reload_button(ui, pal, true) {
                            tv.send(Cmd::LoadApps {
                                refresh_icons: true,
                            });
                        }
                    }
                });
            });
        return;
    }

    // Compact header with Reload apps action
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(format!("Apps ({})", apps.len()))
                .size(14.5)
                .strong()
                .color(Color32::WHITE),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if apps_reload_button(ui, pal, true) {
                tv.send(Cmd::LoadApps {
                    refresh_icons: true,
                });
            }
        });
    });

    let gap = ui.spacing().item_spacing.y;
    let pager_h = 48.0;
    let cols = 3;
    let avail = ui.available_height();

    // Only reserve pager space if the apps actually spill onto multiple pages
    let rows_full = (((avail + gap) / (100.0 + gap)).floor() as usize).max(1);
    let need_pager = apps.len() > cols * rows_full;
    let (rows, grid_h) = if need_pager {
        let gh = avail - pager_h - gap;
        let r = (((gh + gap) / (100.0 + gap)).floor() as usize).max(1);
        (r, gh)
    } else {
        (rows_full, avail)
    };
    let per_page = cols * rows;
    let pages = apps.len().div_ceil(per_page);
    *page = (*page).min(pages - 1);
    let tile_h = ((grid_h - gap * (rows as f32 - 1.0)) / rows as f32).max(60.0);

    // Track horizontal swipe gestures across the apps grid without blocking taps
    let grid_top = ui.cursor().min;
    let grid_rect = egui::Rect::from_min_size(grid_top, vec2(ui.available_width(), grid_h));
    let (pressed, released, interact_pos) = ui.ctx().input(|i| {
        (
            i.pointer.any_pressed(),
            i.pointer.any_released(),
            i.pointer.interact_pos(),
        )
    });
    if pressed {
        *swipe_start = interact_pos.filter(|p| grid_rect.contains(*p));
    }
    let drag_dist = match (*swipe_start, interact_pos) {
        (Some(start), Some(cur)) => cur.distance(start),
        _ => 0.0,
    };
    let swiping = drag_dist >= 18.0;

    let chunk: Vec<_> = apps.iter().skip(*page * per_page).take(per_page).collect();
    for r in 0..rows {
        ui.columns(cols, |c| {
            for (i, col) in c.iter_mut().enumerate() {
                match chunk.get(r * cols + i) {
                    Some(a) => {
                        if app_tile(col, pal, a, tile_h).clicked() && !swiping {
                            tv.send(Cmd::Launch(a.intent.clone()));
                        }
                    }
                    None => {
                        col.allocate_space(vec2(col.available_width(), tile_h));
                    }
                }
            }
        });
    }

    if released {
        if let (Some(start), Some(end)) = (swipe_start.take(), interact_pos) {
            match classify_horizontal_swipe(start, end) {
                1 if *page + 1 < pages => {
                    *page += 1;
                    crate::haptic_tap();
                }
                -1 if *page > 0 => {
                    *page -= 1;
                    crate::haptic_tap();
                }
                _ => {}
            }
        }
    }

    if need_pager {
        ui.columns(3, |c| {
            if pill_ex(&mut c[0], pal, "Prev", pal.btn, pager_h, 16.0, *page > 0).clicked() {
                *page -= 1;
            }
            pill_ex(
                &mut c[1],
                pal,
                &format!("{} / {}", *page + 1, pages),
                pal.disabled_fill,
                pager_h,
                16.0,
                false,
            );
            if pill_ex(
                &mut c[2],
                pal,
                "Next",
                pal.btn,
                pager_h,
                16.0,
                *page + 1 < pages,
            )
            .clicked()
            {
                *page += 1;
            }
        });
    }
}

/// Cohesive Movie/Music Media hub using the same borderless section containers as Settings.
fn media_tab(ui: &mut Ui, pal: Pal, s: &mut RemoteState) {
    let (ambi_supported, ambi_style, screen_supported, screen_on) = {
        let sh = lock(&s.tv.shared);
        (
            sh.ambilight_supported,
            sh.ambi_style.clone(),
            sh.screen_supported,
            sh.screen_on,
        )
    };
    let h = 46.0;

    egui::ScrollArea::vertical()
        .auto_shrink([false; 2])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 12.0;

            settings_section(ui, pal, "Playback", |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                        let mut k = Keys {
                            tv: &s.tv,
                            hold: &mut s.hold,
                            pal,
                        };
                        ui.columns(3, |c| {
                            k.key(&mut c[0], "Rew", "Rewind", pal.btn, h, false);
                            k.key(&mut c[1], "Play", "Play", pal.green, h, false);
                            k.key(&mut c[2], "FF", "FastForward", pal.btn, h, false);
                        });
                        ui.columns(3, |c| {
                            k.key(&mut c[0], "Pause", "Pause", pal.btn, h, false);
                            k.key(&mut c[1], "Rec", "Record", pal.red, h, false);
                            k.key(&mut c[2], "Stop", "Stop", pal.btn, h, false);
                        });
                    });
            });

            settings_section(ui, pal, "Audio & Display", |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        volume_slider(ui, pal, &s.tv, &mut s.vol_drag, &mut s.vol_sent);
                    });
                if screen_supported {
                    settings_divider(ui);
                    let is_off = screen_on == Some(false);
                    if settings_row(
                        ui,
                        pal,
                        SettingsIcon::Screen,
                        "Screen off",
                        Some("Audio only with dark display"),
                        RowTrailing::Switch(is_off),
                        true,
                    )
                    .clicked()
                    {
                        s.tv.send(Cmd::SetScreen(is_off));
                    }
                }
                #[cfg(target_os = "android")]
                {
                    settings_divider(ui);
                    if settings_row(
                        ui,
                        pal,
                        SettingsIcon::Tv,
                        "Cast screen",
                        Some("Open Android wireless display picker"),
                        RowTrailing::Chevron,
                        true,
                    )
                    .clicked()
                    {
                        crate::open_cast_settings();
                    }
                }
            });

            if ambi_supported {
                settings_section(ui, pal, "Ambilight", |ui| {
                    Frame::new()
                        .inner_margin(Margin::symmetric(12, 10))
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            ui.columns(4, |c| {
                                for (i, (label, style)) in [
                                    ("Off", "OFF"),
                                    ("Video", "FOLLOW_VIDEO"),
                                    ("Audio", "FOLLOW_AUDIO"),
                                    ("Lounge", "Lounge light"),
                                ]
                                .into_iter()
                                .enumerate()
                                {
                                    let active = ambi_style.as_deref() == Some(style);
                                    let fill = if active { pal.accent } else { pal.btn };
                                    if pill_ex(&mut c[i], pal, label, fill, 42.0, 13.5, true)
                                        .clicked()
                                    {
                                        s.tv.send(Cmd::AmbiStyle(style));
                                    }
                                }
                            });
                        });
                });
            }

            settings_section(ui, pal, "Broadcast & Colour", |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                        let mut k = Keys {
                            tv: &s.tv,
                            hold: &mut s.hold,
                            pal,
                        };
                        ui.columns(4, |c| {
                            k.key(&mut c[0], "Info", "Info", pal.btn, 42.0, false);
                            k.key(&mut c[1], "Guide", "Find", pal.btn, 42.0, false);
                            k.key(&mut c[2], "Text", "Teletext", pal.btn, 42.0, false);
                            k.key(&mut c[3], "Sub", "Subtitle", pal.btn, 42.0, false);
                        });
                        ui.columns(4, |c| {
                            k.key(&mut c[0], "Red", "RedColour", pal.red, 36.0, false);
                            k.key(&mut c[1], "Green", "GreenColour", pal.green, 36.0, false);
                            k.key(&mut c[2], "Yellow", "YellowColour", pal.yellow, 36.0, false);
                            k.key(&mut c[3], "Blue", "BlueColour", pal.accent, 36.0, false);
                        });
                    });
            });

            ui.add_space(4.0);
        });
}

/// Touch-friendly horizontal slider used for Volume and Appearance settings.
fn touch_slider(
    ui: &mut Ui,
    pal: Pal,
    value: &mut f32,
    range: std::ops::RangeInclusive<f32>,
    active_col: Color32,
) -> bool {
    let (min, max) = (*range.start(), *range.end());
    let span = (max - min).max(f32::EPSILON);
    let (rect, resp) =
        ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click_and_drag());
    let pad = 18.0;
    let (x0, x1) = (rect.left() + pad, rect.right() - pad);
    let mut changed = false;
    if resp.dragged() || resp.is_pointer_button_down_on() || resp.clicked() {
        if let Some(pos) = resp.interact_pointer_pos() {
            let f = ((pos.x - x0) / (x1 - x0).max(1.0)).clamp(0.0, 1.0);
            let next = min + f * span;
            if (next - *value).abs() > 0.002 {
                *value = next;
                changed = true;
            }
        }
    }
    let f = ((*value - min) / span).clamp(0.0, 1.0);
    let cy = rect.center().y;
    let p = ui.painter();
    p.rect_filled(
        egui::Rect::from_min_max(egui::pos2(x0, cy - 5.0), egui::pos2(x1, cy + 5.0)),
        CornerRadius::same(5),
        pal.btn,
    );
    let xt = x0 + (x1 - x0) * f;
    p.rect_filled(
        egui::Rect::from_min_max(egui::pos2(x0, cy - 5.0), egui::pos2(xt, cy + 5.0)),
        CornerRadius::same(5),
        active_col,
    );
    p.circle_filled(
        egui::pos2(xt, cy),
        if resp.is_pointer_button_down_on() {
            16.0
        } else {
            13.0
        },
        Color32::WHITE,
    );
    changed
}

/// Drag/tap volume bar + direct Mute toggle.
fn volume_slider(ui: &mut Ui, pal: Pal, tv: &Tv, drag: &mut Option<u32>, sent: &mut Option<u32>) {
    let vol = lock(&tv.shared).volume;
    let Some(vol) = vol else {
        ui.label(RichText::new("Volume unavailable").weak());
        return;
    };
    let span = vol.max.saturating_sub(vol.min).max(1);
    let shown = drag.unwrap_or(vol.current).clamp(vol.min, vol.max);
    let muted = vol.muted && drag.is_none();

    ui.horizontal(|ui| {
        let label = if muted {
            format!("Volume  {shown} (muted)")
        } else {
            format!("Volume  {shown}")
        };
        ui.label(RichText::new(label).strong().color(Color32::WHITE));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.set_max_width(78.0);
            let (lbl, fill) = if muted {
                ("Unmute", pal.red)
            } else {
                ("Mute", pal.btn)
            };
            if pill_ex(ui, pal, lbl, fill, 28.0, 13.5, true).clicked() {
                tv.send(Cmd::SetMuted(!vol.muted));
            }
        });
    });

    let (rect, resp) =
        ui.allocate_exact_size(vec2(ui.available_width(), 42.0), Sense::click_and_drag());
    let pad = 20.0;
    let (x0, x1) = (rect.left() + pad, rect.right() - pad);
    let pos_to_val = |px: f32| -> u32 {
        let f = ((px - x0) / (x1 - x0).max(1.0)).clamp(0.0, 1.0);
        vol.min + (f * span as f32).round() as u32
    };

    if resp.dragged() || resp.is_pointer_button_down_on() {
        if let Some(pos) = resp.interact_pointer_pos() {
            let v = pos_to_val(pos.x);
            *drag = Some(v);
            if *sent != Some(v) && tv.pending() == 0 {
                *sent = Some(v);
                tv.send(Cmd::SetVolume(v));
            }
        }
    } else if let Some(v) = drag.take() {
        if *sent != Some(v) {
            tv.send(Cmd::SetVolume(v));
        }
        *sent = None;
    } else if resp.clicked() {
        if let Some(pos) = resp.interact_pointer_pos() {
            let v = pos_to_val(pos.x);
            tv.send(Cmd::SetVolume(v));
        }
    }

    let f = shown.saturating_sub(vol.min) as f32 / span as f32;
    let cy = rect.center().y;
    let p = ui.painter();
    p.rect_filled(
        egui::Rect::from_min_max(egui::pos2(x0, cy - 6.0), egui::pos2(x1, cy + 6.0)),
        CornerRadius::same(6),
        pal.btn,
    );
    let xt = x0 + (x1 - x0) * f;
    let bar_col = if muted {
        Color32::from_gray(110)
    } else {
        pal.accent
    };
    p.rect_filled(
        egui::Rect::from_min_max(egui::pos2(x0, cy - 6.0), egui::pos2(xt, cy + 6.0)),
        CornerRadius::same(6),
        bar_col,
    );
    p.circle_filled(
        egui::pos2(xt, cy),
        if resp.is_pointer_button_down_on() {
            18.0
        } else {
            14.0
        },
        Color32::WHITE,
    );
}

fn app_key(app: &App) -> String {
    if !app.id.is_empty() {
        app.id.clone()
    } else {
        app.label.clone()
    }
}

/// Interactive picker for choosing the Top 3 Quick Apps shown on the Main tab.
/// Subtle container fill derived from the active theme (no heavy borders).
fn settings_surface(pal: Pal) -> Color32 {
    let [r, g, b, a] = pal.btn.to_srgba_unmultiplied();
    Color32::from_rgba_unmultiplied(
        r.saturating_sub(8),
        g.saturating_sub(8),
        b.saturating_sub(8),
        a.min(220),
    )
}

#[derive(Clone, Copy)]
enum SettingsIcon {
    Tv,
    Power,
    Screen,
    Sliders,
    Aspect,
    Refresh,
    Palette,
    Apps,
    Haptics,
    Shield,
    Info,
}

#[derive(Clone, Copy)]
enum RowTrailing<'a> {
    Chevron,
    Value(&'a str),
    ValueChevron(&'a str),
    Switch(bool),
}

fn paint_back_arrow(p: &egui::Painter, c: egui::Pos2, col: Color32) {
    let st = egui::Stroke::new(2.0_f32, col);
    p.line_segment([c + vec2(-6.0, 0.0), c + vec2(6.0, 0.0)], st);
    p.line_segment([c + vec2(-6.0, 0.0), c + vec2(-1.0, -5.0)], st);
    p.line_segment([c + vec2(-6.0, 0.0), c + vec2(-1.0, 5.0)], st);
}

fn paint_chevron(p: &egui::Painter, c: egui::Pos2, col: Color32) {
    let st = egui::Stroke::new(1.8_f32, col);
    p.line_segment([c + vec2(-2.5, -4.5), c + vec2(2.5, 0.0)], st);
    p.line_segment([c + vec2(2.5, 0.0), c + vec2(-2.5, 4.5)], st);
}

fn paint_switch(p: &egui::Painter, rect: egui::Rect, on: bool, pal: Pal, enabled: bool) {
    let r = rect.height() * 0.5;
    let track = if !enabled {
        pal.disabled_fill
    } else if on {
        pal.accent
    } else {
        lighten(settings_surface(pal), 18)
    };
    p.rect_filled(rect, CornerRadius::same(r.round() as u8), track);
    if !on {
        p.rect_stroke(
            rect,
            CornerRadius::same(r.round() as u8),
            egui::Stroke::new(1.2_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 45)),
            egui::StrokeKind::Inside,
        );
    }
    let thumb_r = r - 3.0;
    let thumb_x = if on {
        rect.right() - r
    } else {
        rect.left() + r
    };
    let thumb_col = if !enabled {
        Color32::from_gray(120)
    } else if on {
        text_on(pal.accent)
    } else {
        Color32::from_gray(215)
    };
    p.circle_filled(egui::pos2(thumb_x, rect.center().y), thumb_r, thumb_col);
}

fn paint_settings_icon(p: &egui::Painter, rect: egui::Rect, icon: SettingsIcon, col: Color32) {
    let c = rect.center();
    let st = egui::Stroke::new(1.6_f32, col);
    match icon {
        SettingsIcon::Tv => {
            let screen = egui::Rect::from_center_size(c + vec2(0.0, -1.5), vec2(15.0, 10.5));
            p.rect_stroke(screen, CornerRadius::same(2), st, egui::StrokeKind::Inside);
            p.line_segment([c + vec2(-4.0, 6.0), c + vec2(4.0, 6.0)], st);
        }
        SettingsIcon::Power => {
            p.circle_stroke(c + vec2(0.0, 0.5), 6.0, st);
            p.line_segment([c + vec2(0.0, -7.0), c + vec2(0.0, -1.0)], st);
        }
        SettingsIcon::Screen => {
            let screen = egui::Rect::from_center_size(c, vec2(15.0, 10.5));
            p.rect_stroke(screen, CornerRadius::same(2), st, egui::StrokeKind::Inside);
            p.line_segment([c + vec2(-6.5, 5.5), c + vec2(6.5, -5.5)], st);
        }
        SettingsIcon::Sliders => {
            p.line_segment([c + vec2(-7.0, -3.5), c + vec2(7.0, -3.5)], st);
            p.circle_filled(c + vec2(-2.5, -3.5), 2.3, col);
            p.line_segment([c + vec2(-7.0, 3.5), c + vec2(7.0, 3.5)], st);
            p.circle_filled(c + vec2(2.5, 3.5), 2.3, col);
        }
        SettingsIcon::Aspect => {
            let frame = egui::Rect::from_center_size(c, vec2(15.5, 11.0));
            p.rect_stroke(frame, CornerRadius::same(2), st, egui::StrokeKind::Inside);
            p.line_segment([c + vec2(-4.5, -2.5), c + vec2(-2.0, -2.5)], st);
            p.line_segment([c + vec2(-4.5, -2.5), c + vec2(-4.5, 0.0)], st);
            p.line_segment([c + vec2(4.5, 2.5), c + vec2(2.0, 2.5)], st);
            p.line_segment([c + vec2(4.5, 2.5), c + vec2(4.5, 0.0)], st);
        }
        SettingsIcon::Refresh => {
            p.circle_stroke(c, 5.8, st);
            p.line_segment([c + vec2(3.2, -5.8), c + vec2(6.2, -3.2)], st);
            p.line_segment([c + vec2(6.2, -3.2), c + vec2(2.6, -2.0)], st);
        }
        SettingsIcon::Palette => {
            p.circle_stroke(c, 6.8, st);
            p.circle_filled(c + vec2(-2.5, -2.0), 1.4, col);
            p.circle_filled(c + vec2(2.5, -2.0), 1.4, col);
            p.circle_filled(c + vec2(-2.0, 2.5), 1.4, col);
        }
        SettingsIcon::Apps => {
            for (dx, dy) in [(-3.6, -3.6), (3.6, -3.6), (-3.6, 3.6), (3.6, 3.6)] {
                let sq = egui::Rect::from_center_size(c + vec2(dx, dy), vec2(5.2, 5.2));
                p.rect_stroke(sq, CornerRadius::same(1), st, egui::StrokeKind::Inside);
            }
        }
        SettingsIcon::Haptics => {
            let phone = egui::Rect::from_center_size(c, vec2(7.0, 12.5));
            p.rect_stroke(phone, CornerRadius::same(2), st, egui::StrokeKind::Inside);
            p.line_segment([c + vec2(-6.5, -3.5), c + vec2(-6.5, 3.5)], st);
            p.line_segment([c + vec2(6.5, -3.5), c + vec2(6.5, 3.5)], st);
        }
        SettingsIcon::Shield => {
            let pts = vec![
                c + vec2(0.0, -7.2),
                c + vec2(6.0, -4.5),
                c + vec2(5.2, 1.5),
                c + vec2(0.0, 7.2),
                c + vec2(-5.2, 1.5),
                c + vec2(-6.0, -4.5),
            ];
            p.add(egui::Shape::closed_line(pts, st));
        }
        SettingsIcon::Info => {
            p.circle_stroke(c, 6.8, st);
            p.circle_filled(c + vec2(0.0, -3.0), 1.1, col);
            p.line_segment([c + vec2(0.0, -0.5), c + vec2(0.0, 4.0)], st);
        }
    }
}

/// Consistent native-style subpage header with painted back arrow + title.
fn subpage_header(ui: &mut Ui, pal: Pal, title: &str) -> bool {
    let mut back = false;
    ui.horizontal(|ui| {
        let (rect, resp) = ui.allocate_exact_size(vec2(38.0, 38.0), Sense::click());
        let bg = if resp.is_pointer_button_down_on() {
            lighten(pal.btn, 36)
        } else if resp.hovered() {
            lighten(pal.btn, 12)
        } else {
            settings_surface(pal)
        };
        ui.painter().circle_filled(rect.center(), 18.0, bg);
        paint_back_arrow(ui.painter(), rect.center(), Color32::WHITE);
        if resp.clicked() {
            crate::haptic_tap();
            back = true;
        }
        ui.add_space(6.0);
        ui.label(
            RichText::new(title)
                .size(19.0)
                .strong()
                .color(Color32::WHITE),
        );
    });
    ui.add_space(6.0);
    back
}

/// Category header + subtly rounded borderless container for stacked settings rows.
fn settings_section(ui: &mut Ui, pal: Pal, title: &str, add_rows: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.add_space(6.0);
        ui.label(
            RichText::new(title.to_uppercase())
                .size(11.5)
                .strong()
                .color(Color32::from_gray(165)),
        );
    });
    ui.add_space(2.0);
    Frame::new()
        .fill(settings_surface(pal))
        .corner_radius(CornerRadius::same(16))
        .inner_margin(Margin::symmetric(0, 2))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            add_rows(ui);
        });
}

/// Subtle hairline separator indented past the leading icon.
fn settings_divider(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    let y = rect.center().y;
    ui.painter().line_segment(
        [
            egui::pos2(rect.left() + 54.0, y),
            egui::pos2(rect.right() - 14.0, y),
        ],
        egui::Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 18)),
    );
}

/// Reusable Android-style settings row: leading icon, title, optional subtitle, trailing control.
fn settings_row(
    ui: &mut Ui,
    pal: Pal,
    icon: SettingsIcon,
    title: &str,
    subtitle: Option<&str>,
    trailing: RowTrailing<'_>,
    enabled: bool,
) -> egui::Response {
    let h = if subtitle.is_some() { 56.0 } else { 48.0 };
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), sense);
    let p = ui.painter_at(rect);

    if enabled && resp.is_pointer_button_down_on() {
        p.rect_filled(
            rect.shrink2(vec2(4.0, 1.0)),
            CornerRadius::same(12),
            Color32::from_rgba_unmultiplied(255, 255, 255, 22),
        );
    } else if enabled && resp.hovered() {
        p.rect_filled(
            rect.shrink2(vec2(4.0, 1.0)),
            CornerRadius::same(12),
            Color32::from_rgba_unmultiplied(255, 255, 255, 10),
        );
    }

    let ppp = ui.ctx().pixels_per_point();
    let snap = |v: f32| (v * ppp).round() / ppp;

    // Leading icon inside subtle circular badge
    let icon_center = egui::pos2(rect.left() + 28.0, rect.center().y);
    let [ar, ag, ab, _] = pal.accent.to_srgba_unmultiplied();
    let badge_fill = if enabled {
        Color32::from_rgba_unmultiplied(ar, ag, ab, 34)
    } else {
        Color32::from_rgba_unmultiplied(255, 255, 255, 12)
    };
    let icon_col = if enabled {
        lighten(pal.accent, 35)
    } else {
        Color32::from_gray(115)
    };
    p.circle_filled(icon_center, 15.0, badge_fill);
    paint_settings_icon(
        &p,
        egui::Rect::from_center_size(icon_center, vec2(18.0, 18.0)),
        icon,
        icon_col,
    );

    // Trailing control layout & painting
    let right_edge = rect.right() - 14.0;
    let muted = Color32::from_gray(165);
    let chevron_col = if enabled {
        Color32::from_gray(155)
    } else {
        Color32::from_gray(95)
    };
    let text_right = match trailing {
        RowTrailing::Chevron => {
            paint_chevron(
                &p,
                egui::pos2(right_edge - 4.0, rect.center().y),
                chevron_col,
            );
            right_edge - 18.0
        }
        RowTrailing::Value(val) => {
            let g = layout_fit(&p, val, 13.0, 10.5, 110.0, muted);
            let vx = right_edge - g.size().x;
            let vy = rect.center().y - g.size().y / 2.0;
            p.galley(egui::pos2(snap(vx), snap(vy)), g, muted);
            vx - 10.0
        }
        RowTrailing::ValueChevron(val) => {
            paint_chevron(
                &p,
                egui::pos2(right_edge - 4.0, rect.center().y),
                chevron_col,
            );
            let g = layout_fit(&p, val, 13.0, 10.5, 96.0, muted);
            let vx = right_edge - 16.0 - g.size().x;
            let vy = rect.center().y - g.size().y / 2.0;
            p.galley(egui::pos2(snap(vx), snap(vy)), g, muted);
            vx - 10.0
        }
        RowTrailing::Switch(on) => {
            let sw = egui::Rect::from_center_size(
                egui::pos2(right_edge - 21.0, rect.center().y),
                vec2(42.0, 24.0),
            );
            paint_switch(&p, sw, on, pal, enabled);
            sw.left() - 10.0
        }
    };

    // Title + optional subtitle
    let text_left = rect.left() + 54.0;
    let max_w = (text_right - text_left).max(40.0);
    let title_col = if enabled {
        Color32::WHITE
    } else {
        Color32::from_gray(120)
    };
    let sub_col = if enabled {
        Color32::from_gray(165)
    } else {
        Color32::from_gray(100)
    };
    if let Some(sub) = subtitle {
        let tg = layout_fit(&p, title, 14.5, 11.5, max_w, title_col);
        let sg = layout_fit(&p, sub, 12.0, 10.0, max_w, sub_col);
        let total_h = tg.size().y + sg.size().y + 2.0;
        let y0 = rect.center().y - total_h / 2.0;
        p.galley(egui::pos2(snap(text_left), snap(y0)), tg.clone(), title_col);
        p.galley(
            egui::pos2(snap(text_left), snap(y0 + tg.size().y + 2.0)),
            sg,
            sub_col,
        );
    } else {
        let tg = layout_fit(&p, title, 14.5, 11.5, max_w, title_col);
        let y0 = rect.center().y - tg.size().y / 2.0;
        p.galley(egui::pos2(snap(text_left), snap(y0)), tg, title_col);
    }

    if enabled && resp.clicked() {
        crate::haptic_tap();
    }
    resp
}

fn quick_apps_editor(ui: &mut Ui, pal: Pal, s: &mut RemoteState) {
    if subpage_header(ui, pal, "Quick apps (top 3)") {
        s.settings_view = SettingsView::Main;
    }

    let mut pinned_keys: Vec<String> = match &s.favorites {
        Some(f) => f.apps.clone(),
        None => s.favs_cache.iter().map(app_key).collect(),
    };
    let mut changed = false;

    let slot_h = 72.0;
    settings_section(ui, pal, "Pinned on Remote", |ui| {
        Frame::new()
            .inner_margin(Margin::symmetric(10, 10))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.columns(QUICK_APPS, |c| {
                    for (slot, col) in c.iter_mut().enumerate() {
                        let app = pinned_keys.get(slot).and_then(|key| {
                            s.apps_cache.iter().find(|a| {
                                (!a.id.is_empty() && a.id == *key)
                                    || a.label.eq_ignore_ascii_case(key)
                            })
                        });
                        match app {
                            Some(a) => {
                                let tag = format!("#{}", slot + 1);
                                if app_tile_ex(col, pal, a, slot_h, Some(&tag)).clicked() {
                                    pinned_keys.remove(slot);
                                    changed = true;
                                }
                            }
                            None => {
                                pill_ex(
                                    col,
                                    pal,
                                    &format!("Slot {}", slot + 1),
                                    pal.disabled_fill,
                                    slot_h,
                                    13.0,
                                    false,
                                );
                            }
                        }
                    }
                });
            });
    });

    let hint = if pinned_keys.len() >= QUICK_APPS {
        "Tap a pinned app to remove it."
    } else {
        "Tap any app below to pin it."
    };
    ui.label(
        RichText::new(hint)
            .size(13.0)
            .color(Color32::from_gray(175)),
    );

    let gap = ui.spacing().item_spacing.y;
    let pager_h = 42.0;
    let cols = 3;
    let avail = (ui.available_height() - pager_h - gap).max(74.0);
    let rows = (((avail + gap) / (78.0 + gap)).floor() as usize).max(1);
    let per_page = cols * rows;
    let pages = s.apps_cache.len().max(1).div_ceil(per_page);
    s.favs_page = s.favs_page.min(pages - 1);
    let tile_h = ((avail - gap * (rows as f32 - 1.0)) / rows as f32).clamp(64.0, 86.0);

    let apps_snapshot = s.apps_cache.clone();
    let chunk: Vec<_> = apps_snapshot
        .iter()
        .skip(s.favs_page * per_page)
        .take(per_page)
        .collect();
    for r in 0..rows {
        ui.columns(cols, |c| {
            for (i, col) in c.iter_mut().enumerate() {
                match chunk.get(r * cols + i) {
                    Some(a) => {
                        let key = app_key(a);
                        let pos = pinned_keys
                            .iter()
                            .position(|k| *k == key || a.label.eq_ignore_ascii_case(k));
                        let tag = pos.map(|idx| format!("#{}", idx + 1));
                        if app_tile_ex(col, pal, a, tile_h, tag.as_deref()).clicked() {
                            if let Some(idx) = pos {
                                pinned_keys.remove(idx);
                                changed = true;
                            } else if pinned_keys.len() < QUICK_APPS {
                                pinned_keys.push(key);
                                changed = true;
                            }
                        }
                    }
                    None => {
                        col.allocate_space(vec2(col.available_width(), tile_h));
                    }
                }
            }
        });
    }

    ui.columns(3, |c| {
        if pill_ex(
            &mut c[0],
            pal,
            "Prev",
            pal.btn,
            pager_h,
            14.5,
            s.favs_page > 0,
        )
        .clicked()
        {
            s.favs_page -= 1;
        }
        pill_ex(
            &mut c[1],
            pal,
            &format!("{} / {}", s.favs_page + 1, pages),
            pal.disabled_fill,
            pager_h,
            14.5,
            false,
        );
        if pill_ex(
            &mut c[2],
            pal,
            "Next",
            pal.btn,
            pager_h,
            14.5,
            s.favs_page + 1 < pages,
        )
        .clicked()
        {
            s.favs_page += 1;
        }
    });

    if changed {
        s.save_favorites(Some(Favorites { apps: pinned_keys }));
    }
}

/// Theme presets, Accent swatches, custom Background Photo picker, and glass opacity sliders.
fn appearance_editor(ui: &mut Ui, pal: Pal, s: &mut RemoteState, tc: &mut ThemeCtrl<'_>) {
    if subpage_header(ui, pal, "Theme & background") {
        s.settings_view = SettingsView::Main;
    }

    let mut theme_changed = false;

    egui::ScrollArea::vertical()
        .auto_shrink([false; 2])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 10.0;

            settings_section(ui, pal, "Color Theme", |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                        for row in PRESETS.chunks(3) {
                            ui.columns(3, |c| {
                                for (i, preset) in row.iter().enumerate() {
                                    let active =
                                        tc.theme.bg == preset.bg && tc.theme.btn == preset.btn;
                                    let fill = Color32::from_rgb(
                                        preset.btn[0],
                                        preset.btn[1],
                                        preset.btn[2],
                                    );
                                    let resp = pill_ex(
                                        &mut c[i],
                                        pal,
                                        preset.name,
                                        fill,
                                        42.0,
                                        13.5,
                                        true,
                                    );
                                    if active {
                                        c[i].painter().rect_stroke(
                                            resp.rect.shrink(1.0),
                                            CornerRadius::same(12),
                                            egui::Stroke::new(
                                                2.0_f32,
                                                Color32::from_rgb(
                                                    preset.accent[0],
                                                    preset.accent[1],
                                                    preset.accent[2],
                                                ),
                                            ),
                                            egui::StrokeKind::Inside,
                                        );
                                    }
                                    if resp.clicked() {
                                        tc.theme.apply_preset(*preset);
                                        theme_changed = true;
                                    }
                                }
                            });
                        }
                    });
            });

            settings_section(ui, pal, "Accent Color", |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                        for row in ACCENT_SWATCHES.chunks(4) {
                            ui.columns(4, |c| {
                                for (i, &(name, rgb)) in row.iter().enumerate() {
                                    let active = tc.theme.accent == rgb;
                                    let col = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
                                    let resp = pill_ex(&mut c[i], pal, name, col, 36.0, 12.5, true);
                                    if active {
                                        c[i].painter().rect_stroke(
                                            resp.rect.shrink(1.0),
                                            CornerRadius::same(12),
                                            egui::Stroke::new(2.5_f32, Color32::WHITE),
                                            egui::StrokeKind::Inside,
                                        );
                                    }
                                    if resp.clicked() {
                                        tc.theme.accent = rgb;
                                        theme_changed = true;
                                    }
                                }
                            });
                        }
                    });
            });

            settings_section(ui, pal, "Background Photo", |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(12, 10))
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing = vec2(8.0, 8.0);
                        ui.columns(2, |c| {
                            if pill_ex(&mut c[0], pal, "Pick photo", pal.accent, 42.0, 14.0, true)
                                .clicked()
                            {
                                *tc.watch_bg_until =
                                    Some(Instant::now() + Duration::from_secs(120));
                                if let Err(e) = theme::open_photo_picker(c[0].ctx()) {
                                    let mut sh = lock(&s.tv.shared);
                                    sh.status = format!("Photo picker: {e}");
                                    sh.status_ok = false;
                                }
                            }
                            if pill_ex(
                                &mut c[1],
                                pal,
                                "Clear photo",
                                pal.btn,
                                42.0,
                                14.0,
                                tc.has_bg,
                            )
                            .clicked()
                            {
                                if let Err(e) = theme::clear_background() {
                                    let mut sh = lock(&s.tv.shared);
                                    sh.status = format!("Clear photo: {e}");
                                    sh.status_ok = false;
                                } else {
                                    *tc.bg_dirty = true;
                                }
                            }
                        });

                        #[cfg(not(target_os = "android"))]
                        ui.label(
                            RichText::new(
                                "Tip: you can also drag & drop any PNG/JPG/WebP onto this window.",
                            )
                            .size(12.0)
                            .color(Color32::from_gray(165)),
                        );

                        if tc.has_bg {
                            let op_pct = (tc.theme.btn_opacity * 100.0).round() as u32;
                            section_label(ui, &format!("Button opacity  {op_pct}%"));
                            if touch_slider(
                                ui,
                                pal,
                                &mut tc.theme.btn_opacity,
                                0.35..=1.0,
                                pal.accent,
                            ) {
                                theme_changed = true;
                            }
                            let dim_pct = (tc.theme.bg_dim * 100.0).round() as u32;
                            section_label(ui, &format!("Background dim  {dim_pct}%"));
                            if touch_slider(ui, pal, &mut tc.theme.bg_dim, 0.0..=0.85, pal.accent) {
                                theme_changed = true;
                            }
                        }
                    });
            });
        });

    if theme_changed {
        let _ = tc.theme.save();
    }
}

fn section_label(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(13.0).color(TEXT_SECONDARY));
}

/// Dedicated Privacy Policy, Terms of Use & App Info page inside Settings.
fn legal_view(ui: &mut Ui, pal: Pal, s: &mut RemoteState) {
    if subpage_header(ui, pal, "Privacy & Terms") {
        s.settings_view = SettingsView::Main;
    }

    let bullet = |ui: &mut Ui, accent: Color32, title: &str, desc: &str| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let (dot_rect, _) = ui.allocate_exact_size(vec2(8.0, 14.0), Sense::hover());
            ui.painter().circle_filled(dot_rect.center(), 3.5, accent);
            ui.label(
                RichText::new(title)
                    .size(13.5)
                    .strong()
                    .color(Color32::WHITE),
            );
        });
        Frame::new()
            .inner_margin(Margin {
                left: 16,
                right: 0,
                top: 0,
                bottom: 4,
            })
            .show(ui, |ui| {
                ui.label(
                    RichText::new(desc)
                        .size(12.5)
                        .color(Color32::from_gray(185)),
                );
            });
    };

    egui::ScrollArea::vertical()
        .auto_shrink([false; 2])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 10.0;

            settings_section(ui, pal, "About", |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(14, 12))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new("RemoteX")
                                    .size(17.0)
                                    .strong()
                                    .color(Color32::WHITE),
                            );
                            ui.add_space(4.0);
                            Frame::new()
                                .fill(pal.accent)
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(Margin::symmetric(8, 3))
                                .show(ui, |ui| {
                                    ui.label(
                                        RichText::new(format!("v{}", env!("CARGO_PKG_VERSION")))
                                            .size(11.5)
                                            .strong()
                                            .color(text_on(pal.accent)),
                                    );
                                });
                        });
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("Native remote control for Philips JointSpace v6 TVs.")
                                .size(13.0)
                                .color(Color32::from_gray(195)),
                        );
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new(
                                "PolyForm Noncommercial License 1.0.0 · Source-Available",
                            )
                            .size(12.0)
                            .color(lighten(pal.accent, 30)),
                        );
                    });
            });

            settings_section(ui, pal, "Privacy Policy", |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(14, 12))
                    .show(ui, |ui| {
                        bullet(
                            ui,
                            pal.green,
                            "Zero data collection",
                            "No analytics, telemetry, tracking, crash reports, or accounts.",
                        );
                        bullet(
                            ui,
                            pal.green,
                            "100% local Wi-Fi",
                            "Commands go directly from this device to your TV. No cloud servers.",
                        );
                        bullet(
                            ui,
                            pal.green,
                            "Stored only on your device",
                            "Pairing keys, favorites, themes, and custom photos stay local.",
                        );
                    });
            });

            settings_section(ui, pal, "Terms of Use & License", |ui| {
                Frame::new()
                    .inner_margin(Margin::symmetric(14, 12))
                    .show(ui, |ui| {
                        bullet(
                            ui,
                            pal.accent,
                            "Personal & non-commercial use",
                            "Free to use, study, and modify for personal purposes. Commercial use, resale, or ad monetization requires written permission from the author.",
                        );
                        bullet(
                            ui,
                            pal.yellow,
                            "Unofficial project",
                            "Not affiliated with or endorsed by Philips or TP Vision. All trademarks belong to their respective owners.",
                        );
                        ui.add_space(2.0);
                        ui.label(
                            RichText::new("Provided \"as is\", without warranty of any kind.")
                                .size(12.0)
                                .italics()
                                .color(Color32::from_gray(160)),
                        );
                    });
            });
        });
}

/// Compact connected-device summary card at the top of Settings.
fn connected_device_card(ui: &mut Ui, pal: Pal, s: &RemoteState, connected: Option<bool>) {
    let tv_name = if s.cfg.secure {
        "Philips Android TV"
    } else {
        "Philips Smart TV"
    };
    let (status_text, dot_col) = match connected {
        Some(true) if s.cfg.secure => ("Connected · Encrypted JointSpace v6", pal.green),
        Some(true) => ("Connected · Local JointSpace v6", pal.green),
        Some(false) => ("Disconnected · Tap Change TV or Wake TV", pal.red),
        None => ("Connecting to TV...", pal.yellow),
    };

    Frame::new()
        .fill(settings_surface(pal))
        .corner_radius(CornerRadius::same(16))
        .inner_margin(Margin::symmetric(14, 12))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (icon_rect, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
                let [ar, ag, ab, _] = pal.accent.to_srgba_unmultiplied();
                ui.painter().circle_filled(
                    icon_rect.center(),
                    20.0,
                    Color32::from_rgba_unmultiplied(ar, ag, ab, 42),
                );
                paint_settings_icon(
                    ui.painter(),
                    egui::Rect::from_center_size(icon_rect.center(), vec2(20.0, 20.0)),
                    SettingsIcon::Tv,
                    lighten(pal.accent, 35),
                );
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(tv_name)
                                .size(15.5)
                                .strong()
                                .color(Color32::WHITE),
                        );
                        let (dot_r, _) = ui.allocate_exact_size(vec2(10.0, 14.0), Sense::hover());
                        ui.painter().circle_filled(dot_r.center(), 4.0, dot_col);
                    });
                    ui.label(
                        RichText::new(status_text)
                            .size(12.0)
                            .color(Color32::from_gray(170)),
                    );
                });
            });
        });
}

fn active_preset_name(theme: &Theme) -> &'static str {
    PRESETS
        .iter()
        .find(|p| p.bg == theme.bg && p.btn == theme.btn)
        .map(|p| p.name)
        .unwrap_or("Custom")
}

/// Polished native-style Settings screen grouped into logical categories.
fn settings_tab(
    ui: &mut Ui,
    pal: Pal,
    s: &mut RemoteState,
    tc: &mut ThemeCtrl<'_>,
    go_setup: &mut bool,
) {
    match s.settings_view {
        SettingsView::QuickApps => {
            quick_apps_editor(ui, pal, s);
            return;
        }
        SettingsView::Appearance => {
            appearance_editor(ui, pal, s, tc);
            return;
        }
        SettingsView::Legal => {
            legal_view(ui, pal, s);
            return;
        }
        SettingsView::Main => {}
    }

    let (connected, apps_supported) = {
        let sh = lock(&s.tv.shared);
        (sh.connected, sh.apps_supported)
    };

    egui::ScrollArea::vertical()
        .auto_shrink([false; 2])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 12.0;

            connected_device_card(ui, pal, s, connected);

            // 1. Device & Connection
            settings_section(ui, pal, "Device & Connection", |ui| {
                if settings_row(
                    ui,
                    pal,
                    SettingsIcon::Tv,
                    "Change TV",
                    Some("Pair or switch to another TV"),
                    RowTrailing::Chevron,
                    true,
                )
                .clicked()
                {
                    *go_setup = true;
                }
                settings_divider(ui);

                if settings_row(
                    ui,
                    pal,
                    SettingsIcon::Power,
                    "Wake TV",
                    Some("Send Wake-on-LAN signal"),
                    RowTrailing::Chevron,
                    true,
                )
                .clicked()
                {
                    s.tv.send(Cmd::Wake);
                }

                settings_divider(ui);
                if settings_row(
                    ui,
                    pal,
                    SettingsIcon::Sliders,
                    "TV settings",
                    None,
                    RowTrailing::Chevron,
                    true,
                )
                .clicked()
                {
                    s.tv.send(Cmd::Key("Adjust".into()));
                }

                settings_divider(ui);
                if settings_row(
                    ui,
                    pal,
                    SettingsIcon::Aspect,
                    "Picture format",
                    None,
                    RowTrailing::Chevron,
                    true,
                )
                .clicked()
                {
                    s.tv.send(Cmd::Key("Viewmode".into()));
                }
            });

            // 2. Personalization
            settings_section(ui, pal, "Personalization", |ui| {
                let preset_name = active_preset_name(tc.theme);
                if settings_row(
                    ui,
                    pal,
                    SettingsIcon::Palette,
                    "Theme & background",
                    Some("Colors, accent, and custom photo"),
                    RowTrailing::ValueChevron(preset_name),
                    true,
                )
                .clicked()
                {
                    s.settings_view = SettingsView::Appearance;
                }
                settings_divider(ui);

                let fav_count = format!("{} / {}", s.favs_cache.len(), QUICK_APPS);
                let fav_enabled = apps_supported && !s.apps_cache.is_empty();
                if settings_row(
                    ui,
                    pal,
                    SettingsIcon::Apps,
                    "Quick apps",
                    Some("Pin top 3 apps on Remote"),
                    RowTrailing::ValueChevron(&fav_count),
                    fav_enabled,
                )
                .clicked()
                {
                    s.settings_view = SettingsView::QuickApps;
                    s.favs_page = 0;
                }
            });

            // 3. Preferences
            settings_section(ui, pal, "Preferences", |ui| {
                if settings_row(
                    ui,
                    pal,
                    SettingsIcon::Haptics,
                    "Haptic feedback",
                    Some("Subtle vibration on button taps"),
                    RowTrailing::Switch(tc.theme.haptics),
                    true,
                )
                .clicked()
                {
                    tc.theme.haptics = !tc.theme.haptics;
                    crate::set_haptics_enabled(tc.theme.haptics);
                    let _ = tc.theme.save();
                }
            });

            // 4. About
            settings_section(ui, pal, "About", |ui| {
                if settings_row(
                    ui,
                    pal,
                    SettingsIcon::Shield,
                    "Privacy & terms",
                    Some("Privacy policy, license, and disclaimer"),
                    RowTrailing::Chevron,
                    true,
                )
                .clicked()
                {
                    s.settings_view = SettingsView::Legal;
                }
                settings_divider(ui);

                let ver = format!("v{}", env!("CARGO_PKG_VERSION"));
                settings_row(
                    ui,
                    pal,
                    SettingsIcon::Info,
                    "Version",
                    Some("RemoteX · Source-Available"),
                    RowTrailing::Value(&ver),
                    false,
                );
            });

            ui.add_space(4.0);
        });
}

/// Draws the remote. Returns true when the user asked to go back to Setup.
fn remote_ui(ctx: &egui::Context, pal: Pal, s: &mut RemoteState, tc: &mut ThemeCtrl<'_>) -> bool {
    if !ctx.input(|i| i.pointer.any_down()) {
        s.hold.just_released = s.hold.active.take();
    } else {
        s.hold.just_released = None;
    }

    if back_pressed(ctx) {
        if s.tab == RemoteTab::Settings && s.settings_view != SettingsView::Main {
            s.settings_view = SettingsView::Main;
        } else if s.tab != RemoteTab::Main {
            s.tab = RemoteTab::Main;
        }
    }

    s.sync_apps_cache();
    let mut go_setup = false;

    tab_bar(ctx, pal, &mut s.tab);
    if s.tab != RemoteTab::Settings {
        s.settings_view = SettingsView::Main;
    }
    if s.tab == RemoteTab::Media && s.prev_tab != RemoteTab::Media {
        s.tv.send(Cmd::LoadVolume);
        s.tv.send(Cmd::LoadAmbiStyle);
        s.tv.send(Cmd::LoadScreenState);
    }
    s.prev_tab = s.tab;

    egui::CentralPanel::default()
        .frame(Frame::new().fill(pal.panel_fill).inner_margin(Margin {
            left: 14,
            right: 14,
            top: safe_insets().0,
            bottom: 8,
        }))
        .show(ctx, |ui| {
            status_line(ui, pal, &s.tv);
            match s.tab {
                RemoteTab::Main => {
                    let mut k = Keys {
                        tv: &s.tv,
                        hold: &mut s.hold,
                        pal,
                    };
                    main_tab(ui, &mut k, &s.favs_cache);
                }
                RemoteTab::Apps => apps_tab(
                    ui,
                    pal,
                    &s.tv,
                    &s.apps_cache,
                    &mut s.apps_page,
                    &mut s.apps_swipe,
                ),
                RemoteTab::Media => media_tab(ui, pal, s),
                RemoteTab::Settings => settings_tab(ui, pal, s, tc, &mut go_setup),
            }
        });
    go_setup
}

// ───────────────────────────── Setup ─────────────────────────────

#[derive(Default)]
struct SetupShared {
    /// Incremented on every new async operation or step transition so stale threads never clobber UI
    epoch: u64,
    msg: String,
    session: Option<PairSession>,
    /// Paired config if `save()` failed (so credentials are not lost!)
    unsaved: Option<Config>,
    done: Option<Config>,
    busy: bool,
    scanning: bool,
    found: Vec<Found>,
}

#[derive(PartialEq, Clone, Copy)]
enum Step {
    Pick,
    Manual,
    Pin,
}

/// Find the TV on the network, tap it, type the PIN if required.
struct Setup {
    step: Step,
    host: String,
    port: u16,
    pin: String,
    /// Previous config so user can Cancel out of "Change TV", and fallback MAC is preserved
    prev_cfg: Option<Config>,
    started: bool,
    shared: Arc<Mutex<SetupShared>>,
}

/// Read-only value display; input comes from the on-screen keypad.
fn value_box(ui: &mut Ui, pal: Pal, text: &str, placeholder: &str) {
    Frame::new()
        .fill(settings_surface(pal))
        .corner_radius(CornerRadius::same(RADIUS_CARD))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.set_height(56.0);
            ui.centered_and_justified(|ui| {
                if text.is_empty() {
                    ui.label(RichText::new(placeholder).size(24.0).color(TEXT_MUTED));
                } else {
                    ui.label(
                        RichText::new(text)
                            .size(28.0)
                            .strong()
                            .color(Color32::WHITE),
                    );
                }
            });
        });
}

/// 4x3 keypad filling `kh`-high rows; `left` is the bottom-left key ("Clear" or ".").
fn keypad(ui: &mut Ui, pal: Pal, target: &mut String, left: &str, kh: f32) {
    for row in [
        ["1", "2", "3"],
        ["4", "5", "6"],
        ["7", "8", "9"],
        [left, "0", "Del"],
    ] {
        ui.columns(3, |c| {
            for (i, key) in row.iter().enumerate() {
                if pill_ex(&mut c[i], pal, key, pal.btn, kh, 26.0, true).clicked() {
                    match *key {
                        "Del" => {
                            target.pop();
                        }
                        "Clear" => target.clear(),
                        _ => target.push_str(key),
                    }
                }
            }
        });
    }
}

impl Setup {
    fn new(prev: Option<Config>) -> Self {
        let host = prev
            .as_ref()
            .map(|c| c.host.clone())
            .unwrap_or_else(|| "192.168.1.".into());
        Self {
            step: Step::Pick,
            host,
            port: 1926,
            pin: String::new(),
            prev_cfg: prev,
            started: false,
            shared: Arc::new(Mutex::new(SetupShared::default())),
        }
    }

    fn fallback_mac(&self) -> String {
        self.prev_cfg
            .as_ref()
            .filter(|c| c.host == self.host.trim())
            .map(|c| c.mac.clone())
            .unwrap_or_default()
    }

    fn bump_epoch(&self) -> u64 {
        let mut s = lock(&self.shared);
        s.epoch = s.epoch.wrapping_add(1);
        s.epoch
    }

    fn scan(&self, ctx: &egui::Context) {
        let (shared, ctx) = (self.shared.clone(), ctx.clone());
        let epoch = {
            let mut s = lock(&shared);
            if s.scanning {
                return;
            }
            s.epoch = s.epoch.wrapping_add(1);
            s.scanning = true;
            s.msg.clear();
            s.found.clear();
            s.epoch
        };
        thread::spawn(move || {
            let r = discover::scan(Duration::from_millis(2500));
            let mut s = lock(&shared);
            s.scanning = false;
            if s.epoch == epoch {
                match r {
                    Ok(list) if list.is_empty() => {
                        s.msg = "No TV found. Turn it on and connect this device to the same Wi-Fi."
                            .into()
                    }
                    Ok(list) => s.found = list,
                    Err(e) => s.msg = e,
                }
            }
            ctx.request_repaint();
        });
    }

    fn connect_found(&mut self, f: &Found, ctx: &egui::Context) {
        self.host = f.ip.clone();
        self.port = f.port;
        if f.secure {
            self.request_pin(ctx);
        } else {
            self.connect_plain_tv(ctx);
        }
    }

    fn connect_manual(&mut self, ctx: &egui::Context) {
        let host = match validate_host(&self.host) {
            Ok(h) => h,
            Err(e) => {
                let mut s = lock(&self.shared);
                s.msg = e;
                return;
            }
        };
        self.host = host.clone();
        self.step = Step::Pin;
        self.pin.clear();
        let mac = self.fallback_mac();
        let (shared, ctx) = (self.shared.clone(), ctx.clone());
        let epoch = {
            let mut s = lock(&shared);
            s.epoch = s.epoch.wrapping_add(1);
            s.busy = true;
            s.session = None;
            s.unsaved = None;
            s.msg = "Detecting TV…".into();
            s.epoch
        };
        thread::spawn(move || {
            let probed = discover::probe_host(&host);
            let result = match probed {
                Some(f) if !f.secure => connect_plain(&f.ip, f.port, &mac).map(ManualResult::Plain),
                Some(f) => pair_request(&f.ip, f.port).map(ManualResult::Session),
                None => pair_request(&host, 1926).map(ManualResult::Session),
            };
            let mut s = lock(&shared);
            if s.epoch != epoch {
                return;
            }
            match result {
                Ok(ManualResult::Plain(cfg)) => match cfg.save() {
                    Ok(()) => s.done = Some(cfg),
                    Err(e) => {
                        s.msg = format!("Connected, but couldn't save: {e}");
                        s.unsaved = Some(cfg);
                    }
                },
                Ok(ManualResult::Session(sess)) => {
                    s.session = Some(sess);
                    s.msg = "Type the PIN shown on your TV.".into();
                }
                Err(e) => s.msg = e,
            }
            s.busy = false;
            ctx.request_repaint();
        });
    }

    fn connect_plain_tv(&mut self, ctx: &egui::Context) {
        let host = self.host.trim().to_owned();
        let port = self.port;
        let mac = self.fallback_mac();
        let (shared, ctx) = (self.shared.clone(), ctx.clone());
        let epoch = {
            let mut s = lock(&shared);
            s.epoch = s.epoch.wrapping_add(1);
            s.busy = true;
            s.unsaved = None;
            s.msg = "Connecting…".into();
            s.epoch
        };
        thread::spawn(move || {
            let r = connect_plain(&host, port, &mac);
            let mut s = lock(&shared);
            if s.epoch != epoch {
                return;
            }
            match r {
                Ok(cfg) => match cfg.save() {
                    Ok(()) => s.done = Some(cfg),
                    Err(e) => {
                        s.msg = format!("Connected, but couldn't save: {e}");
                        s.unsaved = Some(cfg);
                    }
                },
                Err(e) => s.msg = e,
            }
            s.busy = false;
            ctx.request_repaint();
        });
    }

    fn request_pin(&mut self, ctx: &egui::Context) {
        self.step = Step::Pin;
        self.pin.clear();
        let host = self.host.trim().to_owned();
        let port = self.port;
        let (shared, ctx) = (self.shared.clone(), ctx.clone());
        let epoch = {
            let mut s = lock(&shared);
            s.epoch = s.epoch.wrapping_add(1);
            s.busy = true;
            s.session = None;
            s.unsaved = None;
            s.msg = "Contacting the TV…".into();
            s.epoch
        };
        thread::spawn(move || {
            let r = pair_request(&host, port);
            let mut s = lock(&shared);
            if s.epoch != epoch {
                return;
            }
            match r {
                Ok(sess) => {
                    s.session = Some(sess);
                    s.msg = "Type the PIN shown on your TV.".into();
                }
                Err(e) => s.msg = e,
            }
            s.busy = false;
            ctx.request_repaint();
        });
    }

    fn pair(&self, ctx: &egui::Context) {
        let pin = self.pin.trim().to_owned();
        let mac = self.fallback_mac();
        let (shared, ctx) = (self.shared.clone(), ctx.clone());
        let (sess, epoch) = {
            let mut s = lock(&shared);
            let Some(sess) = s.session.clone() else {
                return;
            };
            s.epoch = s.epoch.wrapping_add(1);
            s.busy = true;
            s.msg = "Pairing…".into();
            (sess, s.epoch)
        };
        thread::spawn(move || {
            let r = pair_grant(&sess, &pin, &mac);
            let mut s = lock(&shared);
            if s.epoch != epoch {
                return;
            }
            match r {
                Ok(cfg) => {
                    s.session = None;
                    match cfg.save() {
                        Ok(()) => s.done = Some(cfg),
                        Err(e) => {
                            s.msg = format!("Paired, but couldn't save: {e}");
                            s.unsaved = Some(cfg);
                        }
                    }
                }
                Err(e) => s.msg = format!("{e} Check PIN or tap New PIN."),
            }
            s.busy = false;
            ctx.request_repaint();
        });
    }

    /// Returns `Some(cfg)` once pairing/connection has succeeded or the user cancelled back to their saved TV.
    fn ui(&mut self, ctx: &egui::Context, pal: Pal) -> Option<Config> {
        if !self.started {
            self.started = true;
            self.scan(ctx);
        }

        if back_pressed(ctx) {
            let busy = lock(&self.shared).busy;
            if !busy {
                match self.step {
                    Step::Pin | Step::Manual => {
                        self.bump_epoch();
                        lock(&self.shared).session = None;
                        self.step = Step::Pick;
                    }
                    Step::Pick => {
                        if let Some(prev) = self.prev_cfg.take() {
                            return Some(prev);
                        }
                    }
                }
            }
        }

        let (msg, busy, scanning, have_session, have_unsaved, done, found) = {
            let mut s = lock(&self.shared);
            (
                s.msg.clone(),
                s.busy,
                s.scanning,
                s.session.is_some(),
                s.unsaved.is_some(),
                s.done.take(),
                s.found.clone(),
            )
        };
        if done.is_some() {
            return done;
        }

        let mut cancelled_cfg: Option<Config> = None;
        let mut use_unsaved_cfg: Option<Config> = None;

        egui::CentralPanel::default()
            .frame(Frame::new().fill(pal.panel_fill).inner_margin(Margin {
                left: 14,
                right: 14,
                top: safe_insets().0,
                bottom: safe_insets().1,
            }))
            .show(ctx, |ui| {
                let gap = ui.spacing().item_spacing.y;
                match self.step {
                    Step::Pick => {
                        if self.prev_cfg.is_some() {
                            if subpage_header(ui, pal, "Select TV") && !busy {
                                cancelled_cfg = self.prev_cfg.take();
                            }
                        } else {
                            ui.label(
                                RichText::new("Connect your TV")
                                    .size(22.0)
                                    .strong()
                                    .color(Color32::WHITE),
                            );
                        }
                        let hint = if busy {
                            msg.clone()
                        } else if scanning {
                            "Searching your local Wi-Fi network...".to_owned()
                        } else if found.is_empty() {
                            msg.clone()
                        } else {
                            "Tap a discovered TV to connect.".to_owned()
                        };
                        ui.label(RichText::new(hint).size(13.5).color(TEXT_SECONDARY));
                        ui.add_space(4.0);

                        let mut chosen: Option<Found> = None;
                        if !found.is_empty() {
                            settings_section(ui, pal, "Discovered TVs", |ui| {
                                for (idx, f) in found.iter().take(5).enumerate() {
                                    if idx > 0 {
                                        settings_divider(ui);
                                    }
                                    let title = if f.name.is_empty() {
                                        f.model.clone()
                                    } else {
                                        f.name.clone()
                                    };
                                    let sub = if f.secure {
                                        "Encrypted JointSpace v6 · PIN pairing"
                                    } else {
                                        "Local JointSpace v6 · Direct connect"
                                    };
                                    if settings_row(
                                        ui,
                                        pal,
                                        SettingsIcon::Tv,
                                        &title,
                                        Some(sub),
                                        RowTrailing::Chevron,
                                        !busy && f.compatible(),
                                    )
                                    .clicked()
                                    {
                                        chosen = Some(f.clone());
                                    }
                                }
                            });
                        }
                        if have_unsaved
                            && pill_ex(
                                ui,
                                pal,
                                "Use TV without saving",
                                pal.yellow,
                                46.0,
                                15.0,
                                true,
                            )
                            .clicked()
                        {
                            use_unsaved_cfg = lock(&self.shared).unsaved.take();
                        }
                        ui.with_layout(egui::Layout::bottom_up(egui::Align::Min), |ui| {
                            if pill_ex(ui, pal, "Enter IP manually", pal.btn, 48.0, 15.0, !busy)
                                .clicked()
                            {
                                self.bump_epoch();
                                lock(&self.shared).msg.clear();
                                self.step = Step::Manual;
                            }
                            if pill_ex(
                                ui,
                                pal,
                                if scanning {
                                    "Scanning..."
                                } else {
                                    "Scan again"
                                },
                                pal.accent,
                                48.0,
                                15.0,
                                !scanning && !busy,
                            )
                            .clicked()
                            {
                                self.scan(ctx);
                            }
                        });
                        if let Some(f) = chosen {
                            self.connect_found(&f, ctx);
                        }
                    }
                    Step::Manual => {
                        if subpage_header(ui, pal, "TV address") {
                            self.bump_epoch();
                            lock(&self.shared).msg.clear();
                            self.step = Step::Pick;
                        }
                        if !msg.is_empty() {
                            ui.label(RichText::new(msg).size(13.0).color(TEXT_ERROR));
                        }
                        value_box(ui, pal, &self.host, "192.168.1.x");
                        let kh =
                            ((ui.available_height() - 52.0 - gap * 5.0) / 4.0).clamp(36.0, 86.0);
                        keypad(ui, pal, &mut self.host, ".", kh);
                        if pill_ex(
                            ui,
                            pal,
                            "Connect",
                            pal.accent,
                            50.0,
                            16.5,
                            !self.host.trim().is_empty(),
                        )
                        .clicked()
                        {
                            self.connect_manual(ctx);
                        }
                    }
                    Step::Pin => {
                        if subpage_header(ui, pal, "Enter PIN") && !busy {
                            self.bump_epoch();
                            let mut s = lock(&self.shared);
                            s.session = None;
                            s.msg.clear();
                            self.step = Step::Pick;
                        }
                        ui.label(
                            RichText::new(if busy && msg.is_empty() {
                                "Working...".to_owned()
                            } else {
                                msg
                            })
                            .size(13.5)
                            .color(TEXT_SECONDARY),
                        );
                        if have_unsaved
                            && pill_ex(
                                ui,
                                pal,
                                "Use TV without saving",
                                pal.yellow,
                                46.0,
                                15.0,
                                true,
                            )
                            .clicked()
                        {
                            use_unsaved_cfg = lock(&self.shared).unsaved.take();
                        }
                        value_box(ui, pal, &self.pin, "PIN");
                        let kh =
                            ((ui.available_height() - 52.0 - gap * 5.0) / 4.0).clamp(36.0, 86.0);
                        keypad(ui, pal, &mut self.pin, "Clear", kh);
                        if have_session {
                            ui.columns(2, |c| {
                                if pill_ex(&mut c[0], pal, "New PIN", pal.btn, 50.0, 15.5, !busy)
                                    .clicked()
                                {
                                    self.request_pin(ctx);
                                }
                                if pill_ex(
                                    &mut c[1],
                                    pal,
                                    "Pair",
                                    pal.accent,
                                    50.0,
                                    16.5,
                                    !busy && !self.pin.trim().is_empty(),
                                )
                                .clicked()
                                {
                                    self.pair(ctx);
                                }
                            });
                        } else if pill_ex(ui, pal, "New PIN", pal.accent, 50.0, 16.5, !busy)
                            .clicked()
                        {
                            self.request_pin(ctx);
                        }
                    }
                }
            });

        use_unsaved_cfg.or(cancelled_cfg)
    }
}

enum ManualResult {
    Plain(Config),
    Session(PairSession),
}

// ───────────────────────────── App ─────────────────────────────

enum Screen {
    Setup(Setup),
    Remote(Box<RemoteState>),
}

pub struct RemoteApp {
    screen: Screen,
    theme: Theme,
    bg_tex: Option<(egui::TextureHandle, [f32; 2])>,
    bg_mtime: Option<SystemTime>,
    bg_evicted: bool,
    watch_bg_until: Option<Instant>,
    last_bg_check: Instant,
    last_frame: Instant,
}

fn remote_screen(cfg: Config, ctx: &egui::Context) -> Screen {
    let tv = Tv::spawn(cfg.clone(), ctx.clone());
    tv.send(Cmd::LoadApps {
        refresh_icons: false,
    });
    tv.send(Cmd::LoadVolume);
    Screen::Remote(Box::new(RemoteState {
        tv,
        cfg,
        hold: Hold::default(),
        tab: RemoteTab::Main,
        prev_tab: RemoteTab::Main,
        apps_page: 0,
        apps_swipe: None,
        favorites: Favorites::load(),
        settings_view: SettingsView::Main,
        favs_page: 0,
        apps_ver: 0,
        apps_cache: Vec::new(),
        favs_cache: Vec::new(),
        vol_drag: None,
        vol_sent: None,
    }))
}

fn apply_style(ctx: &egui::Context, bg: Color32) {
    ctx.set_visuals(egui::Visuals::dark());
    ctx.style_mut(|s| {
        s.animation_time = 0.0;
        s.spacing.item_spacing = vec2(10.0, 10.0);
        s.visuals.panel_fill = bg;
        s.text_styles
            .insert(TextStyle::Body, FontId::proportional(17.0));
        s.text_styles
            .insert(TextStyle::Button, FontId::proportional(19.0));
        s.text_styles
            .insert(TextStyle::Heading, FontId::proportional(26.0));
    });
}

impl RemoteApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let theme = Theme::load();
        crate::set_haptics_enabled(theme.haptics);
        apply_style(&cc.egui_ctx, theme.bg_color());
        let bg_mtime = theme::background_mtime();
        let bg_tex = theme::load_background_texture(&cc.egui_ctx);
        let screen = match Config::load() {
            Some(cfg) => remote_screen(cfg, &cc.egui_ctx),
            None => Screen::Setup(Setup::new(None)),
        };
        Self {
            screen,
            theme,
            bg_tex,
            bg_mtime,
            bg_evicted: false,
            watch_bg_until: None,
            last_bg_check: Instant::now(),
            last_frame: Instant::now(),
        }
    }

    fn reload_background(&mut self, ctx: &egui::Context) {
        self.bg_mtime = theme::background_mtime();
        self.bg_tex = theme::load_background_texture(ctx);
        self.bg_evicted = false;
    }

    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let dropped = ctx.input(|i| i.raw.dropped_files.clone());
        for file in dropped {
            if let Some(path) = file.path {
                if theme::import_background_from_file(&path).is_ok() {
                    self.reload_background(ctx);
                    break;
                }
            }
        }
    }

    fn paint_background(&self, ctx: &egui::Context) {
        let rect = ctx.screen_rect();
        let p = ctx.layer_painter(egui::LayerId::background());
        if let Some((tex, dims)) = &self.bg_tex {
            let uv = theme::cover_uv(rect.size(), *dims);
            p.image(tex.id(), rect, uv, Color32::WHITE);
            let dim = (self.theme.bg_dim.clamp(0.0, 0.85) * 255.0).round() as u8;
            if dim > 0 {
                p.rect_filled(rect, CornerRadius::ZERO, Color32::from_black_alpha(dim));
            }
        } else {
            p.rect_filled(rect, CornerRadius::ZERO, self.theme.bg_color());
        }
    }
}

impl eframe::App for RemoteApp {
    /// egui's shaders use `mediump` floats; with the default font atlas as wide as the GPU
    /// allows (8k-16k texels) glyph UVs lose precision and letters come out clipped.
    /// A 1024-wide atlas keeps the error under a texel.
    #[cfg(target_os = "android")]
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        raw_input.max_texture_side = Some(1024);
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let min_frame = Duration::from_millis(33);
        let elapsed = self.last_frame.elapsed();
        if elapsed < min_frame {
            thread::sleep(min_frame - elapsed);
        }
        self.last_frame = Instant::now();

        self.handle_dropped_files(ctx);

        // Event-driven Android lifecycle & memory-pressure handling (no polling loops)
        crate::android_refresh_insets_if_dirty();
        let paused = crate::android_is_paused();
        if let Screen::Remote(s) = &self.screen {
            s.tv.set_suspended(paused);
        }
        if crate::android_consume_memory_trim() && self.bg_tex.is_some() {
            self.bg_tex = None;
            self.bg_evicted = true;
        } else if !paused && self.bg_evicted {
            self.reload_background(ctx);
        }
        if paused {
            self.watch_bg_until = None;
        }
        if crate::android_consume_photo_picker_done() {
            if theme::background_mtime() != self.bg_mtime {
                self.reload_background(ctx);
            }
            self.watch_bg_until = None;
        }

        // Poll background.jpg mtime briefly after launching native Android/Linux photo picker
        if let Some(until) = self.watch_bg_until {
            if Instant::now() > until {
                self.watch_bg_until = None;
            } else if self.last_bg_check.elapsed() >= Duration::from_millis(350) {
                self.last_bg_check = Instant::now();
                let mt = theme::background_mtime();
                if mt != self.bg_mtime {
                    self.reload_background(ctx);
                    self.watch_bg_until = None;
                } else {
                    ctx.request_repaint_after(Duration::from_millis(400));
                }
            }
        }

        let can_go_back = match &self.screen {
            Screen::Setup(s) => s.prev_cfg.is_some() || !matches!(s.step, Step::Pick),
            Screen::Remote(s) => s.tab != RemoteTab::Main || s.settings_view != SettingsView::Main,
        };
        crate::android_set_can_go_back(can_go_back);

        let pal = Pal::from_theme(&self.theme, self.bg_tex.is_some());
        self.paint_background(ctx);

        let mut bg_dirty = false;
        let mut next = None;
        match &mut self.screen {
            Screen::Setup(s) => {
                if let Some(cfg) = s.ui(ctx, pal) {
                    next = Some(remote_screen(cfg, ctx));
                }
            }
            Screen::Remote(s) => {
                let mut tc = ThemeCtrl {
                    theme: &mut self.theme,
                    has_bg: self.bg_tex.is_some(),
                    bg_dirty: &mut bg_dirty,
                    watch_bg_until: &mut self.watch_bg_until,
                };
                if remote_ui(ctx, pal, s, &mut tc) {
                    next = Some(Screen::Setup(Setup::new(Some(s.cfg.clone()))));
                }
            }
        }
        if bg_dirty {
            self.reload_background(ctx);
        }
        if let Some(n) = next {
            self.screen = n;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_horizontal_swipe_handles_left_right_and_vertical() {
        let p0 = egui::pos2(200.0, 300.0);
        // Swipe left -> next page (+1)
        assert_eq!(classify_horizontal_swipe(p0, egui::pos2(120.0, 310.0)), 1);
        // Swipe right -> prev page (-1)
        assert_eq!(classify_horizontal_swipe(p0, egui::pos2(280.0, 290.0)), -1);
        // Short tap/jitter -> no swipe (0)
        assert_eq!(classify_horizontal_swipe(p0, egui::pos2(170.0, 300.0)), 0);
        // Mostly vertical drag -> no swipe (0)
        assert_eq!(classify_horizontal_swipe(p0, egui::pos2(140.0, 380.0)), 0);
    }
}
