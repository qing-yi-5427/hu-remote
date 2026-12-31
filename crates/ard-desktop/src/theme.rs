use crate::i18n::t;
use ard_links::appearance::Appearance;
use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Pos2, Response,
    Sense, Shape, Stroke, Ui, Vec2, vec2,
};

// The native launcher and the native viewer share Studio's light and dark
// chrome. Remote video, cursor and screenshot textures are always untinted.
pub struct Palette {
    pub app: Color32,
    pub surface: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub line: Color32,
    pub hover: Color32,
    pub selected: Color32,
    pub accent: Color32,
    pub on_accent: Color32,
    pub good: Color32,
    pub danger: Color32,
    pub good_bg: Color32,
    pub danger_bg: Color32,
    pub underline: Color32,
}

const LIGHT: Palette = Palette {
    app: Color32::from_gray(243),
    surface: Color32::WHITE,
    text: Color32::from_gray(31),
    muted: Color32::from_gray(89),
    line: Color32::from_gray(227),
    hover: Color32::from_gray(232),
    selected: Color32::from_rgb(227, 241, 255),
    accent: Color32::from_rgb(0, 95, 184),
    on_accent: Color32::WHITE,
    good: Color32::from_rgb(23, 121, 88),
    danger: Color32::from_rgb(160, 40, 47),
    good_bg: Color32::from_rgb(231, 246, 240),
    danger_bg: Color32::from_rgb(253, 239, 240),
    underline: Color32::from_gray(172),
};

const DARK: Palette = Palette {
    app: Color32::from_gray(32),
    surface: Color32::from_gray(44),
    text: Color32::from_gray(243),
    muted: Color32::from_gray(193),
    line: Color32::from_gray(69),
    hover: Color32::from_gray(57),
    selected: Color32::from_rgb(38, 70, 99),
    accent: Color32::from_rgb(114, 186, 255),
    on_accent: Color32::from_rgb(16, 24, 32),
    good: Color32::from_rgb(107, 215, 172),
    danger: Color32::from_rgb(255, 163, 168),
    good_bg: Color32::from_rgb(28, 57, 47),
    danger_bg: Color32::from_rgb(68, 37, 41),
    underline: Color32::from_gray(114),
};

pub fn palette(ui: &Ui) -> &'static Palette {
    if ui.visuals().dark_mode {
        &DARK
    } else {
        &LIGHT
    }
}

pub const VIEW: Color32 = Color32::from_rgb(16, 21, 31);

pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let windows = std::env::var_os("WINDIR").map(std::path::PathBuf::from);
    if let Some(directory) = windows {
        let files = [
            ("Segoe", "segoeui.ttf"),
            ("Segoe Symbol", "seguisym.ttf"),
            ("YaHei", "msyh.ttc"),
        ];
        for (name, file) in files {
            if let Ok(bytes) = std::fs::read(directory.join("Fonts").join(file)) {
                fonts
                    .font_data
                    .insert(name.to_owned(), Arc::new(FontData::from_owned(bytes)));
                let family = fonts.families.entry(FontFamily::Proportional).or_default();
                if name == "Segoe" {
                    family.insert(0, name.to_owned());
                } else {
                    family.push(name.to_owned());
                }
            }
        }
        for file in ["SegoeIcons.ttf", "segmdl2.ttf"] {
            if let Ok(bytes) = std::fs::read(directory.join("Fonts").join(file)) {
                fonts
                    .font_data
                    .insert("Fluent Icons".into(), Arc::new(FontData::from_owned(bytes)));
                fonts
                    .families
                    .insert(fluent_family(), vec!["Fluent Icons".into()]);
                break;
            }
        }
    }
    if !fonts.families.contains_key(&fluent_family()) {
        let fallback = fonts.families[&FontFamily::Proportional].clone();
        fonts.families.insert(fluent_family(), fallback);
    }
    ctx.set_fonts(fonts);
}

pub fn install(ctx: &egui::Context) {
    install_fonts(ctx);
    ctx.set_style_of(egui::Theme::Light, style(false));
    ctx.set_style_of(egui::Theme::Dark, style(true));
    ctx.options_mut(|options| {
        options.zoom_with_keyboard = false;
        options.fallback_theme = egui::Theme::Light;
    });
    set_appearance(ctx, Appearance::System);
}

pub fn set_appearance(ctx: &egui::Context, value: Appearance) {
    ctx.set_theme(match value {
        Appearance::System => egui::ThemePreference::System,
        Appearance::Light => egui::ThemePreference::Light,
        Appearance::Dark => egui::ThemePreference::Dark,
    });
    ctx.request_repaint();
}

pub fn appearance(ctx: &egui::Context) -> Appearance {
    ctx.options(|options| match options.theme_preference {
        egui::ThemePreference::System => Appearance::System,
        egui::ThemePreference::Light => Appearance::Light,
        egui::ThemePreference::Dark => Appearance::Dark,
    })
}

pub fn appearance_choices(ui: &mut Ui) -> Option<Appearance> {
    let mut current = appearance(ui.ctx());
    let mut choice = None;
    for (value, label) in [
        (Appearance::System, t("跟随系统")),
        (Appearance::Light, t("浅色")),
        (Appearance::Dark, t("深色")),
    ] {
        if ui.radio_value(&mut current, value, label).clicked() {
            choice = Some(value);
            ui.close();
        }
    }
    choice
}

fn style(dark: bool) -> egui::Style {
    let colors = if dark { &DARK } else { &LIGHT };
    let mut style = egui::Style {
        visuals: if dark {
            egui::Visuals::dark()
        } else {
            egui::Visuals::light()
        },
        ..Default::default()
    };
    style.visuals.override_text_color = Some(colors.text);
    style.visuals.weak_text_color = Some(colors.muted);
    style.visuals.panel_fill = colors.app;
    style.visuals.window_fill = colors.surface;
    style.visuals.extreme_bg_color = colors.surface;
    style.visuals.faint_bg_color = colors.app;
    style.visuals.selection.bg_fill = colors.selected;
    style.visuals.selection.stroke = Stroke::new(1.0_f32, colors.accent);
    style.visuals.widgets.inactive.bg_fill = colors.surface;
    style.visuals.widgets.inactive.weak_bg_fill = colors.surface;
    style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, colors.line);
    style.visuals.widgets.hovered.bg_fill = colors.hover;
    style.visuals.widgets.hovered.weak_bg_fill = colors.hover;
    style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, colors.line);
    style.visuals.widgets.active.bg_fill = colors.selected;
    style.visuals.widgets.active.weak_bg_fill = colors.selected;
    style.visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, colors.accent);
    style.visuals.widgets.open.bg_fill = colors.selected;
    style.visuals.widgets.open.weak_bg_fill = colors.selected;
    for widget in [
        &mut style.visuals.widgets.inactive,
        &mut style.visuals.widgets.hovered,
        &mut style.visuals.widgets.active,
        &mut style.visuals.widgets.open,
    ] {
        widget.corner_radius = CornerRadius::same(5);
        widget.fg_stroke = Stroke::new(1.0_f32, colors.text);
    }
    style.visuals.window_corner_radius = CornerRadius::same(12);
    style.spacing.icon_width = 17.0;
    style.spacing.icon_width_inner = 10.0;
    style.spacing.interact_size = vec2(30.0, 30.0);
    style.spacing.item_spacing = vec2(10.0, 6.0);
    style.spacing.button_padding = vec2(9.0, 5.0);
    style
        .text_styles
        .insert(egui::TextStyle::Small, FontId::proportional(12.0));
    style
        .text_styles
        .insert(egui::TextStyle::Body, FontId::proportional(14.0));
    style
        .text_styles
        .insert(egui::TextStyle::Button, FontId::proportional(14.0));
    style
        .text_styles
        .insert(egui::TextStyle::Heading, FontId::proportional(29.0));
    style
}

pub fn heading(ui: &mut Ui, text: &str, size: f32) {
    ui.label(
        egui::RichText::new(text)
            .size(size)
            .strong()
            .color(ui.visuals().text_color()),
    );
}

pub fn hint(ui: &mut Ui, text: impl Into<String>) {
    ui.label(
        egui::RichText::new(text.into())
            .size(13.0)
            .color(ui.visuals().weak_text_color()),
    );
}

pub fn button(ui: &mut Ui, label: &str, primary: bool) -> Response {
    let text = if primary {
        egui::RichText::new(label)
            .color(palette(ui).on_accent)
            .strong()
    } else {
        egui::RichText::new(label).color(ui.visuals().text_color())
    };
    let mut button = egui::Button::new(text).min_size(vec2(if primary { 93.0 } else { 0.0 }, 34.0));
    if primary {
        let accent = palette(ui).accent;
        button = button.fill(accent).stroke(Stroke::new(1.0_f32, accent));
    }
    ui.add(button)
}

/// TextEdit surrenders focus even on key repeat. A held return or an IME
/// commit must not advance through a login or start the remote session.
pub fn login_enter(ui: &Ui, response: &Response) -> bool {
    if !response.lost_focus() {
        return false;
    }
    let (pressed, submit) = ui.input(|i| {
        let pressed = i.key_pressed(egui::Key::Enter);
        let submit = pressed
            && !i.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Ime(_)
                        | egui::Event::Key {
                            key: egui::Key::Enter,
                            pressed: true,
                            repeat: true,
                            ..
                        }
                )
            });
        (pressed, submit)
    });
    if pressed && !submit {
        response.request_focus();
    }
    submit
}

/// TextEdit keeps an unmasked undo buffer even when the field draws bullets.
pub fn forget_password_edit(ctx: &egui::Context, id: egui::Id) {
    ctx.data_mut(|data| data.remove::<egui::text_edit::TextEditState>(id));
    ctx.memory_mut(|memory| memory.surrender_focus(id));
}

const STACK_ACTIONS: f32 = 198.;

/// Size a modal against the *current* viewport. A previous frame can be
/// taller than the window after a DPI change. Keep the buttons outside
/// the scroll area and move the heading into it only on small surfaces.
pub fn modal_body<R>(ui: &mut Ui, limit: f32, title: &str, body: impl FnOnce(&mut Ui) -> R) -> R {
    let bounds = ui.ctx().content_rect().size();
    let width = (bounds.x - 36.).clamp(112., limit);
    ui.set_width(width);
    // ScrollArea also uses the previous frame's available height. Without
    // resetting this bound a growing modal moves its buttons on every click.
    ui.set_max_height(bounds.y);
    let pinned = width >= 300. && bounds.y >= 260.;
    if pinned {
        heading(ui, title, 20.);
        ui.add_space(5.);
    }
    let reserve = if width < STACK_ACTIONS { 116. } else { 76. };
    menu_scroll(ui);
    egui::ScrollArea::vertical()
        .id_salt("modal-body")
        .min_scrolled_height(32.)
        .max_height((bounds.y - reserve - if pinned { 40. } else { 0. }).max(32.))
        .auto_shrink([false, true])
        .show(ui, |ui| {
            if !pinned {
                heading(ui, title, 20.);
                ui.add_space(5.);
            }
            body(ui)
        })
        .inner
}

pub fn modal_actions<R>(ui: &mut Ui, actions: impl FnOnce(&mut Ui) -> R) -> R {
    // An unconstrained right-to-left row centers in the entire previous
    // modal height. Allocate only the row so the window can shrink again.
    ui.add_space(4.);
    let width = ui.available_width();
    if width < STACK_ACTIONS {
        ui.vertical_centered_justified(actions).inner
    } else {
        ui.allocate_ui_with_layout(
            vec2(width, 34.),
            egui::Layout::right_to_left(egui::Align::Center),
            actions,
        )
        .inner
    }
}

/// The default collapsing header extends a single line past its container.
/// Shape the caption first so a narrow modal can still show the full label.
pub fn modal_section(ui: &mut Ui, title: &str, contents: impl FnOnce(&mut Ui)) {
    let spacing = ui.spacing();
    let width = (ui.available_width() - spacing.indent - spacing.button_padding.x).max(1.);
    let caption = egui::WidgetText::from(title).into_galley(
        ui,
        Some(egui::TextWrapMode::Wrap),
        width,
        egui::TextStyle::Button,
    );
    egui::CollapsingHeader::new(caption)
        .id_salt(title)
        .show(ui, contents);
}

pub fn card(ui: &Ui) -> egui::Frame {
    egui::Frame::new()
        .fill(palette(ui).surface)
        .stroke(Stroke::new(1.0_f32, palette(ui).line))
        .corner_radius(9)
        .inner_margin(egui::Margin::symmetric(22, 14))
}

#[derive(Clone, Copy)]
pub enum Glyph {
    Add,
    Search,
    Save,
    Lock,
    Appearance,
    More,
    Monitor,
    Back,
    Info,
    Folder,
    Clipboard,
    Keyboard,
    Sound,
    Muted,
    Fit,
    Fullscreen,
    Window,
    ChevronDown,
    ChevronUp,
    Eye,
    EyeOff,
}

impl Glyph {
    fn accessible(self) -> &'static str {
        crate::i18n::t(match self {
            Self::Eye => "显示密码",
            Self::EyeOff => "隐藏密码",
            Self::More => "更多操作",
            Self::Back => "断开",
            Self::Clipboard => "剪贴板",
            Self::Fit => "适应窗口",
            Self::Keyboard => "按键",
            Self::Sound => "静音",
            Self::Muted => "恢复声音",
            Self::Window => "窗口",
            Self::Folder => "文件工具",
            Self::Info => "关于",
            Self::Lock => "锁定",
            Self::Appearance => "外观",
            Self::Save => "保存配置",
            Self::Add => "新建连接",
            Self::Search => "查找设备",
            Self::Monitor => "连接",
            Self::Fullscreen => "全屏",
            Self::ChevronUp | Self::ChevronDown => "高级设置",
        })
    }
    fn name_button(self, response: &Response, label: &str) {
        let name = if label.is_empty() {
            self.accessible()
        } else {
            label
        };
        response.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, response.enabled(), name)
        });
    }

    fn code(self) -> char {
        match self {
            Self::Add => '\u{e710}',
            Self::Search => '\u{e721}',
            Self::Save => '\u{e74e}',
            Self::Lock => '\u{e72e}',
            Self::Appearance => '\u{e790}',
            Self::More => '\u{e712}',
            Self::Monitor => '\u{e7f4}',
            Self::Back => '\u{e72b}',
            Self::Info => '\u{e946}',
            Self::Folder => '\u{e8b7}',
            Self::Clipboard => '\u{e77f}',
            Self::Keyboard => '\u{e765}',
            Self::Sound => '\u{e767}',
            Self::Muted => '\u{e74f}',
            Self::Fit => '\u{e744}',
            Self::Fullscreen => '\u{e740}',
            Self::Window => '\u{e8f9}',
            Self::ChevronDown => '\u{e70d}',
            Self::ChevronUp => '\u{e70e}',
            Self::Eye => '\u{e890}',
            Self::EyeOff => '\u{ed1a}',
        }
    }
}

fn fluent_family() -> FontFamily {
    FontFamily::Name("Fluent".into())
}

fn glyph_text(glyph: Glyph, label: &str, color: Color32) -> egui::text::LayoutJob {
    let mut text = egui::text::LayoutJob::default();
    text.append(
        &glyph.code().to_string(),
        0.0,
        egui::TextFormat {
            font_id: FontId::new(15.0, fluent_family()),
            color,
            ..Default::default()
        },
    );
    if !label.is_empty() {
        text.append(
            label,
            8.0,
            egui::TextFormat::simple(FontId::proportional(13.0), color),
        );
    }
    text
}

pub fn draw_glyph(ui: &Ui, glyph: Glyph, at: Pos2, color: Color32) {
    ui.painter().text(
        at,
        egui::Align2::CENTER_CENTER,
        glyph.code(),
        FontId::new(18.0, fluent_family()),
        color,
    );
}

pub fn command(ui: &mut Ui, glyph: Glyph, label: &str) -> Response {
    let response = ui.add(
        egui::Button::new(glyph_text(glyph, label, ui.visuals().text_color()))
            .min_size(vec2(34.0, 32.0))
            .frame_when_inactive(false),
    );
    glyph.name_button(&response, label);
    response
}

/// egui deliberately removes borders from menu buttons. In both of our
/// palettes a checkbox uses the same fill as the menu itself, so restore
/// the outline specifically around its indicator.
pub fn menu_check(ui: &mut Ui, checked: &mut bool, label: &str) -> Response {
    ui.scope(|ui| {
        let colors = palette(ui);
        let widgets = &mut ui.visuals_mut().widgets;
        widgets.inactive.bg_stroke = Stroke::new(1.0_f32, colors.underline);
        widgets.hovered.bg_stroke = Stroke::new(1.0_f32, colors.accent);
        widgets.active.bg_stroke = widgets.hovered.bg_stroke;
        ui.checkbox(checked, label)
    })
    .inner
}

pub fn menu_scroll(ui: &mut Ui) {
    ui.spacing_mut().scroll = egui::style::ScrollStyle {
        foreground_color: true,
        ..egui::style::ScrollStyle::solid()
    };
}

pub fn command_menu<R>(
    ui: &mut Ui,
    glyph: Glyph,
    label: &str,
    contents: impl FnOnce(&mut Ui) -> R,
) -> egui::InnerResponse<Option<R>> {
    let result = ui
        .scope(|ui| {
            let inactive = &mut ui.visuals_mut().widgets.inactive;
            inactive.weak_bg_fill = Color32::TRANSPARENT;
            inactive.bg_stroke = Stroke::NONE;
            ui.menu_button(
                glyph_text(glyph, label, ui.visuals().text_color()),
                contents,
            )
        })
        .inner;
    glyph.name_button(&result.response, label);
    result
}

#[derive(Clone, Copy)]
pub enum TitleIcon {
    Fullscreen(bool),
    Min,
    Max,
    Restore,
    Close,
}

fn title_icon(ui: &mut Ui, icon: TitleIcon, rect: egui::Rect, color: Color32) {
    let c = rect.center();
    let stroke = Stroke::new(1.35_f32, color);
    let painter = ui.painter();
    let point = |x, y| c + vec2(x, y);
    let line = |ax, ay, bx, by| painter.line_segment([point(ax, ay), point(bx, by)], stroke);
    let square = |width, height| egui::Rect::from_center_size(c, vec2(width, height));
    match icon {
        TitleIcon::Fullscreen(active) => {
            let (edge, tip) = if active { (2.0, 6.2) } else { (6.2, 2.0) };
            for (x, y) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                line(x * tip, y * edge, x * edge, y * edge);
                line(x * edge, y * edge, x * edge, y * tip);
            }
        }
        TitleIcon::Min => {
            line(-5.0, 0.5, 5.0, 0.5);
        }
        TitleIcon::Max => {
            painter.rect_stroke(square(10.5, 10.5), 1.0, stroke, egui::StrokeKind::Inside);
        }
        TitleIcon::Restore => {
            line(-2.0, -6.0, 6.0, -6.0);
            line(6.0, -6.0, 6.0, 2.0);
            painter.rect_stroke(
                egui::Rect::from_min_max(point(-6.0, -3.0), point(3.0, 6.0)),
                1.0,
                stroke,
                egui::StrokeKind::Inside,
            );
        }
        TitleIcon::Close => {
            line(-4.8, -4.8, 4.8, 4.8);
            line(4.8, -4.8, -4.8, 4.8);
        }
    }
}

pub fn chromebutton(ui: &mut Ui, icon: TitleIcon, title: &str, size: Vec2) -> Response {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, title));
    let fill = if response.hovered() || response.has_focus() {
        if matches!(icon, TitleIcon::Close) {
            Color32::from_rgb(196, 43, 28)
        } else {
            ui.visuals().selection.bg_fill
        }
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 0, fill);
    let color = if matches!(icon, TitleIcon::Close) && fill != Color32::TRANSPARENT {
        Color32::WHITE
    } else {
        ui.visuals().text_color()
    };
    title_icon(ui, icon, rect, color);
    response.on_hover_text(title)
}

pub fn status_dot(ui: &Ui, at: Pos2, color: Color32) {
    ui.painter().add(Shape::circle_filled(at, 3.3, color));
}

pub fn icon() -> egui::IconData {
    eframe::icon_data::from_png_bytes(include_bytes!("../../../vendor/viewer/perchdesk.png"))
        .expect("valid embedded application icon")
}

pub fn set_taskbar_icon(hwnd: isize) {
    use windows_sys::Win32::{
        System::LibraryLoader::GetModuleHandleW,
        UI::WindowsAndMessaging::{ICON_BIG, LoadIconW, SendMessageW, WM_SETICON},
    };

    // Winresource installs the application ICO as resource 1. The shared
    // handle lives for the process, independently of the viewport's small icon.
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        let icon = LoadIconW(module, std::ptr::without_provenance(1));
        if !icon.is_null() {
            SendMessageW(hwnd as _, WM_SETICON, ICON_BIG as _, icon as _);
        }
    }
}

#[cfg(test)]
pub(crate) mod modal_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_appearance_follows_windows_and_supports_both_overrides() {
        let ctx = egui::Context::default();
        install(&ctx);
        let frame = |system_theme| {
            let _ = ctx.run(
                egui::RawInput {
                    system_theme: Some(system_theme),
                    ..Default::default()
                },
                |_| {},
            );
            ctx.style().visuals.clone()
        };
        set_appearance(&ctx, Appearance::System);
        let dark = frame(egui::Theme::Dark);
        assert!(dark.dark_mode);
        assert_eq!(dark.panel_fill, Color32::from_gray(32));
        assert_eq!(dark.text_color(), Color32::from_gray(243));
        assert!(dark.weak_text_color().r() > dark.window_fill.r() + 100);
        assert_eq!(frame(egui::Theme::Light).panel_fill, LIGHT.app);
        set_appearance(&ctx, Appearance::Dark);
        assert!(frame(egui::Theme::Light).dark_mode);
        set_appearance(&ctx, Appearance::Light);
        assert!(!frame(egui::Theme::Dark).dark_mode);
        set_appearance(&ctx, Appearance::Dark);
        set_appearance(&ctx, Appearance::System);
        assert_eq!(frame(egui::Theme::Dark).text_color(), DARK.text);
        assert_eq!(frame(egui::Theme::Light).text_color(), LIGHT.text);
        assert_eq!(appearance(&ctx), Appearance::System);
    }
}
