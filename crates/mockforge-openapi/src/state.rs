//! The state a spec's mock remembers between requests: what an answer makes
//! it remember, what an answer asks of it, and what an answer says with it.
//!
//! A spec declares the state it starts with, at its root:
//!
//! ```json
//! "x-mockforge-state": { "verify_signatures": false }
//! ```
//!
//! Every route made from a loaded spec has the same store, found again by
//! the identity of the spec, and the store lives as long as the spec does:
//! a mock that takes a spec again starts over. An answer's `then` may
//! `remember`, each name to what the request carried or to a value written as
//! it is; an answer's `when` may ask `state`, each name to the text its value
//! is, or one of several; and the body or a header of an answer may say
//! `{{state.<name>}}`, or `json:{{state.<name>}}` for the value as JSON. A
//! spec that declares no state has no store: nothing is remembered, no `when`
//! that asks the state is met, and `{{state.*}}` is left as it is written.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};

use serde_json::Value;

use crate::spec::OpenApiSpec;

/// The extension the root of a spec carries the state it starts with under.
pub const EXTENSION: &str = "x-mockforge-state";

/// The state, a name to its value.
pub type State = BTreeMap<String, Value>;

/// The store of one loaded spec.
static STORES: Mutex<Vec<(usize, Weak<Mutex<State>>)>> = Mutex::new(Vec::new());

/// The state the root of a spec declares, or `None` when it declares none
/// or what it declares is not an object.
pub fn declared(document: Option<&Value>) -> Option<State> {
    let held = document?.get(EXTENSION)?.as_object()?;
    Some(held.iter().map(|(name, value)| (name.clone(), value.clone())).collect())
}

/// The store every route of this spec shares, made from the state the spec
/// declares; `None` when it declares none.
///
/// The store is found by the address of the spec, which is one allocation
/// for every route made from it. A store is kept only while a route holds
/// it: when the last spec of that address is gone, its entry goes with the
/// next lookup, and a spec allocated at the address since gets its own.
pub(crate) fn store_of(spec: &Arc<OpenApiSpec>) -> Option<Arc<Mutex<State>>> {
    let initial = declared(spec.raw_document.as_ref())?;
    let at = Arc::as_ptr(spec) as usize;
    let mut stores = STORES.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    stores.retain(|(_, store)| store.strong_count() > 0);
    if let Some(store) = stores
        .iter()
        .find(|(kept, _)| *kept == at)
        .and_then(|(_, store)| store.upgrade())
    {
        return Some(store);
    }
    let store = Arc::new(Mutex::new(initial));
    stores.push((at, Arc::downgrade(&store)));
    Some(store)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec_with(document: Value) -> Arc<OpenApiSpec> {
        let mut spec = OpenApiSpec::from_json(serde_json::json!({
            "openapi": "3.0.3", "info": { "title": "State", "version": "1" }, "paths": {}
        }))
        .unwrap();
        spec.raw_document = Some(document);
        Arc::new(spec)
    }

    #[test]
    fn the_state_a_spec_declares_is_read_from_its_root() {
        let document = serde_json::json!({
            "openapi": "3.0.3",
            "x-mockforge-state": { "verify_signatures": false, "visits": 0, "name": "Ada" }
        });
        let state = declared(Some(&document)).unwrap();
        assert_eq!(
            state,
            BTreeMap::from([
                ("verify_signatures".to_string(), Value::Bool(false)),
                ("visits".to_string(), serde_json::json!(0)),
                ("name".to_string(), Value::String("Ada".to_string())),
            ])
        );
        assert_eq!(declared(None), None);
        let bare = serde_json::json!({ "openapi": "3.0.3" });
        assert_eq!(declared(Some(&bare)), None);
        let not_an_object = serde_json::json!({ "x-mockforge-state": [1, 2] });
        assert_eq!(declared(Some(&not_an_object)), None);
    }

    #[test]
    fn every_route_of_a_spec_has_the_same_store_and_no_other_spec_has_it() {
        let spec = spec_with(serde_json::json!({ "x-mockforge-state": { "visits": 0 } }));
        let first = store_of(&spec).unwrap();
        let again = store_of(&spec).unwrap();
        assert!(Arc::ptr_eq(&first, &again), "one store for one spec");
        first.lock().unwrap().insert("visits".to_string(), serde_json::json!(3));
        assert_eq!(
            again.lock().unwrap().get("visits"),
            Some(&serde_json::json!(3)),
            "what one route remembered, another sees"
        );

        // Another spec, another store, started as it declares.
        let other = spec_with(serde_json::json!({ "x-mockforge-state": { "visits": 7 } }));
        let theirs = store_of(&other).unwrap();
        assert!(!Arc::ptr_eq(&first, &theirs));
        assert_eq!(theirs.lock().unwrap().get("visits"), Some(&serde_json::json!(7)));

        // A spec that declares no state has no store.
        assert!(store_of(&spec_with(serde_json::json!({ "openapi": "3.0.3" }))).is_none());
    }

    #[test]
    fn a_store_goes_with_its_spec() {
        let at = {
            let spec = spec_with(serde_json::json!({ "x-mockforge-state": { "visits": 1 } }));
            let store = store_of(&spec).unwrap();
            let at = Arc::as_ptr(&spec) as usize;
            assert!(STORES.lock().unwrap().iter().any(|(kept, _)| *kept == at));
            store.lock().unwrap().insert("visits".to_string(), serde_json::json!(9));
            at
        };
        // The spec is gone, and no route holds its store: the entry goes.
        let next = spec_with(serde_json::json!({ "x-mockforge-state": { "visits": 2 } }));
        let store = store_of(&next).unwrap();
        let stores = STORES.lock().unwrap();
        assert!(
            !(stores.iter().any(|(kept, weak)| *kept == at && weak.strong_count() == 0)),
            "the entry of a store nobody holds is not kept"
        );
        assert_eq!(store.lock().unwrap().get("visits"), Some(&serde_json::json!(2)));
    }
}
