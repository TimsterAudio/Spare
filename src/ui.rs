//! Spare's few widgets, large and plain.

use eframe::egui::{
    self, vec2, Align2, Color32, CornerRadius, CursorIcon, FontId, Rect, Response, RichText, Sense,
    Stroke, StrokeKind, TextureHandle, Ui,
};

use crate::theme::{self, Palette, RADIUS};

pub fn pal(ui: &Ui) -> Palette {
    Palette::of(ui.ctx())
}

pub fn text(ui: &mut Ui, s: impl Into<String>, font: FontId, c: Color32) -> Response {
    ui.add(egui::Label::new(RichText::new(s.into()).font(font).color(c)).wrap())
}

pub fn heading(ui: &mut Ui, s: &str) {
    let p = pal(ui);
    text(ui, s, theme::display(36.0), p.ink);
}

pub fn para(ui: &mut Ui, s: impl Into<String>) {
    let p = pal(ui);
    text(ui, s, theme::body(18.0), p.ink);
}

pub fn muted(ui: &mut Ui, s: impl Into<String>) {
    let p = pal(ui);
    text(ui, s, theme::body(16.0), p.ink2);
}

/// A button for the one thing to do (`main`), or one of the others.
pub fn button(ui: &mut Ui, label: &str, main: bool, enabled: bool) -> bool {
    let p = pal(ui);
    let font = theme::semi(if main { 19.0 } else { 17.0 });
    let w = ui
        .painter()
        .layout_no_wrap(label.into(), font.clone(), p.ink)
        .size()
        .x;
    let size = vec2(
        w + if main { 48.0 } else { 34.0 },
        if main { 50.0 } else { 42.0 },
    );
    let (rect, r) = ui.allocate_exact_size(
        size,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, enabled, label));
    let hot = enabled && (r.hovered() || r.has_focus());
    let (fill, line, ink) = match (main, enabled) {
        (true, true) if hot => (theme::mix(p.trace, p.ink, 0.25), p.trace, white(&p)),
        (true, true) => (p.trace, p.trace, white(&p)),
        (true, false) => (p.grid, p.grid, p.ink2),
        (false, _) => (
            if hot { p.sheet } else { Color32::TRANSPARENT },
            if hot { p.ink2 } else { p.grid },
            if enabled { p.ink } else { p.ink2 },
        ),
    };
    ui.painter().rect(
        rect,
        CornerRadius::same(RADIUS),
        fill,
        Stroke::new(1.5, line),
        StrokeKind::Inside,
    );
    ui.painter()
        .text(rect.center(), Align2::CENTER_CENTER, label, font, ink);
    if enabled {
        r.on_hover_cursor(CursorIcon::PointingHand).clicked()
    } else {
        false
    }
}

fn white(p: &Palette) -> Color32 {
    if p.dark {
        p.paper
    } else {
        Color32::WHITE
    }
}

/// A quiet link.
pub fn link(ui: &mut Ui, label: &str) -> bool {
    let p = pal(ui);
    ui.add(
        egui::Label::new(
            RichText::new(label)
                .font(theme::medium(16.0))
                .color(p.trace)
                .underline(),
        )
        .sense(Sense::click()),
    )
    .on_hover_cursor(CursorIcon::PointingHand)
    .clicked()
}

/// A white sheet to group things on.
pub fn sheet<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let p = pal(ui);
    egui::Frame::new()
        .fill(p.sheet)
        .stroke(Stroke::new(1.0, p.grid))
        .corner_radius(CornerRadius::same(RADIUS))
        .inner_margin(egui::Margin::same(18))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// A large choice: a picture, a title and a line about it.
pub fn choice(ui: &mut Ui, picture: &TextureHandle, title: &str, about: &str, h: f32) -> bool {
    let p = pal(ui);
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    r.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, title));
    let hot = r.hovered() || r.has_focus();
    ui.painter().rect(
        rect,
        CornerRadius::same(RADIUS),
        p.sheet,
        Stroke::new(
            if hot { 2.5 } else { 1.5 },
            if hot { p.trace } else { p.grid },
        ),
        StrokeKind::Inside,
    );
    let pic = Rect::from_center_size(rect.left_center() + vec2(64.0, 0.0), vec2(72.0, 72.0));
    ui.painter().image(
        picture.id(),
        pic,
        Rect::from_min_max(egui::pos2(0., 0.), egui::pos2(1., 1.)),
        p.ink,
    );
    let x = rect.left() + 128.0;
    ui.painter().text(
        egui::pos2(x, rect.center().y - 4.0),
        Align2::LEFT_BOTTOM,
        title,
        theme::display(27.0),
        p.ink,
    );
    ui.painter().text(
        egui::pos2(x, rect.center().y + 4.0),
        Align2::LEFT_TOP,
        about,
        theme::body(17.0),
        p.ink2,
    );
    r.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

/// A row to tick, the whole of which can be clicked.
pub fn tick_row(ui: &mut Ui, on: bool, title: &str, about: &str, right: &str) -> bool {
    let p = pal(ui);
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 50.0), Sense::click());
    r.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, true, on, title));
    if r.hovered() || r.has_focus() {
        ui.painter()
            .rect_filled(rect, CornerRadius::same(RADIUS), p.faint);
    }
    let b = Rect::from_center_size(rect.left_center() + vec2(26.0, 0.0), vec2(26.0, 26.0));
    ui.painter().rect(
        b,
        CornerRadius::same(5),
        if on { p.trace } else { Color32::TRANSPARENT },
        Stroke::new(2.0, if on { p.trace } else { p.ink2 }),
        StrokeKind::Inside,
    );
    if on {
        let at = |x: f32, y: f32| b.min + vec2(x, y) * 26.0;
        ui.painter().line(
            vec![at(0.24, 0.52), at(0.43, 0.71), at(0.77, 0.31)],
            Stroke::new(3.0, white(&p)),
        );
    }
    let x = rect.left() + 54.0;
    let y = rect.center().y;
    ui.painter().text(
        egui::pos2(x, y - 1.0),
        Align2::LEFT_BOTTOM,
        title,
        theme::semi(18.0),
        p.ink,
    );
    let room = rect.right() - x - 170.0;
    let mut job = egui::text::LayoutJob::simple_singleline(about.into(), theme::body(14.0), p.ink2);
    job.wrap = egui::text::TextWrapping::truncate_at_width(room);
    let g = ui.painter().layout_job(job);
    ui.painter().galley(egui::pos2(x, y + 2.0), g, p.ink2);
    ui.painter().text(
        rect.right_center() - vec2(12.0, 0.0),
        Align2::RIGHT_CENTER,
        right,
        theme::medium(16.0),
        p.ink2,
    );
    r.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

pub fn bar(ui: &mut Ui, share: f32) {
    let p = pal(ui);
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 14.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::same(7), p.grid);
    let w = (rect.width() * share.clamp(0., 1.)).max(14.0);
    let done = Rect::from_min_size(rect.min, vec2(w, rect.height()));
    ui.painter()
        .rect_filled(done, CornerRadius::same(7), p.trace);
}
