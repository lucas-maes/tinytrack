# Contributing to tinytrack

`tinytrack` follows a minimalist, terminal-first philosophy: keep the codebase small, flat, fast, and easy to read in a single sitting.

## Guidelines

- **Minimalism first.** Before adding a dependency, ask whether it can be written cleanly in std Rust.
- **Keep it flat.** Avoid unnecessary abstractions, trait hierarchies, or multi-crate sprawl.
- **Test with zero warnings.** Run `cargo test` and `cargo build --release` locally and ensure all unit & integration tests pass with zero warnings.
- **Preserve the storage invariants.** Never introduce SQLite or file locks on shared storage, never pass raw keys or tokens via CLI arguments, and never break local macOS/Linux CPU-only builds.

## Pull Request Requirement: Visual Proof

**Every PR must include a GIF or screenshot illustrating the change** so reviewers can verify the behavior at a glance:

- For TUI, plot, theme, or layout changes: attach a short GIF or before/after screenshot showing the new behavior in a terminal.
- For CLI, converter, or API changes: attach a screenshot or terminal capture of the command output / test run.

PRs without visual proof may be asked to add one before review.

See [AGENT.md](AGENT.md) for the full design philosophy and engineering invariants.
