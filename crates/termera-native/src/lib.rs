// SPDX-License-Identifier: GPL-3.0-only

//! The application API used in-process by the native client.

#[cfg(all(test, not(target_os = "android")))]
#[path = "android_files/model.rs"]
mod android_file_model;
#[cfg(all(
    feature = "terminal",
    any(target_os = "linux", target_os = "macos", target_os = "windows")
))]
mod connector;
#[cfg(all(feature = "terminal", not(target_os = "android")))]
pub use connector::ssh_terminal;
#[cfg(all(feature = "remote-desktop", not(target_os = "android")))]
pub mod remote_desktop;
#[cfg(feature = "shell")]
mod shell;
#[cfg(feature = "terminal")]
mod terminal;
pub mod workspace;

#[cfg(all(feature = "shell", not(target_os = "android")))]
pub use shell::run_desktop;
#[cfg(all(
    feature = "shell-tests",
    feature = "terminal",
    not(target_os = "android")
))]
pub use shell::run_visual_smoke;
#[cfg(all(feature = "terminal", not(target_os = "android")))]
pub use terminal::run_terminal_smoke;

pub use termera_core::{Application, AvailableConnection, domain};

/// The current desktop locale preferences in descending order.
#[cfg(not(target_os = "android"))]
pub fn preferred_languages() -> Vec<String> {
    sys_locale::get_locales().collect()
}

/// Read the ordered tags from Android's application LocaleList.
pub fn android_preferred_languages(language_tags: &str) -> impl Iterator<Item = &str> {
    language_tags.split(',').filter(|tag| !tag.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_android_application_locale_order() {
        let languages = android_preferred_languages("de-DE,zh-Hans-CN,en-GB").collect::<Vec<_>>();
        assert_eq!(languages, ["de-DE", "zh-Hans-CN", "en-GB"]);
        assert_eq!(android_preferred_languages("").count(), 0);
    }
}
