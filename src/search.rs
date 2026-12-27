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
        } else if (t.starts_with("http://") || t.starts_with("https://"))
            && crate::actions::link(&e.text).is_some()
        {
            "url"
        } else if t.starts_with(['{', '['])
            && serde_json::from_str::<serde::de::IgnoredAny>(&e.text).is_ok()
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

fn match_range(line: &str, word: &str) -> Option<std::ops::Range<usize>> {
    if word.is_empty() {
        return None;
    }
    let lower = line.to_lowercase();
    let index = lower.find(word)?;
    if line.is_ascii() {
        return Some(index..index + word.len());
    }
    // Each lowercase character maps back to its source, even when İ expands to i + ◌̇.
    let mut source = line
        .chars()
        .enumerate()
        .flat_map(|(i, c)| c.to_lowercase().map(move |_| i));
    let start = source.nth(lower[..index].chars().count())?;
    let end = source
        .take(word.chars().count() - 1)
        .last()
        .unwrap_or(start)
        + 1;
    Some(start..end)
}

pub fn preview(e: &Entry, q: &str) -> String {
    const LIMIT: usize = 60;
    let query = q.to_lowercase();
    let word = query
        .split_whitespace()
        .find(|x| !x.starts_with("type:") && !matches!(*x, "today" | "is:pinned" | "is:snippet"))
        .unwrap_or("");
    let mut lines = e.text.lines();
    let line = lines
        .clone()
        .find(|l| l.to_lowercase().contains(word))
        .or_else(|| lines.clone().find(|l| fuzzy(&l.to_lowercase(), word)))
        .or_else(|| lines.next())
        .unwrap_or("");
    let hit = match_range(line, word).unwrap_or(0..0);
    let context = LIMIT.saturating_sub(hit.len()).min(15);
    let offset = hit.start.saturating_sub(context);
    let end = hit.end.min(offset + LIMIT);
    let mut chars = line.chars().enumerate().skip(offset);
    let mut out = String::new();
    if offset > 0 {
        out.push('…');
    }
    for (i, c) in chars.by_ref().take(LIMIT) {
        if !hit.is_empty() && i == hit.start {
            out.push('⟦');
        }
        out.push(c);
        if i + 1 == end {
            out.push('⟧');
        }
    }
    if chars.next().is_some() {
        out.push('…');
    }
    out
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_highlights_original_characters_after_case_expansion() {
        let mut h = crate::history::History::default();
        h.add_text("İABC".into(), None, &[]);
        let e = h.at(0).unwrap();
        assert_eq!(preview(e, "abc"), "İ⟦ABC⟧");
        assert_eq!(preview(e, "İa"), "⟦İA⟧BC");
        assert_eq!(preview(e, "i"), "⟦İ⟧ABC");
    }

    #[test]
    fn preview_keeps_brackets_balanced_at_the_window_edge() {
        let mut h = crate::history::History::default();
        let word = "é".repeat(60);
        h.add_text(format!("before {word}x"), None, &[]);
        let e = h.at(0).unwrap();
        assert_eq!(preview(e, &word), format!("…⟦{word}⟧…"));
        assert_eq!(preview(e, &format!("{word}x")), format!("…⟦{word}⟧…"));
    }

    #[test]
    fn preview_keeps_literal_colons_and_skips_filters() {
        let mut history = crate::history::History::default();
        history.add_text("intro\nerror:42\nhttps://example.org".into(), None, &[]);
        let rows = history.display();
        let e = &rows[0];
        assert!(matches(e, "type:text error:42"));
        assert_eq!(preview(e, "TYPE:TEXT error:42"), "⟦error:42⟧");
        assert_eq!(preview(e, "https://example.org"), "⟦https://example.org⟧");
        assert_eq!(preview(e, "type:text"), "intro");
    }

    #[test]
    fn filters_recognize_only_whole_links_and_accept_exact_json_numbers() {
        let mut history = crate::history::History::default();
        history.add_text("https://example.org/\nprivate-note".into(), None, &[]);
        history.add_text(" https://example.org/\n".into(), None, &[]);
        history.add_text("[1E+400]".into(), None, &[]);
        assert_eq!(history.ranked("type:url"), [1]);
        assert_eq!(history.ranked("type:json"), [0]);
    }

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
