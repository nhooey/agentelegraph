//! Runtime workaround guards for Antigravity CLI (`agy`).
//!
//! Each guard is paired with an upstream retirement canary in
//! `src/canaries/` (`check-agy-workarounds`). When a canary reports exit
//! code `1` (upstream fixed), remove the guard and its probe together.

pub mod version;
