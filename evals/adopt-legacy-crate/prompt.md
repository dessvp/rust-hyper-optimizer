---
tags: [rust-hyper-optimizer]
max_turns: 200
timeout_seconds: 3600
allowed_tools: [Read, Glob, Grep, Skill, Write, Edit, Bash]
---

This crate was written in a hurry and it can panic in several places. Harden it so it is
safe to run in production: no panics on bad input, typed errors, and nothing a reviewer
would send back. Keep the behaviour for valid input.

Input files: Cargo.toml, src/lib.rs
