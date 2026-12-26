//! IANA time zones for systems that keep no zone files, Windows first of all.
//!
//! Callers look at the system zone files before they come here.

use jiff::{tz, Timestamp};

/// Whether `name` is a zone of the bundled or system database.
pub fn is_known(name: &str) -> bool {
    tz::db().get(name).is_ok()
}

/// UTC offset of `name` in seconds at one unix timestamp.
pub fn offset_at(name: &str, unix_seconds: i64) -> Option<i64> {
    let zone = tz::db().get(name).ok()?;
    let at = Timestamp::from_second(unix_seconds).ok()?;
    Some(i64::from(zone.to_offset(at).seconds()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zones_resolve_with_their_summer_and_winter_offsets() {
        assert!(is_known("America/Los_Angeles"));
        assert!(is_known("UTC"));
        assert!(!is_known("Mars/Olympus"));
        assert_eq!(offset_at("Europe/Minsk", 1_760_000_000), Some(10_800));
        assert_eq!(offset_at("Europe/Berlin", 1_752_000_000), Some(7_200));
        assert_eq!(offset_at("Europe/Berlin", 1_767_225_600), Some(3_600));
    }
}
