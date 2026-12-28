//! Explicit wide-stack thread for copy-engine pipeline tests
//! (`docs/KNOWN-LIMITATIONS.md` #58).
//!
//! `crates/module-copy/tests/event_pipeline.rs` overflowed the Rust test
//! harness's default 2 MiB thread stack; the batch-20 gate worked around it
//! externally with `RUST_MIN_STACK=16777216`. This helper gives each test its
//! own 16 MiB stack in code, so the harness passes without caller-supplied
//! environment variables. `run_with_test_stack` in `super` builds the tokio
//! runtime inside this thread.
//!
//! `std`-only so the stack guarantee is measured standalone.

/// Stack size proven sufficient for the staged pipeline harness.
pub const TEST_STACK_BYTES: usize = 16 * 1024 * 1024;

/// Run `f` on a dedicated thread with [`TEST_STACK_BYTES`] of stack.
/// Panics from `f` are propagated to the caller unchanged.
pub fn run_on_test_stack<F, T>(f: F) -> T
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    std::thread::Builder::new()
        .name("wide-stack-test".into())
        .stack_size(TEST_STACK_BYTES)
        .spawn(f)
        .expect("spawn wide-stack test thread")
        .join()
        .unwrap_or_else(|payload| std::panic::resume_unwind(payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_stack_holds_an_eight_mib_local_frame() {
        let sum = run_on_test_stack(|| {
            // A local array larger than the 2 MiB default test-thread stack.
            // black_box prevents the compiler from optimizing it away.
            let frame = [0x5Au8; 8 * 1024 * 1024];
            std::hint::black_box(frame[frame.len() - 1]) as usize + frame.len()
        });
        assert_eq!(sum, 8 * 1024 * 1024 + 0x5A);
    }

    #[test]
    fn panics_propagate_back_to_the_test_thread() {
        let result = std::panic::catch_unwind(|| {
            run_on_test_stack(|| -> u32 { panic!("deliberate wide-stack panic") })
        });
        assert!(
            result.is_err(),
            "a panic inside the helper must not be swallowed"
        );
    }

    #[test]
    fn stack_size_is_explicitly_declared() {
        assert_eq!(TEST_STACK_BYTES, 16 * 1024 * 1024);
        let declared = std::hint::black_box(TEST_STACK_BYTES);
        assert!(declared >= 8 * 1024 * 1024);
    }
}
