//! SCIP symbols read by their grammar, once, for every question asked of them.
//!
//! A symbol is `<scheme> <manager> <package> <version> <descriptor>+`; each descriptor is a
//! name and what it names: `name/` a namespace, `name#` a type, `name.` a term, `name:` meta,
//! `name!` a macro, `name(disambiguator).` a method, `[name]` a type parameter, `(name)` a
//! parameter. A name is an identifier or, when it holds anything else, written in backticks
//! (a backtick in it doubled). rust-analyzer writes an impl as a type `impl` with its self type
//! and its trait as type parameters: `` impl#[`RootReader<R>`][`Reader<R>`]next(). ``.
//!
//! Reading by the grammar, not by searching the text, is what makes every shape the same
//! question: a trait named `Reader`, `` `Reader<R>` `` or `` `io::Reader<'_, R>` `` is `Reader`.

use std::borrow::Cow;

/// What a descriptor names, by its suffix.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Kind {
    Namespace,
    Type,
    Term,
    Method,
    TypeParameter,
    Parameter,
    Meta,
    Macro,
}

/// One descriptor: its name as written in the source (escapes undone), what it names, and
/// where in the symbol's text it ends (so the text up to it is the symbol of that part).
#[derive(Debug)]
pub(crate) struct Descriptor<'a> {
    pub(crate) name: Cow<'a, str>,
    pub(crate) kind: Kind,
    pub(crate) end: usize,
}

/// A global symbol read into its descriptors.
#[derive(Debug)]
pub(crate) struct Symbol<'a> {
    text: &'a str,
    pub(crate) descriptors: Vec<Descriptor<'a>>,
}

/// The descriptors of a global symbol; `None` for a local one (`local 12`) or text that does
/// not follow the grammar.
pub(crate) fn parse(text: &str) -> Option<Symbol<'_>> {
    if text.starts_with("local ") {
        return None;
    }
    // Scheme, manager, package name, version: four fields, each ended by one space (a space
    // inside a field is written as two).
    let mut at = 0usize;
    for _ in 0..4 {
        at = field_end(text, at)?.checked_add(1)?;
    }
    let mut descriptors = Vec::new();
    while at < text.len() {
        let descriptor = descriptor(text, at)?;
        at = descriptor.end;
        descriptors.push(descriptor);
    }
    (!descriptors.is_empty()).then_some(Symbol { text, descriptors })
}

/// The byte offset of the space that ends the field starting at `from`.
fn field_end(text: &str, from: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut at = from;
    loop {
        match bytes.get(at)? {
            b' ' if bytes.get(at.checked_add(1)?) == Some(&b' ') => at = at.checked_add(2)?,
            b' ' => return Some(at),
            _ => at = at.checked_add(1)?,
        }
    }
}

/// The descriptor starting at `from`.
fn descriptor(text: &str, from: usize) -> Option<Descriptor<'_>> {
    let rest = text.get(from..)?;
    let enclosed = |open: char, close: char, kind: Kind| -> Option<Descriptor<'_>> {
        let start = from.checked_add(open.len_utf8())?;
        let (name, after) = name(text, start)?;
        text.get(after..)?.starts_with(close).then_some(())?;
        Some(Descriptor {
            name,
            kind,
            end: after.checked_add(close.len_utf8())?,
        })
    };
    if rest.starts_with('[') {
        return enclosed('[', ']', Kind::TypeParameter);
    }
    if rest.starts_with('(') {
        return enclosed('(', ')', Kind::Parameter);
    }
    let (name, after) = name(text, from)?;
    let suffix = text.get(after..)?.chars().next()?;
    let one = after.checked_add(1)?;
    let (kind, end) = match suffix {
        '/' => (Kind::Namespace, one),
        '#' => (Kind::Type, one),
        '.' => (Kind::Term, one),
        ':' => (Kind::Meta, one),
        '!' => (Kind::Macro, one),
        '(' => {
            // `name(disambiguator).`
            let close = text
                .get(one..)?
                .find(')')
                .and_then(|at| at.checked_add(one))?;
            let dot = close.checked_add(1)?;
            text.get(dot..)?.starts_with('.').then_some(())?;
            (Kind::Method, dot.checked_add(1)?)
        }
        _ => return None,
    };
    Some(Descriptor { name, kind, end })
}

/// A name starting at `from` and the offset after it: an identifier, or a backtick-escaped
/// name with its doubled backticks undone.
fn name(text: &str, from: usize) -> Option<(Cow<'_, str>, usize)> {
    let rest = text.get(from..)?;
    let Some(escaped) = rest.strip_prefix('`') else {
        let length = rest
            .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '+' | '-' | '$')))
            .unwrap_or(rest.len());
        return Some((
            Cow::Borrowed(rest.get(..length)?),
            from.checked_add(length)?,
        ));
    };
    let start = from.checked_add(1)?;
    let mut owned: Option<String> = None;
    let mut chars = escaped.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        if c != '`' {
            if let Some(owned) = owned.as_mut() {
                owned.push(c);
            }
            continue;
        }
        if chars.peek().is_some_and(|(_, next)| *next == '`') {
            chars.next();
            owned
                .get_or_insert_with(|| escaped.get(..at).unwrap_or_default().to_owned())
                .push('`');
            continue;
        }
        let end = start.checked_add(at)?.checked_add(1)?;
        let name = match owned {
            Some(owned) => Cow::Owned(owned),
            None => Cow::Borrowed(escaped.get(..at)?),
        };
        return Some((name, end));
    }
    None
}

/// A type's or trait's own name, without what surrounds it in an impl's head: `Reader` for
/// `Reader<R>`, `io::Reader<'_, R>`, `&mut Reader`, `dyn Reader`.
pub(crate) fn base(name: &str) -> &str {
    let mut name = name.trim_start_matches(['&', '*']).trim_start();
    if name.starts_with('\'') {
        name = name.split_once(' ').map_or(name, |(_, rest)| rest);
    }
    for prefix in ["mut ", "const ", "dyn "] {
        name = name.strip_prefix(prefix).unwrap_or(name);
    }
    let name = name.split('<').next().unwrap_or(name);
    name.rsplit("::").next().unwrap_or(name).trim()
}

impl<'a> Symbol<'a> {
    /// The last descriptor: what the symbol itself names.
    pub(crate) fn last(&self) -> Option<&Descriptor<'a>> {
        self.descriptors.last()
    }

    /// The name the symbol is known by: its last descriptor's, as a type would be written
    /// (`Reader` for `` [`Reader<R>`] ``).
    pub(crate) fn name(&self) -> &str {
        self.last().map_or("", |last| base(&last.name))
    }

    /// The impl the symbol sits in, as `(self type, trait)` with their full names
    /// (`` impl#[`RootReader<R>`][`Reader<R>`] `` is `("RootReader<R>", Some("Reader<R>"))`).
    pub(crate) fn impl_of(&self) -> Option<(&str, Option<&str>)> {
        let at = self
            .descriptors
            .iter()
            .rposition(|d| d.kind == Kind::Type && d.name == "impl")?;
        let mut parameters = self
            .descriptors
            .iter()
            .skip(at.checked_add(1)?)
            .take_while(|d| d.kind == Kind::TypeParameter)
            .map(|d| d.name.as_ref());
        let ty = parameters.next()?;
        Some((ty, parameters.next()))
    }

    /// A method declared in a trait, as `(trait, method)`: `…/Reader#next().`.
    pub(crate) fn trait_method(&self) -> Option<(&str, &str)> {
        let (owner, method) = self.method_and_owner()?;
        (owner.kind == Kind::Type && owner.name != "impl")
            .then(|| (base(&owner.name), method.name.as_ref()))
    }

    /// A method of an impl of a trait, as `(trait, method)`:
    /// `` …/impl#[`RootReader<R>`][`Reader<R>`]next(). `` is `("Reader", "next")`.
    pub(crate) fn impl_method(&self) -> Option<(&str, &str)> {
        let (owner, method) = self.method_and_owner()?;
        (owner.kind == Kind::TypeParameter).then_some(())?;
        let (_, trait_name) = self.impl_of()?;
        Some((base(trait_name?), method.name.as_ref()))
    }

    /// The symbol of a trait method's trait: `…/Reader#` for `…/Reader#next().`.
    pub(crate) fn trait_of_method(&self) -> Option<&'a str> {
        self.trait_method()?;
        let owner = self.descriptors.iter().rev().nth(1)?;
        self.text.get(..owner.end)
    }

    /// The last descriptor as a method, and the one it belongs to.
    fn method_and_owner(&self) -> Option<(&Descriptor<'a>, &Descriptor<'a>)> {
        let mut back = self.descriptors.iter().rev();
        let method = back.next().filter(|d| d.kind == Kind::Method)?;
        Some((back.next()?, method))
    }

    /// Whether `owner` is a type this symbol belongs to: one of its type descriptors, or the
    /// self type or trait of the impl it sits in, by name (`SessionStore` owns
    /// `…/SessionStore#load().` and `impl#[MemoryStore][SessionStore]load().`; `Store` does not).
    pub(crate) fn owned_by(&self, owner: &str) -> bool {
        self.descriptors.iter().any(|d| match d.kind {
            Kind::Type => d.name != "impl" && base(&d.name) == owner,
            Kind::TypeParameter => base(&d.name) == owner,
            Kind::Namespace
            | Kind::Term
            | Kind::Method
            | Kind::Parameter
            | Kind::Meta
            | Kind::Macro => false,
        })
    }

    /// The module path the symbol is in: its namespaces, `session_store/tests`.
    pub(crate) fn module(&self) -> String {
        self.descriptors
            .iter()
            .filter(|d| d.kind == Kind::Namespace)
            .map(|d| d.name.as_ref())
            .collect::<Vec<_>>()
            .join("/")
    }
}

#[cfg(test)]
mod tests {
    use super::{Kind, base, parse};

    const ROOT: &str = "rust-analyzer cargo serde-xml-rs 0.8.2 de/reader/impl#[`RootReader<R>`][`Reader<R>`]next().";

    #[test]
    fn an_impl_of_a_generic_trait_is_that_trait() {
        let symbol = parse(ROOT).unwrap();
        assert_eq!(symbol.impl_method(), Some(("Reader", "next")));
        assert_eq!(symbol.impl_of(), Some(("RootReader<R>", Some("Reader<R>"))));
        assert_eq!(symbol.trait_method(), None);
        assert!(symbol.owned_by("RootReader"));
        assert!(symbol.owned_by("Reader"));
        assert!(!symbol.owned_by("Root"));
        assert_eq!(symbol.module(), "de/reader");
        assert_eq!(symbol.name(), "next");
    }

    #[test]
    fn a_trait_method_knows_its_trait() {
        let text = "rust-analyzer cargo serde-xml-rs 0.8.2 de/reader/Reader#next().";
        let symbol = parse(text).unwrap();
        assert_eq!(symbol.trait_method(), Some(("Reader", "next")));
        assert_eq!(
            symbol.trait_of_method(),
            Some("rust-analyzer cargo serde-xml-rs 0.8.2 de/reader/Reader#")
        );
        assert_eq!(symbol.impl_method(), None);
    }

    #[test]
    fn an_inherent_method_is_neither_a_trait_method_nor_an_impl_of_one() {
        let symbol = parse("rust-analyzer cargo m 1.0.0 impl#[`Foo<T>`]bar().").unwrap();
        assert_eq!(symbol.trait_method(), None);
        assert_eq!(symbol.impl_method(), None);
        assert_eq!(symbol.impl_of(), Some(("Foo<T>", None)));
        assert!(symbol.owned_by("Foo"));
    }

    #[test]
    fn every_descriptor_kind_and_escape_reads() {
        let symbol =
            parse("rust-analyzer cargo a  b 1.0 m/T#f(+1).[U](x)`we``ird`.mac!k:").unwrap();
        let kinds: Vec<Kind> = symbol.descriptors.iter().map(|d| d.kind).collect();
        assert_eq!(
            kinds,
            [
                Kind::Namespace,
                Kind::Type,
                Kind::Method,
                Kind::TypeParameter,
                Kind::Parameter,
                Kind::Term,
                Kind::Macro,
                Kind::Meta
            ]
        );
        assert_eq!(
            symbol.descriptors.get(5).map(|d| d.name.as_ref()),
            Some("we`ird")
        );
        assert!(parse("local 12").is_none());
        assert!(parse("rust-analyzer cargo m 1.0 m/T").is_none());
    }

    #[test]
    fn a_base_name_drops_paths_generics_and_references() {
        assert_eq!(base("io::Reader<'_, R>"), "Reader");
        assert_eq!(base("&'a mut Store"), "Store");
        assert_eq!(base("dyn Hasher"), "Hasher");
        assert_eq!(base("Plain"), "Plain");
    }
}
