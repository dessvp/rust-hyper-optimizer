//! What a `macro_rules!` invocation writes, as the language defines it.
//!
//! An invocation stands for the items its macro's transcriber writes, its metavariables bound
//! to the invocation's tokens by the first arm whose matcher matches them. So an invocation of
//! a macro that writes tests is those tests, run where the invocation stands, under its
//! module (`route_tests!(app)` in `mod memory_store_tests` is
//! `memory_store_tests::cycle_session_id` and every other test the macro writes), and every
//! use in its tokens is theirs (`app`, which the tests call as `$create_app`).
//!
//! The index records each macro's matchers on its item and each invocation's tokens as its
//! signature; [`resolve`] settles every invocation over the whole index, since a macro is
//! often defined in another file than the one that invokes it (`tests/common/mod.rs`).
//!
//! Matching follows the language: a literal token matches itself, a group matches a group of
//! the same delimiter and contents, `$name:frag` takes one token tree for `ident`, `tt`,
//! `lifetime`, `literal` (a sign with it) and `block`, and for every other fragment the tokens
//! up to the next token the matcher expects; `$( … ) sep op` repeats.

use std::collections::HashMap;

use proc_macro2::{Delimiter, TokenStream, TokenTree};

use crate::index::{File, Kind};

/// Between two arms' matchers in a macro item's `writes`.
pub(crate) const ARM_SEPARATOR: &str = "\u{1f}";

/// The names each metavariable is bound to, one per repetition.
type Bindings = HashMap<String, Vec<String>>;

/// A workspace `macro_rules!`: where it is, its arms' matchers, the tests it writes.
struct Definition {
    path: String,
    matchers: Vec<String>,
    tests: Vec<String>,
}

/// Settles every invocation item (`route_tests!`) against the workspace's macro of its name,
/// the one nearest to it: a test entry point when that macro writes tests, with their names.
/// It reads only what parsing recorded, so it gives the same answer however often it runs.
pub(crate) fn resolve(files: &mut [File]) {
    let mut definitions: HashMap<String, Vec<Definition>> = HashMap::new();
    for file in files.iter() {
        for item in file
            .items
            .iter()
            .filter(|item| item.kind == Kind::Macro && item.written_by.is_empty())
        {
            let tests = file
                .items
                .iter()
                .filter(|written| {
                    written.written_by == item.name
                        && written.test_fn
                        && item.start <= written.start
                        && written.end <= item.end
                })
                .map(|written| written.name.clone())
                .collect();
            definitions
                .entry(item.name.clone())
                .or_default()
                .push(Definition {
                    path: file.path.clone(),
                    matchers: item
                        .writes
                        .split(ARM_SEPARATOR)
                        .filter(|matcher| !matcher.is_empty() || item.writes.is_empty())
                        .map(str::to_owned)
                        .collect(),
                    tests,
                });
        }
    }
    for file in files.iter_mut() {
        let path = file.path.clone();
        for item in &mut file.items {
            if item.kind != Kind::Fn || !item.written_by.is_empty() {
                continue;
            }
            let Some(name) = item.name.strip_suffix('!') else {
                continue;
            };
            let definition = definitions
                .get(name)
                .and_then(|candidates| nearest(candidates, &path));
            match definition {
                Some(definition) if !definition.tests.is_empty() => {
                    item.test_fn = true;
                    item.writes = written_names(definition, &item.signature, name);
                }
                _ => {
                    item.test_fn = false;
                    item.writes.clear();
                }
            }
        }
    }
}

/// Of several macros of one name, the one in the invocation's own file, else the one whose
/// file shares the longest directory with it.
fn nearest<'a>(candidates: &'a [Definition], path: &str) -> Option<&'a Definition> {
    candidates.iter().max_by_key(|definition| {
        let shared = definition
            .path
            .split('/')
            .zip(path.split('/'))
            .take_while(|(a, b)| a == b)
            .count();
        (definition.path == path, shared)
    })
}

/// The names of the tests an invocation writes: the macro's literal ones, and each `$name`
/// as the invocation binds it; `$` for one no arm binds.
fn written_names(definition: &Definition, signature: &str, name: &str) -> String {
    let tokens = signature
        .strip_prefix(name)
        .and_then(|rest| rest.strip_prefix("!("))
        .and_then(|rest| rest.strip_suffix(')'))
        .and_then(|inner| inner.parse::<TokenStream>().ok())
        .unwrap_or_default();
    let input: Vec<TokenTree> = tokens.into_iter().collect();
    let bindings = definition.matchers.iter().find_map(|matcher| {
        let matcher: Vec<TokenTree> = matcher.parse::<TokenStream>().ok()?.into_iter().collect();
        bind(&matcher, &input)
    });
    let mut names: Vec<String> = Vec::new();
    for test in &definition.tests {
        match test.strip_prefix('$') {
            None => names.push(test.clone()),
            Some(variable) => match bindings.as_ref().and_then(|b| b.get(variable)) {
                Some(bound) if !bound.is_empty() => names.extend(bound.iter().cloned()),
                _ => names.push("$".to_owned()),
            },
        }
    }
    names.sort();
    names.dedup();
    names.join(" ")
}

/// The bindings when `matcher` matches all of `input`.
fn bind(matcher: &[TokenTree], input: &[TokenTree]) -> Option<Bindings> {
    let mut bindings = Bindings::new();
    let used = bind_prefix(matcher, input, None, &mut bindings)?;
    (used == input.len()).then_some(bindings)
}

/// Matches all of `matcher` against the start of `input`: how many input trees it took.
/// `follow` is the token after the matcher in an enclosing one (a repetition's separator),
/// where a fragment at its end stops.
fn bind_prefix(
    matcher: &[TokenTree],
    input: &[TokenTree],
    follow: Option<&TokenTree>,
    bindings: &mut Bindings,
) -> Option<usize> {
    let mut m = 0usize;
    let mut i = 0usize;
    while let Some(tree) = matcher.get(m) {
        let after = |skip: usize| matcher.get(m.saturating_add(skip)).or(follow);
        match tree {
            TokenTree::Punct(dollar) if dollar.as_char() == '$' => {
                match matcher.get(m.checked_add(1)?) {
                    // `$name:fragment`
                    Some(TokenTree::Ident(variable)) => {
                        let fragment = match (
                            matcher.get(m.checked_add(2)?),
                            matcher.get(m.checked_add(3)?),
                        ) {
                            (Some(TokenTree::Punct(colon)), Some(TokenTree::Ident(fragment)))
                                if colon.as_char() == ':' =>
                            {
                                fragment.to_string()
                            }
                            // `$crate` and the like: a literal of the expansion, never input.
                            _ => {
                                m = m.checked_add(2)?;
                                continue;
                            }
                        };
                        let rest = input.get(i..)?;
                        let taken = take(&fragment, rest, after(4))?;
                        let text: TokenStream = rest.iter().take(taken).cloned().collect();
                        bindings
                            .entry(variable.to_string())
                            .or_default()
                            .push(text.to_string());
                        i = i.checked_add(taken)?;
                        m = m.checked_add(4)?;
                    }
                    // `$( … ) sep? op`
                    Some(TokenTree::Group(group))
                        if group.delimiter() == Delimiter::Parenthesis =>
                    {
                        let inner: Vec<TokenTree> = group.stream().into_iter().collect();
                        let operator = |tree: Option<&TokenTree>| match tree {
                            Some(TokenTree::Punct(p)) if matches!(p.as_char(), '*' | '+' | '?') => {
                                Some(p.as_char())
                            }
                            _ => None,
                        };
                        let first = matcher.get(m.checked_add(2)?);
                        let (separator, op, width) = match operator(first) {
                            Some(op) => (None, op, 3usize),
                            None => (first, operator(matcher.get(m.checked_add(3)?))?, 4usize),
                        };
                        let stop = separator.or_else(|| after(width));
                        let mut repetitions = 0usize;
                        loop {
                            if op == '?' && repetitions == 1 {
                                break;
                            }
                            let rest = input.get(i..)?;
                            let mut attempt = bindings.clone();
                            match bind_prefix(&inner, rest, stop, &mut attempt) {
                                Some(used) if used > 0 => {
                                    *bindings = attempt;
                                    i = i.checked_add(used)?;
                                    repetitions = repetitions.saturating_add(1);
                                }
                                _ => break,
                            }
                            match (separator, input.get(i)) {
                                (Some(sep), Some(next)) if same(sep, next) => {
                                    // A separator then no repetition is a trailing one.
                                    let next_start = i.checked_add(1)?;
                                    let mut probe = bindings.clone();
                                    let more = input.get(next_start..).and_then(|rest| {
                                        bind_prefix(&inner, rest, stop, &mut probe)
                                    });
                                    if more.is_some_and(|used| used > 0) {
                                        i = next_start;
                                    } else {
                                        break;
                                    }
                                }
                                (Some(_), _) => break,
                                (None, _) => {}
                            }
                        }
                        if op == '+' && repetitions == 0 {
                            return None;
                        }
                        m = m.checked_add(width)?;
                    }
                    _ => {
                        same(tree, input.get(i)?).then_some(())?;
                        i = i.checked_add(1)?;
                        m = m.checked_add(1)?;
                    }
                }
            }
            TokenTree::Group(group) => {
                let TokenTree::Group(given) = input.get(i)? else {
                    return None;
                };
                (given.delimiter() == group.delimiter()).then_some(())?;
                let matcher_inner: Vec<TokenTree> = group.stream().into_iter().collect();
                let given_inner: Vec<TokenTree> = given.stream().into_iter().collect();
                let used = bind_prefix(&matcher_inner, &given_inner, None, bindings)?;
                (used == given_inner.len()).then_some(())?;
                i = i.checked_add(1)?;
                m = m.checked_add(1)?;
            }
            literal => {
                same(literal, input.get(i)?).then_some(())?;
                i = i.checked_add(1)?;
                m = m.checked_add(1)?;
            }
        }
    }
    Some(i)
}

/// How many trees of `rest` a fragment takes: one for the single-tree fragments, else every
/// tree before `next` (the token the matcher expects after it), at least one.
fn take(fragment: &str, rest: &[TokenTree], next: Option<&TokenTree>) -> Option<usize> {
    match fragment {
        "ident" | "lifetime" | "tt" | "block" => rest.first().map(|_| 1),
        "literal" => match rest {
            [TokenTree::Punct(minus), TokenTree::Literal(_), ..] if minus.as_char() == '-' => {
                Some(2)
            }
            [_, ..] => Some(1),
            [] => None,
        },
        "vis" => match rest {
            [TokenTree::Ident(public), TokenTree::Group(scope), ..]
                if public == "pub" && scope.delimiter() == Delimiter::Parenthesis =>
            {
                Some(2)
            }
            [TokenTree::Ident(public), ..] if public == "pub" => Some(1),
            _ => Some(0),
        },
        _ => {
            let length = next.map_or(rest.len(), |next| {
                rest.iter()
                    .position(|tree| same(next, tree))
                    .unwrap_or(rest.len())
            });
            (length > 0).then_some(length)
        }
    }
}

/// Whether two token trees are the same token: a group by its whole text.
fn same(a: &TokenTree, b: &TokenTree) -> bool {
    match (a, b) {
        (TokenTree::Punct(a), TokenTree::Punct(b)) => a.as_char() == b.as_char(),
        (TokenTree::Ident(a), TokenTree::Ident(b)) => a == b,
        (TokenTree::Literal(a), TokenTree::Literal(b)) => a.to_string() == b.to_string(),
        (TokenTree::Group(a), TokenTree::Group(b)) => {
            a.delimiter() == b.delimiter() && a.stream().to_string() == b.stream().to_string()
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::{TokenStream, TokenTree, bind};

    fn trees(text: &str) -> Vec<TokenTree> {
        text.parse::<TokenStream>().unwrap().into_iter().collect()
    }

    fn bound(matcher: &str, input: &str, variable: &str) -> Option<Vec<String>> {
        bind(&trees(matcher), &trees(input)).map(|b| b.get(variable).cloned().unwrap_or_default())
    }

    #[test]
    fn an_expression_is_every_token_up_to_what_follows_it() {
        assert_eq!(
            bound("$create_app:expr", "app", "create_app"),
            Some(vec!["app".to_owned()])
        );
        let matcher = "$name:ident, $text:expr, $($token:expr),*";
        let input = "parses_cdata, \"<x>\", Token::A(1, 2), Token::B";
        assert_eq!(
            bound(matcher, input, "name"),
            Some(vec!["parses_cdata".to_owned()])
        );
        assert_eq!(
            bound(matcher, input, "token"),
            Some(vec![
                "Token :: A (1 , 2)".to_owned(),
                "Token :: B".to_owned()
            ])
        );
    }

    #[test]
    fn a_repetition_binds_each_name_and_allows_a_trailing_separator() {
        let matcher = "$($name:ident => $value:expr),* $(,)?";
        assert_eq!(
            bound(matcher, "a => 1, b => 2,", "name"),
            Some(vec!["a".to_owned(), "b".to_owned()])
        );
    }

    #[test]
    fn a_literal_or_group_that_differs_matches_nothing() {
        assert_eq!(bound("@inner $x:ident", "x", "x"), None);
        assert_eq!(bound("($x:ident)", "[y]", "x"), None);
        assert_eq!(bound("($x:ident)", "(y)", "x"), Some(vec!["y".to_owned()]));
    }
}
