//! Optional supplier contact validation. Draft input is deliberately not validated.
//! GSTIN validation checks the requested format, not checksum/registration status.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContactField {
    Phone,
    Gstin,
    Email,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContactError {
    pub field: ContactField,
}

impl fmt::Display for ContactError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self.field {
            ContactField::Phone => "Phone is optional; if entered, use exactly 10 digits starting with 6, 7, 8 or 9",
            ContactField::Gstin => "GSTIN is optional; if entered, use the 15-character format, for example 27ABCDE1234F1Z5",
            ContactField::Email => "Email is optional; if entered, use an address such as name@example.com",
        })
    }
}
impl std::error::Error for ContactError {}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SupplierContacts {
    pub phone: Option<String>,
    pub gstin: Option<String>,
    pub email: Option<String>,
}

pub fn validate_contacts(
    phone: &str,
    gstin: &str,
    email: &str,
) -> Result<SupplierContacts, ContactError> {
    let phone = phone.trim();
    if !phone.is_empty()
        && !(phone.len() == 10
            && matches!(phone.as_bytes()[0], b'6'..=b'9')
            && phone.bytes().all(|ch| ch.is_ascii_digit()))
    {
        return Err(ContactError {
            field: ContactField::Phone,
        });
    }
    let gstin = gstin.trim().to_ascii_uppercase();
    if !gstin.is_empty() && !gstin_format(&gstin) {
        return Err(ContactError {
            field: ContactField::Gstin,
        });
    }
    let email = email.trim();
    if !email.is_empty() && !email_format(email) {
        return Err(ContactError {
            field: ContactField::Email,
        });
    }
    Ok(SupplierContacts {
        phone: optional(phone),
        gstin: optional(&gstin),
        email: optional(email),
    })
}

fn optional(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_owned())
}

fn gstin_format(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 15
        && bytes[..2].iter().all(u8::is_ascii_digit)
        && bytes[2..7].iter().all(u8::is_ascii_uppercase)
        && bytes[7..11].iter().all(u8::is_ascii_digit)
        && bytes[11].is_ascii_uppercase()
        && matches!(bytes[12],b'1'..=b'9'|b'A'..=b'Z')
        && bytes[13] == b'Z'
        && bytes[14].is_ascii_alphanumeric()
}

fn email_format(value: &str) -> bool {
    if value.len() > 254 || !value.is_ascii() {
        return false;
    }
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    if local.is_empty()
        || local.len() > 64
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
        || !local
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b".!#$%&'*+-/=?^_`{|}~".contains(&ch))
    {
        return false;
    }
    let labels = domain.split('.').collect::<Vec<_>>();
    labels.len() >= 2
        && labels.iter().all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == b'-')
        })
        && labels
            .last()
            .is_some_and(|label| label.bytes().any(|ch| ch.is_ascii_alphabetic()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn all_contact_fields_are_optional() {
        assert_eq!(
            validate_contacts("  ", "", "\t").unwrap(),
            SupplierContacts {
                phone: None,
                gstin: None,
                email: None
            }
        );
    }
    #[test]
    fn gstin_matches_each_segment_of_requested_pattern() {
        for value in ["27ABCDE1234F1Z5", "29ABCDE1234FAZZ", "00AAAAA0000A9Z0"] {
            assert!(validate_contacts("", value, "").is_ok(), "{value}");
        }
        for value in [
            "7ABCDE1234F1Z5",
            "27ABC1E1234F1Z5",
            "27ABCDE123AF1Z5",
            "27ABCDE1234F0Z5",
            "27ABCDE1234F1X5",
            "27ABCDE1234F1Z_",
            "27ABCDE1234F1Z55",
            "２7ABCDE1234F1Z5",
        ] {
            assert!(validate_contacts("", value, "").is_err(), "{value}");
        }
        assert_eq!(
            validate_contacts("", " 27abcde1234f1z5 ", "")
                .unwrap()
                .gstin
                .as_deref(),
            Some("27ABCDE1234F1Z5")
        );
    }
    #[test]
    fn phone_is_exactly_ten_ascii_digits_starting_six_through_nine() {
        for value in ["6123456789", "7123456789", "8123456789", "9123456789"] {
            assert!(validate_contacts(value, "", "").is_ok());
        }
        for value in [
            "5123456789",
            "12345",
            "98765432100",
            "+919876543210",
            "98765 43210",
            "987654321x",
            "९876543210",
        ] {
            assert!(validate_contacts(value, "", "").is_err(), "{value}");
        }
    }
    #[test]
    fn email_accepts_common_forms_and_rejects_broken_addresses() {
        for value in [
            "person@example.com",
            "person+books@shop.example.co.in",
            "first.last@a-b.example",
            " sales@example.test ",
        ] {
            assert!(validate_contacts("", "", value).is_ok(), "{value}");
        }
        for value in [
            "a",
            "a@",
            "@example.com",
            "a@@example.com",
            "a b@example.com",
            "a..b@example.com",
            ".a@example.com",
            "a@-bad.com",
            "a@bad-.com",
            "a@example..com",
            "a@example",
            "a@example.123",
            "a@example.com\nBcc:bad@example.com",
        ] {
            assert!(validate_contacts("", "", value).is_err(), "{value}");
        }
    }
}
