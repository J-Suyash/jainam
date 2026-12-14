//! Explicit allow-list. No seller/GSTIN, numbers, dates, item identities,
//! financial facts or payment fields exist in this deserialization boundary.

use serde::{Deserialize, Serialize};

use super::{
    Result,
    adapter::{self, Invoice},
    files,
    settings::lines,
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PresentationOverrides {
    pub customer_name: Option<String>,
    pub customer_address: Option<Vec<String>>,
    pub customer_contact: Option<String>,
    pub terms: Option<Vec<String>>,
    pub notes: Vec<String>,
    pub show_mrp: Option<bool>,
}

impl PresentationOverrides {
    pub fn validate(&self) -> Result<()> {
        if let Some(name) = &self.customer_name {
            adapter::text(name, 100, "presentation customer name")?;
        }
        if let Some(address) = &self.customer_address {
            lines(address, 4, 80, "presentation customer address")?;
        }
        if let Some(contact) = &self.customer_contact {
            adapter::text(contact, 32, "presentation customer contact")?;
        }
        if let Some(terms) = &self.terms {
            lines(terms, 8, 160, "presentation term")?;
        }
        lines(&self.notes, 4, 160, "presentation note")
    }

    pub fn content_hash(&self) -> Result<String> {
        self.validate()?;
        Ok(files::hash(&files::json(&(1_u32, self), 16 * 1024)?))
    }

    pub(crate) fn apply_to_sample(&self, invoice: &mut Invoice) -> Result<()> {
        self.validate()?;
        if let Some(name) = &self.customer_name {
            invoice.customer.name.clone_from(name);
        }
        if let Some(address) = &self.customer_address {
            invoice.customer.address.clone_from(address);
        }
        if let Some(contact) = &self.customer_contact {
            invoice.customer.phone.clone_from(contact);
        }
        if let Some(show) = self.show_mrp {
            invoice.show_mrp = show;
        }
        for note in &self.notes {
            invoice.note.push_str(" Presentation note: ");
            invoice.note.push_str(note);
        }
        // Mandatory sample labels / completion-time payment caveats survive.
        Ok(())
    }
}
