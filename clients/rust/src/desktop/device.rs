//! What is read from the system: the region setting, the language, the UTC offset and the per-user data directory. No hardware id, no
//! user name, no geolocation.

use std::env;
use std::path::PathBuf;
use std::time::SystemTime;

use chrono::{DateTime, Local, Offset};

use super::consent::split;

#[derive(Clone, Default)]
pub(super) struct Locale {
    pub language: Option<String>,
    pub region: Option<String>,
}

impl Locale {
    /// The BCP-47 tag that decides the consent regime.
    pub fn tag(&self) -> Option<String> {
        match (&self.language, &self.region) {
            (None, None) => None,
            (language, None) => language.clone(),
            (language, Some(region)) => Some(format!("{}-{region}", language.as_deref().unwrap_or("und"))),
        }
    }
}

/// The region is the region setting, not the region of the language: a system in French in Belgium is BE.
#[cfg(windows)]
pub(super) fn locale() -> Locale {
    use windows_registry::CURRENT_USER;

    let international = CURRENT_USER.open(r"Control Panel\International");
    let format = international.as_ref().ok().and_then(|key| key.get_string("LocaleName").ok());
    let country = CURRENT_USER.open(r"Control Panel\International\Geo").and_then(|key| key.get_string("Name")).ok();
    let languages = CURRENT_USER.open(r"Control Panel\International\User Profile").and_then(|key| key.get_multi_string("Languages")).ok();

    let format = split(format.as_deref().unwrap_or_default());
    let preferred = languages.and_then(|languages| languages.first().and_then(|language| split(language).0));
    Locale { language: preferred.or(format.0), region: country.as_deref().and_then(crate::clean::country).or(format.1) }
}

/// The region is the region setting, not the region of the language: a system in French in Belgium is BE.
#[cfg(target_os = "macos")]
pub(super) fn locale() -> Locale {
    let current = objc2_foundation::NSLocale::currentLocale();
    // Its replacement, regionCode, needs macOS 14.
    #[allow(deprecated)]
    let region = current.countryCode().and_then(|country| crate::clean::country(&country.to_string()));
    Locale { language: split(&current.languageCode().to_string()).0, region }
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(super) fn locale() -> Locale {
    posix_locale(|name| env::var(name).ok())
}

/// The desktops write their region setting to `LC_MONETARY` and its siblings, and the language to `LANG`.
#[cfg(any(test, not(any(windows, target_os = "macos"))))]
pub(super) fn posix_locale(variable: impl Fn(&str) -> Option<String>) -> Locale {
    let first = |names: [&str; 3]| {
        let value = names.into_iter().find_map(|name| variable(name).filter(|value| !value.is_empty()));
        split(value.as_deref().unwrap_or_default())
    };
    Locale { language: first(["LC_ALL", "LC_MESSAGES", "LANG"]).0, region: first(["LC_ALL", "LC_MONETARY", "LANG"]).1 }
}

/// Minutes east of UTC at that instant, daylight saving time included.
pub(super) fn utc_offset(at: SystemTime) -> Option<i32> {
    Some(DateTime::<Local>::from(at).offset().fix().local_minus_utc() / 60)
}

/// The directory each app has its own directory under.
pub(super) fn data_directory() -> Option<PathBuf> {
    let absolute = |path: PathBuf| path.is_absolute().then_some(path);
    if cfg!(windows) {
        env::var_os("LOCALAPPDATA").map(PathBuf::from).and_then(absolute)
    } else if cfg!(target_os = "macos") {
        env::home_dir().and_then(absolute).map(|home| home.join("Library/Application Support"))
    } else {
        // The XDG specification ignores a relative path.
        env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .and_then(absolute)
            .or_else(|| env::home_dir().and_then(absolute).map(|home| home.join(".local/share")))
    }
}
