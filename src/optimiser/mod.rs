//! Cleans up a voice. Works on copies: originals are never changed.

pub mod denoise;
pub mod dynamics;
pub mod filters;
pub mod resample;

/// Every stage runs at this rate, in mono.
pub const CHAIN_RATE: u32 = 48_000;

/// One step of the clean-up. The result never depends on how the audio is cut into blocks.
pub trait Stage: Send {
    /// Changes `x` in place.
    fn process(&mut self, x: &mut [f32]);

    /// How many samples later the audio comes out.
    fn latency(&self) -> usize {
        0
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn run(stage: &mut dyn Stage, x: &[f32], block: usize) -> Vec<f32> {
        let mut y = x.to_vec();
        y.chunks_mut(block).for_each(|b| stage.process(b));
        y
    }

    #[track_caller]
    pub fn assert_any_block_size<S: Stage>(make: impl Fn() -> S, x: &[f32]) {
        let whole = run(&mut make(), x, x.len());
        for block in [1, 480, 1000] {
            assert!(run(&mut make(), x, block) == whole, "blocks of {block}");
        }
    }
}
