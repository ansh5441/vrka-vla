//! Contract test for Phase 4 swarm peer lease tightening and decay (Scenario S-05).

use vrka_abi::{assert_cache_line_aligned, VrkaError, CACHE_LINE_BYTES};
use vrka_swarm::{PeerLeaseAggregator, PeerLeaseFrame, DEFAULT_THREAT_POS};

assert_cache_line_aligned!(PeerLeaseFrame, 128);

#[test]
fn test_s05_swarm_peer_lease_tightening() {
    assert_eq!(core::mem::align_of::<PeerLeaseFrame>(), CACHE_LINE_BYTES);
    assert_eq!(core::mem::size_of::<PeerLeaseFrame>(), 128);

    let init_res = PeerLeaseAggregator::new(DEFAULT_THREAT_POS);
    assert!(init_res.is_ok(), "DEFAULT_THREAT_POS must be valid");
    let mut aggregator = init_res.unwrap_or_default();
    assert!((aggregator.effective_obstacle_pos() - DEFAULT_THREAT_POS).abs() < f32::EPSILON);

    let mut frame = PeerLeaseFrame::new_zeroed();
    frame.peer_pos = 4.0;
    frame.peer_vel = 0.5;
    frame.peer_lease_ttl = 3;

    let res = aggregator.ingest_frame(&frame);
    assert!(res.is_ok(), "Ingesting valid peer lease frame must succeed");
    assert!((aggregator.effective_obstacle_pos() - 4.0).abs() < f32::EPSILON);

    aggregator.step_tick();
    aggregator.step_tick();
    aggregator.step_tick();
    assert!((aggregator.effective_obstacle_pos() - DEFAULT_THREAT_POS).abs() < f32::EPSILON);
}

#[test]
fn test_s05_swarm_rejects_invalid_static_threat_pos() {
    assert_eq!(
        PeerLeaseAggregator::new(f32::NAN),
        Err(VrkaError::InvalidVelocity)
    );
    assert_eq!(
        PeerLeaseAggregator::new(f32::INFINITY),
        Err(VrkaError::InvalidVelocity)
    );
    assert_eq!(
        PeerLeaseAggregator::new(f32::NEG_INFINITY),
        Err(VrkaError::InvalidVelocity)
    );
    assert_eq!(
        PeerLeaseAggregator::new(-1.0),
        Err(VrkaError::InvalidVelocity)
    );
}
