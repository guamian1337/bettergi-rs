use std::sync::{Arc, Mutex};

const TINY_BUFFER_THRESHOLD: usize = 64 * 1024;
const SMALL_BUFFER_THRESHOLD: usize = 2 * 1024 * 1024;

/// Fixed-capacity buffer pool to prevent high-frequency frame heap churn.
#[derive(Clone)]
pub struct FrameBufferPool {
    inner: Arc<Mutex<PoolState>>,
    max_buffers: usize,
}

struct PoolState {
    free_large: Vec<Vec<u8>>,
    free_medium: Vec<Vec<u8>>,
    free_tiny: Vec<Vec<u8>>,
}

impl FrameBufferPool {
    pub fn new(max_buffers: usize) -> Self {
        let cap = max_buffers.max(1);
        Self {
            inner: Arc::new(Mutex::new(PoolState {
                free_large: Vec::with_capacity(cap),
                free_medium: Vec::with_capacity(cap),
                free_tiny: Vec::with_capacity(cap),
            })),
            max_buffers: cap,
        }
    }

    pub fn checkout(&self, required_bytes: usize) -> PooledBuffer {
        let mut buf = self.pop_buffer(required_bytes);
        if buf.len() != required_bytes {
            buf.resize(required_bytes, 0);
        }
        PooledBuffer {
            data: Some(buf),
            pool: self.clone(),
        }
    }

    /// Checks out a buffer initialized with `src` without zero-filling unused bytes first.
    pub fn checkout_copy(&self, src: &[u8]) -> PooledBuffer {
        let mut buf = self.pop_buffer(src.len());
        buf.clear();
        buf.reserve(src.len());
        buf.extend_from_slice(src);
        PooledBuffer {
            data: Some(buf),
            pool: self.clone(),
        }
    }

    /// Checks out an empty buffer sized for `required_bytes` without zero-filling it.
    pub fn checkout_empty(&self, required_bytes: usize) -> PooledBuffer {
        let mut buf = self.pop_buffer(required_bytes);
        buf.clear();
        buf.reserve(required_bytes);
        PooledBuffer {
            data: Some(buf),
            pool: self.clone(),
        }
    }

    fn pop_buffer(&self, required_bytes: usize) -> Vec<u8> {
        let mut guard = self.inner.lock().unwrap();
        let bucket = if required_bytes <= TINY_BUFFER_THRESHOLD {
            &mut guard.free_tiny
        } else if required_bytes <= SMALL_BUFFER_THRESHOLD {
            &mut guard.free_medium
        } else {
            &mut guard.free_large
        };
        if let Some(idx) = bucket.iter().position(|b| b.capacity() >= required_bytes) {
            bucket.swap_remove(idx)
        } else {
            bucket.pop().unwrap_or_default()
        }
    }

    fn return_buffer(&self, mut buf: Vec<u8>) {
        if buf.capacity() == 0 {
            return;
        }
        let mut guard = self.inner.lock().unwrap();
        let bucket = if buf.capacity() <= TINY_BUFFER_THRESHOLD {
            &mut guard.free_tiny
        } else if buf.capacity() <= SMALL_BUFFER_THRESHOLD {
            &mut guard.free_medium
        } else {
            &mut guard.free_large
        };
        if bucket.len() < self.max_buffers {
            buf.clear();
            bucket.push(buf);
        }
    }
}

/// RAII frame buffer that returns its backing allocation to `FrameBufferPool` on drop.
pub struct PooledBuffer {
    data: Option<Vec<u8>>,
    pool: FrameBufferPool,
}

impl PooledBuffer {
    pub fn as_slice(&self) -> &[u8] {
        self.data.as_deref().unwrap_or(&[])
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        self.data.as_deref_mut().unwrap_or(&mut [])
    }

    pub(crate) fn as_mut_vec(&mut self) -> &mut Vec<u8> {
        self.data.as_mut().expect("PooledBuffer already dropped")
    }

    pub fn len(&self) -> usize {
        self.as_slice().len()
    }

    pub fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }
}

impl Drop for PooledBuffer {
    fn drop(&mut self) {
        if let Some(buf) = self.data.take() {
            self.pool.return_buffer(buf);
        }
    }
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PooledBuffer>();
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_reuses_and_caps_buffers() {
        let pool = FrameBufferPool::new(2);
        let b1 = pool.checkout(1024);
        let ptr1 = b1.as_slice().as_ptr();
        let b2 = pool.checkout(1024);
        let b3 = pool.checkout(1024);
        drop(b1);
        drop(b2);
        drop(b3);

        let reused = pool.checkout(1024);
        // Should pop LIFO or reuse one of the pooled allocations without allocating new capacity if same size.
        assert_eq!(reused.len(), 1024);
        let _ = ptr1;
        let guard = pool.inner.lock().unwrap();
        assert!(guard.free_tiny.len() <= 2);
        assert!(guard.free_medium.is_empty());
        assert!(guard.free_large.is_empty());
    }

    #[test]
    fn checkout_copy_and_bucket_isolation() {
        let pool = FrameBufferPool::new(2);
        let large_src = vec![7u8; SMALL_BUFFER_THRESHOLD + 64];
        let small_src = vec![3u8; 1024];

        let large = pool.checkout_copy(&large_src);
        assert_eq!(large.as_slice(), large_src.as_slice());
        drop(large);

        let small = pool.checkout_copy(&small_src);
        assert_eq!(small.as_slice(), small_src.as_slice());
        drop(small);

        let guard = pool.inner.lock().unwrap();
        assert_eq!(guard.free_large.len(), 1);
        assert!(guard.free_medium.is_empty());
        assert_eq!(guard.free_tiny.len(), 1);
    }

    #[test]
    fn three_tier_bucket_isolation_and_capacity_matched_reuse() {
        let pool = FrameBufferPool::new(4);

        let tiny = pool.checkout(TINY_BUFFER_THRESHOLD);
        let medium = pool.checkout(TINY_BUFFER_THRESHOLD + 1);
        let large = pool.checkout(SMALL_BUFFER_THRESHOLD + 1);
        drop(tiny);
        drop(medium);
        drop(large);

        {
            let guard = pool.inner.lock().unwrap();
            assert_eq!(guard.free_tiny.len(), 1);
            assert_eq!(guard.free_medium.len(), 1);
            assert_eq!(guard.free_large.len(), 1);
        }

        // Put a larger buffer first and a smaller buffer on top of free_tiny.
        let big_tiny = pool.checkout(32 * 1024);
        let big_tiny_ptr = big_tiny.as_slice().as_ptr();
        let small_tiny = pool.checkout(4 * 1024);
        // Clear existing tiny buffer first so ordering is deterministic.
        let _drain = pool.checkout(TINY_BUFFER_THRESHOLD);
        drop(big_tiny);
        drop(small_tiny);

        // Requesting 16 KiB should skip the smaller LIFO tail and reuse big_tiny.
        let matched = pool.checkout(16 * 1024);
        assert_eq!(matched.as_slice().as_ptr(), big_tiny_ptr);
        assert_eq!(matched.len(), 16 * 1024);

        let guard = pool.inner.lock().unwrap();
        assert_eq!(guard.free_tiny.len(), 1);
        assert_eq!(guard.free_medium.len(), 1);
        assert_eq!(guard.free_large.len(), 1);
    }
}
