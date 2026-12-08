---
state: implemented
needs: []
touches:
  - src/broker/mod.rs
  - src/core/model.rs
  - src/storage/sqlite.rs
  - Cargo.toml
observed-commit: 3f9764e
---

# Broker and core explicit state machines

## Observed state

Three core domain flows currently represent state transitions implicitly via branching over optional fields rather than exhaustive algebraic data types:
- `src/broker/mod.rs:786-885` resolves `wait_for_message` authentication and auto-registration through nested conditionals over session ID, secret, and transport binding.
- `src/core/model.rs:260-319` decides whether a `register` call creates a new session, refreshes an existing session, or reclaims an expired session name without a dedicated decision enum.
- `src/core/model.rs:537-549` represents message delivery status using separate nullable timestamp fields (`delivered_at`, `revoked_at`) where impossible combinations (such as both delivered and revoked) are only prevented by convention.
Additionally, `send_filtered_message` in `src/broker/mod.rs:544` takes ten positional parameters behind `#[allow(clippy::too_many_arguments)]`, and `src/storage/sqlite.rs:58-97` applies schema migrations through repeated `if current_version < N` blocks.

## Desired state

- `src/broker/mod.rs` models wait-authentication planning explicitly with `enum WaitAuthPlan { Bound, AutoRegister, AuthenticateOrRecover }` and exhaustive matching.
- `src/core/model.rs` models session registration lookup and decision explicitly with `ExistingSession<'a>` and `enum RegistrationDecision { CreateNew, RefreshExisting, ReclaimExpired }`.
- `src/core/model.rs` models message delivery lifecycle explicitly with `enum DeliveryStatus { Pending, Delivered { at }, Revoked { at } }`, preserving existing wire JSON and SQLite column compatibility via clean serde/storage mapping.
- `proptest` sequence oracles verify the `WaitAuthPlan`, `RegistrationDecision`, and `DeliveryStatus` state machines across randomized operation sequences so invalid transitions (such as revoking a delivered message or reclaiming a live session) are proven unreachable.
- `send_filtered_message` in `src/broker/mod.rs:544` accepts a typed `SendFilteredRequest` struct and drops `#[allow(clippy::too_many_arguments)]`.
- `src/storage/sqlite.rs:58-97` runs SQLite migrations from a declarative `const MIGRATIONS: &[(i64, &str)]` loop while keeping the existing `schema_migrations` table intact and fully compatible with existing user databases.

## Transition

- Introduce `enum WaitAuthPlan` in `src/broker/mod.rs:786-885` and refactor `wait_for_message` auth/recovery to dispatch exhaustively on the plan.
- Introduce `ExistingSession<'a>` and `enum RegistrationDecision` in `src/core/model.rs:260-319` and route registration validation through a pure decision function.
- Introduce `enum DeliveryStatus { Pending, Delivered { at }, Revoked { at } }` in `src/core/model.rs:537-549` with lossless conversion to/from SQLite columns and existing wire JSON representations.
- Add `proptest` sequence-oracle tests covering `WaitAuthPlan`, `RegistrationDecision`, and `DeliveryStatus` transitions.
- Replace `send_filtered_message`'s ten parameters in `src/broker/mod.rs:544` with `SendFilteredRequest` and remove `#[allow(clippy::too_many_arguments)]`.
- Replace the repeated `if current_version < N` blocks in `src/storage/sqlite.rs:58-97` with a `const MIGRATIONS: &[(i64, &str)]` loop preserving `schema_migrations` semantics, and verify migration tests on fresh and upgraded databases.
- Run `cargo test`, `cargo clippy --all-targets -- --deny warnings`, and `nix flake check`.
