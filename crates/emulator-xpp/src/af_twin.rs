//! The opt-in coupled AF digital twin.
//!
//! The line-group scheduler ([`crate::blocks::LINE_GROUP_BASE`]) normally
//! writes one zero-shift correlation cost curve per block: a stand-in for the
//! PDAF cost curves the real engine computes from sensor phase data. This
//! module adds a declared, parameterised twin of that loop:
//!
//! - [`PdafCurveConfig`] shapes each curve: a baseline, a quadratic contrast
//!   term, a phase shift ([`PdafCurveConfig::k_star_q8`]), a deterministic
//!   pseudo-random noise floor and an optional competing minimum that can make
//!   the global-minimum search ambiguous;
//! - [`AfTwin`] couples the shift to the lens: the phase error
//!   `subject_pos - lens_pos`, converted with `steps_per_bin`, moves the curve
//!   minimum, and the completed jobs are counted.
//!
//! Everything here is a declared model, not a measurement: the curve law, the
//! encoder steps per phase bin and the noise floor are chosen inputs. With the
//! default configuration the block's bytes are exactly the previous zero-shift
//! curves, and [`AfTwin::enabled`] is false, so stock runs do not change
//! behaviour. `lens_pos` is a mirror of the lens port's
//! [`crate::lens::FocusActuator`] position, published by that device.
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Cost samples of one line-group correlation curve.
pub const CURVE_BINS: usize = 50;
/// One bin in Q8 fixed point.
pub const BIN_Q8: i32 = 1 << 8;
/// The zero-shift minimum: sample 25 of 50, as the declared stand-in curve.
pub const CENTRE_Q8: i32 = (CURVE_BINS as i32 / 2) * BIN_Q8;
/// Highest curve bin in Q8: a minimum never leaves the sample window.
pub const TOP_Q8: i32 = (CURVE_BINS as i32 - 1) * BIN_Q8;

/// A competing dip beside the main minimum.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecondaryMinimum {
    /// Bin of the second minimum in Q8.
    pub shift_q8: i32,
    /// Depth of the dip at its centre, in cost units.
    pub depth: u32,
    /// Bins the dip falls to zero over, either side of its centre.
    pub width_bins: u32,
}
/// Shape of one correlation cost curve.
///
/// `C(k) = c0 + amplitude * (k - k_star)^2 - secondary_dip + noise`, clamped
/// to the cost word's range, with `k_star` clamped to the curve's bins. All
/// Q8 fields are exact fixed point, so a rebuild is deterministic on every
/// host.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PdafCurveConfig {
    /// Baseline cost at the minimum.
    pub c0: u32,
    /// Contrast curvature: cost added per squared bin of distance.
    pub amplitude: u32,
    /// Minimum position in Q8 bins. The default is the zero-shift centre.
    pub k_star_q8: i32,
    /// Largest magnitude of the deterministic per-lane noise, in cost units.
    pub noise_amp: u32,
    /// Seed of the noise generator, mixed with the job count and lane.
    pub noise_seed: u32,
    /// Optional competing minimum.
    pub secondary: Option<SecondaryMinimum>,
}
impl Default for PdafCurveConfig {
    fn default() -> Self {
        Self {
            c0: 1000,
            amplitude: 40,
            k_star_q8: CENTRE_Q8,
            noise_amp: 0,
            noise_seed: 0,
            secondary: None,
        }
    }
}
impl PdafCurveConfig {
    /// The minimum position, clamped to the samples the curve covers.
    pub fn minimum_q8(&self) -> i32 {
        self.k_star_q8.clamp(0, TOP_Q8)
    }
    /// The cost of `bin` on `lane` in job number `job`. The lane and job only
    /// enter through the declared noise, so a run is reproducible from the
    /// block's checkpointed job count.
    pub fn cost(&self, bin: usize, job: u64, lane: usize) -> u32 {
        let distance = bin as i64 * i64::from(BIN_Q8) - i64::from(self.minimum_q8());
        let quadratic = (distance * distance) >> 16;
        let mut cost = i64::from(self.c0) + i64::from(self.amplitude) * quadratic;
        if let Some(secondary) = &self.secondary {
            let width = i64::from(secondary.width_bins.max(1)) * i64::from(BIN_Q8);
            let distance = (bin as i64 * i64::from(BIN_Q8) - i64::from(secondary.shift_q8)).abs();
            if distance < width {
                cost -= i64::from(secondary.depth) * (width - distance) / width;
            }
        }
        if self.noise_amp > 0 {
            cost += (noise(self.noise_seed, job, lane, bin) * i64::from(self.noise_amp)) >> 31;
        }
        cost.clamp(0, i64::from(u32::MAX)) as u32
    }
}
/// A signed 32-bit pseudo-random word in `-2^31..=2^31-1`: the mixing halves
/// of two odd 64-bit constants (the "splitmix64" finaliser), so equal inputs
/// always give equal outputs on every host.
fn noise(seed: u32, job: u64, lane: usize, bin: usize) -> i64 {
    let mut z = u64::from(seed)
        ^ job.wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ (lane as u64).wrapping_mul(0xc2b2_ae3d_27d4_eb4f)
        ^ (bin as u64).wrapping_mul(0x1656_67b1_9e37_79f9);
    z = (z ^ (z >> 31)).wrapping_mul(0x7fb5_d329_728e_a185);
    z = (z ^ (z >> 27)).wrapping_mul(0x81da_da77_def4_dcf1);
    z ^= z >> 33;
    i64::from((z >> 32) as u32 as i32)
}

/// The coupled AF twin shared by the line-group scheduler and the lens port.
///
/// The lens port owns the shared handle: it publishes its optical position as
/// `lens_pos` and serialises the complete twin state in its checkpoint. The
/// scheduler only reads the configuration and records completed jobs, so a
/// stock run keeps its bytes exactly.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AfTwin {
    /// The coupling is inert unless a host or run configuration enables it.
    pub enabled: bool,
    /// Where the subject sits, in lens encoder steps.
    pub subject_pos: i32,
    /// Encoder steps of phase error per correlation bin; declared, not
    /// measured.
    pub steps_per_bin: f32,
    /// The optical position the lens port publishes, in encoder steps.
    pub lens_pos: i32,
    /// Curve shape of every lane.
    pub curve: PdafCurveConfig,
    /// Completed PDAF jobs, for diagnostics.
    pub pdaf_jobs: u64,
    /// Focus drive commands, for diagnostics.
    pub lens_moves: u64,
    /// Minimum position of the last written curve set, in bins.
    pub last_k_star: f32,
    /// `subject_pos - lens_pos` at the last job, in encoder steps.
    pub last_focus_err: i32,
}
impl Default for AfTwin {
    fn default() -> Self {
        Self {
            enabled: false,
            subject_pos: 0,
            steps_per_bin: 64.0,
            lens_pos: 0,
            curve: PdafCurveConfig::default(),
            pdaf_jobs: 0,
            lens_moves: 0,
            last_k_star: CENTRE_Q8 as f32 / BIN_Q8 as f32,
            last_focus_err: 0,
        }
    }
}
impl AfTwin {
    /// Whether the twin is still at its declared default and carries
    /// nothing a checkpoint must save.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
    /// The minimum position of the next curve set, in Q8 bins: the configured
    /// shift while the coupling is off, and the phase error while it is on.
    pub fn phase_shift_q8(&self) -> i32 {
        if !self.enabled || !self.steps_per_bin.is_finite() || self.steps_per_bin <= 0.0 {
            return self.curve.minimum_q8();
        }
        let error = f64::from(self.subject_pos.saturating_sub(self.lens_pos));
        let shifted = f64::from(CENTRE_Q8) + error / f64::from(self.steps_per_bin) * 256.0;
        (shifted.round() as i64).clamp(0, i64::from(TOP_Q8)) as i32
    }
    /// Record one completed line-group job and return the shift it used.
    pub fn record_job(&mut self) -> i32 {
        let shift = self.phase_shift_q8();
        self.pdaf_jobs = self.pdaf_jobs.wrapping_add(1);
        self.last_k_star = shift as f32 / BIN_Q8 as f32;
        self.last_focus_err = self.subject_pos.saturating_sub(self.lens_pos);
        shift
    }
    /// Diagnostics of the coupling: never part of a checkpoint.
    pub fn telemetry(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "subject_pos": self.subject_pos,
            "steps_per_bin": f64::from(self.steps_per_bin),
            "lens_pos": self.lens_pos,
            "pdaf_jobs": self.pdaf_jobs,
            "lens_moves": self.lens_moves,
            "last_k_star": f64::from(self.last_k_star),
            "last_focus_err": self.last_focus_err,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_curve_is_the_declared_zero_shift_parabola() {
        let config = PdafCurveConfig::default();
        for bin in 0..CURVE_BINS {
            let distance = bin as i64 - 25;
            let expected = 1000 + 40 * distance * distance;
            assert_eq!(config.cost(bin, 0, 0), expected as u32);
        }
        let minimum = (0..CURVE_BINS)
            .min_by_key(|&bin| config.cost(bin, 0, 0))
            .unwrap();
        assert_eq!(minimum, 25);
    }

    #[test]
    fn the_configured_shift_moves_the_minimum_within_the_window() {
        let config = PdafCurveConfig {
            k_star_q8: 30 * BIN_Q8 + BIN_Q8 / 2,
            ..PdafCurveConfig::default()
        };
        let minimum = (0..CURVE_BINS)
            .min_by_key(|&bin| config.cost(bin, 0, 0))
            .unwrap();
        assert_eq!(minimum, 30);
        // A shift past the window clamps to the last sample, never outside.
        let edge = PdafCurveConfig {
            k_star_q8: 900 * BIN_Q8,
            ..PdafCurveConfig::default()
        };
        assert_eq!(edge.minimum_q8(), TOP_Q8);
    }

    #[test]
    fn a_secondary_minimum_creates_a_competing_dip() {
        let config = PdafCurveConfig {
            secondary: Some(SecondaryMinimum {
                shift_q8: 10 * BIN_Q8,
                depth: 9_800,
                width_bins: 2,
            }),
            ..PdafCurveConfig::default()
        };
        let at = |bin: usize| config.cost(bin, 0, 0);
        // The dip is deepest at its own centre and shallow beside it.
        assert!(at(10) < at(9) && at(10) < at(11));
        assert!(at(10) < at(25));
        // Two local minima: the shifted-away main one and the dip.
        let local: Vec<usize> = (1..CURVE_BINS - 1)
            .filter(|&bin| at(bin) < at(bin - 1) && at(bin) < at(bin + 1))
            .collect();
        assert_eq!(local, vec![10, 25]);
        // Outside its width the dip adds nothing.
        assert_eq!(at(13), PdafCurveConfig::default().cost(13, 0, 0));
    }

    #[test]
    fn the_noise_is_bounded_and_reproduces_identically() {
        let config = PdafCurveConfig {
            noise_amp: 7,
            ..PdafCurveConfig::default()
        };
        let plain = PdafCurveConfig::default();
        for bin in 0..CURVE_BINS {
            let noisy = config.cost(bin, 3, 1);
            assert_eq!(noisy, config.cost(bin, 3, 1));
            let base = plain.cost(bin, 0, 0);
            assert!(noisy.abs_diff(base) <= 7);
        }
        // Job and lane both enter the seed.
        assert_ne!(
            (0..CURVE_BINS)
                .map(|bin| config.cost(bin, 0, 0))
                .collect::<Vec<_>>(),
            (0..CURVE_BINS)
                .map(|bin| config.cost(bin, 0, 1))
                .collect::<Vec<_>>()
        );
        assert_ne!(config.cost(5, 0, 0), config.cost(5, 1, 0));
    }

    #[test]
    fn a_disabled_twin_keeps_the_configured_shift_and_counts_jobs() {
        let mut twin = AfTwin {
            subject_pos: 10_000,
            curve: PdafCurveConfig {
                k_star_q8: 12 * BIN_Q8,
                ..PdafCurveConfig::default()
            },
            ..AfTwin::default()
        };
        assert_eq!(twin.record_job(), 12 * BIN_Q8);
        assert_eq!(twin.pdaf_jobs, 1);
        assert_eq!(twin.last_k_star, 12.0);
    }

    #[test]
    fn the_enabled_twin_turns_the_phase_error_into_a_shift() {
        let mut twin = AfTwin {
            enabled: true,
            subject_pos: 640,
            steps_per_bin: 64.0,
            ..AfTwin::default()
        };
        // 640 steps of error at 64 steps per bin is ten bins past the centre.
        assert_eq!(twin.record_job(), CENTRE_Q8 + 10 * BIN_Q8);
        assert_eq!(twin.last_focus_err, 640);
        // Landing on the subject closes the error and returns the centre.
        twin.lens_pos = 640;
        assert_eq!(twin.record_job(), CENTRE_Q8);
        assert_eq!(twin.last_focus_err, 0);
        // A negative error moves the minimum the other way.
        twin.lens_pos = 1280;
        assert_eq!(twin.record_job(), CENTRE_Q8 - 10 * BIN_Q8);
        // Error beyond the window clamps to the edge samples.
        twin.lens_pos = -100_000;
        assert_eq!(twin.record_job(), TOP_Q8);
    }
}
