//! Provider keys and the frozen, per-module [`Scope`].
//!
//! A scope is the flattened set of providers visible from one module
//! (inherited from ancestors, local, and exported by children). It is built
//! once after initialisation; request-time lookups take no lock.

use std::any::{Any, TypeId, type_name};
use std::collections::HashMap;
use std::sync::Arc;

/// A typed key naming a provider a handler, factory or plugin needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Requirement {
    pub(crate) type_id: TypeId,
    pub(crate) label: &'static str,
}

impl Requirement {
    /// The requirement for provider type `T`.
    pub fn of<T: Any>() -> Self {
        Self {
            type_id: TypeId::of::<T>(),
            label: type_name::<T>(),
        }
    }

    /// Stable human label (the Rust type name) used in diagnostics.
    pub fn label(&self) -> &'static str {
        self.label
    }
}

/// The providers visible from one module, frozen after startup.
#[derive(Default)]
pub struct Scope {
    map: HashMap<TypeId, Arc<dyn Any + Send + Sync>>,
}

impl Scope {
    pub(crate) fn new(map: HashMap<TypeId, Arc<dyn Any + Send + Sync>>) -> Self {
        Self { map }
    }

    /// Returns the singleton of type `T` if it is visible from this scope.
    pub fn get<T: Any + Send + Sync>(&self) -> Option<Arc<T>> {
        let value = self.map.get(&TypeId::of::<T>())?;
        Arc::clone(value).downcast::<T>().ok()
    }

    /// Number of visible providers.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// Whether no provider is visible.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

impl std::fmt::Debug for Scope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scope")
            .field("providers", &self.map.len())
            .finish()
    }
}
