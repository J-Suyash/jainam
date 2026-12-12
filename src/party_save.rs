//! Pure decision helper for the explicit "Save supplier/customer now" button
//! on the purchase and sale entry forms.
//!
//! The forms keep an in-memory snapshot of the identity they last saved or
//! linked. This module owns the comparison rules so repeated clicks on the
//! (green) save button are idempotent and an exact existing catalog record is
//! linked instead of being duplicated. It deliberately has no GPUI dependency
//! so the decision is unit-testable under the default feature set.

use uuid::Uuid;

use crate::storage::CatalogPartyMatch;

/// The identity-bearing fields entered for a supplier or customer. Values are
/// stored trimmed; equality follows the same ASCII-case-insensitive rule the
/// catalog search uses. Display messages can still use the untrimmed name from
/// the form.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PartyIdentity {
    pub name: String,
    pub phone: String,
    pub gstin: String,
    pub email: String,
    pub address: String,
}

impl PartyIdentity {
    pub fn from_parts(name: &str, phone: &str, gstin: &str, email: &str, address: &str) -> Self {
        Self {
            name: name.trim().to_string(),
            phone: phone.trim().to_string(),
            gstin: gstin.trim().to_string(),
            email: email.trim().to_string(),
            address: address.trim().to_string(),
        }
    }

    /// `true` when this typed identity exactly matches a stored catalog party:
    /// same name and every contact field equal. A blank typed field only
    /// matches a blank stored value, so a same-name party with different
    /// contact details stays a distinct record.
    pub fn matches_catalog(&self, matched: &CatalogPartyMatch) -> bool {
        same_name(&self.name, &matched.name)
            && same_field(&matched.phone, &self.phone)
            && same_field(&matched.gstin, &self.gstin)
            && same_field(&matched.email, &self.email)
            && same_field(&matched.address, &self.address)
    }
}

/// What the explicit save button should do for the current form identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartySavePlan {
    /// These exact identity fields were already saved or linked from this
    /// form. Re-affirm success and do not call `create_party` again.
    AlreadySaved,
    /// An exact catalog match exists. Link that party to the bill instead of
    /// inserting a second row or prompting for duplicate confirmation.
    LinkExisting { party_id: Uuid },
    /// No exact match: create a new party row (same-name/different-contact
    /// records remain separate parties).
    Create,
}

/// Decide what an explicit save click should do.
///
/// Order matters: an unchanged repeat click is a no-op even if the first save
/// created a new row, and an exact catalog match is linked before any new row
/// is created.
pub fn party_save_plan(
    saved: Option<&PartyIdentity>,
    current: &PartyIdentity,
    existing: &[CatalogPartyMatch],
) -> PartySavePlan {
    if saved.is_some_and(|saved| saved == current) {
        return PartySavePlan::AlreadySaved;
    }
    if let Some(matched) = existing
        .iter()
        .find(|matched| current.matches_catalog(matched))
    {
        return PartySavePlan::LinkExisting {
            party_id: matched.party_id,
        };
    }
    PartySavePlan::Create
}

fn same_name(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
}

fn same_field(stored: &str, typed: &str) -> bool {
    if typed.trim().is_empty() {
        stored.trim().is_empty()
    } else {
        stored.trim().eq_ignore_ascii_case(typed.trim())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn party(
        name: &str,
        phone: &str,
        gstin: &str,
        email: &str,
        address: &str,
    ) -> CatalogPartyMatch {
        CatalogPartyMatch {
            party_id: Uuid::new_v4(),
            name: name.to_string(),
            phone: phone.to_string(),
            address: address.to_string(),
            gstin: gstin.to_string(),
            email: email.to_string(),
        }
    }

    fn identity(name: &str, phone: &str) -> PartyIdentity {
        PartyIdentity::from_parts(name, phone, "", "", "")
    }

    #[test]
    fn unchanged_repeat_save_is_already_saved() {
        let current = identity("North Books", "98765");
        let plan = party_save_plan(Some(&current), &current, &[]);
        assert_eq!(plan, PartySavePlan::AlreadySaved);
    }

    #[test]
    fn first_save_with_no_match_creates() {
        let current = identity("North Books", "98765");
        let plan = party_save_plan(None, &current, &[]);
        assert_eq!(plan, PartySavePlan::Create);
    }

    #[test]
    fn exact_catalog_match_links_existing_record() {
        let stored = party("North Books", "98765", "", "", "");
        let expected = stored.party_id;
        let current = identity(" north books ", " 98765 ");
        let plan = party_save_plan(None, &current, std::slice::from_ref(&stored));
        assert_eq!(plan, PartySavePlan::LinkExisting { party_id: expected });
    }

    #[test]
    fn same_name_different_contact_creates_a_separate_party() {
        let stored = party("North Books", "11111", "", "", "");
        let current = identity("North Books", "22222");
        assert_eq!(
            party_save_plan(None, &current, std::slice::from_ref(&stored)),
            PartySavePlan::Create
        );
    }

    #[test]
    fn edited_identity_is_not_already_saved() {
        let saved = identity("North Books", "98765");
        let current = identity("North Books", "99999");
        assert_eq!(
            party_save_plan(Some(&saved), &current, &[]),
            PartySavePlan::Create
        );
    }

    #[test]
    fn repeated_clicks_leave_exactly_one_catalog_row() {
        // The button's effect is the plan: only `Create` calls `create_party`.
        // Simulate the catalog and the form's saved snapshot across clicks.
        let mut catalog: Vec<CatalogPartyMatch> = Vec::new();
        let mut saved: Option<PartyIdentity> = None;
        let mut current = identity("North Books", "98765");

        let click = |current: &PartyIdentity,
                     saved: &mut Option<PartyIdentity>,
                     catalog: &mut Vec<CatalogPartyMatch>| {
            match party_save_plan(saved.as_ref(), current, catalog) {
                PartySavePlan::AlreadySaved => {}
                PartySavePlan::LinkExisting { party_id } => {
                    assert!(catalog.iter().any(|row| row.party_id == party_id));
                    *saved = Some(current.clone());
                }
                PartySavePlan::Create => {
                    catalog.push(party(
                        &current.name,
                        &current.phone,
                        &current.gstin,
                        &current.email,
                        &current.address,
                    ));
                    *saved = Some(current.clone());
                }
            }
        };

        click(&current, &mut saved, &mut catalog);
        click(&current, &mut saved, &mut catalog);
        assert_eq!(catalog.len(), 1, "unchanged repeat save must not add a row");

        // Editing a contact field allows a genuinely new party.
        current = identity("North Books", "99999");
        click(&current, &mut saved, &mut catalog);
        assert_eq!(catalog.len(), 2, "changed contact must create a new party");

        // A later exact match links instead of adding another row.
        current = identity("North Books", "98765");
        click(&current, &mut saved, &mut catalog);
        assert_eq!(catalog.len(), 2, "exact match must link, not insert");
    }

    #[test]
    fn blank_typed_field_only_matches_blank_stored_field() {
        let stored = party("North Books", "98765", "", "", "");
        assert!(identity("North Books", "98765").matches_catalog(&stored));

        let stored_with_gstin = party("North Books", "98765", "27ABCDE1234F1Z5", "", "");
        // A blank typed GSTIN must not silently match a stored GSTIN.
        assert!(!identity("North Books", "98765").matches_catalog(&stored_with_gstin));
    }
}
