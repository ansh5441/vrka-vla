//! `#![no_std]` Control Barrier Function (CBF) safety shield crate.
//!
//! Discrete braking-distance barrier filter and continuous QP projection filter.

#![no_std]

pub use vrka_abi::{VrkaError, CACHE_LINE_BYTES};

/// Status code returned by the CBF safety filter evaluation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShieldStatus {
    /// Candidate velocity satisfies forward invariance without modification.
    Nominal,
    /// Candidate velocity was clamped to the maximal forward-invariant safe velocity.
    Clamped,
    /// Solver infeasibility, NaN/Inf, or boundary failure triggered stance-lock fallback.
    StanceLockFallback,
    /// Stub status indicating uninitialized solver state.
    UninitializedStub,
}

/// Evaluates discrete stopping distance at velocity `v` under unit deceleration per tick.
///
/// Verified in Phase 1 TLA+ specification ([`vrka_horizon_lease.tla`]):
/// `BrakingDistance(v) == (v * (v + 1)) \div 2`.
#[must_use]
pub const fn braking_distance(v: u32) -> u32 {
    (v * (v + 1)) / 2
}

/// `#![no_std]` Control Barrier Function safety filter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CbfSafetyFilter;

/// Number of binary search iterations for `f32` mantissa precision (24 bits) on the 500 Hz hot path.
const CBF_BISECTION_ITERS: usize = 24;

/// Maximum clamped candidate velocity in meters per second.
const MAX_CANDIDATE_VEL: f32 = 100.0;

/// Checks whether velocity `v` satisfies the braking-distance barrier
/// `robot_pos + v + v*(v+1)/2 <= effective_obstacle_pos` in `f64` to avoid `f32` absorption.
#[must_use]
fn satisfies_braking_barrier(robot_pos: f32, v: f32, effective_obstacle_pos: f32) -> bool {
    let v64 = f64::from(v);
    let stop_dist = (v64 * (v64 + 1.0)) * 0.5;
    let d_avail = f64::from(effective_obstacle_pos) - f64::from(robot_pos);
    v64 + stop_dist <= d_avail
}

impl CbfSafetyFilter {
    /// Creates a new CBF safety filter instance.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }

    /// Evaluates forward invariance and projects candidate velocity onto the safe velocity set
    /// via a fixed-iteration (`O(1)`) binary search returning the conservative lower bound.
    ///
    /// # Errors
    /// Returns [`VrkaError::InvalidVelocity`] if inputs are non-finite or negative.
    pub fn evaluate_safe_velocity(
        &self,
        robot_pos: f32,
        v_cand: f32,
        effective_obstacle_pos: f32,
    ) -> Result<f32, VrkaError> {
        if !robot_pos.is_finite() || !v_cand.is_finite() || !effective_obstacle_pos.is_finite() {
            return Err(VrkaError::InvalidVelocity);
        }
        if v_cand < 0.0 {
            return Err(VrkaError::InvalidVelocity);
        }

        let max_vel = v_cand.min(MAX_CANDIDATE_VEL);
        if robot_pos >= effective_obstacle_pos {
            return Ok(0.0);
        }
        if satisfies_braking_barrier(robot_pos, max_vel, effective_obstacle_pos) {
            return Ok(max_vel);
        }

        let mut lo = 0.0_f32;
        let mut hi = max_vel;
        for _ in 0..CBF_BISECTION_ITERS {
            let mid = lo + (hi - lo) * 0.5;
            if satisfies_braking_barrier(robot_pos, mid, effective_obstacle_pos) {
                lo = mid;
            } else {
                hi = mid;
            }
        }

        Ok(lo)
    }
}
