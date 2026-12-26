use crate::history::{Entry, Kind};
#[derive(Clone, Debug)]
pub struct Index {
    pub kind: &'static str,
    lower: String,
}
impl Index {
    pub fn new(e: &Entry) -> Self {
        let lower = e.text.to_lowercase();
        let t = lower.trim();
        let kind = if e.kind == Kind::Image {
            "image"
        } else if t.starts_with("http://") || t.starts_with("https://") {
            "url"
        } else if t.starts_with(['{', '['])
            && serde_json::from_str::<serde_json::Value>(&e.text).is_ok()
        {
            "json"
        } else if t.starts_with('#')
            && matches!(t.len(), 4 | 5 | 7 | 9)
            && t[1..].bytes().all(|b| b.is_ascii_hexdigit())
        {
            "color"
        } else if t.contains('@') && !t.contains(char::is_whitespace) {
            "email"
        } else if ["/", "~/", "./", "../"].iter().any(|p| t.starts_with(p)) {
            "path"
        } else if [
            "$ ", "git ", "sudo ", "cargo ", "npm ", "curl ", "python ", "ls ", "cd ",
        ]
        .iter()
        .any(|p| t.starts_with(p))
        {
            "command"
        } else if [
            "fn ",
            "def ",
            "class ",
            "let ",
            "const ",
            "function ",
            "=>",
            "();",
            "</",
        ]
        .iter()
        .any(|p| t.contains(p))
        {
            "code"
        } else {
            "text"
        };
        Self { kind, lower }
    }
}
pub fn swatch(text: &str) -> Option<cosmic::iced::Color> {
    let raw = text.trim().strip_prefix('#')?;
    let hex = if matches!(raw.len(), 3 | 4) {
        raw.chars().flat_map(|c| [c, c]).collect::<String>()
    } else {
        raw.to_string()
    };
    let component = |start| u8::from_str_radix(hex.get(start..start + 2)?, 16).ok();
    Some(cosmic::iced::Color::from_rgb8(
        component(0)?,
        component(2)?,
        component(4)?,
    ))
}
pub fn index(e: &Entry) -> &Index {
    e.index.get_or_init(|| Index::new(e))
}
fn fuzzy(s: &str, q: &str) -> bool {
    let mut chars = s.chars();
    q.chars().all(|c| chars.any(|x| x == c))
}
pub fn matches(e: &Entry, q: &str) -> bool {
    q.split_whitespace().all(|word| match word {
        "today" => chrono::DateTime::from_timestamp(i64::try_from(e.ts).unwrap_or(i64::MAX), 0)
            .is_some_and(|t| {
                t.with_timezone(&chrono::Local).date_naive() == chrono::Local::now().date_naive()
            }),
        "is:pinned" => e.pinned,
        "is:snippet" => !e.name.is_empty(),
        _ => {
            if let Some(k) = word.strip_prefix("type:") {
                index(e).kind == k
            } else {
                let i = index(e);
                i.lower.contains(word)
                    || e.name.to_lowercase().contains(word)
                    || e.tags.to_lowercase().contains(word)
                    || fuzzy(&i.lower, word)
            }
        }
    })
}
pub fn preview(e: &Entry, q: &str) -> String {
    let word = q
        .split_whitespace()
        .find(|x| !x.contains(':') && *x != "today")
        .unwrap_or("")
        .to_lowercase();
    let mut lines = e.text.lines();
    let line = lines
        .clone()
        .find(|l| l.to_lowercase().contains(&word))
        .or_else(|| lines.clone().find(|l| fuzzy(&l.to_lowercase(), &word)))
        .or_else(|| lines.next())
        .unwrap_or("");
    let lower = line.to_lowercase();
    let start = lower.find(&word).map(|p| lower[..p].chars().count());
    let mut out = String::new();
    let offset = start.unwrap_or(0).saturating_sub(15);
    if offset > 0 {
        out.push('…');
    }
    for (i, c) in line.chars().enumerate().skip(offset).take(60) {
        if !word.is_empty() && Some(i) == start {
            out.push('⟦');
        }
        out.push(c);
        if !word.is_empty() && Some(i + 1) == start.map(|n| n + word.chars().count()) {
            out.push('⟧');
        }
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn query_and_line() {
        let mut h = crate::history::History::default();
        h.add_text("fn test()\nTimeout message".into(), None, &[]);
        let rows = h.display();
        let e = &rows[0];
        assert!(matches(e, "type:code tmout"));
        assert!(!matches(e, "is:pinned"));
        assert_eq!(preview(e, "timeout"), "⟦Timeout⟧ message");
    }
}
