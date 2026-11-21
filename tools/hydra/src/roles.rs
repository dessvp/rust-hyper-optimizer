//! A crate's role, read from its manifest exactly as the gate reads it from `cargo metadata`:
//! `[package.metadata.kit] role = "<role>"`, else the crate's name when that is `domain`,
//! `adapters` or `app`, else `other`. The rules of the gate follow the role, never the name.

/// What a crate is for, and so which design rules apply to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    /// Pure logic: names its state machine, depends on no I/O.
    Domain,
    /// The I/O edge: owns its data.
    Adapters,
    /// A binary's composition root: owns its data.
    App,
    /// None of the layer rules.
    Other,
}

impl Role {
    fn parse(text: &str) -> Option<Self> {
        match text {
            "domain" => Some(Self::Domain),
            "adapters" => Some(Self::Adapters),
            "app" => Some(Self::App),
            "other" => Some(Self::Other),
            _ => None,
        }
    }

    /// The name the gate and the manifests use.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Domain => "domain",
            Self::Adapters => "adapters",
            Self::App => "app",
            Self::Other => "other",
        }
    }
}

/// The role a `Cargo.toml` declares or implies; `None` for a manifest without a package
/// (a virtual workspace root) or with a role the gate does not know (the gate reports that).
pub(crate) fn role(manifest: &str) -> Option<Role> {
    let mut section = "";
    let mut name: Option<&str> = None;
    let mut declared: Option<&str> = None;
    for line in manifest.lines() {
        let line = line.trim();
        if let Some(header) = line.strip_prefix('[') {
            section = header.trim_end_matches(']').trim();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value
            .split('#')
            .next()
            .unwrap_or("")
            .trim()
            .trim_matches('"');
        match (section, key.trim()) {
            ("package", "name") => name = Some(value),
            ("package.metadata.kit", "role") => declared = Some(value),
            _ => {}
        }
    }
    if let Some(text) = declared {
        return Role::parse(text);
    }
    Some(Role::parse(name?).unwrap_or(Role::Other))
}

#[cfg(test)]
mod tests {
    use super::{Role, role};

    #[test]
    fn the_name_decides_only_when_nothing_is_declared() {
        assert_eq!(role("[package]\nname = \"domain\"\n"), Some(Role::Domain));
        assert_eq!(role("[package]\nname = \"app\"\n"), Some(Role::App));
        assert_eq!(role("[package]\nname = \"engine\"\n"), Some(Role::Other));
        assert_eq!(role("[package]\nname = \"other\"\n"), Some(Role::Other));
    }

    #[test]
    fn a_declared_role_wins_over_the_name() {
        let core = "[package]\nname = \"matching-core\"\n\n[package.metadata.kit]\nrole = \"domain\" # pure\n";
        assert_eq!(role(core), Some(Role::Domain));
        let renamed = "[package]\nname = \"domain\"\n[package.metadata.kit]\nrole = \"other\"\n";
        assert_eq!(role(renamed), Some(Role::Other));
    }

    #[test]
    fn no_package_or_an_unknown_role_has_none() {
        assert_eq!(role("[workspace]\nmembers = []\n"), None);
        assert_eq!(
            role("[package]\nname = \"x\"\n[package.metadata.kit]\nrole = \"core\"\n"),
            None
        );
    }
}
