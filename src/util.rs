use std::sync::OnceLock;

use serde::{Serialize, Serializer};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

/// Fixed-capacity ring buffer for metric history (zero heap allocation).
#[derive(Clone, Debug)]
pub struct Hist<const N: usize> {
    buf: [f32; N],
    head: usize,
    len: usize,
}

impl<const N: usize> Hist<N> {
    pub const fn new() -> Self {
        Self {
            buf: [0.0; N],
            head: 0,
            len: 0,
        }
    }

    pub fn push(&mut self, v: f32) {
        if N == 0 {
            return;
        }
        self.buf[self.head] = v;
        self.head = (self.head + 1) % N;
        if self.len < N {
            self.len += 1;
        }
    }

    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn latest(&self) -> Option<f32> {
        if self.len == 0 || N == 0 {
            return None;
        }
        let idx = (self.head + N - 1) % N;
        Some(self.buf[idx])
    }

    /// Iterates values in chronological order from oldest to newest.
    pub fn iter(&self) -> impl Iterator<Item = f32> + '_ {
        let start = if N == 0 {
            0
        } else {
            (self.head + N - self.len) % N
        };
        (0..self.len).map(move |i| self.buf[(start + i) % N])
    }

    /// Collects values in chronological order from oldest to newest.
    pub fn as_ordered_vec(&self) -> Vec<f32> {
        self.iter().collect()
    }
}

impl<const N: usize> Default for Hist<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> Serialize for Hist<N> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_seq(self.iter())
    }
}

/// Computes `cur - prev`, saturating at `0` if `cur < prev` (counter reset/wrap protection).
#[inline]
pub fn saturating_delta_u64(cur: u64, prev: u64) -> u64 {
    cur.saturating_sub(prev)
}

/// Returns monotonic seconds derived from Windows `QueryPerformanceCounter`.
pub fn qpc_now_secs() -> f64 {
    static INV_FREQ: OnceLock<f64> = OnceLock::new();
    let inv_freq = *INV_FREQ.get_or_init(|| {
        let mut freq: i64 = 0;
        // SAFETY: Valid mutable pointer passed to QueryPerformanceFrequency.
        let ok = unsafe { QueryPerformanceFrequency(&mut freq) }.is_ok();
        if ok && freq > 0 {
            1.0 / (freq as f64)
        } else {
            1.0e-7
        }
    });

    let mut counter: i64 = 0;
    // SAFETY: Valid mutable pointer passed to QueryPerformanceCounter.
    let _ = unsafe { QueryPerformanceCounter(&mut counter) };
    (counter as f64) * inv_freq
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hist_empty_and_clear() {
        let mut h: Hist<4> = Hist::new();
        assert!(h.is_empty());
        assert_eq!(h.len(), 0);
        assert_eq!(h.latest(), None);
        assert_eq!(h.iter().collect::<Vec<_>>(), Vec::<f32>::new());

        h.push(1.0);
        h.push(2.0);
        assert!(!h.is_empty());
        assert_eq!(h.len(), 2);
        assert_eq!(h.latest(), Some(2.0));
        assert_eq!(h.iter().collect::<Vec<_>>(), vec![1.0, 2.0]);

        h.clear();
        assert!(h.is_empty());
        assert_eq!(h.len(), 0);
        assert_eq!(h.latest(), None);
        assert_eq!(h.iter().collect::<Vec<_>>(), Vec::<f32>::new());
    }

    #[test]
    fn hist_wraparound_order() {
        let mut h: Hist<3> = Hist::new();
        h.push(10.0);
        h.push(20.0);
        h.push(30.0);
        assert_eq!(h.len(), 3);
        assert_eq!(h.latest(), Some(30.0));
        assert_eq!(h.iter().collect::<Vec<_>>(), vec![10.0, 20.0, 30.0]);

        h.push(40.0);
        assert_eq!(h.len(), 3);
        assert_eq!(h.latest(), Some(40.0));
        assert_eq!(h.iter().collect::<Vec<_>>(), vec![20.0, 30.0, 40.0]);

        h.push(50.0);
        h.push(60.0);
        h.push(70.0);
        assert_eq!(h.len(), 3);
        assert_eq!(h.latest(), Some(70.0));
        assert_eq!(h.iter().collect::<Vec<_>>(), vec![50.0, 60.0, 70.0]);
    }

    #[test]
    fn saturating_delta_handles_wrap_and_normal() {
        assert_eq!(saturating_delta_u64(100, 40), 60);
        assert_eq!(saturating_delta_u64(40, 40), 0);
        assert_eq!(saturating_delta_u64(10, 100), 0);
        assert_eq!(saturating_delta_u64(0, u64::MAX), 0);
        assert_eq!(saturating_delta_u64(u64::MAX, 0), u64::MAX);
    }

    #[test]
    fn qpc_is_monotonic() {
        let t1 = qpc_now_secs();
        let t2 = qpc_now_secs();
        assert!(t1 > 0.0);
        assert!(t2 >= t1);
    }
}
