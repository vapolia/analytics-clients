//! The wire shape of `POST /{source}`: `installId`, `country`, `context`, `events` and nothing else. The platform and the build come
//! from the `Authorization` token, never from the body.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::net::IpAddr;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::props::Value;

/// What one request has in common. Events with the same key travel together.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct BatchKey {
    /// `None` for a server's own events, which belong to no installation.
    pub install_id: Option<String>,
    pub country: Option<String>,
    /// The cleaned context as JSON with sorted keys, so that identical contexts compare equal.
    pub context: String,
    /// Sent as a header, one address per request.
    pub client_address: Option<IpAddr>,
}

pub(crate) struct Event {
    pub name: String,
    pub ts: SystemTime,
    pub tz: Option<i32>,
    pub props: BTreeMap<String, Value>,
}

/// Every value was cleaned when the event was tracked.
pub(crate) fn encode_batch(key: &BatchKey, events: &[Event]) -> String {
    let mut json = String::with_capacity(128 + events.len() * 128);
    json.push('{');
    if let Some(install_id) = &key.install_id {
        json.push_str("\"installId\":");
        push_string(&mut json, install_id);
        json.push(',');
    }
    if let Some(country) = &key.country {
        json.push_str("\"country\":");
        push_string(&mut json, country);
        json.push(',');
    }
    if key.context != "{}" {
        json.push_str("\"context\":");
        json.push_str(&key.context);
        json.push(',');
    }

    json.push_str("\"events\":[");
    for (i, event) in events.iter().enumerate() {
        if i > 0 {
            json.push(',');
        }
        json.push_str("{\"name\":");
        push_string(&mut json, &event.name);
        json.push_str(",\"ts\":");
        push_string(&mut json, &rfc3339(event.ts));
        if let Some(tz) = event.tz {
            let _ = write!(json, ",\"tz\":{tz}");
        }
        if !event.props.is_empty() {
            json.push_str(",\"props\":");
            json.push_str(&encode_scalars(&event.props));
        }
        json.push('}');
    }
    json.push_str("]}");
    json
}

pub(crate) fn encode_scalars(values: &BTreeMap<String, Value>) -> String {
    let mut json = String::from("{");
    for (i, (key, value)) in values.iter().enumerate() {
        if i > 0 {
            json.push(',');
        }
        push_string(&mut json, key);
        json.push(':');
        match value {
            Value::Text(value) => push_string(&mut json, value),
            Value::Bool(value) => json.push_str(if *value { "true" } else { "false" }),
            Value::Number(value) => push_number(&mut json, *value),
        }
    }
    json.push('}');
    json
}

fn push_number(json: &mut String, value: f64) {
    // Below 2^53 a whole number is exact, and is written without a fraction: 12, not 12.0.
    let _ = if value.fract() == 0.0 && value.abs() < 9_007_199_254_740_992.0 {
        write!(json, "{}", value as i64)
    } else {
        // Debug rather than Display: 1e300, not three hundred digits.
        write!(json, "{value:?}")
    };
}

fn push_string(json: &mut String, value: &str) {
    json.push('"');
    for c in value.chars() {
        match c {
            '"' => json.push_str("\\\""),
            '\\' => json.push_str("\\\\"),
            '\0'..='\x1f' => {
                let _ = write!(json, "\\u{:04x}", c as u32);
            }
            _ => json.push(c),
        }
    }
    json.push('"');
}

/// UTC with milliseconds. A clock set before 1970 reads as 1970.
pub(crate) fn rfc3339(ts: SystemTime) -> String {
    let since_epoch = ts.duration_since(UNIX_EPOCH).unwrap_or_default();
    let seconds = since_epoch.as_secs();
    let (year, month, day) = civil_from_days(seconds / 86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z",
        seconds / 3_600 % 24,
        seconds / 60 % 60,
        seconds % 60,
        since_epoch.subsec_millis()
    )
}

/// Howard Hinnant's `civil_from_days`, for days since 1970-01-01. Years start in March, which puts the leap day last.
fn civil_from_days(days: u64) -> (u64, u64, u64) {
    let days = days + 719_468;
    let era = days / 146_097;
    let day_of_era = days % 146_097;
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    (year, month, day)
}
