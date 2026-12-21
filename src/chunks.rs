use std::ops::Range;

use anyhow::{
    Result,
    ensure,
};
use serde::{
    Deserialize,
    Serialize,
};

pub const MIB: u64 = 1024 * 1024;
pub const LIMIT: usize = 12;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Policy {
    pub piece_target_count: u32,
    pub piece_size_min_mib: u32,
    pub piece_size_max_mib: u32,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            piece_target_count: 128,
            piece_size_min_mib: 16,
            piece_size_max_mib: 128,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(crate) struct Plan {
    pub total: u64,
    pub size: u64,
}

impl Plan {
    pub fn new(total: u64, policy: Policy) -> Result<Self> {
        let min = policy.piece_size_min_mib as u64 * MIB;
        let max = policy.piece_size_max_mib as u64 * MIB;
        ensure!(
            min.is_power_of_two()
                && max.is_power_of_two()
                && min <= max
                && policy.piece_target_count > 0,
            "Invalid chunk settings"
        );
        let raw = total.div_ceil(policy.piece_target_count as u64);
        Self::from_saved(
            total,
            raw.checked_next_power_of_two()
                .unwrap_or(max)
                .clamp(min, max),
        )
    }
    pub fn from_saved(total: u64, size: u64) -> Result<Self> {
        ensure!(
            size > 0 && total <= i64::MAX as u64 && total.div_ceil(size) <= u32::MAX as u64,
            "Unsupported file layout"
        );
        Ok(Self { total, size })
    }
    pub fn count(self) -> u32 {
        self.total.div_ceil(self.size) as u32
    }
    pub fn range(self, i: u32) -> Option<Range<u64>> {
        if i >= self.count() {
            return None;
        }
        let start = u64::from(i) * self.size;
        Some(start..start.saturating_add(self.size).min(self.total))
    }
    pub fn parallelism(self, pending: usize) -> usize {
        let n = self.total.div_ceil(10 * MIB);
        let workers = n.next_power_of_two().trailing_zeros() as usize;
        workers.clamp(1, LIMIT).min(pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_partition() {
        for n in (0..=102400u64).step_by(16) {
            for len in [(n * MIB).saturating_sub(1), n * MIB, n * MIB + 1] {
                let p = Plan::new(len, Policy::default()).unwrap();
                let mut end = 0;
                for i in 0..p.count() {
                    let r = p.range(i).unwrap();
                    assert_eq!(r.start, end);
                    assert!(!r.is_empty());
                    end = r.end;
                }
                assert_eq!(end, len);
                assert!(p.range(p.count()).is_none());
            }
        }
        let p = Plan::new(1024 * MIB, Policy::default()).unwrap();
        assert_eq!((p.count(), p.parallelism(24), p.parallelism(1)), (64, 7, 1));
        assert!(Plan::from_saved(u64::MAX, 1).is_err());
    }
}
