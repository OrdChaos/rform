//! Opaque keyset cursors for a `(timestamp, id)` descending sort key.
//!
//! Cursors deliberately carry only the last row's sort key. Every query still
//! applies its own authorization/status filters, so a forged cursor cannot
//! widen visibility; it can only choose a position inside the authorized set.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, Utc};

pub fn encode(created_at: DateTime<Utc>, id: &str) -> String {
    URL_SAFE_NO_PAD.encode(format!("{}|{}", created_at.to_rfc3339(), id))
}

const MAX_RAW_CURSOR_LEN: usize = 256;

pub fn decode(raw: &str) -> Option<(DateTime<Utc>, String)> {
    if raw.is_empty() || raw.len() > MAX_RAW_CURSOR_LEN {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(raw).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let (created_at, id) = text.split_once('|')?;
    let created_at = DateTime::parse_from_rfc3339(created_at)
        .ok()?
        .with_timezone(&Utc);
    if id.is_empty() || id.len() > 128 || id.chars().any(char::is_control) {
        return None;
    }
    Some((created_at, id.to_string()))
}

#[cfg(test)]
mod tests {
    use super::{decode, encode};
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use chrono::{TimeZone, Utc};

    #[test]
    fn cursor_round_trips() {
        let ts = Utc.with_ymd_and_hms(2026, 12, 10, 1, 2, 3).unwrap();
        let value = encode(ts, "row-id");
        assert_eq!(decode(&value), Some((ts, "row-id".to_string())));
    }

    #[test]
    fn malformed_cursor_is_rejected() {
        assert!(decode("not-a-cursor").is_none());
        assert!(decode("").is_none());
        assert!(decode(&"a".repeat(300)).is_none());
        let with_nul = URL_SAFE_NO_PAD.encode("2026-12-10T01:02:03Z|row\0id");
        assert!(decode(&with_nul).is_none());
        let with_newline = URL_SAFE_NO_PAD.encode("2026-12-10T01:02:03Z|row\nid");
        assert!(decode(&with_newline).is_none());
    }
}
