//! Deterministic string interner for tag and attribute names.

use std::sync::Arc;

use rustc_hash::FxHashMap;

use browser_common::Atom;

/// Seed strings interned in a fixed order by every fresh interner so that their
/// `Atom` handles are stable across trees.
pub(crate) const SEEDS: [&str; 4] = ["", "style", "id", "class"];

/// `Atom` of the empty string.
pub const EMPTY_ATOM: Atom = Atom(0);
/// `Atom` of `"style"`.
pub const STYLE_ATOM: Atom = Atom(1);
/// `Atom` of `"id"`.
pub const ID_ATOM: Atom = Atom(2);
/// `Atom` of `"class"`.
pub const CLASS_ATOM: Atom = Atom(3);

/// Deduplicating string table producing compact `Atom` handles.
///
/// Handles are assigned in first-intern order and never reused, so a handle is
/// deterministic for a given interning sequence. `Atom(0)` is always `""`.
#[derive(Debug, Default, Clone)]
pub struct StringInterner {
    strings: Vec<Arc<str>>,
    map: FxHashMap<Arc<str>, Atom>,
}

impl StringInterner {
    /// Creates a fresh interner with the stable seed atoms (`""`, `"style"`,
    /// `"id"`, `"class"`).
    pub fn new() -> Self {
        let mut interner = Self {
            strings: Vec::new(),
            map: FxHashMap::default(),
        };
        for seed in SEEDS {
            interner_intern(&mut interner, seed);
        }
        interner
    }

    /// Interns `text`, returning the existing handle when already present.
    pub fn intern(&mut self, text: &str) -> Atom {
        interner_intern(self, text)
    }

    /// Looks up an existing handle without inserting `text`.
    pub fn lookup(&self, text: &str) -> Option<Atom> {
        self.map.get(text).copied()
    }

    /// Resolves an `Atom` back to its string; unknown handles resolve to `""`.
    pub fn resolve(&self, atom: Atom) -> &str {
        self.strings
            .get(atom.raw() as usize)
            .map_or("", |s| s.as_ref())
    }

    /// Number of interned strings (including the empty string).
    pub fn len(&self) -> usize {
        self.strings.len()
    }

    /// Returns true when no strings are stored (never true for a seeded interner).
    pub fn is_empty(&self) -> bool {
        self.strings.is_empty()
    }

    /// Estimated retained heap bytes.
    pub fn estimated_bytes(&self) -> usize {
        self.strings.capacity() * std::mem::size_of::<Arc<str>>()
            + self.strings.iter().map(|s| s.len() + 16).sum::<usize>()
            + self.map.capacity()
                * (std::mem::size_of::<Arc<str>>() + std::mem::size_of::<Atom>() + 8)
    }
}

fn interner_intern(interner: &mut StringInterner, text: &str) -> Atom {
    if let Some(&atom) = interner.map.get(text) {
        return atom;
    }
    let atom = Atom(u32::try_from(interner.strings.len()).unwrap_or(u32::MAX));
    let shared: Arc<str> = Arc::from(text);
    interner.strings.push(Arc::clone(&shared));
    interner.map.insert(shared, atom);
    atom
}
