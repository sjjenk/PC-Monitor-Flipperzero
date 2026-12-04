//! Collectors: one per displayed metric, each failing on its own.
//!
//! Every collector exposes `sample(&mut self) -> Availability<...>`. A collector that
//! fails must never take its siblings with it, and must never be papered over with a
//! derived or estimated number.

pub mod adlx;
pub mod cpu;
pub mod dxgi;
pub mod gpu;
pub mod mem;
pub mod pdh;
pub mod vram;

pub use cpu::CpuCollector;
pub use mem::MemCollector;
