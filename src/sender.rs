use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};

/// A sender whose mail is fetched: a domain, which also matches its subdomains, or one address.
///
/// Parse what users type with [`Sender::parse`], in your form's validation too. It accepts only
/// ASCII letters, digits and `. - _ + @`, with an internationalized domain as punycode
/// (`xn--...`), so nothing a user types can change an IMAP command.
///
/// It serializes as its string, such as `"westfield.sch.uk"`, so a `db::Json<Vec<Sender>>` column
/// holds a list of strings, and deserializing parses each one again.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Sender {
    /// `westfield.sch.uk`: mail from it or any of its subdomains, such as `mail.westfield.sch.uk`.
    Domain(String),
    /// `coach@club.org`: mail from this address only.
    Address(String),
}

impl Sender {
    /// `westfield.sch.uk` or `coach@club.org`, lowercased. `None` for anything else, such as a
    /// display name, a domain without a dot, or a character outside the set.
    pub fn parse(input: &str) -> Option<Self> {
        let input = input.trim().to_ascii_lowercase();
        let allowed = |byte: u8| byte.is_ascii_alphanumeric() || b".-_+@".contains(&byte);
        if input.len() > 254 || !input.bytes().all(allowed) {
            return None;
        }

        match input.split_once('@') {
            None => is_domain(&input).then_some(Self::Domain(input)),
            Some((local, domain)) => {
                (!local.is_empty() && is_domain(domain)).then_some(Self::Address(input))
            }
        }
    }

    /// Whether mail from `address`, the bare address in a `From` header such as
    /// `head@westfield.sch.uk`, is from this sender, whatever its case. A look-alike such as
    /// `evil-westfield.sch.uk` or `westfield.sch.uk.example` doesn't match.
    pub fn matches(&self, address: &str) -> bool {
        match self {
            Self::Address(sender) => address.eq_ignore_ascii_case(sender),
            Self::Domain(sender) => address.rsplit_once('@').is_some_and(|(_, domain)| {
                let domain = domain.to_ascii_lowercase();
                domain == *sender
                    || domain
                        .strip_suffix(sender.as_str())
                        .is_some_and(|subdomain| subdomain.ends_with('.'))
            }),
        }
    }
}

impl fmt::Display for Sender {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Domain(sender) | Self::Address(sender) => f.write_str(sender),
        }
    }
}

impl Serialize for Sender {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Sender {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let input = String::deserialize(deserializer)?;
        Self::parse(&input)
            .ok_or_else(|| de::Error::custom("a sender is a domain or an email address"))
    }
}

/// Mail services anyone can sign up to, where a domain sender would match everyone with an
/// address there: `docs/api.md` lists them.
#[cfg(feature = "public-suffix")]
const SHARED_DOMAINS: &[&str] = &[
    "126.com",
    "163.com",
    "aim.com",
    "aol.com",
    "att.net",
    "btinternet.com",
    "comcast.net",
    "email.com",
    "fastmail.com",
    "fastmail.fm",
    "free.fr",
    "gmail.com",
    "gmx.com",
    "gmx.de",
    "gmx.net",
    "googlemail.com",
    "hey.com",
    "icloud.com",
    "mac.com",
    "mail.com",
    "mail.ru",
    "me.com",
    "msn.com",
    "naver.com",
    "orange.fr",
    "pm.me",
    "proton.me",
    "protonmail.ch",
    "protonmail.com",
    "qq.com",
    "rocketmail.com",
    "sky.com",
    "t-online.de",
    "tuta.io",
    "tutanota.com",
    "verizon.net",
    "virginmedia.com",
    "web.de",
    "ymail.com",
    "zoho.com",
];

/// Shared services on many countries' domains, such as `yahoo.co.uk` and `hotmail.fr`.
#[cfg(feature = "public-suffix")]
const SHARED_BRANDS: &[&str] = &["hotmail", "live", "outlook", "yahoo", "yandex"];

#[cfg(feature = "public-suffix")]
impl Sender {
    /// As [`parse`](Self::parse), and also `None` for a domain that would match people who don't
    /// know each other: a public suffix from Mozilla's Public Suffix List, such as `co.uk`, or a
    /// shared mail service, such as `gmail.com` or `yahoo.co.uk`, and their subdomains. An
    /// address on one, such as `coach@gmail.com`, is still a sender.
    ///
    /// The list has `*.sch.uk`, since English schools are `name.county.sch.uk`, so
    /// `westfield.sch.uk` is refused and `westfield.surrey.sch.uk` isn't. It needs the
    /// `public-suffix` feature.
    pub fn parse_strict(input: &str) -> Option<Self> {
        let sender = Self::parse(input)?;
        let Self::Domain(domain) = &sender else {
            return Some(sender);
        };
        // `None` when the domain is itself a public suffix.
        let registrable = psl::domain_str(domain)?;
        let name = registrable.split('.').next().unwrap_or_default();
        let shared = SHARED_DOMAINS.contains(&registrable) || SHARED_BRANDS.contains(&name);
        (!shared).then_some(sender)
    }
}

/// Two or more labels of letters, digits and hyphens. One label, such as `com`, would match a
/// whole top-level domain.
fn is_domain(domain: &str) -> bool {
    domain.contains('.')
        && domain.split('.').all(|label| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

#[cfg(test)]
mod tests {
    use super::Sender;

    #[test]
    fn parses_domains_and_addresses_lowercased() {
        assert_eq!(
            Sender::parse(" Westfield.Sch.UK "),
            Some(Sender::Domain("westfield.sch.uk".into()))
        );
        assert_eq!(
            Sender::parse("Coach+news@club.org"),
            Some(Sender::Address("coach+news@club.org".into()))
        );
        assert_eq!(
            Sender::parse("xn--bcher-kva.example"),
            Some(Sender::Domain("xn--bcher-kva.example".into()))
        );
    }

    #[test]
    fn refuses_what_could_change_a_command_or_match_too_much() {
        for input in [
            "",
            "com",
            "westfield..sch.uk",
            ".westfield.sch.uk",
            "@club.org",
            "coach@",
            "coach@club",
            "a@b@club.org",
            "\"Westfield\" <head@westfield.sch.uk>",
            "west\"field.sch.uk",
            "westfield.sch.uk\r\nA1 DELETE INBOX",
            "bücher.example",
            "west_field.sch.uk",
        ] {
            assert_eq!(Sender::parse(input), None, "{input:?}");
        }
        assert_eq!(Sender::parse(&format!("{}.uk", "a".repeat(260))), None);
    }

    #[test]
    fn a_domain_matches_itself_and_its_subdomains() {
        let sender = Sender::parse("westfield.sch.uk").unwrap();

        assert!(sender.matches("head@westfield.sch.uk"));
        assert!(sender.matches("Head@WESTFIELD.sch.uk"));
        assert!(sender.matches("office@mail.westfield.sch.uk"));
    }

    #[test]
    fn a_domain_doesnt_match_look_alikes_or_display_names() {
        let sender = Sender::parse("westfield.sch.uk").unwrap();

        for address in [
            "evil@evil-westfield.sch.uk",
            "evil@westfield.sch.uk.example",
            "evil@notwestfield.sch.uk",
            "westfield.sch.uk@evil.example",
            "\"westfield.sch.uk\" <evil@evil.example>",
            "westfield.sch.uk",
            "evil@sch.uk",
        ] {
            assert!(!sender.matches(address), "{address}");
        }
    }

    #[test]
    fn serializes_as_its_string_and_parses_it_again() {
        let senders = vec![
            Sender::parse("westfield.sch.uk").unwrap(),
            Sender::parse("coach@club.org").unwrap(),
        ];

        let json = serde_json::to_string(&senders).unwrap();

        assert_eq!(json, r#"["westfield.sch.uk","coach@club.org"]"#);
        assert_eq!(serde_json::from_str::<Vec<Sender>>(&json).unwrap(), senders);
        assert!(serde_json::from_str::<Sender>(r#""west\"field.sch.uk""#).is_err());
    }

    #[cfg(feature = "public-suffix")]
    #[test]
    fn parse_strict_refuses_public_suffixes_and_shared_services() {
        for input in [
            "co.uk",
            "westfield.sch.uk",
            "gmail.com",
            "mail.gmail.com",
            "yahoo.co.uk",
            "hotmail.fr",
            "github.io",
        ] {
            assert_eq!(Sender::parse_strict(input), None, "{input}");
        }
        for input in [
            "westfield.surrey.sch.uk",
            "club.org",
            "mail.club.org",
            "coach@gmail.com",
            "head@co.uk",
        ] {
            assert_eq!(Sender::parse_strict(input), Sender::parse(input), "{input}");
            assert!(Sender::parse_strict(input).is_some(), "{input}");
        }
    }

    #[test]
    fn an_address_matches_only_itself() {
        let sender = Sender::parse("coach@club.org").unwrap();

        assert!(sender.matches("Coach@Club.org"));
        for address in [
            "coach@mail.club.org",
            "other@club.org",
            "xcoach@club.org",
            "coach@club.org.example",
            "\"coach@club.org\" <evil@evil.example>",
        ] {
            assert!(!sender.matches(address), "{address}");
        }
    }
}
