// SPDX-License-Identifier: GPL-3.0-only

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use termera_domain::LocalePreference;
use termera_i18n::{FluentArgs, TranslationError, Translations};

slint::slint! {
    #[edition = "1.19"]
    import { ComboBox, VerticalBox } from "std-widgets.slint";

    export component LocaleWindow inherits Window {
        in property <string> heading;
        in property <string> language-label;
        in property <[string]> options;
        in property <string> count;
        in property <string> recent;
        in-out property <int> selected-index;
        callback language-selected(int);
        title: root.heading;
        preferred-width: 360px;

        VerticalBox {
            Text { text: root.heading; font-size: 24px; wrap: word-wrap; }
            Text { text: root.language-label; wrap: word-wrap; }
            ComboBox {
                model: root.options;
                accessible-label: root.language-label;
                current-index <=> root.selected-index;
                selected => { root.language-selected(self.current-index); }
            }
            Text { text: root.count; wrap: word-wrap; }
            Text { text: root.recent; wrap: word-wrap; }
        }
    }
}

fn open(
    preferred: impl Fn() -> Vec<String> + 'static,
    pseudo: bool,
) -> Result<LocaleWindow, Box<dyn std::error::Error>> {
    let window = LocaleWindow::new()?;
    let environment = preferred();
    let mut text = Translations::new(
        &LocalePreference::default(),
        environment.iter().map(String::as_str),
    )?;
    text.set_pseudo(pseudo);
    render(&window, &text, 0)?;

    let weak = window.as_weak();
    let text = std::cell::RefCell::new(text);
    window.on_language_selected(move |index| {
        let Some(window) = weak.upgrade() else { return };
        let preference = match index {
            0 => LocalePreference::default(),
            1 => LocalePreference::explicit("en").expect("valid language tag"),
            2 => LocalePreference::explicit("zh-Hans").expect("valid language tag"),
            _ => return,
        };
        let environment = preferred();
        let mut text = text.borrow_mut();
        text.set_preference(&preference, environment.iter().map(String::as_str));
        render(&window, &text, index).expect("embedded messages and sample data are valid");
    });
    Ok(window)
}

fn render(window: &LocaleWindow, text: &Translations, index: i32) -> Result<(), TranslationError> {
    window.set_heading(text.message("settings-title", None)?.into());
    window.set_language_label(text.message("language-label", None)?.into());
    let labels = [
        "language-system-default",
        "language-english",
        "language-simplified-chinese",
    ]
    .into_iter()
    .map(|id| text.message(id, None).map(SharedString::from))
    .collect::<Result<Vec<_>, _>>()?;
    window.set_options(ModelRc::new(VecModel::from(labels)));
    window.set_selected_index(index);
    window.set_count(text.connection_count(1234)?.into());
    let mut args = FluentArgs::new();
    args.set("date", text.date(2026, 12, 2)?);
    window.set_recent(text.message("recent-activity", Some(&args))?.into());
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    open(
        termera_native::preferred_languages,
        std::env::var_os("TERMERA_PSEUDO_LOCALE").is_some(),
    )?
    .run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changing_the_selection_updates_the_same_slint_window() {
        i_slint_backend_testing::init_no_event_loop();
        let window = open(|| vec!["nl-NL".into(), "zh-SG".into()], false).unwrap();
        assert_eq!(window.get_language_label(), "界面语言");
        assert!(window.get_recent().contains("2026年12月2日"));
        window.invoke_language_selected(1);
        assert_eq!(window.get_language_label(), "Language");
        assert_eq!(window.get_selected_index(), 1);
        assert!(window.get_count().contains("1,234"));
        assert!(window.get_recent().contains("Dec 2, 2026"));
        window.invoke_language_selected(0);
        assert_eq!(window.get_language_label(), "界面语言");
    }
}
