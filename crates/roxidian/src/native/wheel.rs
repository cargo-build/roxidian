//! Animate the actual Blitz scroll offsets of the reader panes.

use blitz_dom::NodeId;
use dioxus::{html::geometry::WheelDelta, prelude::EventHandler};
use dioxus_native::NodeHandle;
use std::{
    cell::RefCell,
    collections::HashMap,
    time::{Duration, Instant},
};

pub(crate) const WHEEL_MULTIPLIER: f64 = 4.;
const LINE_PIXELS: f64 = 20.;
const DEFAULT_DURATION: Duration = Duration::from_millis(200);
const MIN_DURATION: Duration = Duration::from_millis(120);
const MAX_DURATION: Duration = Duration::from_millis(360);
const CONTINUOUS_GAP: Duration = Duration::from_millis(200);
const DURATION_TO_INTERVAL_RATIO: f64 = 2.25;
const BURST_WINDOW: Duration = Duration::from_millis(120);
const MAX_BOOST_LEVEL: u8 = 4;
const BOOST_PER_LEVEL: f64 = 0.25;

pub(crate) fn wheel_pixels(delta: WheelDelta, page_height: f64) -> (f64, f64) {
    let scale = match delta {
        WheelDelta::Lines(_) => LINE_PIXELS,
        WheelDelta::Pixels(_) => 1.,
        WheelDelta::Pages(_) => page_height,
    };
    let delta = delta.strip_units();
    (delta.x * scale, delta.y * scale)
}

#[derive(Clone, Copy)]
struct MotionSample {
    position: f64,
    velocity: f64,
}

impl MotionSample {
    fn at_rest(position: f64) -> Self {
        Self {
            position,
            velocity: 0.,
        }
    }

    fn clamped(self, extent: f64) -> Self {
        let position = self.position.clamp(0., extent);
        if position == self.position {
            self
        } else {
            Self::at_rest(position)
        }
    }
}

#[derive(Clone, Copy)]
struct Motion {
    start: MotionSample,
    target: f64,
    started: Instant,
    duration: Duration,
}

impl Motion {
    fn new(start: MotionSample, target: f64, started: Instant, duration: Duration) -> Self {
        let distance = (target - start.position).abs();
        let duration = match (distance == 0., start.velocity == 0.) {
            (true, _) => Duration::ZERO,
            (_, true) => duration,
            // A shorter curve can carry a high initial speed without overshooting a nearby target.
            _ => Duration::from_secs_f64(
                duration
                    .as_secs_f64()
                    .min(2.5 * distance / start.velocity.abs()),
            ),
        };
        Self {
            start,
            target,
            started,
            duration,
        }
    }

    fn remaining(self, now: Instant) -> Duration {
        self.duration
            .saturating_sub(now.saturating_duration_since(self.started))
    }

    fn sample_at(self, now: Instant) -> MotionSample {
        let remaining = self.remaining(now);
        if remaining.is_zero() {
            return MotionSample::at_rest(self.target);
        }
        let duration = self.duration.as_secs_f64();
        let rest = remaining.as_secs_f64() / duration;
        let t = 1. - rest;
        let distance = self.target - self.start.position;
        // Cubic Hermite interpolation with the sampled initial velocity and zero final velocity.
        MotionSample {
            position: self.start.position
                + distance * t * t * (3. - 2. * t)
                + self.start.velocity * duration * t * rest * rest,
            velocity: rest * (6. * distance * t / duration + self.start.velocity * (1. - 3. * t)),
        }
    }

    fn retarget(self, target: f64, extent: f64, now: Instant, duration: Duration) -> Self {
        Self::new(self.sample_at(now).clamped(extent), target, now, duration)
    }
}

#[derive(Default)]
struct WheelSequence {
    last: Option<(Instant, bool)>,
    interval: Option<Duration>,
    boost_level: u8,
}

impl WheelSequence {
    fn step(&mut self, distance: f64, now: Instant, boost_enabled: bool) -> (f64, Duration) {
        let forward = distance.is_sign_positive();
        let gap = self
            .last
            .filter(|&(_, direction)| direction == forward)
            .map(|(at, _)| now.saturating_duration_since(at));
        self.last = Some((now, forward));
        self.interval = gap.filter(|&gap| gap < CONTINUOUS_GAP).map(|latest| {
            self.interval
                .map_or(latest, |previous| (previous + latest) / 2)
        });
        let duration = self.interval.map_or(DEFAULT_DURATION, |interval| {
            interval
                .mul_f64(DURATION_TO_INTERVAL_RATIO)
                .clamp(MIN_DURATION, MAX_DURATION)
        });
        self.boost_level = match boost_enabled && gap.is_some_and(|gap| gap < BURST_WINDOW) {
            true => (self.boost_level + 1).min(MAX_BOOST_LEVEL),
            false => 0,
        };
        (
            distance * (1. + f64::from(self.boost_level) * BOOST_PER_LEVEL),
            duration,
        )
    }
}

struct PaneAnimation {
    pane: NodeHandle,
    motion: Motion,
    measure: EventHandler<()>,
}

impl PaneAnimation {
    fn advance(&mut self, now: Instant) -> Option<(bool, bool)> {
        let mut doc = self.pane.doc_mut();
        let id = self.pane.node_id();
        let node = doc.get_node(id)?;
        let extent = f64::from(node.final_layout().scroll_height());
        let target = self.motion.target.min(extent);
        let sample = self.motion.sample_at(now);
        let bounded = sample.clamped(extent);
        if bounded.position != sample.position || target != self.motion.target {
            self.motion = Motion::new(bounded, target, now, self.motion.remaining(now));
        }
        let active = !self.motion.remaining(now).is_zero();
        let position = match active {
            true => bounded.position,
            false => target,
        };
        let changed = node.scroll_offset().y != position;
        if changed {
            let x = node.scroll_offset().x;
            doc.scroll_to(id, x, position, blitz_dom::ScrollBehavior::Instant);
        }
        Some((changed, active))
    }
}

pub(crate) struct WheelAnimations {
    panes: RefCell<Vec<PaneAnimation>>,
    sequences: RefCell<HashMap<NodeId, WheelSequence>>,
    boost_enabled: bool,
}

impl WheelAnimations {
    pub(crate) fn new(boost_enabled: bool) -> Self {
        Self {
            panes: RefCell::default(),
            sequences: RefCell::default(),
            boost_enabled,
        }
    }

    pub(crate) fn queue(
        &self,
        pane: &NodeHandle,
        delta: WheelDelta,
        now: Instant,
        measure: EventHandler<()>,
    ) -> bool {
        let WheelDelta::Lines(lines) = delta else {
            return false;
        };
        let distance = -lines.y * LINE_PIXELS * WHEEL_MULTIPLIER;
        if lines.x != 0. || !distance.is_finite() || distance == 0. {
            return false;
        }

        let doc = pane.doc();
        let Some(node) = doc.get_node(pane.node_id()) else {
            return false;
        };
        let extent = f64::from(node.final_layout().scroll_height());
        let position = node.scroll_offset().y;
        let (distance, duration) = self
            .sequences
            .borrow_mut()
            .entry(node.id)
            .or_default()
            .step(distance, now, self.boost_enabled);
        let mut panes = self.panes.borrow_mut();
        let existing = panes
            .iter()
            .position(|animation| animation.pane.node_id() == node.id);
        let previous = existing.map(|index| panes[index].motion);
        let pending_target = previous
            .map_or(position, |motion| motion.target)
            .min(extent);
        let target = (pending_target + distance).clamp(0., extent);
        if target == position {
            return match existing {
                Some(index) => {
                    panes.swap_remove(index);
                    true
                }
                None => false,
            };
        }
        if previous.is_some_and(|motion| motion.target == target) {
            return true;
        }

        let motion = match previous {
            Some(motion) => motion.retarget(target, extent, now, duration),
            None => Motion::new(MotionSample::at_rest(position), target, now, duration),
        };
        let animation = PaneAnimation {
            pane: pane.clone(),
            motion,
            measure,
        };
        match existing {
            Some(index) => panes[index] = animation,
            None => panes.push(animation),
        }
        doc.shell_provider.request_redraw();
        true
    }

    /// Apply this frame's offsets and return whether another frame is needed.
    pub(crate) fn advance(&self, now: Instant) -> bool {
        let mut changed = Vec::new();
        let active = {
            let mut panes = self.panes.borrow_mut();
            panes.retain_mut(|animation| {
                let Some((moved, active)) = animation.advance(now) else {
                    return false;
                };
                if moved {
                    changed.push(animation.measure);
                }
                active
            });
            !panes.is_empty()
        };
        changed.into_iter().for_each(|measure| measure.call(()));
        active
    }

    pub(crate) fn cancel(&self, pane: &NodeHandle) {
        self.sequences.borrow_mut().remove(&pane.node_id());
        self.panes
            .borrow_mut()
            .retain(|animation| animation.pane.node_id() != pane.node_id());
    }

    pub(crate) fn clear(&self) {
        self.sequences.borrow_mut().clear();
        self.panes.borrow_mut().clear();
    }

    #[cfg(test)]
    pub(crate) fn started_at(&self, id: blitz_dom::NodeId) -> Option<Instant> {
        self.panes
            .borrow()
            .iter()
            .find(|animation| animation.pane.node_id() == id)
            .map(|animation| animation.motion.started)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steady_wheel_cadence_maintains_speed() {
        [100, 60, 150].into_iter().for_each(|millis| {
            let started = Instant::now();
            let mut sequence = WheelSequence::default();
            let (distance, duration) = sequence.step(80., started, false);
            let mut motion = Motion::new(MotionSample::at_rest(0.), distance, started, duration);
            (1..=12).for_each(|tick| {
                let at = started + Duration::from_millis(tick * millis);
                let (distance, duration) = sequence.step(80., at, false);
                motion = motion.retarget(motion.target + distance, 2_000., at, duration);
            });
            let (slowest, fastest) = (0..=millis)
                .map(|ms| {
                    motion
                        .sample_at(motion.started + Duration::from_millis(ms))
                        .velocity
                })
                .fold((f64::INFINITY, 0_f64), |(slowest, fastest), speed| {
                    (slowest.min(speed), fastest.max(speed))
                });
            assert!(
                slowest >= fastest * 0.75,
                "{millis} ms cadence dropped from {fastest:.1} to {slowest:.1} CSS px/s"
            );
            let end = motion.sample_at(motion.started + Duration::from_secs(1));
            assert_eq!(end.position, 1040.);
            assert_eq!(end.velocity, 0.);
        });
    }

    #[test]
    fn motion_accelerates_and_brakes_before_settling() {
        let started = Instant::now();
        let motion = Motion::new(MotionSample::at_rest(0.), 80., started, DEFAULT_DURATION);
        let sample = |millis| motion.sample_at(started + Duration::from_millis(millis));
        assert_eq!(sample(0).velocity, 0.);
        let accelerating = sample(25);
        let peak = sample(100);
        let braking = sample(150);
        let tail = sample(190);
        assert!(accelerating.velocity > 0. && peak.velocity > accelerating.velocity);
        assert!(
            peak.velocity > braking.velocity
                && braking.velocity > tail.velocity
                && tail.velocity > 0.
        );
        assert!(
            0. < accelerating.position && braking.position < tail.position && tail.position < 80.
        );
        let stopped = sample(200);
        assert_eq!(stopped.position, 80.);
        assert_eq!(stopped.velocity, 0.);
    }

    #[test]
    fn retargeting_carries_the_current_position_and_velocity() {
        let started = Instant::now();
        let motion = Motion::new(MotionSample::at_rest(10.), 90., started, DEFAULT_DURATION);
        let retargeted_at = started + Duration::from_millis(20);
        let previous = motion.sample_at(retargeted_at);
        let next = motion.retarget(190., 300., retargeted_at, Duration::from_millis(225));
        let actual = next.sample_at(retargeted_at);
        assert!((actual.position - previous.position).abs() < 1e-9);
        assert!((actual.velocity - previous.velocity).abs() < 1e-9);
        assert!(
            next.sample_at(retargeted_at + Duration::from_millis(10))
                .velocity
                > actual.velocity
        );
    }

    #[test]
    fn burst_distance_caps_and_resets_at_the_threshold_or_on_reversal() {
        let started = Instant::now();
        let mut sequence = WheelSequence::default();
        let mut step = |millis, distance| {
            sequence
                .step(distance, started + Duration::from_millis(millis), true)
                .0
        };
        [
            (0, 80., 80.),
            (30, 80., 100.),
            (60, 80., 120.),
            (90, 80., 140.),
            (120, 80., 160.),
            (150, 80., 160.),
            (270, 80., 80.),
            (389, 80., 100.),
            (390, -80., -80.),
            (410, -80., -100.),
        ]
        .into_iter()
        .for_each(|(millis, distance, expected)| assert_eq!(step(millis, distance), expected));
    }

    #[test]
    fn animation_duration_tracks_cadence_with_boost_disabled() {
        let started = Instant::now();
        let mut sequence = WheelSequence::default();
        [
            (0, 80., 200_000),
            (100, 80., 225_000),
            (150, 80., 168_750),
            (290, 80., 241_875),
            (491, 80., 200_000),
            (521, 80., 120_000),
            (534, -80., 200_000),
            (703, -80., 360_000),
        ]
        .into_iter()
        .for_each(|(millis, distance, micros)| {
            let actual = sequence.step(distance, started + Duration::from_millis(millis), false);
            assert_eq!(actual, (distance, Duration::from_micros(micros)));
        });
    }
}
