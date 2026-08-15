//! Gameplay-variety RNG, backed by the stock [`rand`] crate.
//!
//! This doubles as an ecosystem-compatibility proof: mods are ordinary Rust
//! crates, so crates.io libraries work inside them. `rand` seeds from the OS
//! entropy source, which on `wasm32-wasip2` is `getrandom` -> `wasi:random`
//! (linked by the host for every guest).
//!
//! Deliberately **not** stored in the world: RNG state is not simulation
//! state — reseeding on reload/restart is exactly what randomness wants.

use rand::rngs::SmallRng;
use rand::seq::SliceRandom;
use rand::{Rng as _, SeedableRng};

use crate::maze::{DIR_DOWN, DIR_LEFT, DIR_RIGHT, DIR_UP};

pub struct Rng(SmallRng);

impl Rng {
    /// Seed from OS entropy (`wasi:random`); `salt` additionally decorrelates
    /// co-resident users.
    pub fn from_entropy(salt: u64) -> Self {
        let mut rng = SmallRng::from_os_rng();
        // Fold the salt in by advancing a salted amount.
        for _ in 0..(salt % 13) {
            let _: u64 = rng.random();
        }
        Self(rng)
    }

    /// Deterministic stream from a seed — for anything that several mods must
    /// reproduce identically, like the generated maze.
    pub fn from_seed(seed: u64) -> Self {
        Self(SmallRng::seed_from_u64(seed))
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.0.random()
    }

    #[inline]
    pub fn next_u32(&mut self) -> u32 {
        self.0.random()
    }

    /// Uniform value in `0..n` (n > 0).
    #[inline]
    pub fn below(&mut self, n: u32) -> u32 {
        self.0.random_range(0..n)
    }

    /// The four directions in a fresh random order, so ties in direction
    /// scoring do not always break the same way.
    pub fn shuffled_dirs(&mut self) -> [u32; 4] {
        let mut dirs = [DIR_UP, DIR_LEFT, DIR_DOWN, DIR_RIGHT];
        dirs.shuffle(&mut self.0);
        dirs
    }
}
