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
    let u = Url::parse(s.trim()).ok()?;
    (matches!(u.scheme(), "http" | "https")
        && u.host().is_some()
        && u.username().is_empty()
        && u.password().is_none())
    .then_some(u)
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
        "JSON" | "JSON↘" => {
            let v: serde_json::Value = serde_json::from_str(s).ok()?;
            if action == "JSON" {
                serde_json::to_string_pretty(&v).ok()?
            } else {
                v.to_string()
            }
        }
        "Base64+" => STANDARD.encode(s),
        "Base64−" => String::from_utf8(STANDARD.decode(s.trim()).ok()?).ok()?,
        "URL+" => url::form_urlencoded::byte_serialize(s.as_bytes()).collect(),
        "URL−" => url::form_urlencoded::parse(format!("x={}", s.replace('&', "%26")).as_bytes())
            .next()?
            .1
            .into_owned(),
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
        "−utm" => {
            let mut u = link(s)?;
            let keep = u
                .query_pairs()
                .filter(|(k, _)| {
                    !k.starts_with("utm_") && !matches!(k.as_ref(), "fbclid" | "gclid" | "msclkid")
                })
                .map(|(k, v)| (k.into_owned(), v.into_owned()))
                .collect::<Vec<_>>();
            u.set_query(None);
            if !keep.is_empty() {
                u.query_pairs_mut().extend_pairs(keep);
            }
            u.to_string()
        }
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
