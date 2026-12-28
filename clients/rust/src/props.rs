use std::collections::BTreeMap;

/// A scalar: the only kind of value an event property or a batch context may hold.
///
/// Numbers are `f64`, which is how the collector reads them.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// Trimmed, stripped of control characters and cut at [`MAX_VALUE_LENGTH`](crate::MAX_VALUE_LENGTH).
    Text(String),
    /// Dropped when it is NaN or infinite.
    Number(f64),
    /// A boolean.
    Bool(bool),
}

impl From<&str> for Value {
    fn from(value: &str) -> Self {
        Self::Text(value.to_owned())
    }
}

impl From<String> for Value {
    fn from(value: String) -> Self {
        Self::Text(value)
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}

macro_rules! from_number {
    ($($number:ty),*) => {$(
        impl From<$number> for Value {
            fn from(value: $number) -> Self {
                Self::Number(value as f64)
            }
        }
    )*};
}

from_number!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize, f32, f64);

/// The properties of an event, or a batch context: scalars by name.
///
/// ```
/// use vapolia_analytics::Props;
///
/// let mixed = Props::new().with("result", "win").with("moves", 34);
/// let uniform = Props::from([("mode", "duel"), ("map", "forest")]);
/// ```
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Props(pub(crate) BTreeMap<String, Value>);

impl Props {
    /// Returns an empty set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the same set with one more value. A key already present is replaced.
    #[must_use]
    pub fn with(mut self, key: impl Into<String>, value: impl Into<Value>) -> Self {
        self.insert(key, value);
        self
    }

    /// Adds one value. A key already present is replaced.
    pub fn insert(&mut self, key: impl Into<String>, value: impl Into<Value>) {
        self.0.insert(key.into(), value.into());
    }
}

impl<K: Into<String>, V: Into<Value>> FromIterator<(K, V)> for Props {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(values: I) -> Self {
        Self(values.into_iter().map(|(key, value)| (key.into(), value.into())).collect())
    }
}

impl<K: Into<String>, V: Into<Value>, const N: usize> From<[(K, V); N]> for Props {
    fn from(values: [(K, V); N]) -> Self {
        values.into_iter().collect()
    }
}
