use std::collections::HashMap;
use std::fmt::{Display, Write};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum Language {
    #[default]
    SimplifiedChinese,
    English,
}

impl Language {
    pub const ALL: [Self; 2] = [Self::SimplifiedChinese, Self::English];

    pub fn tag(self) -> &'static str {
        ["zh-CN", "en"][self as usize]
    }

    pub fn label(self) -> &'static str {
        ["简体中文", "English"][self as usize]
    }

    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag.split(['-', '_']).next()?.to_ascii_lowercase().as_str() {
            "zh" => Some(Self::SimplifiedChinese),
            "en" | "de" | "fr" | "es" | "ja" | "ko" => Some(Self::English),
            _ => None,
        }
    }

    fn text(self, source: &str) -> &str {
        if self == Self::SimplifiedChinese {
            return source;
        }
        CATALOG.get(source).copied().unwrap_or(source)
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(Language::SimplifiedChinese as u8);
static CATALOG: LazyLock<HashMap<&'static str, &'static str>> = LazyLock::new(|| {
    include_str!("../locales/ui.tsv")
        .lines()
        .skip(1)
        .filter_map(|line| line.split_once('\t'))
        .collect()
});

#[cfg(test)]
thread_local! {
    // Layout tests run alongside tests that rely on the process language.
    static TEST_LANGUAGE: std::cell::Cell<Option<Language>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn with_test_language(language: Language, run: impl FnOnce()) {
    let previous = TEST_LANGUAGE.replace(Some(language));
    run();
    TEST_LANGUAGE.set(previous);
}

pub fn current() -> Language {
    #[cfg(test)]
    if let Some(language) = TEST_LANGUAGE.get() {
        return language;
    }
    Language::ALL[usize::from(CURRENT.load(Ordering::Relaxed))]
}

pub fn load(profile_path: Option<&Path>) {
    let language = profile_path
        .and_then(|path| fs::read(path.with_file_name("language.json")).ok())
        .and_then(|contents| serde_json::from_slice::<String>(&contents).ok())
        .and_then(|tag| Language::from_tag(&tag))
        .unwrap_or_default();
    CURRENT.store(language as u8, Ordering::Relaxed);
}

pub(crate) fn apply(language: Language) {
    CURRENT.store(language as u8, Ordering::Relaxed);
}

pub fn select(profile_path: Option<&Path>, language: Language) -> io::Result<()> {
    apply(language);
    let profile_path = profile_path.ok_or(io::ErrorKind::NotFound)?;
    crate::profiles::store(
        &profile_path.with_file_name("language.json"),
        language.tag(),
    )
}

pub fn t(source: &str) -> &str {
    current().text(source)
}

fn format_text(template: &str, values: &[&dyn Display]) -> String {
    let mut result = String::new();
    for (index, part) in template.split("{}").enumerate() {
        if index > 0 {
            if let Some(value) = values.get(index - 1) {
                let _ = write!(&mut result, "{value}");
            } else {
                result.push_str("{}");
            }
        }
        result.push_str(part);
    }
    result
}

pub fn tf(source: &str, values: &[&dyn Display]) -> String {
    format_text(t(source), values)
}

/// Only classify errors raised while opening the destination. A refused
/// TCP connection and a denied Mac login require different remedies.
fn address_error(cause: &io::Error) -> String {
    use io::ErrorKind::*;
    use windows_sys::Win32::Networking::WinSock::{WSAHOST_NOT_FOUND, WSANO_DATA};

    let advice = match (cause.kind(), cause.raw_os_error()) {
        (NotFound, _) | (_, Some(WSAHOST_NOT_FOUND | WSANO_DATA)) => {
            "找不到这台 Mac。请检查主机名，或改用 IP 地址。"
        }
        (ConnectionRefused, _) => "连接被拒绝。请检查端口和 Mac 的屏幕共享设置。",
        (TimedOut, _) => "连接超时。请确认 Mac 已唤醒并且网络可用。",
        (NetworkUnreachable | HostUnreachable | NetworkDown, _) => {
            "无法到达这台 Mac。请检查网络和连接地址。"
        }
        _ => return tf("无法连接到 Mac（{}）。", &[cause]),
    };
    match cause.raw_os_error() {
        Some(code) => format!("{} ({code})", t(advice)),
        None => t(advice).to_owned(),
    }
}

pub fn connection_error(error: &ard_core::Error) -> String {
    match error {
        ard_core::Error::Address(cause) => address_error(cause),
        _ => t(&error.to_string()).to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_is_complete_for_each_entry() {
        let lines = include_str!("../locales/ui.tsv").lines().skip(1);
        assert_eq!(lines.clone().count(), CATALOG.len());
        for (source, english) in CATALOG.iter() {
            assert!(!english.is_empty() && !english.contains('\t'), "{source}");
            assert_eq!(source.matches("{}").count(), english.matches("{}").count());
        }
        for language in Language::ALL {
            assert_eq!(Language::from_tag(language.tag()), Some(language));
            let label = language.text("语言");
            assert_eq!(label == "语言", language == Language::SimplifiedChinese);
        }
        assert_eq!(Language::from_tag("unsupported"), None);
    }

    #[test]
    fn saved_legacy_languages_map_to_supported_languages() {
        for tag in ["zh", "zh-TW", "zh-HK", "zh-Hant-HK", "zh_CN"] {
            assert_eq!(Language::from_tag(tag), Some(Language::SimplifiedChinese));
        }
        for tag in ["en-GB", "de", "fr", "es", "ja", "ko"] {
            assert_eq!(Language::from_tag(tag), Some(Language::English));
        }
    }
    #[test]
    fn address_advice_keeps_system_codes_and_does_not_mask_login_errors() {
        use windows_sys::Win32::Networking::WinSock::{WSAECONNREFUSED, WSAHOST_NOT_FOUND};
        for (code, expected) in [
            (
                WSAECONNREFUSED,
                "连接被拒绝。请检查端口和 Mac 的屏幕共享设置。",
            ),
            (
                WSAHOST_NOT_FOUND,
                "找不到这台 Mac。请检查主机名，或改用 IP 地址。",
            ),
        ] {
            let err = ard_core::Error::Address(io::Error::from_raw_os_error(code));
            assert_eq!(connection_error(&err), format!("{} ({code})", t(expected)));
        }
        let login = ard_core::Error::Authentication("Mac 拒绝了屏幕共享会话。");
        assert_eq!(connection_error(&login), t("Mac 拒绝了屏幕共享会话。"));
    }

    #[test]
    fn template_arguments_remain_unchanged() {
        assert_eq!(
            format_text("Connecting to {} on port {}", &[&"节点{}", &5900]),
            "Connecting to 节点{} on port 5900"
        );
    }
}
