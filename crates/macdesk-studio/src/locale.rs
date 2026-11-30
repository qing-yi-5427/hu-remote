use serde::Serialize;
use std::collections::BTreeMap;

const LANGUAGES: [&str; 8] = ["zh-CN", "zh-TW", "en", "de", "fr", "es", "ja", "ko"];

#[derive(Serialize)]
pub struct StudioLocale {
    language: &'static str,
    phrases: BTreeMap<String, String>,
    english: BTreeMap<String, String>,
}

impl StudioLocale {
    pub fn selected() -> Self {
        Self::load(std::env::var("PERCHDESK_LANGUAGE").as_deref().unwrap_or(""))
    }

    fn load(requested: &str) -> Self {
        let language = LANGUAGES
            .into_iter()
            .find(|candidate| *candidate == requested)
            .unwrap_or("zh-CN");
        let english = if language == "zh-CN" {
            BTreeMap::new()
        } else {
            Self::phrases("en")
        };
        let phrases = match language {
            "zh-CN" | "en" => BTreeMap::new(),
            _ => Self::phrases(language),
        };
        Self {
            language,
            phrases,
            english,
        }
    }

    fn phrases(language: &str) -> BTreeMap<String, String> {
        crate::bridge::Assets::get(&format!("locale/studio-{language}.json"))
            .and_then(|asset| serde_json::from_slice(&asset.data).ok())
            .unwrap_or_default()
    }

    pub fn text<'a>(&'a self, key: &'a str) -> &'a str {
        if self.language == "zh-CN" {
            return key;
        }
        self.phrases
            .get(key)
            .or_else(|| self.english.get(key))
            .map(String::as_str)
            .unwrap_or(key)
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
        assert_eq!(StudioLocale::load("zh-TW").text("连接"), "連線");
        assert_eq!(StudioLocale::load("../en").text("连接"), "连接");
        assert_eq!(StudioLocale::load("").text("连接"), "连接");
    }
}
