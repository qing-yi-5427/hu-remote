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
    TraditionalChinese,
    English,
    German,
    French,
    Spanish,
    Japanese,
    Korean,
}

impl Language {
    pub const ALL: [Self; 8] = [
        Self::SimplifiedChinese,
        Self::TraditionalChinese,
        Self::English,
        Self::German,
        Self::French,
        Self::Spanish,
        Self::Japanese,
        Self::Korean,
    ];

    pub fn tag(self) -> &'static str {
        ["zh-CN", "zh-TW", "en", "de", "fr", "es", "ja", "ko"][self as usize]
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Japanese => t("日语"),
            Self::Korean => t("韩语"),
            _ => [
                "简体中文",
                "繁體中文",
                "English",
                "Deutsch",
                "Français",
                "Español",
            ][self as usize],
        }
    }

    pub fn extra_font(self) -> Option<&'static str> {
        match self {
            Self::TraditionalChinese => Some("msjh.ttc"),
            Self::Japanese => Some("YuGothM.ttc"),
            Self::Korean => Some("malgun.ttf"),
            _ => None,
        }
    }

    pub fn from_tag(tag: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|language| language.tag() == tag)
    }

    fn text(self, source: &str) -> &str {
        if self == Self::SimplifiedChinese {
            return source;
        }
        CATALOG
            .get(source)
            .map_or(source, |entries| entries[self as usize - 1])
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(Language::SimplifiedChinese as u8);
static CATALOG: LazyLock<HashMap<&'static str, [&'static str; 7]>> = LazyLock::new(|| {
    include_str!("../locales/ui.tsv")
        .lines()
        .skip(1)
        .filter_map(|line| {
            let (source, translations) = line.split_once('\t')?;
            let translations: [&str; 7] = translations
                .split('\t')
                .collect::<Vec<_>>()
                .try_into()
                .ok()?;
            Some((source, translations))
        })
        .collect()
});

pub fn current() -> Language {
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

pub fn select(profile_path: Option<&Path>, language: Language) -> io::Result<()> {
    CURRENT.store(language as u8, Ordering::Relaxed);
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

pub fn connection_error(error: &ard_core::Error) -> String {
    match error {
        ard_core::Error::Address(cause) => tf("无法连接到 Mac（{}）。", &[cause]),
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
        for (source, localized) in CATALOG.iter() {
            assert!(localized.iter().all(|line| !line.is_empty()));
            let slots = source.matches("{}").count();
            assert!(
                localized
                    .iter()
                    .all(|line| line.matches("{}").count() == slots),
                "{source}"
            );
        }
        for language in Language::ALL {
            assert_eq!(Language::from_tag(language.tag()), Some(language));
            let label = language.text("语言");
            assert_eq!(label == "语言", language == Language::SimplifiedChinese);
        }
        assert_eq!(Language::from_tag("unsupported"), None);
    }

    #[test]
    fn template_arguments_remain_unchanged() {
        assert_eq!(
            format_text("Connecting to {} on port {}", &[&"节点{}", &5900]),
            "Connecting to 节点{} on port 5900"
        );
    }
}
