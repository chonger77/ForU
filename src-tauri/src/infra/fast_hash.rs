//! 面向 u64 键的高频哈希表。
//!
//! RAG 召回的热点是「对每条分块统计上千个三元组词袋 + 逐个查表」，
//! 单次召回的哈希操作量在百万级。标准库的 `RandomState` 走 SipHash-1-3，
//! 对 8 字节键也要十几纳秒，是这条路径上的主要成本。
//!
//! 三元组键是打包后的 Unicode 码点，本身已有良好熵，用乘法混淆（FxHash 变体）
//! 即可把单次哈希降到纳秒级。
//!
//! 安全性说明：本哈希**不是抗碰撞**的，理论上可被刻意构造的输入退化。
//! 但输入是用户自己的附件文本，单块上限 800 字符、最坏 O(n²) 也只有毫秒级，
//! 且本地单机应用没有对抗面，因此可以接受。真正需要抗碰撞时不应使用此模块。

use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};

/// FxHash 变体的乘法混淆哈希器。
#[derive(Debug, Default, Clone, Copy)]
pub struct FastHasher {
    hash: u64,
}

/// 混淆常数（FxHash 使用的黄金比例派生值）。
const SEED: u64 = 0x51_7c_c1_b7_27_22_0a_95;

impl FastHasher {
    #[inline]
    fn add(&mut self, word: u64) {
        self.hash = (self.hash.rotate_left(5) ^ word).wrapping_mul(SEED);
    }
}

impl Hasher for FastHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        // 与 FxHash 一致：逐字节混入。
        for &b in bytes {
            self.add(u64::from(b));
        }
    }

    #[inline]
    fn write_u64(&mut self, n: u64) {
        self.add(n);
    }

    #[inline]
    fn write_usize(&mut self, n: usize) {
        self.add(n as u64);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.hash
    }
}

/// 与 [`FastHasher`] 配套的 `BuildHasher`。
#[derive(Debug, Default, Clone, Copy)]
pub struct FastBuildHasher;

impl BuildHasher for FastBuildHasher {
    type Hasher = FastHasher;

    #[inline]
    fn build_hasher(&self) -> FastHasher {
        FastHasher { hash: 0 }
    }
}

/// 使用 [`FastBuildHasher`] 的 `HashMap`。
pub type FastMap<K, V> = HashMap<K, V, FastBuildHasher>;

/// 带容量预分配的 [`FastMap`]。
pub fn fast_map_with_capacity<K, V>(capacity: usize) -> FastMap<K, V> {
    FastMap::with_capacity_and_hasher(capacity, FastBuildHasher)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fast_map_behaves_like_std_map() {
        let mut map = fast_map_with_capacity::<u64, f32>(16);
        for i in 0..1000u64 {
            map.insert(i, i as f32 * 2.0);
        }
        assert_eq!(map.len(), 1000);
        for i in 0..1000u64 {
            assert_eq!(map.get(&i), Some(&(i as f32 * 2.0)));
        }
        map.clear();
        assert!(map.is_empty());
    }

    #[test]
    fn fast_hasher_distinguishes_keys() {
        let mut a = FastBuildHasher.build_hasher();
        a.write_u64(1);
        let mut b = FastBuildHasher.build_hasher();
        b.write_u64(2);
        assert_ne!(a.finish(), b.finish());
    }
}
