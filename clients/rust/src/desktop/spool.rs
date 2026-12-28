use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{Value as Json, json};

use super::identity::{lock_file, read_file, with_suffix, write_file};
use crate::clean::{self, MAX_CONTEXT_KEYS, MAX_PROPS_PER_EVENT};
use crate::props::{Props, Value};
use crate::wire::{BatchKey, Event, encode_scalars};

pub(super) type Item = (BatchKey, Event);
pub(super) type Buffers = BTreeMap<BatchKey, Vec<Event>>;

const VERSION: u64 = 1;

/// Processes of the same app that can each have a spool at the same time.
const MAX_PROCESSES: usize = 8;

/// The events that could not be sent, on disk.
///
/// Each running process owns one file and holds a lock on it. The system releases the lock when the process ends, and the next process to
/// start takes over the files nobody holds. No file is ever shared.
pub(super) struct Spool {
    path: PathBuf,
    capacity: usize,
    /// The file this process owns, and its lock.
    own: Option<(PathBuf, File)>,
    is_empty: bool,
}

impl Spool {
    pub fn new(path: PathBuf, capacity: usize) -> Self {
        Self { path, capacity, own: None, is_empty: true }
    }

    /// Takes over what the processes that ended left. It creates no file when there is none.
    pub fn load(&mut self) -> Vec<Item> {
        if self.capacity == 0 || !self.files().any(|file| file.exists()) {
            return Vec::new();
        }

        let mut items = Vec::new();
        for file in self.files().collect::<Vec<_>>() {
            if self.own.is_some() && !file.exists() {
                continue;
            }
            let Ok(Some(lock)) = lock_file(&with_suffix(&file, ".lock")) else { continue };
            items.extend(read_file(&file).ok().flatten().and_then(|text| parse(&text)).unwrap_or_default());
            // Deleted before it is written again under another name: a crash loses events rather than sending them twice.
            let _ = fs::remove_file(&file);
            if self.own.is_none() {
                self.own = Some((file, lock));
            }
        }

        items.sort_by_key(|(_, event)| event.ts);
        items.truncate(self.capacity);
        let mut buffers = Buffers::new();
        for (key, event) in items {
            buffers.entry(key).or_default().push(event);
        }
        self.save(&buffers);
        buffers.into_iter().flat_map(|(key, events)| events.into_iter().map(move |event| (key.clone(), event))).collect()
    }

    /// Replaces the file. Beyond the capacity, the oldest events are kept. Returns how many events were left out.
    pub fn save(&mut self, buffers: &Buffers) -> usize {
        let count: usize = buffers.values().map(Vec::len).sum();
        if count == 0 {
            if let (false, Some((file, _))) = (self.is_empty, &self.own) {
                let _ = fs::remove_file(file);
            }
            self.is_empty = true;
            return 0;
        }
        if self.capacity == 0 {
            return count;
        }

        if self.own.is_none() {
            self.own = self.files().find_map(|file| {
                let lock = lock_file(&with_suffix(&file, ".lock")).ok().flatten()?;
                // A file left by a process that ended after this one started is not ours to replace.
                (!file.exists()).then_some((file, lock))
            });
        }
        let Some((file, _)) = &self.own else { return count };

        let mut items: Vec<_> = buffers.iter().flat_map(|(key, events)| events.iter().map(move |event| (key, event))).collect();
        items.sort_by_key(|(_, event)| event.ts);
        items.truncate(self.capacity);
        let text = json!({ "version": VERSION, "items": items.iter().map(|(key, event)| to_json(key, event)).collect::<Vec<_>>() });

        if write_file(file, &text.to_string()).is_err() {
            // The previous content may hold events that have left since.
            let _ = fs::remove_file(file);
            return count;
        }
        self.is_empty = false;
        count - items.len()
    }

    /// Deletes every file, those of the other processes included: a refusal applies to all of them.
    pub fn clear(&mut self) {
        for file in self.files() {
            let _ = fs::remove_file(file);
        }
        self.is_empty = true;
    }

    fn files(&self) -> impl Iterator<Item = PathBuf> + use<> {
        let path = self.path.clone();
        (0..MAX_PROCESSES).map(move |i| if i == 0 { path.clone() } else { with_suffix(Path::new(&path), &format!(".{i}")) })
    }
}

fn to_json(key: &BatchKey, event: &Event) -> Json {
    let props: serde_json::Map<_, _> = event
        .props
        .iter()
        .map(|(key, value)| {
            let value = match value {
                Value::Text(value) => json!(value),
                Value::Number(value) => json!(value),
                Value::Bool(value) => json!(value),
            };
            (key.clone(), value)
        })
        .collect();
    json!({
        "installId": key.install_id,
        "country": key.country,
        "context": key.context,
        "name": event.name,
        "ts": event.ts.duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64,
        "tz": event.tz,
        "props": props,
    })
}

/// `None` for a file of another version or that is not one. An item that is not usable is left out.
fn parse(text: &str) -> Option<Vec<Item>> {
    let file: Json = serde_json::from_str(text).ok()?;
    if file["version"] != VERSION {
        return None;
    }
    Some(file["items"].as_array()?.iter().filter_map(from_json).collect())
}

/// Cleans everything again: what is read from a file is no more trusted than what an app passes.
fn from_json(item: &Json) -> Option<Item> {
    let context: Json = serde_json::from_str(item["context"].as_str()?).ok()?;
    let key = BatchKey {
        install_id: Some(clean::install_id(item["installId"].as_str()?)?),
        country: item["country"].as_str().and_then(clean::country),
        context: encode_scalars(&clean::scalars(to_props(&context), MAX_CONTEXT_KEYS)),
        client_address: None,
    };
    let event = Event {
        name: clean::text(item["name"].as_str()?)?,
        ts: UNIX_EPOCH.checked_add(Duration::from_millis(item["ts"].as_u64()?))?,
        tz: item["tz"].as_i64().and_then(|tz| i32::try_from(tz).ok()).and_then(clean::time_zone),
        props: clean::scalars(to_props(&item["props"]), MAX_PROPS_PER_EVENT),
    };
    Some((key, event))
}

fn to_props(json: &Json) -> Props {
    let scalars = json.as_object().into_iter().flatten().filter_map(|(key, value)| {
        let value = match value {
            Json::String(value) => Value::Text(value.clone()),
            Json::Number(value) => Value::Number(value.as_f64()?),
            Json::Bool(value) => Value::Bool(*value),
            _ => return None,
        };
        Some((key.clone(), value))
    });
    scalars.collect()
}
