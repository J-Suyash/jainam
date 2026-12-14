//! Progressive customer/item autocomplete data and matching (sale-local copy).
//!
//! This is a sale-local, kind-neutral variant of the purchase page's matcher:
//! the query text the user types is kept separate from the chosen catalog id,
//! selecting a suggestion records the id atomically, and any later free typing
//! clears the stale link. Matching is ANDed whitespace tokens, so duplicate
//! identities (same name, different barcode) stay distinct instead of merging.
//!
//! The read-only catalog seams (`search_purchase_parties`/`search_purchase_items`)
//! are provided by the storage owner and return the real catalog match types.
//! This module only holds the UI suggestion shapes and their token matching; it
//! never fabricates a master or a price.

use jainam_inventory::purchase_document::IdentityResolution;
use uuid::Uuid;

/// One customer/party suggestion. Mirrors the storage `CatalogPartyMatch` fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartySuggestion {
    pub party_id: Uuid,
    pub name: String,
    pub phone: String,
    pub address: String,
    pub gstin: String,
    pub email: String,
}

impl PartySuggestion {
    /// Short second line for the dropdown: contact and GSTIN when present.
    pub fn detail(&self) -> String {
        let mut parts = Vec::new();
        if !self.phone.trim().is_empty() {
            parts.push(self.phone.trim().to_string());
        }
        if !self.gstin.trim().is_empty() {
            parts.push(format!("GSTIN {}", self.gstin.trim()));
        }
        if parts.is_empty() {
            "Existing customer".to_string()
        } else {
            parts.join(" · ")
        }
    }
}

/// One item suggestion, either from the catalog (`item_id` set) or from a row
/// already added in this session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemSuggestion {
    pub item_id: Option<Uuid>,
    pub name: String,
    pub barcode: String,
    pub hsn: String,
    pub group: String,
    pub custom_group: String,
    /// Master defaults recorded on the item. Blank means nothing stored: the
    /// editor's typed value is never cleared.
    pub mrp: String,
    pub selling_price: String,
    pub identity: IdentityResolution,
    pub from_session: bool,
}

impl ItemSuggestion {
    pub fn detail(&self) -> String {
        let mut parts = Vec::new();
        if !self.barcode.trim().is_empty() {
            parts.push(format!("Barcode {}", self.barcode.trim()));
        }
        if !self.group.trim().is_empty() {
            parts.push(self.group.trim().to_string());
        }
        if self.from_session {
            parts.push("this bill".to_string());
        }
        if parts.is_empty() {
            "Existing item".to_string()
        } else {
            parts.join(" · ")
        }
    }
}

/// The identity fields a just-added session row contributes to the item
/// autocomplete.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionItem {
    pub item_id: Option<Uuid>,
    pub name: String,
    pub barcode: String,
    pub hsn: String,
    pub group: String,
    pub custom_group: String,
    pub identity: IdentityResolution,
}

impl SessionItem {
    fn to_suggestion(&self) -> ItemSuggestion {
        ItemSuggestion {
            item_id: self.item_id,
            name: self.name.clone(),
            barcode: self.barcode.clone(),
            hsn: self.hsn.clone(),
            group: self.group.clone(),
            custom_group: self.custom_group.clone(),
            mrp: String::new(),
            selling_price: String::new(),
            identity: self.identity,
            from_session: true,
        }
    }
}

/// `true` when every whitespace token in `query` occurs (case-insensitively) in
/// at least one of `fields`. A blank query matches nothing.
pub fn matches_tokens(query: &str, fields: &[&str]) -> bool {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|token| token.to_lowercase())
        .collect();
    if tokens.is_empty() {
        return false;
    }
    let haystack: Vec<String> = fields.iter().map(|field| field.to_lowercase()).collect();
    tokens
        .iter()
        .all(|token| haystack.iter().any(|field| field.contains(token)))
}

/// Filter party suggestions by the typed query, preserving catalog order.
pub fn filter_parties(query: &str, parties: &[PartySuggestion]) -> Vec<PartySuggestion> {
    parties
        .iter()
        .filter(|party| matches_tokens(query, &[&party.name, &party.phone, &party.gstin]))
        .cloned()
        .collect()
}

/// Filter item suggestions by the typed query across name/barcode/HSN/group.
pub fn filter_items(query: &str, items: &[ItemSuggestion]) -> Vec<ItemSuggestion> {
    items
        .iter()
        .filter(|item| {
            jainam_inventory::storage::catalog_item_query_matches(
                query,
                &[&item.name, &item.barcode, &item.hsn, &item.group],
            )
        })
        .cloned()
        .collect()
}

/// The one suggestion whose stored barcode equals `code` exactly (trimmed,
/// ASCII-case-insensitive).
pub fn exact_barcode_match(code: &str, items: &[ItemSuggestion]) -> Option<ItemSuggestion> {
    let code = code.trim();
    if code.is_empty() {
        return None;
    }
    items
        .iter()
        .find(|item| item.barcode.trim().eq_ignore_ascii_case(code))
        .cloned()
}

/// Build session-row suggestions from already-added lines.
pub fn session_items(lines: impl Iterator<Item = SessionItem>) -> Vec<ItemSuggestion> {
    let mut out: Vec<ItemSuggestion> = Vec::new();
    for line in lines {
        let suggestion = line.to_suggestion();
        if !out
            .iter()
            .any(|existing| same_session_identity(existing, &suggestion))
        {
            out.push(suggestion);
        }
    }
    out
}

fn same_session_identity(left: &ItemSuggestion, right: &ItemSuggestion) -> bool {
    if left.item_id.is_some() && left.item_id == right.item_id {
        return true;
    }
    left.name.eq_ignore_ascii_case(&right.name) && left.barcode.trim() == right.barcode.trim()
}

/// Drop a session suggestion already represented by a catalog result with the
/// same item id or the same non-empty barcode.
pub fn dedupe_session_against_catalog(
    catalog: &[ItemSuggestion],
    session: Vec<ItemSuggestion>,
) -> Vec<ItemSuggestion> {
    session
        .into_iter()
        .filter(|candidate| {
            !catalog.iter().any(|existing| {
                if let (Some(left), Some(right)) = (candidate.item_id, existing.item_id) {
                    if left == right {
                        return true;
                    }
                }
                let barcode = candidate.barcode.trim();
                !barcode.is_empty() && barcode == existing.barcode.trim()
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn party(name: &str, phone: &str, gstin: &str) -> PartySuggestion {
        PartySuggestion {
            party_id: Uuid::new_v4(),
            name: name.to_string(),
            phone: phone.to_string(),
            address: String::new(),
            gstin: gstin.to_string(),
            email: String::new(),
        }
    }

    fn item(name: &str, barcode: &str, group: &str) -> ItemSuggestion {
        ItemSuggestion {
            item_id: None,
            name: name.to_string(),
            barcode: barcode.to_string(),
            hsn: String::new(),
            group: group.to_string(),
            custom_group: String::new(),
            mrp: String::new(),
            selling_price: String::new(),
            identity: IdentityResolution::NewCatalogCandidate,
            from_session: true,
        }
    }

    fn session(
        item_id: Option<Uuid>,
        name: &str,
        barcode: &str,
        group: &str,
        identity: IdentityResolution,
    ) -> SessionItem {
        SessionItem {
            item_id,
            name: name.to_string(),
            barcode: barcode.to_string(),
            hsn: String::new(),
            group: group.to_string(),
            custom_group: String::new(),
            identity,
        }
    }

    #[test]
    fn every_token_must_match_somewhere() {
        assert!(matches_tokens("white pants", &["White Cotton Pants"]));
        assert!(matches_tokens("white pants", &["pants", "white"]));
        assert!(!matches_tokens("white pants", &["White shirt"]));
        assert!(!matches_tokens("", &["anything"]));
    }

    #[test]
    fn party_filter_matches_name_phone_gstin() {
        let parties = vec![
            party("White House Traders", "98765", "27AAAAA0000A1Z5"),
            party("Pants Palace", "11111", ""),
        ];
        assert_eq!(filter_parties("white", &parties).len(), 1);
        assert_eq!(filter_parties("27AAAAA", &parties).len(), 1);
        assert!(filter_parties("missing", &parties).is_empty());
    }

    #[test]
    fn duplicate_names_with_distinct_barcodes_stay_distinct() {
        let items = vec![
            item("Notebook", "A001", "Books"),
            item("Notebook", "A002", "Books"),
        ];
        assert_eq!(filter_items("notebook", &items).len(), 2);
    }

    #[test]
    fn multi_word_item_and_session_matching_uses_shared_prefix_rules() {
        let olympiad = item("MTG ENGLISH OLYMPIAD", "MTG-EO-01", "Books");
        assert!(filter_items("MTG M", std::slice::from_ref(&olympiad)).is_empty());
        assert_eq!(
            filter_items("MTG E", std::slice::from_ref(&olympiad)).len(),
            1
        );
        assert_eq!(
            filter_items("GLISH", std::slice::from_ref(&olympiad)).len(),
            1
        );
        assert_eq!(
            filter_items("Notebook A001", &[item("Notebook", "A001", "Books")]).len(),
            1
        );
        assert_eq!(
            filter_items("MTG M", &[item("MTG MATHS", "", "Books")]).len(),
            1
        );

        let session = session_items(
            [session(
                None,
                "MTG ENGLISH OLYMPIAD",
                "MTG-EO-01",
                "Books",
                IdentityResolution::Unresolved,
            )]
            .into_iter(),
        );
        assert!(filter_items("MTG M", &session).is_empty());
        assert_eq!(filter_items("MTG E", &session).len(), 1);
    }

    #[test]
    fn session_items_preserve_catalog_link_group_and_identity() {
        let id = Uuid::new_v4();
        let built = session_items(
            [session(
                Some(id),
                "Notebook",
                "A001",
                "Stationery",
                IdentityResolution::ExactBarcode,
            )]
            .into_iter(),
        );
        assert_eq!(built.len(), 1);
        assert_eq!(built[0].item_id, Some(id));
        assert_eq!(built[0].group, "Stationery");
        assert_eq!(built[0].identity, IdentityResolution::ExactBarcode);
        assert!(built[0].from_session);
    }

    #[test]
    fn catalog_duplicate_is_suppressed_by_item_id_or_barcode_only() {
        let id = Uuid::new_v4();
        let mut catalog = item("Notebook", "A001", "Books");
        catalog.item_id = Some(id);
        catalog.from_session = false;

        let same_id = session(
            Some(id),
            "Notebook",
            "OLD-BARCODE",
            "Books",
            IdentityResolution::ExplicitManual,
        );
        let same_barcode = session(
            None,
            "Other name",
            "A001",
            "Books",
            IdentityResolution::Unresolved,
        );
        let distinct = session(
            None,
            "Notebook",
            "A002",
            "Books",
            IdentityResolution::Unresolved,
        );

        let kept = dedupe_session_against_catalog(
            &[catalog],
            session_items([same_id, same_barcode, distinct].into_iter()),
        );
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].barcode, "A002");
    }

    #[test]
    fn exact_barcode_match_requires_the_full_stored_code() {
        let items = vec![
            item("Notebook", "J100001", "Books"),
            item("Pen", "", "Stationery"),
        ];
        assert_eq!(
            exact_barcode_match("J100001", &items).map(|found| found.name),
            Some("Notebook".to_string())
        );
        assert!(exact_barcode_match("J1000", &items).is_none());
        assert!(exact_barcode_match("J100002", &items).is_none());
        assert!(exact_barcode_match("", &items).is_none());
    }
}
