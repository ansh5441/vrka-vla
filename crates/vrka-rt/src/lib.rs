//! Deterministic 500 Hz real-time control spine state machine and watchdog.

use vrka_abi::{ActionChunkSlot, FlightRecorderEntry, VrkaError};
use vrka_cbf::CbfSafetyFilter;

/// 500 Hz control spine operational mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CtrlMode {
    /// Active valid horizon lease with forward-invariant trajectory tracking.
    Nominal = 0,
    /// Approaching lease expiry; deterministic deceleration ladder active.
    DecelFallback = 1,
    /// Lease expired or safety fault; zero velocity stance locked.
    StanceLock = 2,
}

/// State of the 500 Hz real-time control spine.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RtSpineState {
    /// Monotonic control tick counter.
    pub tick: u64,
    /// Active control mode.
    pub mode: CtrlMode,
    /// Active horizon lease TTL in ticks.
    pub ctrl_ttl: u16,
    /// Commanded velocity in meters per second.
    pub ctrl_vel: f32,
    /// Current estimated robot position.
    pub robot_pos: f32,
    /// Current effective obstacle position.
    pub effective_obstacle_pos: f32,
}

impl Default for RtSpineState {
    fn default() -> Self {
        Self::new()
    }
}

impl RtSpineState {
    /// Creates an initial stance-locked spine state.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            tick: 0,
            mode: CtrlMode::StanceLock,
            ctrl_ttl: 0,
            ctrl_vel: 0.0,
            robot_pos: 0.0,
            effective_obstacle_pos: 7.0,
        }
    }
}

/// 500 Hz real-time daemon supervisor.
pub struct RtSpine {
    state: RtSpineState,
}

impl Default for RtSpine {
    fn default() -> Self {
        Self::new()
    }
}

/// Computes the next `(ttl, mode)` pair when no fresh valid action chunk arrives on a tick.
#[must_use]
const fn eval_ttl_decay(ttl: u16) -> (u16, CtrlMode) {
    if ttl > 2 {
        (ttl - 1, CtrlMode::Nominal)
    } else if ttl == 2 {
        (1, CtrlMode::DecelFallback)
    } else {
        (0, CtrlMode::StanceLock)
    }
}

/// Evaluates the candidate velocity for the given control mode and base velocity.
#[must_use]
fn eval_candidate_vel(mode: CtrlMode, base_vel: f32) -> f32 {
    match mode {
        CtrlMode::Nominal => base_vel,
        CtrlMode::DecelFallback => (base_vel - 1.0).max(0.0),
        CtrlMode::StanceLock => 0.0,
    }
}

impl RtSpine {
    /// Creates a new spine instance in stance lock.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: RtSpineState::new(),
        }
    }

    /// Returns the current spine state.
    #[must_use]
    pub const fn state(&self) -> &RtSpineState {
        &self.state
    }

    fn next_candidate_velocity(&mut self, fresh_read: Option<&ActionChunkSlot>) -> f32 {
        let (next_ttl, next_mode, base_vel) = match fresh_read {
            Some(chunk) if chunk.is_valid() => {
                let mode = if chunk.chunk_ttl > 1 {
                    CtrlMode::Nominal
                } else {
                    CtrlMode::DecelFallback
                };
                (chunk.chunk_ttl, mode, chunk.cmd_vel)
            }
            _ => {
                let (ttl, mode) = eval_ttl_decay(self.state.ctrl_ttl);
                (ttl, mode, self.state.ctrl_vel)
            }
        };

        self.state.ctrl_ttl = next_ttl;
        self.state.mode = next_mode;
        eval_candidate_vel(next_mode, base_vel)
    }

    /// Steps the 500 Hz control loop for a single tick.
    ///
    /// # Errors
    /// Returns [`VrkaError::SafetyViolation`] and forces [`CtrlMode::StanceLock`] if the CBF
    /// safety shield rejects the state or candidate velocity.
    pub fn step_tick(
        &mut self,
        now_ns: u64,
        fresh_read: Option<&ActionChunkSlot>,
    ) -> Result<FlightRecorderEntry, VrkaError> {
        let v_cand = self.next_candidate_velocity(fresh_read);

        if self.state.mode == CtrlMode::StanceLock {
            self.state.ctrl_vel = 0.0;
        } else {
            let filter = CbfSafetyFilter::new();
            if let Ok(safe_vel) = filter.evaluate_safe_velocity(
                self.state.robot_pos,
                v_cand,
                self.state.effective_obstacle_pos,
            ) {
                self.state.ctrl_vel = safe_vel;
                self.state.robot_pos += self.state.ctrl_vel;
            } else {
                self.state.mode = CtrlMode::StanceLock;
                self.state.ctrl_ttl = 0;
                self.state.ctrl_vel = 0.0;
                return Err(VrkaError::SafetyViolation);
            }
        }

        let entry = FlightRecorderEntry {
            tick: self.state.tick,
            timestamp_ns: now_ns,
            shm_seq: fresh_read.map_or(0, |c| c.header.sequence),
            jitter_ns: 0,
            ctrl_vel: self.state.ctrl_vel,
            robot_pos: self.state.robot_pos,
            ctrl_ttl: self.state.ctrl_ttl,
            peer_lease_ttl: 0,
            ctrl_mode: self.state.mode as u8,
            reserved0: [0u8; 3],
            reserved1: [0u8; 16],
        };

        self.state.tick += 1;
        Ok(entry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eval_ttl_decay_transitions_nominal_decel_stance_lock() {
        assert_eq!(eval_ttl_decay(4), (3, CtrlMode::Nominal));
        assert_eq!(eval_ttl_decay(3), (2, CtrlMode::Nominal));
        assert_eq!(eval_ttl_decay(2), (1, CtrlMode::DecelFallback));
        assert_eq!(eval_ttl_decay(1), (0, CtrlMode::StanceLock));
        assert_eq!(eval_ttl_decay(0), (0, CtrlMode::StanceLock));
    }

    #[test]
    fn eval_candidate_vel_clamps_non_negative() {
        assert!((eval_candidate_vel(CtrlMode::Nominal, 2.5) - 2.5).abs() < f32::EPSILON);
        assert!((eval_candidate_vel(CtrlMode::DecelFallback, 2.5) - 1.5).abs() < f32::EPSILON);
        assert!(eval_candidate_vel(CtrlMode::DecelFallback, 0.5).abs() < f32::EPSILON);
        assert!(eval_candidate_vel(CtrlMode::StanceLock, 2.5).abs() < f32::EPSILON);
    }

    #[test]
    fn step_tick_fails_closed_to_stance_lock_on_cbf_error() {
        let mut spine = RtSpine::new();
        spine.state.robot_pos = f32::NAN;

        let mut chunk = ActionChunkSlot::new_zeroed();
        chunk.chunk_ttl = 3;
        chunk.cmd_vel = 1.0;

        let res = spine.step_tick(1_000_000_000, Some(&chunk));
        assert_eq!(res, Err(VrkaError::SafetyViolation));
        assert_eq!(spine.state().mode, CtrlMode::StanceLock);
        assert_eq!(spine.state().ctrl_ttl, 0);
        assert!(spine.state().ctrl_vel.abs() < f32::EPSILON);
    }
}
