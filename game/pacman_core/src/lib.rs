//! Shared Pac-Man maze logic: parsing, tile math, movement stepping and BFS
//! search. Used by the `pacman` mod and the `pacman-autopilot` mod so both
//! reason about exactly the same geometry.

pub mod maze;
pub mod mazegen;
pub mod rng;
