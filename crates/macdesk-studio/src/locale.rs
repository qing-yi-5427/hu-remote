use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Serialize)]
pub struct StudioLocale {
    language: &'static str,
    english: BTreeMap<String, String>,
}

impl StudioLocale {
    pub fn selected() -> Self {
        Self::load(std::env::var("PERCHDESK_LANGUAGE").as_deref().unwrap_or(""))
    }

    fn load(requested: &str) -> Self {
        let primary = requested.split(['-', '_']).next().unwrap_or("");
        let language = if primary.is_empty() || primary.eq_ignore_ascii_case("zh") {
            "zh-CN"
        } else {
            "en"
        };
        let english = if language == "en" {
            serde_json::from_str(include_str!("../../../vendor/viewer/locale/studio-en.json"))
                .expect("bundled English translations must be valid")
        } else {
            BTreeMap::new()
        };
        Self { language, english }
    }

    pub fn text<'a>(&'a self, key: &'a str) -> &'a str {
        if self.language == "zh-CN" {
            return key;
        }
        self.english.get(key).map(String::as_str).unwrap_or(key)
    }

    pub fn error(&self, key: &str, error: impl std::fmt::Display) -> String {
        self.text(key).replace("{error}", &error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::StudioLocale;

    #[test]
    fn launcher_uses_the_explicit_language() {
        assert_eq!(StudioLocale::load("en").text("连接"), "Connect");
        assert_eq!(StudioLocale::load("zh-TW").text("连接"), "连接");
        assert_eq!(StudioLocale::load("fr").text("连接"), "Connect");
        assert_eq!(StudioLocale::load("").text("连接"), "连接");
    }
}
