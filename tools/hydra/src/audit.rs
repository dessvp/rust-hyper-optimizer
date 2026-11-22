//! The gate's design rules that need no compiler, checked in milliseconds so the model hears
//! about them before it spends a full gate run. The gate runs the same two rules in bash
//! (`step_arch` in the template's `gate.sh`); the self-test checks that both agree.
//!
//! - **Machine:** a `domain` crate that has a state machine (`lifecycle!`, a typestate
//!   `PhantomData<…>` marker, or a `#[repr(u8)]` enum) says which pattern and why, in its
//!   crate docs: `//! Machine: <pattern> because <reason>`.
//! - **Ownership:** `adapters` and `app` own their data. A public struct, enum, trait or
//!   type alias there has no lifetime parameter, unless a `kit:borrow <reason>` comment sits
//!   directly above it.
//! - **Unsafe:** `unsafe_code` is lowered (`#[allow]`, `#[expect]`) only in a crate that
//!   declares `[package.metadata.kit] unsafe = "audited"`.

use std::fmt::Write as _;
use std::path::{Component, Path};
use std::time::Instant;

use rayon::prelude::*;

use crate::error::Report;
use crate::fingerprint::elapsed;
use crate::walk;

/// Which layer of the workspace a source file belongs to, from its path: the directory that
/// holds `src`, named `domain`, `adapters` or `app`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Layer {
    Domain,
    Adapters,
    App,
}

pub(crate) fn run(repo: &Path, started: Instant) -> Report {
    let files = walk::files(repo, |path| path.extension().is_some_and(|e| e == "rs"));
    // The reference copy of the example in docs/ and agent worktrees in .claude/ are not the
    // workspace; the gate leaves them out too.
    let layered: Vec<(Layer, &Path)> = files
        .iter()
        .filter(|relative| !relative.starts_with("docs") && !relative.starts_with(".claude"))
        .filter_map(|relative| layer_of(repo, relative).map(|layer| (layer, relative.as_path())))
        .collect();
    let sources: Vec<(Layer, String, String)> = layered
        .par_iter()
        .filter_map(|(layer, relative)| {
            let text = std::fs::read_to_string(repo.join(relative)).ok()?;
            Some((*layer, relative.display().to_string(), text))
        })
        .collect();

    let mut problems: Vec<String> = Vec::new();
    problems.extend(unaudited_unsafe(repo, &files));
    problems.extend(machine_problem(&sources));
    for (layer, name, text) in &sources {
        if *layer != Layer::Domain {
            problems.extend(borrowed_types(name, text));
        }
    }
    problems.sort();

    let mut out = String::new();
    for problem in &problems {
        // Writing to a String cannot fail.
        writeln!(out, "{problem}").ok();
    }
    write!(
        out,
        "audit {} design-rule problem(s) in {} files (the rules clippy cannot check; lints are hydra_check's) {}",
        problems.len(),
        files
            .iter()
            .filter(|relative| !relative.starts_with("docs") && !relative.starts_with(".claude"))
            .count(),
        elapsed(started)
    )
    .ok();
    Report {
        text: out,
        code: u8::from(!problems.is_empty()),
    }
}

/// The layer of a source file: the role of the crate that holds its `src` directory, as the
/// gate decides it (`[package.metadata.kit] role`, else the crate's name when that is
/// `domain`, `adapters` or `app`).
fn layer_of(repo: &Path, relative: &Path) -> Option<Layer> {
    let parts: Vec<&str> = relative
        .components()
        .filter_map(|part| match part {
            Component::Normal(name) => name.to_str(),
            Component::Prefix(_)
            | Component::RootDir
            | Component::CurDir
            | Component::ParentDir => None,
        })
        .collect();
    let at = parts.iter().position(|part| *part == "src")?;
    let crate_dir: std::path::PathBuf = parts.iter().take(at).collect();
    let manifest = std::fs::read_to_string(repo.join(crate_dir).join("Cargo.toml")).ok()?;
    match crate::roles::role(&manifest)? {
        crate::roles::Role::Domain => Some(Layer::Domain),
        crate::roles::Role::Adapters => Some(Layer::Adapters),
        crate::roles::Role::App => Some(Layer::App),
        crate::roles::Role::Other => None,
    }
}

/// `#[allow(unsafe_code)]` or `#[expect(unsafe_code, …)]` in a crate that does not declare
/// `[package.metadata.kit] unsafe = "audited"`: unsafe is denied, and only a crate that says
/// it cannot do without it may lower the lint.
fn unaudited_unsafe(repo: &Path, files: &[std::path::PathBuf]) -> Vec<String> {
    files
        .par_iter()
        .filter(|relative| !relative.starts_with("docs") && !relative.starts_with(".claude"))
        .filter_map(|relative| {
            let parts: Vec<&std::ffi::OsStr> = relative.iter().collect();
            let at = parts.iter().position(|part| *part == "src")?;
            let crate_dir: std::path::PathBuf = parts.iter().take(at).collect();
            let text = std::fs::read_to_string(repo.join(relative)).ok()?;
            let lines: Vec<&str> = text.lines().collect();
            let found: Vec<usize> = (0..lines.len())
                .filter(|at| lowers_unsafe(&lines, *at))
                .map(|at| at.saturating_add(1))
                .collect();
            if found.is_empty() {
                return None;
            }
            let manifest =
                std::fs::read_to_string(repo.join(&crate_dir).join("Cargo.toml")).unwrap_or_default();
            (!declares_audited(&manifest)).then(|| {
                found
                    .iter()
                    .map(|line| {
                        format!(
                            "{}:{line}: lowers unsafe_code without declaring itself audited: add [package.metadata.kit] unsafe = \"audited\" to its Cargo.toml when unsafe is the only way, or remove the unsafe code",
                            relative.display()
                        )
                    })
                    .collect::<Vec<_>>()
            })
        })
        .flatten()
        .collect()
}

/// Whether line `at` opens an attribute that lowers `unsafe_code`: `#[allow(` or
/// `#![expect(` naming it on that line or the next two (as the gate reads it).
fn lowers_unsafe(lines: &[&str], at: usize) -> bool {
    let Some(line) = lines.get(at).map(|line| line.trim_start()) else {
        return false;
    };
    let opens = (line.starts_with("#[") || line.starts_with("#!["))
        && (line.contains("allow(") || line.contains("expect("));
    opens
        && lines
            .iter()
            .skip(at)
            .take(3)
            .any(|next| next.contains("unsafe_code"))
}

/// `[package.metadata.kit]` says `unsafe = "audited"`.
fn declares_audited(manifest: &str) -> bool {
    let mut in_kit = false;
    for line in manifest.lines().map(str::trim) {
        if line.starts_with('[') {
            in_kit = line == "[package.metadata.kit]";
        } else if in_kit && line.replace(' ', "") == "unsafe=\"audited\"" {
            return true;
        }
    }
    false
}

/// A domain crate with a state machine but no `Machine: … because …` line in its docs.
fn machine_problem(sources: &[(Layer, String, String)]) -> Option<String> {
    let domain: Vec<&(Layer, String, String)> = sources
        .iter()
        .filter(|(layer, _, _)| *layer == Layer::Domain)
        .collect();
    let machine = domain.iter().find(|(_, _, text)| has_machine(text))?;
    let named = domain.iter().any(|(_, _, text)| names_machine(text));
    (!named).then(|| {
        format!(
            "{}: a state machine, but no `//! Machine: <pattern> because <reason>` line in the \
             domain crate docs (docs/rust-kit/design-locks.md says how to choose)",
            machine.1
        )
    })
}

fn has_machine(text: &str) -> bool {
    text.contains("lifecycle!") || text.contains("PhantomData<") || text.contains("repr(u8)")
}

fn names_machine(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_start();
        line.starts_with("//!") && line.contains("Machine:") && line.contains("because")
    })
}

/// Public types with a lifetime parameter and no `kit:borrow` comment above them.
fn borrowed_types(name: &str, text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut excused = false;
    for (index, line) in text.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("//") || trimmed.starts_with("#[") {
            if trimmed.contains("kit:borrow") {
                excused = true;
            }
            continue;
        }
        if declares_borrowing_type(trimmed) && !excused && !trimmed.contains("kit:borrow") {
            found.push(format!(
                "{name}:{}: public type with a lifetime parameter in a layer that owns its \
                 data (own it, or put `// kit:borrow <reason>` above it): {}",
                index.saturating_add(1),
                trimmed.chars().take(70).collect::<String>()
            ));
        }
        excused = false;
    }
    found
}

fn declares_borrowing_type(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("pub ") else {
        return false;
    };
    let rest = rest.trim_start();
    let after = ["struct ", "enum ", "trait ", "type "]
        .iter()
        .find_map(|keyword| rest.strip_prefix(keyword));
    let Some(after) = after else { return false };
    let name_len = after
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(after.len());
    let tail = after.get(name_len..).unwrap_or("");
    tail.strip_prefix('<')
        .is_some_and(|generics| generics.trim_start().starts_with('\''))
}

#[cfg(test)]
mod tests {
    use super::{borrowed_types, declares_borrowing_type, has_machine, names_machine, run};
    use std::time::Instant;

    fn write(dir: &std::path::Path, file: &str, text: &str) {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn the_reference_copy_in_docs_does_not_satisfy_the_machine_rule() {
        let dir = std::env::temp_dir().join(format!("hydra-audit-docs-{}", std::process::id()));
        write(
            &dir,
            "crates/domain/Cargo.toml",
            "[package]\nname = \"domain\"\n",
        );
        write(
            &dir,
            "crates/domain/src/lib.rs",
            "lifecycle::lifecycle! {}\n",
        );
        write(
            &dir,
            "docs/rust-kit/example/crates/domain/src/lib.rs",
            "//! Machine: x because y\nlifecycle::lifecycle! {}\n",
        );
        let report = run(&dir, Instant::now());
        assert_eq!(report.code, 1, "{}", report.text);
        assert!(
            report.text.contains("crates/domain/src/lib.rs"),
            "{}",
            report.text
        );
        write(
            &dir,
            "crates/domain/src/lib.rs",
            "//! Machine: m because r\nlifecycle::lifecycle! {}\n",
        );
        assert_eq!(run(&dir, Instant::now()).code, 0);
    }

    #[test]
    fn the_role_not_the_name_decides_which_rules_apply() {
        let dir = std::env::temp_dir().join(format!("hydra-audit-roles-{}", std::process::id()));
        // A pure core under another name is held to the Machine rule.
        write(
            &dir,
            "crates/core/Cargo.toml",
            "[package]\nname = \"matching-core\"\n[package.metadata.kit]\nrole = \"domain\"\n",
        );
        write(&dir, "crates/core/src/lib.rs", "lifecycle::lifecycle! {}\n");
        // An edge under another name owns its data.
        write(
            &dir,
            "crates/gateway/Cargo.toml",
            "[package]\nname = \"gateway\"\n[package.metadata.kit]\nrole = \"adapters\"\n",
        );
        write(
            &dir,
            "crates/gateway/src/lib.rs",
            "pub struct View<'a>(&'a str);\n",
        );
        // A crate named app that declares itself `other` is not checked.
        write(
            &dir,
            "crates/app/Cargo.toml",
            "[package]\nname = \"app\"\n[package.metadata.kit]\nrole = \"other\"\n",
        );
        write(
            &dir,
            "crates/app/src/lib.rs",
            "pub struct Free<'a>(&'a str);\n",
        );
        let report = run(&dir, Instant::now());
        assert_eq!(report.code, 1, "{}", report.text);
        assert!(
            report.text.contains("crates/core/src/lib.rs"),
            "{}",
            report.text
        );
        assert!(
            report.text.contains("crates/gateway/src/lib.rs:1"),
            "{}",
            report.text
        );
        assert!(!report.text.contains("crates/app/"), "{}", report.text);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_lifetime_parameter_on_a_public_type_is_found() {
        assert!(declares_borrowing_type("pub struct View<'a> {"));
        assert!(declares_borrowing_type("pub enum Cow2< 'a, T> {"));
        assert!(declares_borrowing_type("pub trait Visitor<'v> {"));
        assert!(declares_borrowing_type("pub type Ref<'a> = &'a str;"));
        assert!(!declares_borrowing_type("pub struct Plain<T> {"));
        assert!(!declares_borrowing_type("struct Private<'a> {"));
        assert!(!declares_borrowing_type("pub fn f<'a>(x: &'a str) {"));
    }

    #[test]
    fn the_comment_above_excuses_one_item_only() {
        let text = "\
// kit:borrow wraps a borrowed error for display
pub struct Chain<'a>(&'a str);
pub struct Other<'a>(&'a str);
";
        let found = borrowed_types("x.rs", text);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found
                .first()
                .is_some_and(|line| line.starts_with("x.rs:3:"))
        );
    }

    #[test]
    fn the_comment_may_sit_above_the_attributes() {
        let text = "// kit:borrow reason\n#[derive(Debug)]\npub struct Chain<'a>(&'a str);\n";
        assert_eq!(borrowed_types("x.rs", text), Vec::<String>::new());
    }

    #[test]
    fn machines_and_their_naming_line() {
        assert!(has_machine("lifecycle::lifecycle! {"));
        assert!(has_machine("#[repr(u8)]\npub enum S { A }"));
        assert!(has_machine("struct S<T>(PhantomData<T>);"));
        assert!(!has_machine("pub struct Plain;"));
        assert!(names_machine(
            "//! Machine: lifecycle! table because it is stored.\n"
        ));
        assert!(!names_machine("//! Machine: lifecycle! table\n"));
        assert!(!names_machine("// Machine: x because y\n"));
    }
}
