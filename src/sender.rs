use std::fmt;

/// A sender whose mail is fetched: a domain, which also matches its subdomains, or one address.
///
/// Parse what users type with [`Sender::parse`], in your form's validation too. It accepts only
/// ASCII letters, digits and `. - _ + @`, with an internationalized domain as punycode
/// (`xn--...`), so nothing a user types can change an IMAP command.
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
