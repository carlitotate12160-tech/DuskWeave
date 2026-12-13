//! Generic capability registry (knows no concrete adapters; composition lives in `adapters`).
use super::CapabilityAdapter;
use crate::{Fail, Res};
use std::collections::BTreeMap;

#[derive(Default)]
pub struct CapabilityRegistry {
    adapters: BTreeMap<&'static str, Box<dyn CapabilityAdapter>>,
}

impl CapabilityRegistry {
    pub fn new() -> Self {
        Self {
            adapters: BTreeMap::new(),
        }
    }

    pub fn register(&mut self, adapter: Box<dyn CapabilityAdapter>) -> Res<()> {
        let id = adapter.capability_id();
        if id.is_empty() {
            return Err(Fail::Input("invalid_capability_id"));
        }
        if self.adapters.contains_key(id) {
            return Err(Fail::Conflict("duplicate_capability"));
        }
        self.adapters.insert(id, adapter);
        Ok(())
    }

    pub fn get(&self, capability_id: &str) -> Option<&dyn CapabilityAdapter> {
        self.adapters.get(capability_id).map(AsRef::as_ref)
    }
}
