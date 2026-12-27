use base64::{Engine, engine::general_purpose::STANDARD};
use heck::{ToKebabCase, ToLowerCamelCase, ToSnakeCase, ToUpperCamelCase};
use url::Url;

pub const ACTIONS: &[&str] = &[
    "Aa→AA",
    "Aa→aa",
    "trim",
    "A–Z",
    "uniq",
    "JSON",
    "JSON↘",
    "Base64+",
    "Base64−",
    "URL+",
    "URL−",
    "escape",
    "unescape",
    "Unix→ISO",
    "ISO→Unix",
    "snake_case",
    "kebab-case",
    "camelCase",
    "PascalCase",
    "domain",
    "−utm",
    "Markdown",
];
pub fn link(s: &str) -> Option<Url> {
    let s = s.trim();
    // URL parsing silently removes tabs and line breaks, joining unrelated text.
    if s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let u = Url::parse(s).ok()?;
    (matches!(u.scheme(), "http" | "https")
        && u.host().is_some()
        && u.username().is_empty()
        && u.password().is_none())
    .then_some(u)
}

fn remove_tracking(s: &str) -> Option<String> {
    let s = s.trim();
    link(s)?;
    let (before_fragment, fragment) = s.split_at(s.find('#').unwrap_or(s.len()));
    let Some((base, query)) = before_fragment.split_once('?') else {
        return Some(s.into());
    };
    // Decode only to identify tracking keys. Keep original spelling and order.
    let keep = query
        .split('&')
        .filter(|part| {
            !url::form_urlencoded::parse(part.as_bytes())
                .next()
                .is_some_and(|(key, _)| {
                    key.starts_with("utm_")
                        || matches!(key.as_ref(), "fbclid" | "gclid" | "msclkid")
                })
        })
        .collect::<Vec<_>>();
    if keep.is_empty() {
        Some(format!("{base}{fragment}"))
    } else {
        Some(format!("{base}?{}{fragment}", keep.join("&")))
    }
}

fn format_json(s: &str, pretty: bool) -> Option<String> {
    // Validate syntax without converting numbers to floats or collapsing keys.
    serde_json::from_str::<serde::de::IgnoredAny>(s).ok()?;
    let mut out = String::new();
    let mut depth = 0;
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c.is_ascii_whitespace() {
            continue;
        }
        if pretty {
            let closing = matches!(c, ']' | '}');
            if closing {
                depth -= 1;
            }
            // Keep empty arrays and objects on one line.
            let after_open = out.ends_with(['[', '{']);
            if after_open != closing || out.ends_with(',') {
                out.push('\n');
                out.extend(std::iter::repeat_n(' ', depth * 2));
            } else if out.ends_with(':') {
                out.push(' ');
            }
            if matches!(c, '[' | '{') {
                depth += 1;
            }
        }
        out.push(c);
        if c == '"' {
            loop {
                let ch = chars.next()?;
                out.push(ch);
                match ch {
                    '\\' => out.push(chars.next()?),
                    '"' => break,
                    _ => {}
                }
            }
        }
        // Stop indentation growth for deeply nested input.
        if out.len() > crate::history::MAX_ENTRY_BYTES {
            return None;
        }
    }
    Some(out)
}

// Decode one form value, rejecting malformed escapes and invalid UTF-8.
fn decode_url(s: &str) -> Option<String> {
    let mut input = s.bytes();
    let mut decoded = Vec::with_capacity(s.len());
    while let Some(byte) = input.next() {
        decoded.push(match byte {
            b'+' => b' ',
            b'%' => {
                let high = char::from(input.next()?).to_digit(16)?;
                let low = char::from(input.next()?).to_digit(16)?;
                u8::try_from((high << 4) | low).ok()?
            }
            _ => byte,
        });
    }
    String::from_utf8(decoded).ok()
}

pub fn transform(action: &str, s: &str) -> Option<String> {
    Some(match action {
        "Aa→AA" => s.to_uppercase(),
        "Aa→aa" => s.to_lowercase(),
        "trim" => s.trim().into(),
        "A–Z" => {
            let mut lines = s.lines().collect::<Vec<_>>();
            lines.sort_unstable();
            lines.join("\n")
        }
        "uniq" => {
            let mut seen = std::collections::HashSet::new();
            s.lines()
                .filter(|l| seen.insert(*l))
                .collect::<Vec<_>>()
                .join("\n")
        }
        "JSON" | "JSON↘" => format_json(s, action == "JSON")?,
        "Base64+" => STANDARD.encode(s),
        "Base64−" => String::from_utf8(STANDARD.decode(s.trim()).ok()?).ok()?,
        "URL+" => url::form_urlencoded::byte_serialize(s.as_bytes()).collect(),
        "URL−" => decode_url(s)?,
        "escape" => serde_json::to_string(s).ok()?,
        "unescape" => serde_json::from_str::<String>(s).ok()?,
        "Unix→ISO" => chrono::DateTime::from_timestamp(s.trim().parse().ok()?, 0)?.to_rfc3339(),
        "ISO→Unix" => chrono::DateTime::parse_from_rfc3339(s.trim())
            .ok()?
            .timestamp()
            .to_string(),
        "snake_case" => s.to_snake_case(),
        "kebab-case" => s.to_kebab_case(),
        "camelCase" => s.to_lower_camel_case(),
        "PascalCase" => s.to_upper_camel_case(),
        "domain" => link(s)?.host_str()?.into(),
        "−utm" => remove_tracking(s)?,
        "Markdown" => {
            let u = link(s)?;
            format!("[{}](<{u}>)", u.host_str()?)
        }
        _ => return None,
    })
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_decode_requires_valid_percent_escapes_and_utf8() {
        for bad in ["%FF", "%C3", "%", "%1", "%+1", "%GG", "test%4☕"] {
            assert_eq!(transform("URL−", bad), None, "{bad:?}");
        }
        assert_eq!(
            transform("URL−", "%E2%98%95+%2b&x=%25%EF%BF%BD").as_deref(),
            Some("☕ +&x=%\u{fffd}")
        );
    }

    #[test]
    fn links_reject_extra_lines_and_interior_controls() {
        for text in [
            "https://example.org/\nprivate-note",
            "https://example.org/\r\nanother-line",
            "https://example.org/\tfield",
            "https://example.org/extra words",
            "https://example.org/\u{0000}note",
            "https://example.org/\u{2028}line",
        ] {
            assert!(link(text).is_none(), "{text:?}");
            assert!(transform("−utm", text).is_none());
        }
        assert_eq!(
            link(" \nhttps://example.org/a%20b\t ").unwrap().as_str(),
            "https://example.org/a%20b"
        );
    }

    #[test]
    fn tracking_removal_preserves_other_url_bytes() {
        for (input, expected) in [
            (
                "https://example.org/?flag&q=a%20b&utm_source=x",
                "https://example.org/?flag&q=a%20b",
            ),
            (
                "https://EXAMPLE.org?q=%2f&&%75tm_medium=y&q=1+2#keep?utm_term=x",
                "https://EXAMPLE.org?q=%2f&&q=1+2#keep?utm_term=x",
            ),
            ("https://example.org?fbclid=x#ok", "https://example.org#ok"),
            ("https://example.org?raw=%ff", "https://example.org?raw=%ff"),
            (
                "https://example.org#?gclid=x",
                "https://example.org#?gclid=x",
            ),
        ] {
            assert_eq!(transform("−utm", input).as_deref(), Some(expected));
        }
    }

    #[test]
    fn json_changes_only_whitespace_outside_strings() {
        let compact = r#"{"z":18446744073709551617,"z":-0,"a":[1.234567890123456789,1E+400,{},[]],"s":"a, b: \"\\\u0041[]{}"}"#;
        let pretty = transform("JSON", compact).unwrap();
        assert!(pretty.starts_with("{\n  \"z\": 18446744073709551617,\n"));
        assert!(pretty.contains("\n    {},\n    []\n  ],"));
        assert_eq!(transform("JSON↘", &pretty).as_deref(), Some(compact));
        for bad in ["[1,]", "01", "1e+", "true false", r#"{"key":"\q"}"#] {
            assert!(transform("JSON", bad).is_none(), "{bad:?}");
            assert!(transform("JSON↘", bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn json_limits_the_result_including_indentation() {
        let limit = crate::history::MAX_ENTRY_BYTES;
        let full = format!("\"{}\"", "é".repeat((limit - 2) / 2));
        assert_eq!(transform("JSON", &full).as_deref(), Some(full.as_str()));
        let nested = format!("{}0{}", "[".repeat(250), "]".repeat(250));
        assert!(transform("JSON", &nested).is_none());
        assert_eq!(
            transform("JSON↘", &nested).as_deref(),
            Some(nested.as_str())
        );
    }

    #[test]
    fn inert_and_reversible() {
        let t = "echo $USER && ☕\n";
        for (encode, decode) in [
            ("Base64+", "Base64−"),
            ("URL+", "URL−"),
            ("escape", "unescape"),
            ("Unix→ISO", "ISO→Unix"),
        ] {
            let input = if encode == "Unix→ISO" { "0" } else { t };
            assert_eq!(
                transform(decode, &transform(encode, input).unwrap()).as_deref(),
                Some(input)
            );
        }
        assert!(link("file:///tmp/x").is_none());
        assert!(link("javascript:alert(1)").is_none());
        assert_eq!(
            transform("−utm", "https://example.org/?utm_source=x&a=b#c").unwrap(),
            "https://example.org/?a=b#c"
        );
        assert_eq!(transform("uniq", "b\na\nb").unwrap(), "b\na");
        assert!(transform("JSON", "{").is_none());
    }
}
