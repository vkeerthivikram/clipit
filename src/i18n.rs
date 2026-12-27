use i18n_embed::fluent::{FluentLanguageLoader, fluent_language_loader};
use i18n_embed::{DefaultLocalizer, DesktopLanguageRequester, LanguageLoader, Localizer};
use rust_embed::RustEmbed;
use std::sync::LazyLock;

#[derive(RustEmbed)]
#[folder = "i18n/"]
struct Localizations;

pub static LANGUAGE_LOADER: LazyLock<FluentLanguageLoader> = LazyLock::new(|| {
    let loader: FluentLanguageLoader = fluent_language_loader!();
    loader
        .load_fallback_language(&Localizations)
        .expect("clipit: failed to load fallback language");
    loader
});

/// Loads the system language once; call before any `fl!` use.
pub fn localize() {
    static ONCE: LazyLock<()> = LazyLock::new(|| {
        let localizer = Box::from(DefaultLocalizer::new(&*LANGUAGE_LOADER, &Localizations));
        if let Err(error) = localizer.select(&DesktopLanguageRequester::requested_languages()) {
            eprintln!("clipit: language selection failed: {error}");
        }
    });
    LazyLock::force(&ONCE);
}

#[macro_export]
macro_rules! fl {
    ($message_id:literal) => {
        i18n_embed_fl::fl!($crate::i18n::LANGUAGE_LOADER, $message_id)
    };
    ($message_id:literal, $($arg_name:ident = $arg_value:expr),+ $(,)?) => {
        i18n_embed_fl::fl!(
            $crate::i18n::LANGUAGE_LOADER,
            $message_id,
            $($arg_name = $arg_value),+
        )
    };
}

/// Translate only the displayed action, keeping the transformation key intact.
pub fn action_label(action: &str) -> String {
    match action {
        "Aa→AA" => crate::fl!("action-uppercase"),
        "Aa→aa" => crate::fl!("action-lowercase"),
        "trim" => crate::fl!("action-trim"),
        "A–Z" => crate::fl!("action-sort-lines"),
        "uniq" => crate::fl!("action-unique-lines"),
        "JSON" => crate::fl!("action-json-format"),
        "JSON↘" => crate::fl!("action-json-minify"),
        "Base64+" => crate::fl!("action-base64-encode"),
        "Base64−" => crate::fl!("action-base64-decode"),
        "URL+" => crate::fl!("action-url-encode"),
        "URL−" => crate::fl!("action-url-decode"),
        "escape" => crate::fl!("action-escape"),
        "unescape" => crate::fl!("action-unescape"),
        "Unix→ISO" => crate::fl!("action-unix-to-iso"),
        "ISO→Unix" => crate::fl!("action-iso-to-unix"),
        "snake_case" => crate::fl!("action-snake"),
        "kebab-case" => crate::fl!("action-kebab"),
        "camelCase" => crate::fl!("action-camel"),
        "PascalCase" => crate::fl!("action-pascal"),
        "domain" => crate::fl!("action-domain"),
        "−utm" => crate::fl!("action-remove-tracking"),
        "Markdown" => crate::fl!("action-markdown"),
        _ => action.to_owned(),
    }
}

/// Filter queries always use the original type names, even in translated UIs.
pub fn kind_label(kind: &str) -> String {
    match kind {
        "text" => crate::fl!("kind-text"),
        "image" => crate::fl!("kind-image"),
        "url" => crate::fl!("kind-url"),
        "email" => crate::fl!("kind-email"),
        "color" => crate::fl!("kind-color"),
        "path" => crate::fl!("kind-path"),
        "command" => crate::fl!("kind-command"),
        "code" => crate::fl!("kind-code"),
        "json" => crate::fl!("kind-json"),
        _ => kind.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{DefaultLocalizer, FluentLanguageLoader, Localizations, fluent_language_loader};
    use i18n_embed::{LanguageLoader, Localizer};

    fn strip(s: &str) -> String {
        s.replace(['\u{2068}', '\u{2069}'], "")
    }

    #[test]
    fn fallback_strings_resolve() {
        assert_eq!(crate::fl!("clear"), "Clear");
        assert_eq!(crate::fl!("copy"), "Copy");
    }

    #[test]
    fn plurals_resolve_by_number() {
        assert_eq!(
            strip(&crate::fl!("stats", items = 3, pinned = 1)),
            "3 items · 1 pin"
        );
        assert_eq!(
            strip(&crate::fl!("stats", items = 1, pinned = 0)),
            "1 item · 0 pins"
        );
        assert_eq!(strip(&crate::fl!("expire-days", days = 7)), "7 days");
        assert_eq!(strip(&crate::fl!("expire-days", days = 1)), "1 day");
    }

    #[test]
    fn display_labels_preserve_query_and_transform_keys() {
        assert_eq!(super::action_label("uniq"), "Unique lines");
        assert_eq!(
            crate::actions::transform("uniq", "b\nb").as_deref(),
            Some("b")
        );
        assert_eq!(super::kind_label("url"), "Link");
        let mut history = crate::history::History::default();
        history.add_text("https://example.org/".into(), None, &[]);
        assert_eq!(history.ranked("type:url"), [0]);
    }

    #[test]
    fn all_locales_cover_every_message() {
        // Inspect the parsed messages for each locale without English fallback.
        let loader: FluentLanguageLoader = fluent_language_loader!();
        let ids = |locale: &str| {
            let language: unic_langid::LanguageIdentifier = locale.parse().unwrap();
            loader
                .load_languages(&Localizations, std::slice::from_ref(&language))
                .unwrap();
            loader.with_message_iter(&language, |messages| {
                let mut set = std::collections::BTreeSet::new();
                for message in messages {
                    let id = message.id.name;
                    assert!(
                        message.value.is_some(),
                        "missing value for {id} in {locale}"
                    );
                    assert!(set.insert(id.to_owned()), "duplicate {id} in {locale}");
                }
                set
            })
        };
        let base = std::path::Path::new("i18n");
        let en = ids("en");
        assert_eq!(
            en.iter().filter(|id| id.starts_with("action-")).count(),
            crate::actions::ACTIONS.len()
        );
        let mut checked = 0;
        for entry in std::fs::read_dir(base)
            .expect("i18n dir must exist")
            .flatten()
        {
            let path = entry.path().join("clipit.ftl");
            if !path.is_file() {
                continue;
            }
            let locale = entry.file_name();
            if locale == "en" {
                continue;
            }
            let ids = ids(locale.to_str().unwrap());
            let missing: Vec<_> = en.difference(&ids).collect();
            let extra: Vec<_> = ids.difference(&en).collect();
            assert!(
                missing.is_empty() && extra.is_empty(),
                "locale {}: missing {missing:?}, extra {extra:?}",
                locale.to_string_lossy()
            );
            checked += 1;
        }
        assert!(checked >= 25, "expected 25+ locales, found {checked}");
    }

    #[test]
    fn german_and_russian_bundles_parse_and_select() {
        let loader: FluentLanguageLoader = fluent_language_loader!();
        loader
            .load_fallback_language(&Localizations)
            .expect("fallback must load");
        let localizer = DefaultLocalizer::new(&loader, &Localizations);

        let de: unic_langid::LanguageIdentifier = "de".parse().unwrap();
        localizer.select(&[de]).unwrap();
        assert_eq!(i18n_embed_fl::fl!(loader, "clear"), "Leeren");
        assert_eq!(i18n_embed_fl::fl!(loader, "action-trim"), "Trimmen");
        assert_eq!(i18n_embed_fl::fl!(loader, "kind-image"), "Bild");

        let ru: unic_langid::LanguageIdentifier = "ru".parse().unwrap();
        localizer.select(&[ru]).unwrap();
        assert_eq!(strip(&i18n_embed_fl::fl!(loader, "clear")), "Очистить");
        assert_eq!(
            strip(&i18n_embed_fl::fl!(loader, "expire-days", days = 2)),
            "2 дня"
        );
        assert_eq!(
            strip(&i18n_embed_fl::fl!(loader, "expire-days", days = 5)),
            "5 дней"
        );
    }
}
