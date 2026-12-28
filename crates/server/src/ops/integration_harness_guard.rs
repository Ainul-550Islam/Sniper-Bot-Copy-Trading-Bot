//! Self-contained integration-harness contract (`docs/KNOWN-LIMITATIONS.md` #58).
//!
//! Two pre-existing environment requirements used to break the integration
//! gate for anyone who did not supply them externally:
//!
//! * `crates/core/tests/broadcast_reservation_sweep_pg.rs` panicked when
//!   `POSTGRES_URL` was absent; it now prints `NOT_RUN` and returns cleanly.
//! * `crates/module-copy/tests/event_pipeline.rs` overflowed the default 2 MiB
//!   Rust test thread and required `RUST_MIN_STACK=16777216`; all 7 tests now
//!   run inside `common::run_with_test_stack` (16 MiB dedicated thread).
//!
//! The real PostgreSQL harness was compiled and executed standalone
//! (`/home/user/integration-harness-env-gate-tests.txt`: 2/2 with
//! `POSTGRES_URL` unset + 2/2 with a blank value, clean `NOT_RUN`), and the
//! real stack helper passed 3/3 (`/home/user/copy-stack-guard-tests.txt`). This
//! std-only guard pins the source contracts so a future edit cannot silently
//! reintroduce an external environment requirement.

use std::fmt;

/// Expected number of tests in the copy pipeline harness.
pub const PIPELINE_TEST_COUNT: usize = 7;
/// Explicit stack size of the copy test thread (16 MiB).
pub const TEST_STACK_BYTES: &str = "16 * 1024 * 1024";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessViolation {
    /// A required source contract needle is missing.
    MissingContract(&'static str),
    /// The PostgreSQL harness panics or runs assertions without `POSTGRES_URL`.
    UngatedPostgresHarness,
    /// A copy pipeline test is not wrapped in the wide-stack helper.
    UnwrappedPipelineTest,
}

impl fmt::Display for HarnessViolation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MissingContract(needle) => {
                write!(f, "integration harness contract missing: {needle}")
            }
            Self::UngatedPostgresHarness => f.write_str(
                "PostgreSQL integration harness must gate on POSTGRES_URL and report NOT_RUN",
            ),
            Self::UnwrappedPipelineTest => {
                f.write_str("every copy pipeline test must run inside common::run_with_test_stack")
            }
        }
    }
}

impl std::error::Error for HarnessViolation {}

/// Verify both harnesses, the stack helper and the `main.rs` startup assert.
pub fn verify_integration_harness_source(
    pg_harness: &str,
    pipeline: &str,
    stack: &str,
    common: &str,
    main_src: &str,
) -> Result<(), HarnessViolation> {
    let needle = |src: &str, expected: &'static str| -> Result<(), HarnessViolation> {
        if src.contains(expected) {
            Ok(())
        } else {
            Err(HarnessViolation::MissingContract(expected))
        }
    };

    // Fail closed if the env gate is bypassed with expect(), or if any test
    // escapes the wide-stack wrapper and reintroduces RUST_MIN_STACK.
    if pg_harness.contains("std::env::var(\"POSTGRES_URL\").expect(")
        || !pg_harness.contains(".filter(|s| !s.is_empty())")
    {
        return Err(HarnessViolation::UngatedPostgresHarness);
    }
    if pipeline.contains("RUST_MIN_STACK") {
        return Err(HarnessViolation::UnwrappedPipelineTest);
    }

    for expected in [
        "std::env::var(\"POSTGRES_URL\")",
        "NOT_RUN: broadcast_reservation_sweep_pg",
        "return None;",
        "let Some(_db) = setup().await else {",
        "let Some(db) = setup().await else {",
    ] {
        needle(pg_harness, expected)?;
    }
    for expected in [
        "pub const TEST_STACK_BYTES: usize = 16 * 1024 * 1024;",
        ".stack_size(TEST_STACK_BYTES)",
        "pub fn run_on_test_stack",
        "std::panic::resume_unwind(payload)",
    ] {
        needle(stack, expected)?;
    }
    for expected in [
        "pub fn run_with_test_stack",
        "stack::run_on_test_stack",
        ".block_on(future)",
    ] {
        needle(common, expected)?;
    }
    needle(main_src, "verify_integration_harness_source(")?;
    let _ = TEST_STACK_BYTES;

    let tests = pipeline.matches("#[test]").count();
    let wrapped = pipeline.matches("common::run_with_test_stack(").count();
    if tests != PIPELINE_TEST_COUNT || wrapped != tests {
        return Err(HarnessViolation::UnwrappedPipelineTest);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(rel: &str) -> String {
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/").to_string() + rel)
            .unwrap_or_else(|e| panic!("cannot read {rel}: {e}"))
    }

    fn sources() -> (String, String, String, String, String) {
        (
            read("../../core/tests/broadcast_reservation_sweep_pg.rs"),
            read("../../module-copy/tests/event_pipeline.rs"),
            read("../../module-copy/tests/common/stack.rs"),
            read("../../module-copy/tests/common/mod.rs"),
            read("main.rs"),
        )
    }

    #[test]
    fn production_harnesses_are_self_contained() {
        let (pg, pipeline, stack, common, main) = sources();
        assert_eq!(
            verify_integration_harness_source(&pg, &pipeline, &stack, &common, &main),
            Ok(())
        );
    }

    #[test]
    fn postgres_harness_without_env_gate_is_refused() {
        let (pg, pipeline, stack, common, main) = sources();
        let bad = pg.replace(".filter(|s| !s.is_empty())", "");
        assert_eq!(
            verify_integration_harness_source(&bad, &pipeline, &stack, &common, &main),
            Err(HarnessViolation::UngatedPostgresHarness)
        );
    }

    #[test]
    fn postgres_harness_with_expect_gate_is_refused() {
        let (pg, pipeline, stack, common, main) = sources();
        let bad = pg.replace(
            "std::env::var(\"POSTGRES_URL\")\n        .ok()",
            "std::env::var(\"POSTGRES_URL\").expect(\"POSTGRES_URL\")",
        );
        assert_eq!(
            verify_integration_harness_source(&bad, &pipeline, &stack, &common, &main),
            Err(HarnessViolation::UngatedPostgresHarness)
        );
    }

    #[test]
    fn unwrapped_pipeline_test_is_refused() {
        let (pg, pipeline, stack, common, main) = sources();
        let bad = pipeline.replacen("common::run_with_test_stack(", "// unwrapped(", 1);
        assert_eq!(
            verify_integration_harness_source(&pg, &bad, &stack, &common, &main),
            Err(HarnessViolation::UnwrappedPipelineTest)
        );
    }

    #[test]
    fn rust_min_stack_requirement_is_refused() {
        let (pg, pipeline, stack, common, main) = sources();
        let bad = format!("// needs RUST_MIN_STACK=16777216\n{pipeline}");
        assert_eq!(
            verify_integration_harness_source(&pg, &bad, &stack, &common, &main),
            Err(HarnessViolation::UnwrappedPipelineTest)
        );
    }

    #[test]
    fn missing_wide_stack_helper_is_refused() {
        let (pg, pipeline, stack, common, main) = sources();
        let bad = stack.replace(".stack_size(TEST_STACK_BYTES)", "");
        assert_eq!(
            verify_integration_harness_source(&pg, &pipeline, &bad, &common, &main),
            Err(HarnessViolation::MissingContract(
                ".stack_size(TEST_STACK_BYTES)"
            ))
        );
    }

    #[test]
    fn error_messages_are_actionable() {
        assert!(HarnessViolation::UngatedPostgresHarness
            .to_string()
            .contains("POSTGRES_URL"));
        assert!(HarnessViolation::UnwrappedPipelineTest
            .to_string()
            .contains("run_with_test_stack"));
        assert!(HarnessViolation::MissingContract("x")
            .to_string()
            .contains("integration harness"));
    }
}
