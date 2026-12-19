use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Pos2, Response,
    Sense, Shape, Stroke, Ui, Vec2, vec2,
};

pub const APP: Color32 = Color32::from_rgb(243, 243, 243);
pub const RAIL: Color32 = Color32::from_rgb(243, 243, 243);
pub const SURFACE: Color32 = Color32::WHITE;
pub const TEXT: Color32 = Color32::from_rgb(31, 31, 31);
pub const MUTED: Color32 = Color32::from_rgb(89, 89, 89);
pub const LINE: Color32 = Color32::from_rgb(227, 227, 227);
pub const ACCENT: Color32 = Color32::from_rgb(0, 95, 184);
pub const PALE: Color32 = Color32::from_rgb(227, 241, 255);
pub const HOVER: Color32 = Color32::from_rgb(232, 232, 232);
pub const DANGER: Color32 = Color32::from_rgb(160, 40, 47);
pub const GOOD: Color32 = Color32::from_rgb(23, 121, 88);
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
    let mut style = egui::Style {
        visuals: egui::Visuals::light(),
        ..Default::default()
    };
    style.visuals.override_text_color = Some(TEXT);
    style.visuals.panel_fill = APP;
    style.visuals.window_fill = SURFACE;
    style.visuals.extreme_bg_color = SURFACE;
    style.visuals.faint_bg_color = APP;
    style.visuals.selection.bg_fill = PALE;
    style.visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT);
    style.visuals.widgets.inactive.bg_fill = SURFACE;
    style.visuals.widgets.inactive.weak_bg_fill = SURFACE;
    style.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, LINE);
    style.visuals.widgets.hovered.bg_fill = HOVER;
    style.visuals.widgets.hovered.weak_bg_fill = HOVER;
    style.visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, LINE);
    style.visuals.widgets.active.bg_fill = PALE;
    style.visuals.widgets.active.weak_bg_fill = PALE;
    style.visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    style.visuals.widgets.open.bg_fill = PALE;
    style.visuals.widgets.open.weak_bg_fill = PALE;
    for widget in [
        &mut style.visuals.widgets.inactive,
        &mut style.visuals.widgets.hovered,
        &mut style.visuals.widgets.active,
        &mut style.visuals.widgets.open,
    ] {
        widget.corner_radius = CornerRadius::same(5);
        widget.fg_stroke = Stroke::new(1.0_f32, TEXT);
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
    ctx.set_style_of(egui::Theme::Light, style);
    ctx.set_theme(egui::ThemePreference::Light);
    ctx.options_mut(|options| options.zoom_with_keyboard = false);
}

pub fn heading(ui: &mut Ui, text: &str, size: f32) {
    ui.label(egui::RichText::new(text).size(size).strong().color(TEXT));
}

pub fn hint(ui: &mut Ui, text: impl Into<String>) {
    ui.label(egui::RichText::new(text.into()).size(13.0).color(MUTED));
}

pub fn button(ui: &mut Ui, label: &str, primary: bool) -> Response {
    let text = if primary {
        egui::RichText::new(label).color(Color32::WHITE).strong()
    } else {
        egui::RichText::new(label).color(TEXT)
    };
    let mut button = egui::Button::new(text).min_size(vec2(if primary { 93.0 } else { 0.0 }, 34.0));
    if primary {
        button = button.fill(ACCENT).stroke(Stroke::new(1.0_f32, ACCENT));
    }
    ui.add(button)
}

pub fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0_f32, LINE))
        .corner_radius(9)
        .inner_margin(egui::Margin::symmetric(22, 14))
}

#[derive(Clone, Copy)]
pub enum Glyph {
    Add,
    Search,
    Save,
    Lock,
    More,
    Monitor,
    Back,
    Info,
    Folder,
    Clipboard,
    Keyboard,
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
            Self::Window => "窗口",
            Self::Folder => "文件工具",
            Self::Info => "关于",
            Self::Lock => "锁定",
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
            Self::More => '\u{e712}',
            Self::Monitor => '\u{e7f4}',
            Self::Back => '\u{e72b}',
            Self::Info => '\u{e946}',
            Self::Folder => '\u{e8b7}',
            Self::Clipboard => '\u{e77f}',
            Self::Keyboard => '\u{e765}',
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

pub fn glyph_text(glyph: Glyph, label: &str) -> egui::text::LayoutJob {
    let mut text = egui::text::LayoutJob::default();
    text.append(
        &glyph.code().to_string(),
        0.0,
        egui::TextFormat {
            font_id: FontId::new(15.0, fluent_family()),
            color: TEXT,
            ..Default::default()
        },
    );
    if !label.is_empty() {
        text.append(
            label,
            8.0,
            egui::TextFormat::simple(FontId::proportional(13.0), TEXT),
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
        egui::Button::new(glyph_text(glyph, label))
            .min_size(vec2(34.0, 32.0))
            .frame_when_inactive(false),
    );
    glyph.name_button(&response, label);
    response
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
            ui.menu_button(glyph_text(glyph, label), contents)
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
            DANGER
        } else {
            PALE
        }
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 0, fill);
    let color = if fill == DANGER { Color32::WHITE } else { TEXT };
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
