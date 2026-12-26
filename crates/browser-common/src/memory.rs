//! Memory accounting trait implemented by cache and engine subsystems.

/// Estimate of bytes retained by a value.
///
/// Used by `about:memory`, suspend decisions and memory regression tests.
/// Implementations should approximate heap allocations (capacities where cheap)
/// and include inline struct size where practical.
pub trait MemoryUsage {
    /// Estimated retained bytes.
    fn estimated_bytes(&self) -> usize;
}
