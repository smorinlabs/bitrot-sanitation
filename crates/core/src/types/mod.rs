//! The `ObjectType` seam (design §6, D-20).
//!
//! P02 declares the "list/locate" part of the trait: `key`, `canonicalize`,
//! `locate`, and `conditions`. The check, plan, and execute methods arrive
//! with the milestones that call them (P03 blocker evaluation, P05 clean).

mod cloud;
mod custom;
mod git;
mod path;
mod pr;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::error::{BrotError, ErrorCode};
use crate::model::ConditionKind;
use crate::ports::Ports;

pub use cloud::CloudType;
pub use custom::CustomType;
pub use git::{BranchType, WorktreeType};
pub use path::PathType;
pub use pr::{PrType, canonical_pr_url};

/// Raw user or hook input for one locator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawLocator {
    /// The positional locator as given.
    pub input: String,
    /// The caller's working directory, for relative paths; `None` when it
    /// cannot be read (for example, it was deleted).
    pub cwd: Option<PathBuf>,
    /// `--subtype` (custom).
    pub subtype: Option<String>,
    /// `--repo` (branch); defaults to `cwd`.
    pub repo: Option<PathBuf>,
    /// `--remote` (branch).
    pub remote: Option<String>,
}

impl RawLocator {
    /// Raw input with no type-specific options.
    pub fn new(input: impl Into<String>, cwd: impl Into<PathBuf>) -> Self {
        Self::with_cwd(input, Some(cwd.into()))
    }

    /// Raw input with no type-specific options and a working directory
    /// that may be unreadable.
    pub fn with_cwd(input: impl Into<String>, cwd: Option<PathBuf>) -> Self {
        Self {
            input: input.into(),
            cwd,
            subtype: None,
            repo: None,
            remote: None,
        }
    }

    /// The working directory, for resolving a relative path.
    ///
    /// # Errors
    /// `BROT101` when it cannot be read.
    pub fn require_cwd(&self) -> Result<&Path, BrotError> {
        self.cwd.as_deref().ok_or_else(no_cwd)
    }
}

/// `BROT101`: a relative path must be resolved, but the working directory
/// cannot be read.
fn no_cwd() -> BrotError {
    BrotError::new(ErrorCode::Io, "the current directory cannot be read")
        .with_hint("it may have been deleted; cd to an existing directory and retry")
}

/// A canonical, exact locator (FR-OBJ-2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Locator {
    /// The type key, also the `locator_key` prefix.
    pub type_key: &'static str,
    /// Subtype (custom).
    pub subtype: Option<String>,
    /// The canonical form as one string, for example `file:/a/b`.
    pub key: String,
    /// The locator's fields.
    pub fields: BTreeMap<String, String>,
}

impl Locator {
    /// The locator without its `<type>:` prefix, for display.
    #[must_use]
    pub fn display(&self) -> &str {
        display_locator(&self.key)
    }

    /// The fields as JSON text (`objects.locator_json`).
    #[must_use]
    pub fn json(&self) -> String {
        let map: serde_json::Map<String, Value> = self
            .fields
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        Value::Object(map).to_string()
    }
}

impl Locator {
    /// Rebuild a locator from a stored object row's columns.
    ///
    /// # Errors
    /// `BROT000` when `locator_json` is not a JSON object of strings.
    pub fn from_stored(
        type_key: &'static str,
        subtype: Option<String>,
        key: &str,
        json: &str,
    ) -> Result<Self, BrotError> {
        let bad = || {
            BrotError::new(
                ErrorCode::Unexpected,
                format!("stored locator_json is malformed: {json}"),
            )
        };
        let map: serde_json::Map<String, Value> = serde_json::from_str(json).map_err(|_| bad())?;
        let fields = map
            .into_iter()
            .map(|(k, v)| v.as_str().map(|s| (k, s.to_owned())).ok_or_else(bad))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            type_key,
            subtype,
            key: key.to_owned(),
            fields,
        })
    }
}

/// A stored `locator_key` without its `<type>:` prefix.
#[must_use]
pub fn display_locator(key: &str) -> &str {
    key.split_once(':').map_or(key, |(_, rest)| rest)
}

/// Whether the thing a locator names exists now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Existence {
    /// It exists.
    Exists,
    /// It is gone.
    Gone,
    /// It cannot be checked locally, with the reason.
    Unknown(String),
}

/// One object type (design §6.1).
pub trait ObjectType: Send + Sync {
    /// The stable type key stored in `objects.type`.
    fn key(&self) -> &'static str;

    /// Raw input to the canonical, exact locator (FR-OBJ-2). Local,
    /// non-network reads only; idempotent (contract C1).
    ///
    /// # Errors
    /// `BROT201` for input this type cannot accept; `BROT103` when a local
    /// tool (`git`) fails; `BROT101` for other I/O failures.
    fn canonicalize(&self, raw: &RawLocator, ports: &Ports<'_>) -> Result<Locator, BrotError>;

    /// Whether the located thing exists now. Local reads only.
    ///
    /// # Errors
    /// An I/O or tool failure that is not a plain "absent".
    fn locate(&self, loc: &Locator, ports: &Ports<'_>) -> Result<Existence, BrotError>;

    /// The checked-blocker conditions this type evaluates (FR-OBJ-7).
    fn conditions(&self) -> &'static [ConditionKind] {
        &[]
    }
}

/// The registration bus (design §6.1): every type is looked up here.
#[derive(Default)]
pub struct TypeRegistry {
    types: BTreeMap<&'static str, Box<dyn ObjectType>>,
}

impl TypeRegistry {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a type, replacing any with the same key.
    pub fn register(&mut self, t: Box<dyn ObjectType>) {
        self.types.insert(t.key(), t);
    }

    /// The type with this key.
    ///
    /// # Errors
    /// `BROT201` naming the known types.
    pub fn get(&self, key: &str) -> Result<&dyn ObjectType, BrotError> {
        self.types.get(key).map(AsRef::as_ref).ok_or_else(|| {
            BrotError::new(ErrorCode::Usage, format!("unknown object type '{key}'"))
                .with_hint(format!("known types: {}", self.keys().join(", ")))
        })
    }

    /// Registered keys, sorted.
    #[must_use]
    pub fn keys(&self) -> Vec<&'static str> {
        self.types.keys().copied().collect()
    }
}

/// Register every built-in type. The composition root calls this; nothing
/// else names the concrete types.
pub fn register_builtin_types(registry: &mut TypeRegistry) {
    registry.register(Box::new(PathType::FILE));
    registry.register(Box::new(PathType::DIRECTORY));
    registry.register(Box::new(WorktreeType));
    registry.register(Box::new(BranchType));
    registry.register(Box::new(PrType));
    registry.register(Box::new(CloudType));
    registry.register(Box::new(CustomType));
}

/// A registry holding the built-in types.
#[must_use]
pub fn builtin_registry() -> TypeRegistry {
    let mut r = TypeRegistry::new();
    register_builtin_types(&mut r);
    r
}

pub(crate) fn usage(message: impl Into<String>) -> BrotError {
    BrotError::new(ErrorCode::Usage, message)
}

pub(crate) fn locator(
    type_key: &'static str,
    subtype: Option<String>,
    key_body: &str,
    fields: impl IntoIterator<Item = (&'static str, String)>,
) -> Locator {
    Locator {
        type_key,
        subtype,
        key: format!("{type_key}:{key_body}"),
        fields: fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect(),
    }
}

#[cfg(test)]
mod tests;
