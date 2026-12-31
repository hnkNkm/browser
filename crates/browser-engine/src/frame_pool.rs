//! Bounded per-tab recycling pool for full-frame RGBA8 pixel buffers.
//!
//! Frame buffers are viewport-sized (physical pixels × 4 bytes) and are
//! produced on every full paint or scroll-tile assembly. Returning replaced
//! frames to the owning tab engine lets the next frame reuse the same
//! allocation instead of zero-filling a fresh `Vec<u8>`.

use std::collections::VecDeque;

use browser_gfx::MAX_FRAME_PIXELS;

/// Maximum number of recycled buffers retained by one tab engine.
pub const FRAME_BUFFER_POOL_MAX_BUFFERS: usize = 4;
/// Normal steady-state total bytes retained by recycled buffers in one tab
/// engine (128 MiB). Two 5120×2880 frames (56.25 MiB each) or one 8K frame
/// (126.6 MiB) fit within this budget. One larger frame buffer (up to
/// [`FRAME_BUFFER_MAX_BYTES`]) may still be retained as the sole pooled buffer
/// so even larger frames can be reused without permanently raising the
/// steady-state budget.
pub const FRAME_BUFFER_POOL_MAX_BYTES: usize = 128 * 1024 * 1024;
/// Maximum byte length of a single frame buffer accepted for recycling
/// (64 MiPixel RGBA8 = 256 MiB, matching the rasterizer frame cap).
pub const FRAME_BUFFER_MAX_BYTES: usize = MAX_FRAME_PIXELS * 4;

/// Counters describing one [`FrameBufferPool`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameBufferPoolStats {
    /// Buffers accepted into the pool by `recycle`.
    pub recycled: u64,
    /// Buffers rejected by `recycle` because they were empty, not a whole
    /// number of RGBA pixels, or exceeded the pool/frame byte caps.
    pub rejected: u64,
    /// Oldest buffers dropped to stay within the buffer-count/byte caps.
    pub evicted: u64,
    /// `take` calls satisfied by an existing pooled buffer.
    pub reused: u64,
    /// `take` calls that allocated a fresh zeroed buffer.
    pub allocated: u64,
    /// Buffers currently retained by the pool.
    pub buffered: usize,
    /// Total retained buffer capacity in bytes.
    pub buffered_bytes: usize,
}

/// FIFO pool of recycled frame pixel buffers, bounded by buffer count and
/// total capacity. Buffers are matched by exact byte length so callers never
/// receive a partially initialized buffer.
pub(crate) struct FrameBufferPool {
    buffers: VecDeque<Vec<u8>>,
    bytes: usize,
    max_buffers: usize,
    max_bytes: usize,
    /// Largest single buffer accepted as the sole pooled entry (256 MiB in
    /// production; tests can lower it together with `max_bytes`).
    max_single_bytes: usize,
    stats: FrameBufferPoolStats,
}

impl Default for FrameBufferPool {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameBufferPool {
    pub(crate) const fn new() -> Self {
        Self {
            buffers: VecDeque::new(),
            bytes: 0,
            max_buffers: FRAME_BUFFER_POOL_MAX_BUFFERS,
            max_bytes: FRAME_BUFFER_POOL_MAX_BYTES,
            max_single_bytes: FRAME_BUFFER_MAX_BYTES,
            stats: FrameBufferPoolStats {
                recycled: 0,
                rejected: 0,
                evicted: 0,
                reused: 0,
                allocated: 0,
                buffered: 0,
                buffered_bytes: 0,
            },
        }
    }

    #[cfg(test)]
    pub(crate) fn with_limits(max_buffers: usize, max_bytes: usize) -> Self {
        let mut pool = Self::new();
        pool.max_buffers = max_buffers;
        pool.max_bytes = max_bytes;
        pool.max_single_bytes = max_bytes;
        pool
    }

    #[cfg(test)]
    pub(crate) fn with_budgets(
        max_buffers: usize,
        max_bytes: usize,
        max_single_bytes: usize,
    ) -> Self {
        let mut pool = Self::new();
        pool.max_buffers = max_buffers;
        pool.max_bytes = max_bytes;
        pool.max_single_bytes = max_single_bytes;
        pool
    }

    /// Return a buffer for later reuse. Empty, misaligned or oversized
    /// buffers are dropped and counted as rejected.
    ///
    /// Buffers larger than the normal `max_bytes` budget (for example frames
    /// beyond 8K-class) are accepted up to `max_single_bytes` as the sole
    /// pooled buffer, evicting any smaller buffers first so the normal steady
    /// state stays at the 128 MiB budget.
    pub(crate) fn recycle(&mut self, pixels: Vec<u8>) {
        let len = pixels.len();
        let bytes = pixels.capacity();
        if !valid_buffer_len(len) || bytes > self.max_single_bytes || self.max_buffers == 0 {
            self.stats.rejected = self.stats.rejected.saturating_add(1);
            return;
        }
        if bytes > self.max_bytes {
            while let Some(evicted) = self.buffers.pop_front() {
                self.bytes = self.bytes.saturating_sub(evicted.capacity());
                self.stats.evicted = self.stats.evicted.saturating_add(1);
            }
            self.bytes = bytes;
            self.buffers.push_back(pixels);
            self.stats.recycled = self.stats.recycled.saturating_add(1);
            return;
        }
        while self.buffers.len() >= self.max_buffers
            || self.bytes.saturating_add(bytes) > self.max_bytes
        {
            let Some(evicted) = self.buffers.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(evicted.capacity());
            self.stats.evicted = self.stats.evicted.saturating_add(1);
        }
        if self.buffers.len() >= self.max_buffers
            || self.bytes.saturating_add(bytes) > self.max_bytes
        {
            self.stats.rejected = self.stats.rejected.saturating_add(1);
            return;
        }
        self.bytes = self.bytes.saturating_add(bytes);
        self.buffers.push_back(pixels);
        self.stats.recycled = self.stats.recycled.saturating_add(1);
    }

    /// Take a zeroed buffer of exactly `len` bytes, reusing a pooled buffer of
    /// the same length when available.
    ///
    /// A reused buffer may contain stale pixel bytes: callers must overwrite
    /// every byte (the scroll-tile assembler copies every viewport byte, and
    /// the rasterizer clears the pixmap before drawing).
    pub(crate) fn take(&mut self, len: usize) -> Vec<u8> {
        if len == 0 || !valid_buffer_len(len) {
            return Vec::new();
        }
        if let Some(index) = self.buffers.iter().position(|buffer| buffer.len() == len)
            && let Some(buffer) = self.buffers.remove(index)
        {
            self.bytes = self.bytes.saturating_sub(buffer.capacity());
            self.stats.reused = self.stats.reused.saturating_add(1);
            return buffer;
        }
        self.stats.allocated = self.stats.allocated.saturating_add(1);
        vec![0u8; len]
    }

    /// Drop every retained buffer (used by memory trims and tab teardown).
    pub(crate) fn clear(&mut self) {
        self.buffers.clear();
        self.buffers.shrink_to_fit();
        self.bytes = 0;
    }

    pub(crate) fn estimated_bytes(&self) -> usize {
        self.bytes.saturating_add(
            self.buffers
                .capacity()
                .saturating_mul(std::mem::size_of::<Vec<u8>>()),
        )
    }

    pub(crate) fn stats(&self) -> FrameBufferPoolStats {
        let mut stats = self.stats;
        stats.buffered = self.buffers.len();
        stats.buffered_bytes = self.bytes;
        stats
    }
}

fn valid_buffer_len(len: usize) -> bool {
    len > 0 && len % 4 == 0 && len <= FRAME_BUFFER_MAX_BYTES
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn exact_length_reuse_and_fresh_allocation_on_mismatch() {
        let mut pool = FrameBufferPool::new();
        pool.recycle(vec![0xAA; 16]);
        let stats = pool.stats();
        assert_eq!(stats.recycled, 1);
        assert_eq!(stats.buffered, 1);
        assert_eq!(stats.buffered_bytes, 16);

        let reused = pool.take(16);
        assert_eq!(reused.len(), 16);
        assert!(reused.iter().all(|&byte| byte == 0xAA));
        let stats = pool.stats();
        assert_eq!(stats.reused, 1);
        assert_eq!(stats.allocated, 0);
        assert_eq!(stats.buffered, 0);
        assert_eq!(stats.buffered_bytes, 0);

        // A shorter/different length never receives the 16-byte buffer.
        let fresh = pool.take(12);
        assert_eq!(fresh.len(), 12);
        assert!(fresh.iter().all(|&byte| byte == 0));
        let stats = pool.stats();
        assert_eq!(stats.reused, 1);
        assert_eq!(stats.allocated, 1);

        // Taking an invalid length yields an empty buffer without allocating.
        assert!(pool.take(0).is_empty());
        assert!(pool.take(6).is_empty());
        assert_eq!(pool.stats().allocated, 1);
    }

    #[test]
    fn fifo_eviction_respects_max_buffers() {
        let mut pool = FrameBufferPool::with_limits(4, 1024);
        for len in [4usize, 8, 12, 16] {
            pool.recycle(vec![len as u8; len]);
        }
        assert_eq!(pool.stats().buffered, 4);
        assert_eq!(pool.stats().evicted, 0);

        pool.recycle(vec![0x20; 20]);
        let stats = pool.stats();
        assert_eq!(stats.buffered, 4);
        assert_eq!(stats.evicted, 1);
        assert_eq!(stats.recycled, 5);

        // FIFO: the oldest 4-byte buffer was evicted, so taking 4 bytes
        // allocates instead of reusing while the newer lengths remain pooled.
        assert_eq!(pool.take(4).len(), 4);
        assert_eq!(pool.stats().allocated, 1);
        assert_eq!(pool.take(8).len(), 8);
        assert_eq!(pool.stats().reused, 1);
        assert_eq!(pool.take(12).len(), 12);
        assert_eq!(pool.take(16).len(), 16);
        assert_eq!(pool.take(20).len(), 20);
        assert_eq!(pool.stats().reused, 4);
        assert_eq!(pool.stats().buffered, 0);
    }

    #[test]
    fn max_total_bytes_evicts_oldest_buffers() {
        let mut pool = FrameBufferPool::with_limits(4, 24);
        pool.recycle(vec![1u8; 8]);
        pool.recycle(vec![2u8; 12]);
        assert_eq!(pool.stats().buffered_bytes, 20);

        // 20 + 8 > 24: evict the oldest 8-byte buffer, leaving 12 + 8 = 20.
        pool.recycle(vec![3u8; 8]);
        let stats = pool.stats();
        assert_eq!(stats.buffered, 2);
        assert_eq!(stats.buffered_bytes, 20);
        assert_eq!(stats.evicted, 1);

        // A single buffer larger than the total cap is rejected without
        // evicting existing buffers.
        pool.recycle(vec![4u8; 28]);
        let stats = pool.stats();
        assert_eq!(stats.rejected, 1);
        assert_eq!(stats.buffered, 2);
        assert_eq!(stats.buffered_bytes, 20);
    }

    #[test]
    fn two_4k_frames_and_one_8k_frame_fit_within_budget() {
        // 5120×2880 (56.25 MiB) is retained twice, and 8K (~126.6 MiB) fits
        // once without falling back to the sole-large-buffer rule.
        let wide = 5120usize * 2880 * 4;
        let eight_k = 7680usize * 4320 * 4;
        assert!(valid_buffer_len(wide));
        assert!(valid_buffer_len(eight_k));
        assert!(wide * 2 <= FRAME_BUFFER_POOL_MAX_BYTES);
        assert!(eight_k <= FRAME_BUFFER_POOL_MAX_BYTES);
        assert!(eight_k > wide);

        let mut pool = FrameBufferPool::new();
        pool.recycle(vec![0x11u8; wide]);
        pool.recycle(vec![0x22u8; wide]);
        let stats = pool.stats();
        assert_eq!(stats.buffered, 2);
        assert_eq!(stats.buffered_bytes, wide * 2);
        assert_eq!(stats.evicted, 0);
        assert_eq!(pool.take(wide).len(), wide);
        assert_eq!(pool.take(wide).len(), wide);
        assert_eq!(pool.stats().reused, 2);

        let mut pool = FrameBufferPool::new();
        pool.recycle(vec![0x33u8; eight_k]);
        let stats = pool.stats();
        assert_eq!(stats.buffered, 1);
        assert_eq!(stats.buffered_bytes, eight_k);
        assert_eq!(stats.evicted, 0);
        assert_eq!(pool.take(eight_k).len(), eight_k);
        assert_eq!(pool.stats().reused, 1);
    }

    #[test]
    fn large_buffer_is_kept_as_sole_buffer_within_bounds() {
        // ~135 MiB exceeds the 128 MiB steady-state cap but must be accepted
        // as the sole large buffer for the next frame of that size.
        let above_budget = 7680usize * 4608 * 4;
        assert!(valid_buffer_len(above_budget));
        assert!(above_budget > FRAME_BUFFER_POOL_MAX_BYTES);
        assert!(above_budget <= FRAME_BUFFER_MAX_BYTES);

        let mut pool = FrameBufferPool::new();
        pool.recycle(vec![0x11u8; 32]);
        pool.recycle(vec![0u8; above_budget]);
        let stats = pool.stats();
        assert_eq!(stats.recycled, 2);
        assert_eq!(stats.evicted, 1, "large buffer evicts smaller buffers");
        assert_eq!(stats.buffered, 1);
        assert_eq!(stats.buffered_bytes, above_budget);
        assert!(pool.estimated_bytes() >= above_budget);
        let reused = pool.take(above_budget);
        assert_eq!(reused.len(), above_budget);
        let stats = pool.stats();
        assert_eq!(stats.reused, 1);
        assert_eq!(stats.allocated, 0);
        assert_eq!(stats.buffered, 0);

        // A subsequent small buffer evicts the large one so steady state
        // returns to the normal 128 MiB budget.
        pool.recycle(vec![0u8; above_budget]);
        pool.recycle(vec![0x22u8; 64]);
        let stats = pool.stats();
        assert_eq!(stats.buffered, 1);
        assert_eq!(stats.buffered_bytes, 64);
        assert_eq!(stats.evicted, 2);
    }

    #[test]
    fn large_buffer_limits_are_enforced_with_small_budgets() {
        // Small-budget proxy for the 256 MiB single-buffer cap: 80 bytes is
        // accepted as the sole large buffer, 120 bytes is rejected without
        // evicting it, and a normal buffer evicts the large one.
        let mut pool = FrameBufferPool::with_budgets(4, 24, 100);
        pool.recycle(vec![1u8; 8]);
        pool.recycle(vec![2u8; 80]);
        let stats = pool.stats();
        assert_eq!(stats.buffered, 1);
        assert_eq!(stats.buffered_bytes, 80);
        assert_eq!(stats.evicted, 1);

        pool.recycle(vec![3u8; 120]);
        let stats = pool.stats();
        assert_eq!(stats.rejected, 1);
        assert_eq!(stats.buffered, 1);
        assert_eq!(stats.buffered_bytes, 80);

        pool.recycle(vec![4u8; 12]);
        let stats = pool.stats();
        assert_eq!(stats.buffered, 1);
        assert_eq!(stats.buffered_bytes, 12);
        assert_eq!(stats.evicted, 2);

        // More than one large buffer is never retained.
        pool.recycle(vec![5u8; 60]);
        pool.recycle(vec![6u8; 72]);
        let stats = pool.stats();
        assert_eq!(stats.buffered, 1);
        assert_eq!(stats.buffered_bytes, 72);
    }

    #[test]
    fn invalid_buffers_are_rejected_and_cleared() {
        let mut pool = FrameBufferPool::new();
        pool.recycle(Vec::new());
        pool.recycle(vec![0u8; 6]);
        pool.recycle(vec![0u8; 2]);
        let stats = pool.stats();
        assert_eq!(stats.rejected, 3);
        assert_eq!(stats.recycled, 0);
        assert_eq!(stats.buffered, 0);

        // Global frame-length validation (checked without allocating 256 MiB).
        assert!(!valid_buffer_len(0));
        assert!(!valid_buffer_len(3));
        assert!(!valid_buffer_len(FRAME_BUFFER_MAX_BYTES + 4));
        assert!(valid_buffer_len(FRAME_BUFFER_MAX_BYTES));
        assert!(valid_buffer_len(4));

        pool.recycle(vec![0u8; 16]);
        assert_eq!(pool.stats().buffered, 1);
        pool.clear();
        let stats = pool.stats();
        assert_eq!(stats.buffered, 0);
        assert_eq!(stats.buffered_bytes, 0);
        assert!(pool.estimated_bytes() < 16);
    }
}
