//! JSON merge patches (RFC 7386) for the details that `Change::State` and
//! `Change::TimelineState` carry from [`MERGE_PATCH_VERSION`].
//!
//! A host sends only what changed since the detail it sent before. A key whose
//! value is null and a missing key mean the same thing, so a receiver that merges
//! each patch into the detail it holds reads the same values as the host.
use serde_json::{Map, Value};

/// From this version `Change::State` and `Change::TimelineState` carry a merge
/// patch of the detail sent before, not the whole detail.
pub const MERGE_PATCH_VERSION: u32 = 12;

/// The merge patch that turns `old` into `new`, or `None` when they are equal.
/// Objects are compared key by key, at any depth; any other value that differs is
/// sent whole. A key that is gone, or now null, is sent as null.
pub fn diff(old: &Value, new: &Value) -> Option<Value> {
    let (Value::Object(old_map), Value::Object(new_map)) = (old, new) else {
        return (old != new).then(|| new.clone());
    };
    let mut patch = Map::new();
    for (key, value) in new_map {
        match old_map.get(key) {
            None if value.is_null() => {}
            None => {
                patch.insert(key.clone(), value.clone());
            }
            Some(before) => {
                if let Some(change) = diff_member(before, value) {
                    patch.insert(key.clone(), change);
                }
            }
        }
    }
    for (key, before) in old_map {
        if !before.is_null() && !new_map.contains_key(key) {
            patch.insert(key.clone(), Value::Null);
        }
    }
    (!patch.is_empty()).then_some(Value::Object(patch))
}

/// A member's patch. Null clears it, so a new object is merged into nothing and
/// keeps only its non-null members, which reads the same.
fn diff_member(old: &Value, new: &Value) -> Option<Value> {
    match (old, new) {
        (Value::Object(_), Value::Object(_)) => diff(old, new),
        _ if old == new => None,
        _ => Some(new.clone()),
    }
}

/// Apply a merge patch to `target`.
pub fn merge(target: &mut Value, patch: Value) {
    let Value::Object(patch) = patch else {
        *target = patch;
        return;
    };
    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    let Value::Object(map) = target else {
        unreachable!()
    };
    for (key, value) in patch {
        if value.is_null() {
            map.remove(&key);
        } else {
            merge(map.entry(key).or_insert(Value::Null), value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// `value` without null members, at any depth: what a receiver holds.
    fn without_nulls(value: &Value) -> Value {
        match value {
            Value::Object(map) => Value::Object(
                map.iter()
                    .filter(|(_, v)| !v.is_null())
                    .map(|(k, v)| (k.clone(), without_nulls(v)))
                    .collect(),
            ),
            other => other.clone(),
        }
    }

    #[test]
    fn a_patch_carries_only_the_changed_members_and_merges_back_to_the_detail() {
        let old = json!({"usage":{"input":10,"output":2},"reviews":{"order":["a"],"turns":{"a":{"plan_text":"x","items":[1]}}},"error":"gone","same":[1,2],"model":null});
        let new = json!({"usage":{"input":12,"output":2},"reviews":{"order":["a","b"],"turns":{"a":{"plan_text":"x","items":[1]},"b":{"plan_text":"y","items":[2],"explanation":null}}},"error":null,"same":[1,2],"model":"gpt","added":{"k":null,"v":1}});
        let patch = diff(&old, &new).unwrap();
        assert_eq!(
            patch,
            json!({"usage":{"input":12},"reviews":{"order":["a","b"],"turns":{"b":{"plan_text":"y","items":[2],"explanation":null}}},"error":null,"model":"gpt","added":{"k":null,"v":1}})
        );
        let mut held = without_nulls(&old);
        merge(&mut held, patch);
        assert_eq!(held, without_nulls(&new));
        assert_eq!(diff(&new, &new), None);
        // A whole detail merged over any earlier one reads as that detail.
        let mut held = without_nulls(&old);
        merge(&mut held, new.clone());
        assert_eq!(held, without_nulls(&new));
    }

    #[test]
    fn a_member_that_stops_being_an_object_is_replaced() {
        let old = json!({"a":{"b":1},"c":[1],"d":null});
        let new = json!({"a":3,"c":{"x":1},"d":{"y":null}});
        let patch = diff(&old, &new).unwrap();
        let mut held = without_nulls(&old);
        merge(&mut held, patch);
        assert_eq!(held, without_nulls(&new));
        let mut held = json!(null);
        merge(&mut held, diff(&json!(null), &new).unwrap());
        assert_eq!(held, without_nulls(&new));
    }

    #[test]
    fn dropping_a_null_member_produces_no_empty_patch() {
        assert_eq!(diff(&json!({"a": null}), &json!({})), None);
        assert_eq!(
            diff(&json!({"nested": {"a": null}}), &json!({"nested": {}})),
            None
        );
    }
}
