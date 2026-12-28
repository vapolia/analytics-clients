use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv6Addr};
use std::time::Duration;

use crate::props::{Props, Value};

// Limits mirrored from the collector's EventSanitizer, which applies them again on arrival.

/// Events one request may carry.
pub const MAX_EVENTS_PER_BATCH: usize = 100;
/// Properties one event may carry.
pub const MAX_PROPS_PER_EVENT: usize = 12;
/// Keys a batch context may carry.
pub const MAX_CONTEXT_KEYS: usize = 12;
/// Characters an event name, a key or a string value may hold, counted in UTF-16 units as the collector does.
pub const MAX_VALUE_LENGTH: usize = 64;
/// How far back the collector accepts a timestamp.
pub const MAX_EVENT_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// Trims, cuts at the maximum length and strips control characters. Blank is `None`.
pub(crate) fn text(value: &str) -> Option<String> {
    let mut length = 0;
    let cleaned: String = value
        .trim()
        .chars()
        .take_while(|c| {
            length += c.len_utf16();
            length <= MAX_VALUE_LENGTH
        })
        .filter(|c| !c.is_control())
        .collect();

    let cleaned = cleaned.trim();
    (!cleaned.is_empty()).then(|| cleaned.to_owned())
}

/// Serves both an event's props and a batch context. Keys are cleaned like the values.
pub(crate) fn scalars(props: Props, max_keys: usize) -> BTreeMap<String, Value> {
    let mut kept = BTreeMap::new();
    for (key, value) in props.0 {
        if kept.len() == max_keys {
            break;
        }

        let value = match value {
            Value::Text(value) => text(&value).map(Value::Text),
            Value::Number(value) => value.is_finite().then_some(Value::Number(value)),
            Value::Bool(value) => Some(Value::Bool(value)),
        };
        if let (Some(key), Some(value)) = (text(&key), value) {
            kept.insert(key, value);
        }
    }
    kept
}

/// Accepts exactly two ASCII letters, or nothing: truncating would turn "GERMANY" into "GE", which is Georgia.
pub(crate) fn country(value: &str) -> Option<String> {
    let trimmed = value.trim();
    (trimmed.len() == 2 && trimmed.bytes().all(|b| b.is_ascii_alphabetic())).then(|| trimmed.to_ascii_uppercase())
}

/// Accepts the canonical UUID form only, and refuses the nil UUID.
pub(crate) fn install_id(value: &str) -> Option<String> {
    let id = value.trim().to_ascii_lowercase();
    let is_canonical = id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        });
    let is_nil = id.bytes().all(|b| matches!(b, b'0' | b'-'));
    (is_canonical && !is_nil).then_some(id)
}

/// Keeps an offset within the real range, UTC−12:00 to UTC+14:00.
pub(crate) fn time_zone(minutes: i32) -> Option<i32> {
    (-12 * 60..=14 * 60).contains(&minutes).then_some(minutes)
}

/// Returns one IPv4 or IPv6 address. An IPv4-mapped IPv6 address becomes its IPv4 form, and an IPv6 zone is removed.
pub(crate) fn client_address(value: &str) -> Option<IpAddr> {
    let trimmed = value.trim();
    let address = match trimmed.split_once('%') {
        Some((address, zone)) if !zone.is_empty() => IpAddr::V6(address.parse::<Ipv6Addr>().ok()?),
        _ => trimmed.parse().ok()?,
    };
    Some(address.to_canonical())
}
