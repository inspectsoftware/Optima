//! The shipped CHANGELOG.md for the UPDATE LOG page (ChangelogParser.cs).

/// One build's worth of changes: the `## date - title` heading plus its bullets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangelogEntry {
    pub date: String,
    pub title: String,
    pub changes: Vec<String>,
}

pub fn parse(markdown: &str) -> Vec<ChangelogEntry> {
    let mut entries = Vec::new();
    let mut current: Option<ChangelogEntry> = None;
    for raw in markdown.split('\n') {
        let line = raw.trim_end_matches('\r');
        if let Some(heading) = line.strip_prefix("## ") {
            entries.extend(current.take());
            let heading = heading.trim();
            let (date, title) = match heading.find(" - ") {
                Some(i) if i > 0 => (heading[..i].trim(), heading[i + 3..].trim()),
                _ => ("", heading),
            };
            current = Some(ChangelogEntry { date: date.into(), title: title.into(), changes: Vec::new() });
            continue;
        }
        let Some(entry) = current.as_mut() else { continue };
        let trimmed = line.trim_start();
        if let Some(change) = trimmed.strip_prefix("- ") {
            entry.changes.push(change.trim().into());
        } else if !trimmed.is_empty() && line.starts_with(' ')
            && let Some(last) = entry.changes.last_mut()
        {
            last.push(' ');
            last.push_str(trimmed);
        }
    }
    entries.extend(current);
    entries
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_entries_with_date_and_title_and_joins_continuations() {
        let md = "# Changelog\n\nSome preamble.\n\n## 2026-08-27 - Big feature drop\n\n- first change\n- a long bullet that wraps\n  onto the next line\n\n## 2026-08-26 - Earlier build\n\n- old change\n";
        let entries = parse(md);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].date, "2026-08-27");
        assert_eq!(entries[0].title, "Big feature drop");
        assert_eq!(entries[0].changes, ["first change", "a long bullet that wraps onto the next line"]);
        assert_eq!(entries[1].title, "Earlier build");
    }

    #[test]
    fn edge_cases() {
        let e = parse("## Unreleased\n- something");
        assert_eq!((e[0].date.as_str(), e[0].title.as_str()), ("", "Unreleased"));
        assert!(parse("").is_empty());
        assert!(parse("# Changelog\n\njust prose\n- a stray bullet before any entry").is_empty());
        assert!(parse("## 2026-01-01 - Quiet build\n\nprose only\n")[0].changes.is_empty());
    }

    #[test]
    fn parses_the_repo_changelog_file() {
        let md = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../CHANGELOG.md")).unwrap();
        let entries = parse(&md);
        assert!(!entries.is_empty());
        assert!(entries.iter().all(|e| !e.title.trim().is_empty() && !e.changes.is_empty()));
    }
}
