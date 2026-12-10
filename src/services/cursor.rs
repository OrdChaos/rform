//! Opaque keyset cursors for `(created_at, id)` descending lists.
//!
//! Cursors deliberately carry only the last row's sort key. Every query still
//! applies its own authorization/status filters, so a forged cursor cannot
//! widen visibility; it can only choose a position inside the authorized set.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use chrono::{DateTime, Utc};

pub fn encode(created_at: DateTime<Utc>, id: &str) -> String {
    URL_SAFE_NO_PAD.encode(format!("{}|{}", created_at.to_rfc3339(), id))
}

pub fn decode(raw: &str) -> Option<(DateTime<Utc>, String)> {
    let bytes = URL_SAFE_NO_PAD.decode(raw).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let (created_at, id) = text.split_once('|')?;
    let created_at = DateTime::parse_from_rfc3339(created_at)
        .ok()?
        .with_timezone(&Utc);
    if id.is_empty() || id.len() > 128 {
        return None;
    }
    Some((created_at, id.to_string()))
}

#[cfg(test)]
mod tests {
    use super::{decode, encode};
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
    }
}
