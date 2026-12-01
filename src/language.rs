use std::{env, sync::OnceLock};

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    En,
    Uk,
}

impl Language {
    pub fn from_locale(locale: &str) -> Self {
        match locale.split(['_', '-', '.', '@']).next() {
            Some("uk") => Self::Uk,
            _ => Self::En,
        }
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::En => "en",
            Self::Uk => "uk",
        }
    }
}

pub const OVERRIDE_ENV: &str = "WAYLAND_GLANCE_LANGUAGE";
static LANGUAGE: OnceLock<Language> = OnceLock::new();

pub fn initialize(preference: Option<Language>) {
    let override_language = match env::var(OVERRIDE_ENV).as_deref() {
        Ok("en") => Some(Language::En),
        Ok("uk") => Some(Language::Uk),
        _ => None,
    };
    let system_language = || {
        ["LC_ALL", "LC_MESSAGES", "LANG"]
            .into_iter()
            .find_map(|key| env::var(key).ok().filter(|value| !value.is_empty()))
            .map_or(Language::En, |locale| Language::from_locale(&locale))
    };
    let _ = LANGUAGE.set(
        override_language
            .or(preference)
            .unwrap_or_else(system_language),
    );
}

pub fn current() -> Language {
    LANGUAGE.get().copied().unwrap_or(Language::En)
}

macro_rules! tr {
    ($en:literal, $uk:literal $(,)?) => {
        match $crate::language::current() {
            $crate::language::Language::En => $en,
            $crate::language::Language::Uk => $uk,
        }
    };
}

macro_rules! tr_format {
    ($en:literal, $uk:literal $(, $arg:expr)* $(,)?) => {
        match $crate::language::current() {
            $crate::language::Language::En => format!($en $(, $arg)*),
            $crate::language::Language::Uk => format!($uk $(, $arg)*),
        }
    };
}

pub(crate) use {tr, tr_format};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_uses_ukrainian_only_for_ukrainian_locales() {
        for locale in ["uk", "uk_UA.UTF-8", "uk-UA"] {
            assert_eq!(Language::from_locale(locale), Language::Uk);
        }
        for locale in ["en_US.UTF-8", "C.UTF-8", "de_DE", "en_UK", ""] {
            assert_eq!(Language::from_locale(locale), Language::En);
        }
    }
}
