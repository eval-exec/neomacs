//! Shared validation contract for the packaged Linux `.desktop` entries.
//!
//! Included by both `build.rs` (at compile time, to emit the canonical runtime
//! application identity) and unit tests (to verify positive and negative cases
//! against the exact production validator).

use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DesktopEntryRole {
    Primary,
    Client,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ValidatedDesktopIdentity<'a> {
    pub(crate) icon_name: &'a str,
}

struct ParsedDesktopEntry<'a> {
    role: DesktopEntryRole,
    groups: BTreeMap<&'a str, BTreeMap<&'a str, &'a str>>,
}

impl<'a> ParsedDesktopEntry<'a> {
    fn entry_value(&self, key: &str) -> Result<&'a str, String> {
        let group = self
            .groups
            .get("Desktop Entry")
            .ok_or_else(|| format!("{:?} desktop entry missing [Desktop Entry]", self.role))?;
        let value = group
            .get(key)
            .copied()
            .ok_or_else(|| format!("{:?} desktop entry must define {key}", self.role))?;
        if value.is_empty() {
            return Err(format!("{:?} desktop entry has empty {key}", self.role));
        }
        Ok(value)
    }
}

pub(crate) fn validate_desktop_pair<'a>(
    app_id: &str,
    primary_contents: &'a str,
    client_contents: &'a str,
) -> Result<ValidatedDesktopIdentity<'a>, String> {
    let primary = parse_desktop_entry(primary_contents, DesktopEntryRole::Primary)?;
    let icon_name = primary.entry_value("Icon")?;
    let startup_wm_class = primary.entry_value("StartupWMClass")?;
    validate_desktop_mime_types(primary.entry_value("MimeType")?, DesktopEntryRole::Primary)?;
    validate_desktop_actions(&primary)?;
    if startup_wm_class != app_id {
        return Err(format!(
            "StartupWMClass ({startup_wm_class:?}) must match the desktop file stem/application ID ({app_id:?})"
        ));
    }

    let client = parse_desktop_entry(client_contents, DesktopEntryRole::Client)?;
    let client_icon = client.entry_value("Icon")?;
    if client_icon != icon_name {
        return Err(format!(
            "neomacsclient.desktop Icon ({client_icon:?}) must match neomacs.desktop ({icon_name:?})"
        ));
    }
    let client_wm_class = client.entry_value("StartupWMClass")?;
    if client_wm_class != app_id {
        return Err(format!(
            "neomacsclient.desktop StartupWMClass ({client_wm_class:?}) must match application ID ({app_id:?})"
        ));
    }
    validate_desktop_mime_types(client.entry_value("MimeType")?, DesktopEntryRole::Client)?;
    validate_desktop_actions(&client)?;

    Ok(ValidatedDesktopIdentity { icon_name })
}

fn parse_desktop_entry<'a>(
    contents: &'a str,
    role: DesktopEntryRole,
) -> Result<ParsedDesktopEntry<'a>, String> {
    let mut groups: BTreeMap<&'a str, BTreeMap<&'a str, &'a str>> = BTreeMap::new();
    let mut current_group: Option<&'a str> = None;

    for raw_line in contents.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(header) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            if header.is_empty() {
                return Err(format!("{role:?} desktop entry has empty group header"));
            }
            if groups.contains_key(header) {
                return Err(format!(
                    "{role:?} desktop entry defines duplicate group [{header}]"
                ));
            }
            groups.insert(header, BTreeMap::new());
            current_group = Some(header);
            continue;
        }
        let group_name = current_group.ok_or_else(|| {
            format!(
                "{role:?} desktop entry key-value line appears before any group header: {line:?}"
            )
        })?;
        let (key, value) = line
            .split_once('=')
            .ok_or_else(|| format!("{role:?} desktop entry line is not key=value: {line:?}"))?;
        let prev = groups
            .get_mut(group_name)
            .expect("current group exists")
            .insert(key, value);
        if prev.is_some() {
            return Err(format!(
                "{role:?} desktop entry defines duplicate key {key:?} in [{group_name}]"
            ));
        }
    }

    Ok(ParsedDesktopEntry { role, groups })
}

fn validate_desktop_mime_types(value: &str, role: DesktopEntryRole) -> Result<(), String> {
    let Some(body) = value.strip_suffix(';') else {
        return Err(format!(
            "{role:?} desktop entry MimeType list must terminate with ';': {value:?}"
        ));
    };
    let mut seen = BTreeSet::new();
    for entry in body.split(';') {
        if entry.is_empty() {
            return Err(format!(
                "{role:?} desktop entry MimeType list contains an empty item: {value:?}"
            ));
        }
        let Some((kind, subtype)) = entry.split_once('/') else {
            return Err(format!(
                "{role:?} desktop entry MimeType entry must be type/subtype: {entry:?}"
            ));
        };
        if kind.is_empty() || subtype.is_empty() || entry.chars().any(char::is_whitespace) {
            return Err(format!(
                "{role:?} desktop entry MimeType entry is malformed: {entry:?}"
            ));
        }
        if !seen.insert(entry) {
            return Err(format!(
                "{role:?} desktop entry MimeType list contains duplicate entry: {entry:?}"
            ));
        }
    }
    if !seen.contains("text/plain") {
        return Err(format!(
            "{role:?} desktop entry MimeType list must register text/plain"
        ));
    }
    if role == DesktopEntryRole::Client && !seen.contains("x-scheme-handler/org-protocol") {
        return Err(
            "neomacsclient.desktop MimeType list must register x-scheme-handler/org-protocol"
                .to_string(),
        );
    }
    Ok(())
}

fn validate_desktop_actions(parsed: &ParsedDesktopEntry<'_>) -> Result<(), String> {
    let role = parsed.role;
    if parsed.groups.contains_key("Desktop Action") {
        return Err(format!(
            "{role:?} desktop entry contains nameless [Desktop Action] section"
        ));
    }
    let action_sections: BTreeSet<&str> = parsed
        .groups
        .keys()
        .filter_map(|group| group.strip_prefix("Desktop Action "))
        .collect();
    for section_id in &action_sections {
        if section_id.is_empty() {
            return Err(format!(
                "{role:?} desktop entry contains empty [Desktop Action ] section"
            ));
        }
    }

    let listed_actions = parsed
        .groups
        .get("Desktop Entry")
        .and_then(|group| group.get("Actions"))
        .copied();
    let mut declared = BTreeSet::new();
    match (role, listed_actions) {
        (DesktopEntryRole::Client, None) => {
            return Err(format!("{role:?} desktop entry must define Actions"));
        }
        (DesktopEntryRole::Primary, None) => {}
        (_, Some(actions)) => {
            let Some(body) = actions.strip_suffix(';').filter(|b| !b.is_empty()) else {
                return Err(format!(
                    "{role:?} desktop entry Actions list must be non-empty and terminate with ';': {actions:?}"
                ));
            };
            for action in body.split(';') {
                if action.is_empty() {
                    return Err(format!(
                        "{role:?} desktop entry Actions list contains an empty entry: {actions:?}"
                    ));
                }
                if !declared.insert(action) {
                    return Err(format!(
                        "{role:?} desktop entry Actions list contains duplicate action {action:?}"
                    ));
                }
            }
        }
    }

    if declared != action_sections {
        return Err(format!(
            "{role:?} desktop entry Actions= entries ({declared:?}) must exactly match [Desktop Action <id>] sections ({action_sections:?})"
        ));
    }

    for action in declared {
        let group_name = format!("Desktop Action {action}");
        let group = parsed
            .groups
            .get(group_name.as_str())
            .expect("bijection verified above");
        if !group.get("Name").is_some_and(|v| !v.is_empty()) {
            return Err(format!(
                "{role:?} desktop entry [{group_name}] must define non-empty Name"
            ));
        }
        if !group.get("Exec").is_some_and(|v| !v.is_empty()) {
            return Err(format!(
                "{role:?} desktop entry [{group_name}] must define non-empty Exec"
            ));
        }
    }
    Ok(())
}
