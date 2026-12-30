//! Deterministic string interner for tag and attribute names.

use std::sync::{Arc, LazyLock};

use rustc_hash::FxHashMap;

use browser_common::Atom;

/// Seed strings interned in a fixed order by every fresh interner so that their
/// `Atom` handles are stable across trees.
pub(crate) const SEEDS: &[&str] = &[
    "",
    "style",
    "id",
    "class",
    // Common HTML tags (indices 4..)
    "html",
    "head",
    "body",
    "div",
    "span",
    "a",
    "p",
    "img",
    "svg",
    "table",
    "tr",
    "td",
    "th",
    "thead",
    "tbody",
    "tfoot",
    "colgroup",
    "col",
    "caption",
    "ul",
    "ol",
    "li",
    "input",
    "button",
    "select",
    "option",
    "textarea",
    "form",
    "label",
    "dialog",
    "template",
    "slot",
    "script",
    "link",
    "meta",
    "base",
    "title",
    "iframe",
    "frame",
    "frameset",
    "canvas",
    "br",
    "wbr",
    "hr",
    // Common HTML attributes
    "href",
    "src",
    "srcset",
    "type",
    "name",
    "value",
    "disabled",
    "checked",
    "selected",
    "hidden",
    "media",
    "rel",
    "width",
    "height",
    "viewbox",
    "align",
    "bgcolor",
    "colspan",
    "rowspan",
    "tabindex",
    "open",
    "multiple",
    "placeholder",
    "readonly",
    "required",
    "loading",
];

/// `Atom` of the empty string.
pub const EMPTY_ATOM: Atom = Atom(0);
/// `Atom` of `"style"`.
pub const STYLE_ATOM: Atom = Atom(1);
/// `Atom` of `"id"`.
pub const ID_ATOM: Atom = Atom(2);
/// `Atom` of `"class"`.
pub const CLASS_ATOM: Atom = Atom(3);
/// `Atom` of `"slot"`.
pub const SLOT_ATOM: Atom = Atom(35);
/// `Atom` of `"template"`.
pub const TEMPLATE_ATOM: Atom = Atom(34);
/// `Atom` of `"link"`.
pub const LINK_ATOM: Atom = Atom(37);
/// `Atom` of `"rel"`.
pub const REL_ATOM: Atom = Atom(59);
/// `Atom` of `"href"`.
pub const HREF_ATOM: Atom = Atom(48);
/// `Atom` of `"media"`.
pub const MEDIA_ATOM: Atom = Atom(58);
/// `Atom` of `"disabled"`.
pub const DISABLED_ATOM: Atom = Atom(54);
/// `Atom` of `"name"`.
pub const NAME_ATOM: Atom = Atom(52);
/// `Atom` of `"input"`.
pub const INPUT_ATOM: Atom = Atom(26);
/// `Atom` of `"button"`.
pub const BUTTON_ATOM: Atom = Atom(27);
/// `Atom` of `"select"`.
pub const SELECT_ATOM: Atom = Atom(28);
/// `Atom` of `"option"`.
pub const OPTION_ATOM: Atom = Atom(29);
/// `Atom` of `"textarea"`.
pub const TEXTAREA_ATOM: Atom = Atom(30);

static BASE_INTERNER: LazyLock<StringInterner> = LazyLock::new(|| {
    let mut interner = StringInterner {
        strings: Vec::with_capacity(SEEDS.len()),
        map: FxHashMap::with_capacity_and_hasher(SEEDS.len(), Default::default()),
    };
    for seed in SEEDS {
        interner_intern(&mut interner, seed);
    }
    interner
});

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
    /// `"id"`, `"class"`, plus common HTML tag and attribute names).
    pub fn new() -> Self {
        BASE_INTERNER.clone()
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
