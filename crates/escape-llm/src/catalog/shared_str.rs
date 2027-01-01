//! Interned catalog strings.
//!
//! Capability modalities, variant ids, provider ids, and families repeat across
//! thousands of models. Sharing one allocation per distinct value keeps the
//! idle catalog inside the process memory budget.

use std::borrow::Borrow;
use std::collections::HashSet;
use std::fmt;
use std::ops::Deref;
use std::sync::{Arc, LazyLock, Mutex};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Shared UTF-8 catalog token.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct SharedStr(Arc<str>);

static INTERN: LazyLock<Mutex<HashSet<Arc<str>>>> = LazyLock::new(|| Mutex::new(HashSet::new()));

impl SharedStr {
    /// Borrow the shared text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Return the shared allocation for `value`, creating it on first use.
    #[must_use]
    pub fn intern(value: &str) -> Self {
        let mut table = INTERN.lock().expect("catalog intern table");
        if let Some(existing) = table.get(value) {
            return Self(Arc::clone(existing));
        }
        let owned: Arc<str> = Arc::from(value);
        table.insert(Arc::clone(&owned));
        Self(owned)
    }

    /// Wrap `value` without inserting it into the global intern table.
    #[must_use]
    pub fn uninterned(value: &str) -> Self {
        Self(Arc::from(value))
    }

    #[cfg(test)]
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

#[cfg(test)]
pub(crate) fn is_interned(value: &str) -> bool {
    INTERN.lock().expect("catalog intern table").contains(value)
}

/// Drop intern-table entries that no catalog value still holds.
pub(crate) fn gc() {
    let mut table = INTERN.lock().expect("catalog intern table");
    table.retain(|entry| Arc::strong_count(entry) > 1);
    table.shrink_to_fit();
}

impl Deref for SharedStr {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<str> for SharedStr {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for SharedStr {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for SharedStr {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Default for SharedStr {
    fn default() -> Self {
        Self::intern("")
    }
}

impl From<&str> for SharedStr {
    fn from(value: &str) -> Self {
        Self::intern(value)
    }
}

impl From<String> for SharedStr {
    fn from(value: String) -> Self {
        Self::intern(&value)
    }
}

impl From<SharedStr> for String {
    fn from(value: SharedStr) -> Self {
        value.as_str().to_owned()
    }
}

impl PartialEq<SharedStr> for String {
    fn eq(&self, other: &SharedStr) -> bool {
        self == other.as_str()
    }
}

impl PartialOrd for SharedStr {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for SharedStr {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.cmp(&other.0)
    }
}

impl PartialEq<str> for SharedStr {
    fn eq(&self, other: &str) -> bool {
        &*self.0 == other
    }
}

impl PartialEq<&str> for SharedStr {
    fn eq(&self, other: &&str) -> bool {
        &*self.0 == *other
    }
}

impl PartialEq<String> for SharedStr {
    fn eq(&self, other: &String) -> bool {
        &*self.0 == other
    }
}

impl Serialize for SharedStr {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for SharedStr {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(Self::intern(&value))
    }
}

/// Intern every string in `values`.
#[must_use]
pub fn intern_all<I, S>(values: I) -> Vec<SharedStr>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    values
        .into_iter()
        .map(|value| SharedStr::intern(value.as_ref()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{SharedStr, gc, is_interned};

    #[test]
    fn gc_drops_interned_strings_with_no_remaining_holders() {
        let held = SharedStr::intern("held-catalog-token");
        {
            let _gone = SharedStr::intern("transient-catalog-token");
        }
        gc();
        let again = SharedStr::intern("held-catalog-token");
        assert_eq!(held.as_str(), again.as_str());
        assert!(std::sync::Arc::ptr_eq(&held.0, &again.0));
        let revived = SharedStr::intern("transient-catalog-token");
        assert_eq!(revived.as_str(), "transient-catalog-token");
    }

    #[test]
    fn uninterned_does_not_insert_into_intern_table() {
        let token = "uninterned-catalog-token-unique";
        let first = SharedStr::uninterned(token);
        let second = SharedStr::uninterned(token);
        assert_eq!(first.as_str(), token);
        assert_eq!(second.as_str(), token);
        assert!(!std::sync::Arc::ptr_eq(&first.0, &second.0));
        assert!(!is_interned(token));
    }
}
