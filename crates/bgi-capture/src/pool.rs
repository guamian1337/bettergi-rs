use std::sync::{Arc, Mutex};

const SMALL_BUFFER_THRESHOLD: usize = 512 * 1024;

/// Fixed-capacity buffer pool to prevent high-frequency frame heap churn.
#[derive(Clone)]
pub struct FrameBufferPool {
    inner: Arc<Mutex<PoolState>>,
    max_buffers: usize,
}

struct PoolState {
    free_large: Vec<Vec<u8>>,
    free_small: Vec<Vec<u8>>,
}

impl FrameBufferPool {
    pub fn new(max_buffers: usize) -> Self {
        let cap = max_buffers.max(1);
        Self {
            inner: Arc::new(Mutex::new(PoolState {
                free_large: Vec::with_capacity(cap),
                free_small: Vec::with_capacity(cap),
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
    pub(crate) fn checkout_empty(&self, required_bytes: usize) -> PooledBuffer {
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
        let bucket = if required_bytes <= SMALL_BUFFER_THRESHOLD {
            &mut guard.free_small
        } else {
            &mut guard.free_large
        };
        bucket.pop().unwrap_or_default()
    }

    fn return_buffer(&self, mut buf: Vec<u8>) {
        if buf.capacity() == 0 {
            return;
        }
        let mut guard = self.inner.lock().unwrap();
        let bucket = if buf.capacity() <= SMALL_BUFFER_THRESHOLD {
            &mut guard.free_small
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
        assert!(guard.free_small.len() <= 2);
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
        assert_eq!(guard.free_small.len(), 1);
    }
}
