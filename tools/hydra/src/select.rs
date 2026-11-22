//! The arms of each `select!` in an item, with the future each one awaits and whether tokio
//! documents that future as cancel safe: a `select!` drops every arm but the winner, and a
//! future that is not cancel safe loses what it had done.

use std::str::FromStr;

use proc_macro2::{Delimiter, Spacing, TokenStream, TokenTree};

/// Futures tokio documents as cancel safe, by the method that makes them.
const SAFE: &[&str] = &[
    "recv",
    "recv_from",
    "recv_many",
    "changed",
    "accept",
    "read",
    "read_buf",
    "write",
    "write_buf",
    "send_to",
    "sleep",
    "sleep_until",
    "tick",
    "cancelled",
    "next",
    "join_next",
    "readable",
    "writable",
    "ready",
];

/// Futures tokio documents as not cancel safe, with what a cancel loses.
const UNSAFE: &[(&str, &str)] = &[
    ("read_exact", "the bytes read so far"),
    ("read_to_end", "the bytes read so far"),
    ("read_to_string", "the text read so far"),
    ("read_line", "the line read so far"),
    ("read_until", "the bytes read so far"),
    ("write_all", "how much was written"),
    ("write_all_buf", "how much was written"),
    ("copy", "how much was copied"),
    ("send", "the message, for a bounded channel"),
    ("reserve", "its place in the queue"),
    ("lock", "its place in the queue"),
    ("acquire", "its place in the queue"),
];

/// One arm: its line, its pattern, the future it awaits, and what is known of its safety.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Arm {
    pub(crate) line: usize,
    pub(crate) pattern: String,
    pub(crate) future: String,
    pub(crate) verdict: String,
}

/// Every `select!` in `source` (an item's text, its first line being `first_line`).
pub(crate) fn arms(source: &str, first_line: usize) -> Vec<(usize, Vec<Arm>)> {
    let Ok(stream) = TokenStream::from_str(source) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    find(stream, first_line, &mut found);
    found
}

fn find(stream: TokenStream, first_line: usize, found: &mut Vec<(usize, Vec<Arm>)>) {
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    for (at, tree) in trees.iter().enumerate() {
        let TokenTree::Group(group) = tree else {
            continue;
        };
        let is_select = at
            .checked_sub(2)
            .and_then(|name| trees.get(name))
            .is_some_and(|name| matches!(name, TokenTree::Ident(ident) if ident == "select"))
            && at
                .checked_sub(1)
                .and_then(|bang| trees.get(bang))
                .is_some_and(|bang| matches!(bang, TokenTree::Punct(p) if p.as_char() == '!'));
        if is_select && group.delimiter() == Delimiter::Brace {
            let line = group
                .span()
                .start()
                .line
                .saturating_add(first_line)
                .saturating_sub(1);
            found.push((line, split(group.stream(), first_line)));
        }
        find(group.stream(), first_line, found);
    }
}

/// `pattern = future [, if cond] => handler,` for each arm; `else => …` and `biased;` skipped.
fn split(stream: TokenStream, first_line: usize) -> Vec<Arm> {
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    let mut arms = Vec::new();
    let mut at = 0_usize;
    while at < trees.len() {
        // The pattern runs to a lone `=` (not `==`, not `=>`).
        let start = at;
        let mut equals = None;
        while let Some(tree) = trees.get(at) {
            if let TokenTree::Punct(p) = tree {
                let next_is = |c: char| matches!(trees.get(at.saturating_add(1)), Some(TokenTree::Punct(n)) if n.as_char() == c);
                if p.as_char() == '=' && p.spacing() == Spacing::Alone {
                    equals = Some(at);
                    break;
                }
                if p.as_char() == '=' && next_is('>') {
                    break; // `else => …`
                }
                if p.as_char() == ';' {
                    break; // `biased;`
                }
            }
            at = at.saturating_add(1);
        }
        let Some(equals) = equals else {
            at = skip_arm(&trees, at);
            continue;
        };
        // The future runs to `=>`, or to `, if` for a precondition.
        let mut end = equals.saturating_add(1);
        while let Some(tree) = trees.get(end) {
            let arrow = matches!(tree, TokenTree::Punct(p) if p.as_char() == '=')
                && matches!(trees.get(end.saturating_add(1)), Some(TokenTree::Punct(n)) if n.as_char() == '>');
            let guard = matches!(tree, TokenTree::Punct(p) if p.as_char() == ',')
                && matches!(trees.get(end.saturating_add(1)), Some(TokenTree::Ident(i)) if i == "if");
            if arrow || guard {
                break;
            }
            end = end.saturating_add(1);
        }
        let text = |from: usize, to: usize| -> String {
            trees
                .get(from..to)
                .unwrap_or_default()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(" ")
        };
        let line = trees
            .get(start)
            .map_or(0, |tree| tree.span().start().line)
            .saturating_add(first_line)
            .saturating_sub(1);
        let future_trees = trees.get(equals.saturating_add(1)..end).unwrap_or_default();
        arms.push(Arm {
            line,
            pattern: compact(&text(start, equals)),
            future: compact(&text(equals.saturating_add(1), end)),
            verdict: verdict(future_trees),
        });
        at = skip_arm(&trees, end);
    }
    arms
}

/// The index just after the arm that `from` is in: past its `=>` and its handler, to the
/// top-level `,` that ends it.
fn skip_arm(trees: &[TokenTree], from: usize) -> usize {
    let mut at = from;
    while let Some(tree) = trees.get(at) {
        if matches!(tree, TokenTree::Punct(p) if p.as_char() == '=')
            && matches!(trees.get(at.saturating_add(1)), Some(TokenTree::Punct(n)) if n.as_char() == '>')
        {
            at = at.saturating_add(2);
            // The handler: a block, or an expression to the next `,`.
            if matches!(trees.get(at), Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Brace)
            {
                at = at.saturating_add(1);
                if matches!(trees.get(at), Some(TokenTree::Punct(p)) if p.as_char() == ',') {
                    at = at.saturating_add(1);
                }
                return at;
            }
            while let Some(tree) = trees.get(at) {
                at = at.saturating_add(1);
                if matches!(tree, TokenTree::Punct(p) if p.as_char() == ',') {
                    return at;
                }
            }
            return at;
        }
        if matches!(tree, TokenTree::Punct(p) if p.as_char() == ';') {
            return at.saturating_add(1);
        }
        at = at.saturating_add(1);
    }
    at
}

/// What tokio documents about the future: by the last method it calls (`.await` aside).
fn verdict(future: &[TokenTree]) -> String {
    let methods: Vec<String> = future
        .windows(2)
        .filter_map(|pair| match pair {
            [TokenTree::Punct(dot), TokenTree::Ident(name)]
                if dot.as_char() == '.' && name != "await" =>
            {
                Some(name.to_string())
            }
            _ => None,
        })
        .collect();
    let named: Vec<String> = future
        .iter()
        .filter_map(|tree| match tree {
            TokenTree::Ident(ident) => Some(ident.to_string()),
            TokenTree::Group(_) | TokenTree::Punct(_) | TokenTree::Literal(_) => None,
        })
        .collect();
    let last = methods.last().or_else(|| named.last());
    match last.map(String::as_str) {
        Some(name) if SAFE.contains(&name) => format!("cancel safe ({name})"),
        Some(name) => UNSAFE
            .iter()
            .find(|(unsafe_name, _)| *unsafe_name == name)
            .map_or_else(
                || format!("unknown: check that `{name}` is cancel safe"),
                |(_, loses)| format!("NOT cancel safe ({name}: a cancel loses {loses})"),
            ),
        None => "unknown: check it is cancel safe".to_owned(),
    }
}

fn compact(text: &str) -> String {
    let joined = text
        .replace(" . ", ".")
        .replace(" (", "(")
        .replace("( ", "(")
        .replace(" )", ")")
        .replace(" ,", ",")
        .replace("& ", "&")
        .replace(":: ", "::")
        .replace(" ::", "::");
    let cut: String = joined.chars().take(70).collect();
    if joined.chars().count() > 70 {
        format!("{cut}…")
    } else {
        cut
    }
}

/// What a function's body awaits, judged by the same table: `Some(verdict)` when every await
/// is known (all safe, or one not), `None` when an await is unknown too.
pub(crate) fn body_verdict(body: &str) -> Option<String> {
    let stream = TokenStream::from_str(body).ok()?;
    let mut awaited: Vec<String> = Vec::new();
    collect_awaits(stream, &mut awaited);
    if awaited.is_empty() {
        return Some("cancel safe (its body awaits nothing)".to_owned());
    }
    if let Some((name, loses)) = awaited
        .iter()
        .find_map(|name| UNSAFE.iter().find(|(unsafe_name, _)| unsafe_name == name))
    {
        return Some(format!(
            "NOT cancel safe (its body awaits {name}: a cancel loses {loses})"
        ));
    }
    awaited
        .iter()
        .all(|name| SAFE.contains(&name.as_str()))
        .then(|| format!("cancel safe (its body awaits only {})", awaited.join(", ")))
}

/// The method names directly before each `.await` in a body.
fn collect_awaits(stream: TokenStream, awaited: &mut Vec<String>) {
    let trees: Vec<TokenTree> = stream.into_iter().collect();
    for (at, tree) in trees.iter().enumerate() {
        if let TokenTree::Group(group) = tree {
            collect_awaits(group.stream(), awaited);
        }
        let is_await = matches!(tree, TokenTree::Ident(ident) if ident == "await")
            && matches!(at.checked_sub(1).and_then(|b| trees.get(b)), Some(TokenTree::Punct(p)) if p.as_char() == '.');
        if !is_await {
            continue;
        }
        // `.name(args).await`: the name two or three trees before the `.await`.
        let before = at.saturating_sub(1);
        let name = match (
            before.checked_sub(1).and_then(|b| trees.get(b)),
            before.checked_sub(2).and_then(|b| trees.get(b)),
        ) {
            (Some(TokenTree::Group(_)), Some(TokenTree::Ident(name)))
            | (Some(TokenTree::Ident(name)), _) => Some(name.to_string()),
            _ => None,
        };
        if let Some(name) = name
            && !awaited.contains(&name)
        {
            awaited.push(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{arms, body_verdict};

    #[test]
    fn a_workspace_future_is_judged_by_what_its_body_awaits() {
        assert_eq!(
            body_verdict("async fn read_frame(&mut self) { loop { if 0 == self.stream.read_buf(&mut self.buffer).await? { return; } } }").as_deref(),
            Some("cancel safe (its body awaits only read_buf)")
        );
        assert_eq!(
            body_verdict("async fn f(&mut self) { self.s.read_exact(&mut b).await?; }").as_deref(),
            Some(
                "NOT cancel safe (its body awaits read_exact: a cancel loses the bytes read so far)"
            )
        );
        assert_eq!(body_verdict("async fn f() { other().await }"), None);
    }

    #[test]
    fn each_arm_gets_its_future_and_what_tokio_says_of_it() {
        let source = "async fn run(&mut self) {\n    tokio::select! {\n        biased;\n        msg = self.rx.recv() => { handle(msg) }\n        n = self.sock.read_exact(&mut buf) => n?,\n        _ = shutdown.cancelled(), if armed => return,\n        res = custom_thing() => {}\n        else => {}\n    }\n}\n";
        let found = arms(source, 10);
        assert_eq!(found.len(), 1);
        let (line, arms) = &found[0];
        assert_eq!(*line, 11);
        let summary: Vec<(usize, &str, &str, &str)> = arms
            .iter()
            .map(|arm| {
                (
                    arm.line,
                    arm.pattern.as_str(),
                    arm.future.as_str(),
                    arm.verdict.as_str(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (13, "msg", "self.rx.recv()", "cancel safe (recv)"),
                (
                    14,
                    "n",
                    "self.sock.read_exact(&mut buf)",
                    "NOT cancel safe (read_exact: a cancel loses the bytes read so far)"
                ),
                (15, "_", "shutdown.cancelled()", "cancel safe (cancelled)"),
                (
                    16,
                    "res",
                    "custom_thing()",
                    "unknown: check that `custom_thing` is cancel safe"
                ),
            ]
        );
    }
}
