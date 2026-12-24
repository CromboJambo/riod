# Vendored: crabjar-guard

Snapshot of `crabjar/crates/guard` for riod's hermetic builds (ADR-019 Phase 2, option 3).

- **Source**: https://github.com/CromboJambo/crabjar.git @ `8863a55976707abea858f84c778f578975a9125b` (2026-12-24)
- **Crate version**: 0.1.0 — standalone: workspace-inherited deps rewritten to pinned versions matching crabjar's workspace at snapshot time; edition 2024 preserved from source.
- **Why vendored**: riod previously depended on this crate via `git = "https://github.com/CromboJambo/crabjar.git", branch = "main"` — a moving-branch dep on an unpublished crate. crane's `vendor-cargo-deps` cannot vendor git deps hermetically (symlinks the package into a separate store path that dangles inside the build sandbox). Diagnosis + options: ADR-019 Phase 2 log in the crabjar repo.
- **Surface riod uses**: `PolicyChain::new`, `TrustResolver::new`/`resolve`, `RequestedTrust::working`, `TrustResolution.effective.{layer, confidence, allows_auto_execute}` — all in `src/guard_integration.rs`.
- **Sync discipline**: this is a snapshot, not a live checkout. When guard's trust API changes in crabjar and riod needs the change, re-copy the crate, update the rev above, and re-run `cargo test`. Drift is compile-time visible because riod pins its API surface.
- **Upgrade path**: when the fleet Gitea runs a cargo registry (ADR-019 option 3b), prefer publishing guard there and depending on it by version — then delete this directory.
- **Removed from snapshot**: `guard.db` (runtime state, not source), `AGENTS.md` (crabjar-internal agent guidance).