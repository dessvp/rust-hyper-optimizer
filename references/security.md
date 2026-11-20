# Security: every input is hostile

That includes the network, files, environment variables, upstream responses and rows
read back from the database.

## Rules

- **Bound before you allocate or loop.** Body size (`RequestBodyLimitLayer`), frame size
  (`max_frame_length`), collection lengths and page sizes (bounded newtypes), string
  lengths (`nutype` `len_char_max`), recursion depth, header counts, upstream response
  size (`http.md`). A length field from the wire is checked against a cap before it is
  used to reserve memory.
- **Parse into types at the boundary**, then trust the type. `TryFrom<Dto>`,
  `Order::restore` for database rows. `deny_unknown_fields` on every request DTO, and
  read bodies through `ApiJson` (`http.md`): serde alone accepts a positional array for
  any struct, which bypasses the field names entirely.
- **No `as`.** `From` when lossless, `TryFrom` + `?` otherwise.
- **Arithmetic on input is checked.** `checked_*` then `?`. A `Duration` or count that came
  from outside can overflow `Instant + Duration` and friends.
- **Secrets** are `SecretString` / `SecretBox<T>` (redacted `Debug`, wiped on drop). Read
  them with `expose_secret()` at the single point of use. Compare with
  `subtle::ConstantTimeEq`. Never put them in errors, logs, spans, metrics, URLs or
  command-line parser messages (see `Secret` in `example/crates/app/src/config.rs`).
- **An empty secret must not authenticate.** Validate configured keys at startup
  (`ApiKey::new` rejects short keys).
- **Hash-map keys from clients** use the default std hasher (keyed, HashDoS resistant).
  Fast unkeyed hashers are for trusted keys only.
- **SQL is parameterised**, always: `query!` with binds.
- **Errors shown to clients say what they did wrong, never what went wrong inside.**
- **`unsafe` is forbidden.** If a measured hot path needs it: a separate crate that does
  nothing else, its own `[lints]` table with `unsafe_code = "deny"` and a `// SAFETY:`
  comment per block, listed in `LINT_EXEMPT`, with a Kani proof and Miri in the gate
  (the gate runs Miri automatically for any crate that contains `unsafe`).
- **Supply chain**: `deny.toml` bans OpenSSL and native-tls, unknown registries and git
  sources, yanked crates and known advisories, and allows permissive licenses only.

## Passwords

Argon2id costs tens of milliseconds of CPU by design. Call these through `offload`
(`async.md`), never directly inside an async fn.

```rust
use argon2::Argon2;
use argon2::password_hash::phc::PasswordHash;
use argon2::password_hash::{PasswordHasher, PasswordVerifier};
use secrecy::{ExposeSecret, SecretString};

/// Hashes a password into a PHC string (Argon2id, random salt).
pub fn hash_password(password: &SecretString) -> Result<String, argon2::password_hash::Error> {
    let hash = Argon2::default().hash_password(password.expose_secret().as_bytes())?;
    Ok(hash.to_string())
}

/// Checks a password against a stored PHC string. Any failure is just `false`.
#[must_use]
pub fn verify_password(password: &SecretString, stored: &str) -> bool {
    PasswordHash::new(stored).is_ok_and(|hash| {
        Argon2::default().verify_password(password.expose_secret().as_bytes(), &hash).is_ok()
    })
}
```

## Key material

```rust
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, ZeroizeOnDrop};

/// A symmetric key that is wiped from memory when dropped and never printed.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct SessionKey([u8; 32]);

impl SessionKey {
    /// Wraps raw key bytes.
    #[must_use]
    pub const fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Constant-time comparison: timing does not reveal how many bytes matched.
    #[must_use]
    pub fn matches(&self, candidate: &[u8; 32]) -> bool {
        self.0.ct_eq(candidate).into()
    }
}
```
