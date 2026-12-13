//! Non-lossy merge of two or more items into one.
//!
//! Never drops data:
//! - Keeps all primary fields in order.
//! - Fills empty/missing primary fields from secondary items.
//! - Deduplicates identical field values, websites, tags and notes.
//! - Preserves conflicting non-empty values as extra fields in a
//!   `Merged from “<Title>”` section so passwords, one-time codes, SSH keys
//!   and custom fields from every merged item stay accessible.

use onepassword::{Item, ItemCategory, ItemField, ItemFieldType, ItemSection, fields, totp::Totp};

/// A conflicting non-empty field value kept as an extra field rather than dropped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeConflict {
    pub label: String,
    pub from_title: String,
    pub kept_as: String,
}

/// What merging `others` into `primary` produces, before saving.
#[derive(Clone, Debug)]
pub struct MergePlan {
    pub merged: Item,
    /// Labels of fields filled or added from other items.
    pub filled: Vec<String>,
    /// Identical field values skipped as duplicates.
    pub deduped_fields: usize,
    /// Conflicting field values preserved in a "Merged from …" section.
    pub conflicts: Vec<MergeConflict>,
    /// Website URLs added from other items.
    pub added_websites: Vec<String>,
    /// Tags added from other items.
    pub added_tags: Vec<String>,
    /// Titles of other items whose notes were appended.
    pub appended_notes: Vec<String>,
    /// Names of attached files carried over from other items.
    pub carried_files: Vec<String>,
    /// Notes for the user (mixed categories, secondary document files).
    pub warnings: Vec<String>,
}

fn squeezed(s: &str) -> String {
    s.chars().filter(|c| !matches!(c, ' ' | '_' | '-')).flat_map(char::to_lowercase).collect()
}

fn display_label(f: &ItemField) -> String {
    if !f.title.trim().is_empty() {
        f.title.trim().to_owned()
    } else if !f.id.trim().is_empty() {
        f.id.trim().to_owned()
    } else {
        crate::edit::kind_label(f.field_type).to_lowercase()
    }
}

fn field_empty(f: &ItemField) -> bool {
    if f.field_type == ItemFieldType::Address { fields::address_text(&fields::address(f)).trim().is_empty() } else { f.value.trim().is_empty() }
}

fn field_value_eq(a: &ItemField, b: &ItemField) -> bool {
    if a.field_type == ItemFieldType::Address && b.field_type == ItemFieldType::Address {
        return fields::address_text(&fields::address(a)).trim() == fields::address_text(&fields::address(b)).trim();
    }
    if a.field_type == ItemFieldType::Totp
        && b.field_type == ItemFieldType::Totp
        && let (Ok(ta), Ok(tb)) = (Totp::parse(&a.value), Totp::parse(&b.value))
    {
        return ta.secret == tb.secret;
    }
    if a.field_type == ItemFieldType::SshKey
        && b.field_type == ItemFieldType::SshKey
        && let (Some(da), Some(db)) = (crate::agent::derived(&a.value), crate::agent::derived(&b.value))
    {
        return da.fingerprint == db.fingerprint;
    }
    let na = fields::normalized(a.field_type, &a.value).unwrap_or_else(|_| a.value.clone());
    let nb = fields::normalized(b.field_type, &b.value).unwrap_or_else(|_| b.value.clone());
    na.trim() == nb.trim()
}

fn section_title<'a>(item: &'a Item, section_id: Option<&str>) -> &'a str {
    section_id.and_then(|id| item.sections.iter().find(|s| s.id == id)).map(|s| s.title.trim()).unwrap_or("")
}

fn normalize_url(url: &str) -> String {
    let trimmed = url.trim();
    let with_scheme = if trimmed.contains("://") { trimmed.to_owned() } else { format!("https://{trimmed}") };
    if let Ok(mut parsed) = url::Url::parse(&with_scheme) {
        let _ = parsed.set_scheme(&parsed.scheme().to_ascii_lowercase());
        if let Some(host) = parsed.host_str().map(str::to_ascii_lowercase) {
            let _ = parsed.set_host(Some(&host));
        }
        let s = parsed.to_string();
        return s.trim_end_matches('/').to_owned();
    }
    trimmed.trim_end_matches('/').to_ascii_lowercase()
}

fn ensure_section(merged: &mut Item, title: &str) -> String {
    if let Some(existing) = merged.sections.iter().find(|s| !title.is_empty() && s.title.eq_ignore_ascii_case(title)) {
        return existing.id.clone();
    }
    let id = crate::edit::new_id();
    merged.sections.push(ItemSection { id: id.clone(), title: title.to_owned() });
    id
}

fn ensure_untitled_section(merged: &mut Item) -> String {
    if let Some(existing) = merged.sections.iter().find(|s| s.title.is_empty()) {
        return existing.id.clone();
    }
    let id = crate::edit::new_id();
    merged.sections.push(ItemSection { id: id.clone(), title: String::new() });
    id
}

fn unique_field_id(merged: &Item, preferred: &str) -> String {
    if !preferred.is_empty() && !merged.fields.iter().any(|f| f.id == preferred) {
        preferred.to_owned()
    } else {
        let mut id = crate::edit::new_id();
        while merged.fields.iter().any(|f| f.id == id) {
            id = crate::edit::new_id();
        }
        id
    }
}

/// Find the primary/canonical matching field index in `merged` for `other_f` from `other`.
fn find_matching_field(merged: &Item, other: &Item, other_f: &ItemField) -> Option<usize> {
    // Built-in top-level username / password match by id first.
    if other_f.section_id.is_none()
        && matches!(other_f.id.as_str(), "username" | "password")
        && let Some(i) = merged.fields.iter().position(|m| m.section_id.is_none() && m.id == other_f.id)
    {
        return Some(i);
    }
    // TOTP fields match an existing TOTP field (preferring same label, else first TOTP).
    if other_f.field_type == ItemFieldType::Totp {
        let want = squeezed(&display_label(other_f));
        if let Some(i) = merged.fields.iter().position(|m| m.field_type == ItemFieldType::Totp && squeezed(&display_label(m)) == want) {
            return Some(i);
        }
        return merged.fields.iter().position(|m| m.field_type == ItemFieldType::Totp);
    }
    // SSH private keys match an existing SSH key field.
    if other_f.field_type == ItemFieldType::SshKey {
        return merged.fields.iter().position(|m| m.field_type == ItemFieldType::SshKey);
    }
    // General fields: match by squeezed label and compatible section title.
    let want_label = squeezed(&display_label(other_f));
    if want_label.is_empty() {
        return None;
    }
    let other_sec = section_title(other, other_f.section_id.as_deref());
    merged.fields.iter().position(|m| {
        if m.section_id.as_deref() == Some(crate::passkey::SECTION) {
            return false;
        }
        let m_label = squeezed(&display_label(m));
        if m_label != want_label {
            return false;
        }
        let m_sec = section_title(merged, m.section_id.as_deref());
        other_sec.eq_ignore_ascii_case(m_sec)
    })
}

/// Build a complete, non-lossy merge plan combining `others` into `primary`.
pub fn plan_merge(primary: &Item, others: &[Item], target_vault: &str, title: &str) -> MergePlan {
    let mut merged = primary.clone();
    merged.vault_id = target_vault.to_owned();
    let title = title.trim();
    if !title.is_empty() {
        merged.title = title.to_owned();
    }

    let mut filled = Vec::new();
    let mut deduped_fields = 0usize;
    let mut conflicts = Vec::new();
    let mut added_websites = Vec::new();
    let mut added_tags = Vec::new();
    let mut appended_notes = Vec::new();
    let mut carried_files = Vec::new();
    let mut warnings = Vec::new();

    for other in others {
        if other.id == primary.id {
            continue;
        }
        if other.category != primary.category {
            // For translators, the item title comes first, then its category and the primary item's category.
            warnings.push(olo_kit::tr!("“{}” is a {} (merged into {}).", other.title, olo_kit::words::tr(other.category.label()), olo_kit::words::tr(primary.category.label())));
        }

        // Handle passkey section as an atomic unit so we never mix fields of two different passkeys.
        let other_passkey = crate::passkey::stored(other);
        let merged_passkey = crate::passkey::stored(&merged);
        let skip_other_passkey = match (&merged_passkey, &other_passkey) {
            (Some(mp), Some(op)) if mp.credential_id == op.credential_id => {
                deduped_fields += other.fields.iter().filter(|f| f.section_id.as_deref() == Some(crate::passkey::SECTION)).count();
                true
            }
            (None, Some(_)) => {
                // Carry over the whole passkey section intact.
                if !merged.sections.iter().any(|s| s.id == crate::passkey::SECTION) {
                    merged.sections.push(crate::passkey::section());
                }
                for f in other.fields.iter().filter(|f| f.section_id.as_deref() == Some(crate::passkey::SECTION)) {
                    let mut copy = f.clone();
                    copy.id = unique_field_id(&merged, &copy.id);
                    merged.fields.push(copy);
                }
                filled.push("passkey".to_owned());
                true
            }
            (Some(_), Some(_)) => {
                // Two different passkeys: preserve the secondary passkey's fields in a "Merged from" section
                // and warn the user that only the primary passkey is active for WebAuthn signing.
                let sec_title = format!("Merged from {}", other.title);
                let sec_id = ensure_section(&mut merged, &sec_title);
                for f in other.fields.iter().filter(|f| f.section_id.as_deref() == Some(crate::passkey::SECTION) && !field_empty(f)) {
                    let mut copy = f.clone();
                    copy.id = crate::edit::new_id();
                    copy.section_id = Some(sec_id.clone());
                    merged.fields.push(copy);
                }
                conflicts.push(MergeConflict { label: "passkey".to_owned(), from_title: other.title.clone(), kept_as: format!("{sec_title} › passkey") });
                true
            }
            (Some(_), None) | (None, None) => false,
        };

        let mut conflict_section: Option<(String, String)> = None;
        for f in &other.fields {
            if skip_other_passkey && f.section_id.as_deref() == Some(crate::passkey::SECTION) {
                continue;
            }
            if field_empty(f) {
                continue;
            }
            let label = display_label(f);
            if let Some(idx) = find_matching_field(&merged, other, f) {
                if field_empty(&merged.fields[idx]) {
                    merged.fields[idx].value = f.value.clone();
                    merged.fields[idx].details = f.details.clone();
                    filled.push(label);
                } else if field_value_eq(&merged.fields[idx], f) {
                    deduped_fields += 1;
                } else {
                    // Check if any already-preserved field in merged already carries this exact value for this label/type.
                    let already_preserved = merged.fields.iter().any(|m| (m.field_type == f.field_type || squeezed(&display_label(m)) == squeezed(&label)) && field_value_eq(m, f));
                    if already_preserved {
                        deduped_fields += 1;
                        continue;
                    }
                    let (sec_id, sec_title) = conflict_section.get_or_insert_with(|| {
                        let sec_title = format!("Merged from {}", other.title);
                        let sec_id = ensure_section(&mut merged, &sec_title);
                        (sec_id, sec_title)
                    });
                    let mut extra = ItemField {
                        id: unique_field_id(&merged, ""),
                        title: label.clone(),
                        section_id: Some(sec_id.clone()),
                        field_type: f.field_type,
                        value: f.value.clone(),
                        details: f.details.clone(),
                    };
                    if extra.title.is_empty() {
                        extra.title = crate::edit::kind_label(extra.field_type).to_lowercase();
                    }
                    merged.fields.push(extra);
                    conflicts.push(MergeConflict { label: label.clone(), from_title: other.title.clone(), kept_as: format!("{sec_title} › {label}") });
                }
            } else {
                // Brand new field not present on primary: carry it over with its section.
                let other_sec = section_title(other, f.section_id.as_deref());
                let dest_section = if !other_sec.is_empty() {
                    Some(ensure_section(&mut merged, other_sec))
                } else if f.section_id.is_some() {
                    Some(ensure_untitled_section(&mut merged))
                } else {
                    // Built-in fields of other categories become custom fields in an untitled section if not built-in for primary.
                    let primary_builtin = crate::edit::starting_fields(merged.category).iter().any(|b| b.id == f.id);
                    if primary_builtin { None } else { Some(ensure_untitled_section(&mut merged)) }
                };
                let new_id = if dest_section.is_none() { unique_field_id(&merged, &f.id) } else { unique_field_id(&merged, "") };
                merged.fields.push(ItemField {
                    id: new_id,
                    title: if f.title.is_empty() { label.clone() } else { f.title.clone() },
                    section_id: dest_section,
                    field_type: f.field_type,
                    value: f.value.clone(),
                    details: f.details.clone(),
                });
                filled.push(label);
            }
        }

        // Union websites, deduplicating by normalized URL.
        for w in &other.websites {
            let norm = normalize_url(&w.url);
            if norm.is_empty() {
                continue;
            }
            if !merged.websites.iter().any(|m| normalize_url(&m.url) == norm) {
                merged.websites.push(w.clone());
                added_websites.push(w.url.clone());
            }
        }

        // Union tags, preserving order and deduplicating case-insensitively.
        for t in &other.tags {
            let trimmed = t.trim();
            if trimmed.is_empty() {
                continue;
            }
            if !merged.tags.iter().any(|m| m.eq_ignore_ascii_case(trimmed)) {
                merged.tags.push(trimmed.to_owned());
                added_tags.push(trimmed.to_owned());
            }
        }

        // Concatenate distinct non-empty notes.
        let other_notes = other.notes.trim();
        if !other_notes.is_empty() {
            if merged.notes.trim().is_empty() {
                merged.notes = other.notes.clone();
                appended_notes.push(other.title.clone());
            } else if !merged.notes.contains(other_notes) {
                merged.notes.push_str(&format!("\n\n--- From “{}” ---\n{}", other.title, other_notes));
                appended_notes.push(other.title.clone());
            }
        }

        // Carry over attached files.
        for f in &other.files {
            if !merged.files.iter().any(|m| m.attributes.id == f.attributes.id) {
                merged.files.push(f.clone());
                carried_files.push(f.attributes.name.clone());
            }
        }

        // Document items hold a single document blob; warn if a secondary item has one.
        if let Some(doc) = &other.document {
            if merged.document.is_none() && merged.category == ItemCategory::Document {
                merged.document = Some(doc.clone());
                carried_files.push(doc.name.clone());
            } else {
                // For translators, the item title comes before the file name.
                warnings.push(olo_kit::tr!("“{}” has an attached document (“{}”). Keep the other items in the Archive if you still need that file.", other.title, doc.name));
            }
        }
    }

    let _ = fields::normalize(&mut merged.fields);

    MergePlan { merged, filled, deduped_fields, conflicts, added_websites, added_tags, appended_notes, carried_files, warnings }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use onepassword::{AutofillBehavior, Website};

    fn item(id: &str, title: &str) -> Item {
        let now = Utc::now();
        Item {
            id: id.into(),
            title: title.into(),
            category: ItemCategory::Login,
            vault_id: "v1".into(),
            fields: vec![ItemField::new("username", "username", ItemFieldType::Text, ""), ItemField::new("password", "password", ItemFieldType::Concealed, "")],
            sections: Vec::new(),
            notes: String::new(),
            tags: Vec::new(),
            websites: Vec::new(),
            version: 1,
            files: Vec::new(),
            document: None,
            created_at: now,
            updated_at: now,
        }
    }

    #[test]
    fn merge_fills_missing_dedupes_identical_and_preserves_conflicts() {
        let mut a = item("a", "GitHub");
        a.fields[0].value = "octo".into();
        a.fields[1].value = "new-secret".into();
        a.notes = "primary note".into();
        a.tags = vec!["work".into()];
        a.websites = vec![Website { url: "https://github.com/".into(), label: "website".into(), autofill_behavior: AutofillBehavior::AnywhereOnWebsite }];

        let mut b = item("b", "GitHub Old");
        b.fields[0].value = "octo".into(); // identical -> deduped
        b.fields[1].value = "old-secret".into(); // conflict -> preserved!
        b.fields.push(ItemField::new("otp1", "one-time password", ItemFieldType::Totp, "JBSWY3DPEHPK3PXP"));
        b.fields.push(ItemField::new("rc", "Recovery Code", ItemFieldType::Concealed, "1234-5678").in_section("sec-b"));
        b.sections.push(ItemSection { id: "sec-b".into(), title: "Security".into() });
        b.notes = "legacy token note".into();
        b.tags = vec!["Work".into(), "dev".into()];
        b.websites = vec![
            Website { url: "https://GITHUB.COM".into(), label: "website".into(), autofill_behavior: AutofillBehavior::AnywhereOnWebsite },
            Website { url: "https://gist.github.com".into(), label: "website".into(), autofill_behavior: AutofillBehavior::AnywhereOnWebsite },
        ];

        let plan = plan_merge(&a, &[b], "v2", "GitHub Combined");
        assert_eq!(plan.merged.title, "GitHub Combined");
        assert_eq!(plan.merged.vault_id, "v2");
        // Primary password stays as primary password, old password preserved in "Merged from GitHub Old"
        assert_eq!(plan.merged.field("password").unwrap().value, "new-secret");
        assert_eq!(plan.conflicts.len(), 1);
        assert!(plan.merged.fields.iter().any(|f| f.value == "old-secret" && f.section_id.is_some()));
        assert!(plan.merged.sections.iter().any(|s| s.title == "Merged from GitHub Old"));
        // Identical username deduped (not duplicated)
        assert_eq!(plan.merged.fields.iter().filter(|f| f.value == "octo").count(), 1);
        assert_eq!(plan.deduped_fields, 1);
        // TOTP and Recovery Code carried over with Security section
        assert!(plan.merged.fields.iter().any(|f| f.field_type == ItemFieldType::Totp && f.value == "JBSWY3DPEHPK3PXP"));
        assert!(plan.merged.fields.iter().any(|f| f.title == "Recovery Code" && f.value == "1234-5678"));
        assert!(plan.merged.sections.iter().any(|s| s.title == "Security"));
        // Websites unioned & normalized-deduped
        assert_eq!(plan.merged.websites.len(), 2);
        assert_eq!(plan.added_websites, vec!["https://gist.github.com"]);
        // Tags unioned case-insensitively
        assert_eq!(plan.merged.tags, vec!["work", "dev"]);
        // Notes concatenated with provenance
        assert!(plan.merged.notes.contains("primary note"));
        assert!(plan.merged.notes.contains("From “GitHub Old”"));
        assert!(plan.merged.notes.contains("legacy token note"));
    }
}
