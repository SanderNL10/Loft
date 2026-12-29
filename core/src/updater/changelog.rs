//! What's new notes: reads them from the release notes, for this version and for updates.

use super::CURRENT_VERSION;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    New = 1,
    Improved = 2,
    Fixed = 3,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangelogEntry {
    pub kind: ChangeKind,
    pub label: String,
    pub detail: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangelogNotes {
    pub version: String,
    pub entries: Vec<ChangelogEntry>,
}

fn entry(kind: ChangeKind, label: &str, detail: &str) -> ChangelogEntry {
    ChangelogEntry {
        kind,
        label: label.to_string(),
        detail: detail.to_string(),
    }
}

fn infer_kind(text: &str) -> ChangeKind {
    let lower = text.trim().to_ascii_lowercase();
    if lower.starts_with("fix") || lower.contains("fixed ") || lower.contains("bug") {
        ChangeKind::Fixed
    } else if lower.starts_with("add") || lower.starts_with("new") {
        ChangeKind::New
    } else {
        ChangeKind::Improved
    }
}

/// The notes for this version come from the same file the release page uses.
pub fn current_version_changelog() -> ChangelogNotes {
    parse_release_changelog(&format!("v{CURRENT_VERSION}"), include_str!("../../../docs/release-notes.md"))
}

fn clean_bullet(line: &str, section_kind: Option<ChangeKind>) -> Option<ChangelogEntry> {
    let trimmed = line.trim();
    let body = trimmed
        .strip_prefix("- ")
        .or_else(|| trimmed.strip_prefix("* "))
        .or_else(|| trimmed.strip_prefix("• "))?;
    let clean = body.replace("**", "").replace('`', "").trim().to_string();
    if clean.is_empty()
        || clean.starts_with("SHA-256")
        || clean.starts_with("Built automatically from commit")
    {
        return None;
    }
    let kind = section_kind.unwrap_or_else(|| infer_kind(&clean));
    if let Some((left, right)) = clean.split_once(": ") {
        let l = left.trim();
        let r = right.trim();
        if !l.is_empty() && l.len() <= 32 && !r.is_empty() {
            return Some(entry(kind, l, r));
        }
    }
    Some(entry(kind, "", &clean))
}

/// Reads the bullets under `### New`, `### Improved`, `### Fixed` or `### Simple` headings.
pub fn parse_release_changelog(tag: &str, body: &str) -> ChangelogNotes {
    let mut entries = Vec::new();
    // Bullets under other headings, used when a release has none of the headings above.
    let mut other = Vec::new();
    let mut in_changes = false;
    let mut section_kind: Option<ChangeKind> = None;

    for line in body.lines() {
        let lower = line.trim().to_ascii_lowercase();
        if lower.starts_with('#') {
            section_kind = if lower.contains("new") || lower.contains("added") {
                Some(ChangeKind::New)
            } else if lower.contains("improved") || lower.contains("changed") {
                Some(ChangeKind::Improved)
            } else if lower.contains("fixed") || lower.contains("bug") {
                Some(ChangeKind::Fixed)
            } else {
                None
            };
            in_changes = section_kind.is_some() || lower.contains("simple") || lower.contains("highlights");
            continue;
        }
        if let Some(item) = clean_bullet(line, section_kind) {
            if in_changes {
                entries.push(item);
            } else {
                other.push(item);
            }
        }
    }

    if entries.is_empty() {
        entries = other;
    }
    if entries.is_empty() {
        entries.push(entry(
            ChangeKind::New,
            "Update ready",
            &format!("Release {tag} is available on SourceForge"),
        ));
    }
    ChangelogNotes { version: tag.to_string(), entries }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_changelog_matches_crate_version() {
        let notes = current_version_changelog();
        assert_eq!(notes.version, format!("v{CURRENT_VERSION}"));
        // The first release has nothing to improve or fix yet.
        assert!(notes.entries.iter().any(|e| e.kind == ChangeKind::New), "no notes");
        assert!(notes.entries.iter().all(|e| !e.label.is_empty()), "a label is missing or too long");
    }

    #[test]
    fn release_notes_use_their_headings() {
        let notes = parse_release_changelog(
            "v3.0.2",
            "### New\n- **Sound:** On every click\n\n### Fixed\n- **Menu:** Stays closed\n\n### Downloads\n- **`Loft.exe`** - x64",
        );
        assert_eq!(
            notes.entries,
            vec![
                entry(ChangeKind::New, "Sound", "On every click"),
                entry(ChangeKind::Fixed, "Menu", "Stays closed")
            ]
        );
    }
}
