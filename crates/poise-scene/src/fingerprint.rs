//! A fast hasher for telling whether something changed, inside one process.

use std::hash::Hasher;

/// A 64-bit hash for change detection: the scene's paint-cache key and the per-node damage
/// fingerprints, computed for every node on every frame that moves something
/// (docs/history/efficiency.md, step 7b). SipHash's protection against chosen keys is not needed
/// there and cost about 15 % of a frame of an open transition at 40 windows.
///
/// Each step maps the state through a bijection for a given input word, so two inputs of the same
/// length that differ in one word never hash the same: a single changed field is always seen. Each
/// step also mixes fully (multiply, then fold the high half down) and `finish` runs murmur3's
/// 64-bit finaliser, so several fields that change together, by small or symmetric amounts (x and
/// y swapped, +1 and -1), do not cancel: they collide with the chance of a random 64-bit value.
/// A release build has no full-rebuild check behind it, so a collision here would show as a stale
/// window; the tests below hold the mix to that. Not for hash maps keyed by input from outside.
#[derive(Default, Clone, Copy)]
pub struct Fingerprint(u64);

/// Odd, so multiplying by it is a bijection on `u64`.
const K: u64 = 0xf135_7aea_2e62_a9c5;

impl Fingerprint {
    #[inline]
    fn add(&mut self, word: u64) {
        // `^ word`, `* K` (odd) and `^ >> 32` are each a bijection of the state.
        let s = (self.0 ^ word).wrapping_mul(K);
        self.0 = s ^ (s >> 32);
    }
}

impl Hasher for Fingerprint {
    #[inline]
    fn finish(&self) -> u64 {
        // murmur3 fmix64: a bijection with full avalanche.
        let mut h = self.0;
        h ^= h >> 33;
        h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^= h >> 33;
        h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
        h ^ (h >> 33)
    }

    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut chunks = bytes.chunks_exact(8);
        for chunk in &mut chunks {
            self.add(u64::from_le_bytes(chunk.try_into().expect("8 bytes")));
        }
        let rest = chunks.remainder();
        if !rest.is_empty() {
            let mut last = [0u8; 8];
            last[..rest.len()].copy_from_slice(rest);
            self.add(u64::from_le_bytes(last));
        }
        self.add(bytes.len() as u64);
    }

    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u16(&mut self, i: u16) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.add(u64::from(i));
    }

    #[inline]
    fn write_u64(&mut self, i: u64) {
        self.add(i);
    }

    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.add(i as u64);
    }
}

#[cfg(test)]
mod tests {
    use super::Fingerprint;
    use std::hash::{Hash, Hasher};

    fn of(words: &[u32]) -> u64 {
        let mut h = Fingerprint::default();
        for w in words {
            w.hash(&mut h);
        }
        h.finish()
    }

    #[test]
    fn one_changed_word_changes_the_hash() {
        let base: Vec<u32> = (0..64).map(|i| 1.5f32.to_bits() ^ i).collect();
        let h = of(&base);
        for i in 0..base.len() {
            for bit in 0..32 {
                let mut changed = base.clone();
                changed[i] ^= 1 << bit;
                assert_ne!(of(&changed), h, "word {i} bit {bit}");
            }
        }
    }

    /// A small deterministic generator, so the test needs no crate and fails the same way twice.
    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            z ^ (z >> 31)
        }
        fn below(&mut self, n: u64) -> u64 {
            self.next() % n
        }
    }

    /// Fields shaped like a node's: f32 positions and sizes near each other, small integers.
    fn node_like(rng: &mut Rng, n: usize) -> Vec<u32> {
        (0..n)
            .map(|i| match i % 3 {
                0 => (rng.below(4000) as f32 * 0.5).to_bits(),
                1 => (rng.below(100) as f32 / 100.0).to_bits(),
                _ => rng.below(8) as u32,
            })
            .collect()
    }

    /// Change several fields at once by the amounts that cancel in a weak mixer.
    fn change_together(rng: &mut Rng, base: &[u32]) -> Vec<u32> {
        let mut v = base.to_vec();
        let n = v.len();
        let fields = 2 + rng.below(6) as usize;
        for _ in 0..fields {
            let i = rng.below(n as u64) as usize;
            let j = rng.below(n as u64) as usize;
            match rng.below(5) {
                0 => v.swap(i, j),
                1 => {
                    v[i] = v[i].wrapping_add(1);
                    v[j] = v[j].wrapping_sub(1);
                }
                2 => {
                    let d = 1 << rng.below(32);
                    v[i] ^= d;
                    v[j] ^= d;
                }
                3 => {
                    let x = f32::from_bits(v[i]);
                    let y = f32::from_bits(v[j]);
                    v[i] = (x + 1.0).to_bits();
                    v[j] = (y - 1.0).to_bits();
                }
                _ => v[i] = rng.next() as u32,
            }
        }
        v
    }

    #[test]
    fn fields_that_change_together_do_not_cancel() {
        let mut rng = Rng(7);
        let mut collisions = 0;
        let mut tried = 0;
        for _ in 0..200 {
            let n = 3 + rng.below(30) as usize;
            let base = node_like(&mut rng, n);
            let h = of(&base);
            for _ in 0..500 {
                let changed = change_together(&mut rng, &base);
                if changed != base {
                    tried += 1;
                    if of(&changed) == h {
                        collisions += 1;
                    }
                }
            }
        }
        assert!(tried > 90_000);
        assert_eq!(
            collisions, 0,
            "{collisions} of {tried} changes kept the hash"
        );
    }

    /// Full avalanche: flipping any one input bit flips about half of the output bits, and no
    /// output bit stays fixed. A weak final mix shows here as a mean far from 32 or a stuck bit;
    /// the last field is the hard case, since no later step mixes it further.
    #[test]
    fn one_flipped_bit_flips_half_the_output() {
        let mut rng = Rng(11);
        let mut flips = 0u64;
        let mut per_bit = [0u32; 64];
        let mut samples = 0u32;
        for _ in 0..2000 {
            let base = node_like(&mut rng, 12);
            let h = of(&base);
            let mut changed = base.clone();
            let i = if samples % 2 == 0 {
                11
            } else {
                rng.below(12) as usize
            };
            changed[i] ^= 1 << rng.below(32);
            let d = of(&changed) ^ h;
            flips += u64::from(d.count_ones());
            for (b, count) in per_bit.iter_mut().enumerate() {
                *count += ((d >> b) & 1) as u32;
            }
            samples += 1;
        }
        let mean = flips as f64 / f64::from(samples);
        assert!((31.0..33.0).contains(&mean), "mean flipped bits {mean}");
        for (b, count) in per_bit.iter().enumerate() {
            let p = f64::from(*count) / f64::from(samples);
            assert!((0.43..0.57).contains(&p), "output bit {b} flips with p {p}");
        }
    }

    #[test]
    fn strings_of_other_lengths_differ() {
        let hash = |s: &str| {
            let mut h = Fingerprint::default();
            s.hash(&mut h);
            h.finish()
        };
        assert_ne!(hash("ab"), hash("ab\0"));
        assert_ne!(hash(""), hash("\0"));
    }
}
