//! The shapes behind a lint: every place it fires, its source text reduced to a rewrite
//! pattern, so Claude reads a handful of shapes instead of every place, and answers them all
//! with one `hydra rewrite` call of several rules.
//!
//! An operand (a name, a literal, a path, with any `.field`, `.method(…)`, `[index]`, call or
//! `?` after it) becomes a placeholder, the way `hydra rewrite` matches one; operators,
//! brackets, keywords and the type after `as` stay. `b'0' + (nanos / 1_000 % 10) as u8` is
//! `$a + ($b / $c % $d) as u8`.

use std::str::FromStr;

use proc_macro2::{Delimiter, Spacing, TokenStream, TokenTree};

/// Keywords stay what they are: they are the structure, not an operand.
const KEYWORDS: &[&str] = &[
    "as", "break", "const", "continue", "else", "fn", "for", "if", "in", "let", "loop", "match",
    "move", "mut", "ref", "return", "static", "unsafe", "where", "while", "async", "await", "pub",
    "crate", "struct", "enum", "trait", "type", "use", "mod", "impl", "extern", "dyn", "super",
];

/// Lines above which a span is a whole item (`panic_in_result_fn` marks a function): its head
/// is the shape, up to the body.
const ITEM_LINES: usize = 3;

/// The rewrite pattern of one piece of source; `None` when it is not Rust tokens.
pub(crate) fn of(text: &str) -> Option<String> {
    let item_start = [
        "pub ",
        "pub(",
        "fn ",
        "async fn ",
        "struct ",
        "enum ",
        "impl ",
        "impl<",
        "trait ",
        "mod ",
        "const ",
        "static ",
        "type ",
        "#[",
    ]
    .iter()
    .any(|start| text.trim_start().starts_with(start));
    if item_start && text.lines().count() > ITEM_LINES {
        let head = text
            .split('{')
            .next()
            .unwrap_or(text)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        return Some(format!("item: {head} {{ … }}"));
    }
    let stream = TokenStream::from_str(text).ok()?;
    let mut holes = 0_usize;
    let mut out = String::new();
    write(
        &stream.into_iter().collect::<Vec<_>>(),
        &mut holes,
        &mut out,
    );
    Some(out.trim().to_owned())
}

/// The finer pattern of a place that is one operand whole (`i8::max_value()`, `x.len()`),
/// where [`of`] says only `$a`: its path and method names kept, a leading local name and
/// every argument list made placeholders. `self.values.get(i + 1)` is `$a.values.get($b)`.
pub(crate) fn of_operand(text: &str) -> Option<String> {
    let trees: Vec<TokenTree> = TokenStream::from_str(text).ok()?.into_iter().collect();
    let mut holes = 0_usize;
    let mut out = String::new();
    for (at, tree) in trees.iter().enumerate() {
        match tree {
            TokenTree::Ident(ident) if at == 0 => {
                let word = ident.to_string();
                let path = matches!(trees.get(1), Some(TokenTree::Punct(p)) if p.as_char() == ':');
                let local = word.chars().next().is_some_and(char::is_lowercase) && !path;
                if local && word != "self" {
                    out.push_str(&hole(&mut holes));
                } else {
                    out.push_str(&word);
                }
            }
            TokenTree::Ident(ident) => out.push_str(&ident.to_string()),
            // A macro's own `$T` is text to a rule: `$$T`.
            TokenTree::Punct(punct) if punct.as_char() == '$' => out.push_str("$$"),
            TokenTree::Punct(punct) => out.push(punct.as_char()),
            TokenTree::Literal(_) => out.push_str(&hole(&mut holes)),
            TokenTree::Group(group) => {
                let (open, close) = match group.delimiter() {
                    Delimiter::Parenthesis => ("(", ")"),
                    Delimiter::Bracket => ("[", "]"),
                    Delimiter::Brace => ("{", "}"),
                    Delimiter::None => ("", ""),
                };
                out.push_str(open);
                if !group.stream().is_empty() {
                    out.push_str(&hole(&mut holes));
                }
                out.push_str(close);
            }
        }
    }
    Some(out)
}

fn hole(holes: &mut usize) -> String {
    let at = *holes;
    *holes = holes.saturating_add(1);
    let letters = b"abcdefghijklmnopqrstuvwxyz";
    match letters.get(at) {
        Some(letter) => format!("${}", char::from(*letter)),
        None => format!("$v{at}"),
    }
}

fn is_operand_start(tree: &TokenTree) -> bool {
    match tree {
        TokenTree::Ident(ident) => !KEYWORDS.contains(&ident.to_string().as_str()),
        TokenTree::Literal(_) => true,
        TokenTree::Group(_) | TokenTree::Punct(_) => false,
    }
}

/// How many trees after `from` continue the operand that starts there: paths, fields, method
/// calls, calls, indexing and `?`.
fn operand_len(trees: &[TokenTree], from: usize) -> usize {
    let mut at = from.saturating_add(1);
    loop {
        match (
            trees.get(at),
            trees.get(at.saturating_add(1)),
            trees.get(at.saturating_add(2)),
        ) {
            // `::name`
            (Some(TokenTree::Punct(a)), Some(TokenTree::Punct(b)), Some(TokenTree::Ident(_)))
                if a.as_char() == ':' && a.spacing() == Spacing::Joint && b.as_char() == ':' =>
            {
                at = at.saturating_add(3);
            }
            // `.name` or `.0`
            (Some(TokenTree::Punct(dot)), Some(TokenTree::Ident(_) | TokenTree::Literal(_)), _)
                if dot.as_char() == '.' =>
            {
                at = at.saturating_add(2);
            }
            // a call or an index
            (Some(TokenTree::Group(group)), _, _)
                if matches!(
                    group.delimiter(),
                    Delimiter::Parenthesis | Delimiter::Bracket
                ) =>
            {
                at = at.saturating_add(1);
            }
            (Some(TokenTree::Punct(question)), _, _) if question.as_char() == '?' => {
                at = at.saturating_add(1);
            }
            _ => return at.saturating_sub(from),
        }
    }
}

fn write(trees: &[TokenTree], holes: &mut usize, out: &mut String) {
    let mut at = 0_usize;
    let mut after_as = false;
    let mut joint = false;
    while let Some(tree) = trees.get(at) {
        let was_joint = joint;
        joint = false;
        if after_as {
            // The type after `as` is the point of the cast: it stays.
            push_word(out, &tree.to_string());
            after_as = false;
            at = at.saturating_add(1);
            continue;
        }
        if is_operand_start(tree) {
            push_word(out, &hole(holes));
            let len = operand_len(trees, at);
            write_methods(trees, at, at.saturating_add(len), holes, out);
            at = at.saturating_add(len);
            continue;
        }
        match tree {
            TokenTree::Ident(ident) => {
                let word = ident.to_string();
                after_as = word == "as";
                push_word(out, &word);
            }
            TokenTree::Punct(punct) => {
                // `+=`, `::`, `->`: the parts of one operator stay together.
                if !was_joint && !out.is_empty() && !out.ends_with(['(', '[', '{', ' ']) {
                    out.push(' ');
                }
                out.push(punct.as_char());
                if punct.spacing() == Spacing::Alone {
                    out.push(' ');
                } else {
                    joint = true;
                }
            }
            TokenTree::Group(group) => {
                let (open, close) = match group.delimiter() {
                    Delimiter::Parenthesis => ("(", ")"),
                    Delimiter::Bracket => ("[", "]"),
                    Delimiter::Brace => ("{ ", " }"),
                    Delimiter::None => ("", ""),
                };
                if !out.is_empty() && !out.ends_with(['(', '[', ' ']) {
                    out.push(' ');
                }
                out.push_str(open);
                let mut inner = String::new();
                write(
                    &group.stream().into_iter().collect::<Vec<_>>(),
                    holes,
                    &mut inner,
                );
                out.push_str(inner.trim());
                out.push_str(close);
                // `(x as u64).add(n)`: a bracketed operand with methods after it.
                let len = operand_len(trees, at);
                write_methods(trees, at, at.saturating_add(len), holes, out);
                at = at.saturating_add(len);
                continue;
            }
            TokenTree::Literal(_) => {}
        }
        at = at.saturating_add(1);
    }
}

/// The method calls and indexing of an operand, their insides as shapes: `.mul(1000)` is the
/// point of `n.mul(1000)` and `[i]` of `v[i]`, while fields, paths, calls and `?` are part of
/// the operand.
fn write_methods(trees: &[TokenTree], from: usize, to: usize, holes: &mut usize, out: &mut String) {
    let mut at = from.saturating_add(1);
    while at < to {
        if let (
            Some(TokenTree::Punct(dot)),
            Some(TokenTree::Ident(name)),
            Some(TokenTree::Group(args)),
        ) = (
            trees.get(at),
            trees.get(at.saturating_add(1)),
            trees.get(at.saturating_add(2)),
        ) && dot.as_char() == '.'
            && args.delimiter() == Delimiter::Parenthesis
        {
            let mut inner = String::new();
            write(
                &args.stream().into_iter().collect::<Vec<_>>(),
                holes,
                &mut inner,
            );
            out.push('.');
            out.push_str(&name.to_string());
            out.push('(');
            out.push_str(inner.trim());
            out.push(')');
            at = at.saturating_add(3);
            // `?` after a call says it is already checked: Claude needs to see that.
            if let Some(TokenTree::Punct(question)) = trees.get(at)
                && question.as_char() == '?'
            {
                out.push('?');
                at = at.saturating_add(1);
            }
            continue;
        }
        if let Some(TokenTree::Group(index)) = trees.get(at)
            && index.delimiter() == Delimiter::Bracket
        {
            let mut inner = String::new();
            write(
                &index.stream().into_iter().collect::<Vec<_>>(),
                holes,
                &mut inner,
            );
            out.push('[');
            out.push_str(inner.trim());
            out.push(']');
        }
        at = at.saturating_add(1);
    }
}

fn push_word(out: &mut String, word: &str) {
    if !out.is_empty() && !out.ends_with(['(', '[', ' ']) {
        out.push(' ');
    }
    out.push_str(word);
}

/// The operand around a one-name span (`max_value` in `$T::max_value() - 1`): the path before
/// it and one argument list after it, as byte offsets into `source`.
pub(crate) fn widen(source: &str, start: usize, end: usize) -> (usize, usize) {
    let bytes = source.as_bytes();
    let word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut from = start;
    // `seg::` before, as often as it repeats; `$` of a macro placeholder too.
    while let Some(colons) = from.checked_sub(2) {
        if bytes.get(colons..from) != Some(b"::".as_slice()) {
            break;
        }
        let mut seg = colons;
        // `<$T>::` or `<Vec<u8>>::`: the qualified type, brackets matched.
        if bytes.get(seg.saturating_sub(1)) == Some(&b'>') {
            let mut depth = 0_usize;
            while let Some(at) = seg.checked_sub(1) {
                match bytes.get(at) {
                    Some(b'>') => depth = depth.saturating_add(1),
                    Some(b'<') => depth = depth.saturating_sub(1),
                    Some(b'\n') | None => break,
                    Some(_) => {}
                }
                seg = at;
                if depth == 0 {
                    break;
                }
            }
            from = seg;
            continue;
        }
        while seg > 0 && bytes.get(seg.saturating_sub(1)).copied().is_some_and(word) {
            seg = seg.saturating_sub(1);
        }
        if seg == colons {
            break;
        }
        if seg > 0 && bytes.get(seg.saturating_sub(1)) == Some(&b'$') {
            seg = seg.saturating_sub(1);
        }
        from = seg;
    }
    let mut to = end;
    if bytes.get(to) == Some(&b'(') {
        let mut depth = 0_usize;
        for (at, byte) in bytes.iter().enumerate().skip(to) {
            match byte {
                b'(' => depth = depth.saturating_add(1),
                b')' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        to = at.saturating_add(1);
                        break;
                    }
                }
                b'\n' => break,
                _ => {}
            }
        }
    }
    (from, to)
}

#[cfg(test)]
mod tests {
    use super::of;

    #[test]
    fn a_whole_operand_keeps_its_names_and_a_one_name_span_its_path() {
        assert_eq!(
            super::of_operand("self.values.get(i + 1)").unwrap(),
            "self.values.get($a)"
        );
        assert_eq!(super::of_operand("x.len()").unwrap(), "$a.len()");
        let source = "let m = ($T::max_value() - 1) + core::u64::MAX;";
        let at = source.find("max_value").unwrap();
        let (from, to) = super::widen(source, at, at + "max_value".len());
        assert_eq!(
            super::of_operand(source.get(from..to).unwrap()).unwrap(),
            "$$T::max_value()"
        );
        let at = source.find("MAX").unwrap();
        let (from, to) = super::widen(source, at, at + 3);
        assert_eq!(source.get(from..to), Some("core::u64::MAX"));
    }

    #[test]
    fn operands_become_placeholders_and_structure_stays() {
        assert_eq!(of("mon + 2").as_deref(), Some("$a + $b"));
        assert_eq!(
            of("b'0' + (nanos / 1_000 % 10) as u8").as_deref(),
            Some("$a + ($b / $c % $d) as u8")
        );
        assert_eq!(
            of("c as u64 - '0' as u64").as_deref(),
            Some("$a as u64 - $b as u64")
        );
        assert_eq!(of("b.len() - 1").as_deref(), Some("$a.len() - $b"));
        assert_eq!(of("ydays += day - 1").as_deref(), Some("$a += $b - $c"));
        assert_eq!(
            of("two_digits(b[0], b[1])? * 100 + two_digits(b[2], b[3])?").as_deref(),
            Some("$a * $b + $c")
        );
        assert_eq!(
            of("UNIX_EPOCH + Duration::new(s, n)").as_deref(),
            Some("$a + $b")
        );
        assert_eq!(of("self.0 [i] - x.y").as_deref(), Some("$a[$b] - $c"));
        assert_eq!(of("alphabet[value]").as_deref(), Some("$a[$b]"));
        assert_eq!(of("&v[a..b]").as_deref(), Some("& $a[$b .. $c]"));
        assert_eq!(
            of("self.table()[i + 1]").as_deref(),
            Some("$a.table()[$b + $c]")
        );
        assert_eq!(of("n.mul(1000)").as_deref(), Some("$a.mul($b)"));
        assert_eq!(
            of("n.mul(1000)?.div(d)").as_deref(),
            Some("$a.mul($b)?.div($c)")
        );
        assert_eq!(
            of("(out.subsec_nanos() as u64).add(nsec)").as_deref(),
            Some("($a.subsec_nanos() as u64).add($b)")
        );
        assert_eq!(
            of("nanos += mult * (b[idx] as char).to_digit(10).ok_or(E::X)?").as_deref(),
            Some("$a += $b * ($c[$d] as char).to_digit($e).ok_or($f)?")
        );
    }

    #[test]
    fn items_keep_their_keywords_and_whole_items_their_head() {
        assert_eq!(of("pub").as_deref(), Some("pub"));
        // A long expression is no item: it gets an expression's shape.
        assert_eq!(
            of("self\n    .limit\n    .clone()\n    .acquire_owned()\n    .await\n    .unwrap()")
                .as_deref(),
            Some("$a.clone().acquire_owned().unwrap()")
        );
        assert_eq!(of("pub struct Props").as_deref(), Some("pub struct $a"));
        assert_eq!(
            of("pub fn load(s: &str) -> Result<Vec<Yaml>, ScanError> {\n    a;\n    b;\n    c\n}")
                .as_deref(),
            Some("item: pub fn load(s: &str) -> Result<Vec<Yaml>, ScanError> { … }")
        );
    }

    #[test]
    fn every_shape_parses_back_as_a_rewrite_pattern() {
        for text in [
            "mon + 2",
            "(a * 10 + b)",
            "c as u64 - '0' as u64",
            "-x * 2",
            "&v[i] + 1",
        ] {
            let shape = of(text).unwrap();
            assert!(crate::rewrite::pattern_ok(&shape), "{text} → {shape}");
        }
    }
}
