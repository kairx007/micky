//! micky: test, compare and optimise mics in the terminal.

pub mod align;
pub mod analysis;
pub mod capture;
pub mod cli;
pub mod devices;
pub mod dsp;
pub mod engine;
pub mod error;
pub mod guided;
pub mod history;
pub mod optimiser;
pub mod paths;
pub mod permission;
pub mod playback;
pub mod synth;
pub mod take;
#[cfg(test)]
mod testing;
pub mod tui;
pub mod types;
pub mod wav;
