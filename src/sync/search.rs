use laravel::time::{SignedDuration, Timestamp};

use crate::Sender;

/// The senders in one search. Each but the last adds an `OR`, which nests the search a level
/// deeper.
const SENDERS_PER_SEARCH: usize = 20;

/// The `UID SEARCH` commands for mail from `senders`, with a UID of `from_uid` or more, received
/// on `floor`'s day or later: `UID 7:* SINCE 30-Nov-2026 OR FROM "a" OR FROM "b" FROM "c"`.
///
/// `SINCE` compares dates in the server's time zone, so it starts a day early, and the exact
/// time is checked against `INTERNALDATE` afterwards. `Sender::parse`'s character set has no
/// quote, backslash or line break, so each sender goes between quotes as it is.
pub(super) fn searches(senders: &[Sender], from_uid: u32, floor: Timestamp) -> Vec<String> {
    let since = day_before(floor).strftime("%-d-%b-%Y");
    senders
        .chunks(SENDERS_PER_SEARCH)
        .map(|group| {
            let mut search = format!("UID SEARCH UID {from_uid}:* SINCE {since}");
            for (i, sender) in group.iter().enumerate() {
                let or = if i + 1 < group.len() { " OR" } else { "" };
                search.push_str(&format!("{or} FROM \"{sender}\""));
            }
            search
        })
        .collect()
}

pub(super) fn day_before(time: Timestamp) -> Timestamp {
    time.checked_sub(SignedDuration::from_hours(24))
        .unwrap_or(Timestamp::MIN)
}

#[cfg(test)]
mod tests {
    use laravel::time::Timestamp;

    use super::searches;
    use crate::Sender;

    fn senders(names: &[&str]) -> Vec<Sender> {
        names
            .iter()
            .map(|name| Sender::parse(name).unwrap())
            .collect()
    }

    fn floor() -> Timestamp {
        "2026-12-01T08:00:00Z".parse().unwrap()
    }

    #[test]
    fn chains_the_senders_with_or_from_a_day_early() {
        assert_eq!(
            searches(&senders(&["westfield.sch.uk"]), 7, floor()),
            [r#"UID SEARCH UID 7:* SINCE 30-Nov-2026 FROM "westfield.sch.uk""#]
        );
        assert_eq!(
            searches(
                &senders(&["a.example", "coach@club.org", "c.example"]),
                7,
                floor()
            ),
            [
                r#"UID SEARCH UID 7:* SINCE 30-Nov-2026 OR FROM "a.example" OR FROM "coach@club.org" FROM "c.example""#
            ]
        );
    }

    #[test]
    fn puts_twenty_senders_in_a_search() {
        let names: Vec<String> = (0..25).map(|i| format!("s{i}.example")).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();

        let searches = searches(&senders(&names), 1, floor());

        assert_eq!(searches.len(), 2);
        assert_eq!(searches[0].matches(" OR ").count(), 19);
        assert_eq!(searches[0].matches(" FROM ").count(), 20);
        assert!(searches[0].ends_with(r#"FROM "s19.example""#));
        assert_eq!(searches[1].matches(" FROM ").count(), 5);
        assert!(searches[1].contains(r#"OR FROM "s20.example""#));
    }

    #[test]
    fn no_senders_means_no_search() {
        assert!(searches(&[], 1, floor()).is_empty());
    }
}
