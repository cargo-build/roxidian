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
const START_STIFFNESS: f64 = 1250.;
const MIN_DURATION: Duration = Duration::from_millis(100);
const MAX_DURATION: Duration = Duration::from_millis(300);
const CONTINUOUS_GAP: Duration = Duration::from_millis(200);
const DURATION_TO_INTERVAL_RATIO: f64 = 1.8;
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
enum Response {
    Spring,
    Continuous(Duration),
}

#[derive(Clone, Copy)]
struct Motion {
    start: MotionSample,
    target: f64,
    started: Instant,
    response: Response,
}

impl Motion {
    fn new(mut start: MotionSample, target: f64, started: Instant, response: Response) -> Self {
        let distance = (target - start.position).abs();
        let response = match response {
            Response::Spring => {
                let limit = START_STIFFNESS.sqrt() * distance;
                start.velocity = start.velocity.clamp(-limit, limit);
                Response::Spring
            }
            // Shorten the curve near an edge to carry speed without overshoot.
            Response::Continuous(duration) if start.velocity != 0. => {
                let seconds = duration
                    .as_secs_f64()
                    .min(2.5 * distance / start.velocity.abs());
                Response::Continuous(Duration::from_secs_f64(seconds))
            }
            _ => response,
        };
        Self {
            start,
            target,
            started,
            response,
        }
    }

    fn spring(self, seconds: f64) -> MotionSample {
        // Closed-form critical damping keeps the first step independent of frame rate.
        let rate = START_STIFFNESS.sqrt();
        let offset = self.start.position - self.target;
        let travel = (self.start.velocity + rate * offset) * seconds;
        let decay = (-rate * seconds).exp();
        let remaining = (offset + travel) * decay;
        let velocity = (self.start.velocity - rate * travel) * decay;
        if remaining.abs() < 0.1 && velocity.abs() < 2. {
            return MotionSample::at_rest(self.target);
        }
        MotionSample {
            position: self.target + remaining,
            velocity,
        }
    }

    fn sample_at(self, now: Instant) -> MotionSample {
        let elapsed = now.saturating_duration_since(self.started);
        let Response::Continuous(duration) = self.response else {
            return self.spring(elapsed.as_secs_f64());
        };
        if elapsed >= duration || self.start.position == self.target {
            return MotionSample::at_rest(self.target);
        }
        let duration = duration.as_secs_f64();
        let t = elapsed.as_secs_f64() / duration;
        let rest = 1. - t;
        let distance = self.target - self.start.position;
        // Cubic Hermite interpolation with the sampled initial velocity and zero final velocity.
        MotionSample {
            position: self.start.position
                + distance * t * t * (3. - 2. * t)
                + self.start.velocity * duration * t * rest * rest,
            velocity: rest * (6. * distance * t / duration + self.start.velocity * (1. - 3. * t)),
        }
    }

    fn retarget(self, target: f64, extent: f64, now: Instant, response: Response) -> Self {
        Self::new(self.sample_at(now).clamped(extent), target, now, response)
    }
}

#[derive(Default)]
struct WheelSequence {
    last: Option<(Instant, bool)>,
    interval: Option<Duration>,
    boost_level: u8,
}

impl WheelSequence {
    fn step(&mut self, distance: f64, now: Instant, boost_enabled: bool) -> (f64, Response) {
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
        // Following repeated steps with separate springs would brake between notches.
        let response = self.interval.map_or(Response::Spring, |interval| {
            Response::Continuous(
                interval
                    .mul_f64(DURATION_TO_INTERVAL_RATIO)
                    .clamp(MIN_DURATION, MAX_DURATION),
            )
        });
        self.boost_level = match boost_enabled && gap.is_some_and(|gap| gap < BURST_WINDOW) {
            true => (self.boost_level + 1).min(MAX_BOOST_LEVEL),
            false => 0,
        };
        (
            distance * (1. + f64::from(self.boost_level) * BOOST_PER_LEVEL),
            response,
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
            self.motion = Motion::new(bounded, target, now, Response::Spring);
        }
        let position = bounded.position;
        let active = position != target || bounded.velocity != 0.;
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
        let (distance, response) = self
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
            Some(motion) => motion.retarget(target, extent, now, response),
            None => Motion::new(MotionSample::at_rest(position), target, now, response),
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
            let (distance, response) = sequence.step(80., started, false);
            let mut motion = Motion::new(MotionSample::at_rest(0.), distance, started, response);
            (1..=12).for_each(|tick| {
                let at = started + Duration::from_millis(tick * millis);
                let (distance, response) = sequence.step(80., at, false);
                motion = motion.retarget(motion.target + distance, 2_000., at, response);
            });
            let next_step = motion.sample_at(motion.started + Duration::from_millis(millis));
            assert!(
                motion.target - next_step.position < 40.,
                "lag at {millis} ms"
            );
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
        let motion = Motion::new(MotionSample::at_rest(0.), 80., started, Response::Spring);
        let sample = |millis| motion.sample_at(started + Duration::from_millis(millis));
        assert_eq!(sample(0).velocity, 0.);
        let accelerating = sample(7);
        let peak = sample(28);
        let braking = sample(100);
        let tail = sample(190);
        assert!(accelerating.position > 1.);
        assert!((42. ..43.).contains(&sample(50).position));
        assert!(accelerating.velocity > 0. && peak.velocity > accelerating.velocity);
        assert!(
            peak.velocity > braking.velocity
                && braking.velocity > tail.velocity
                && tail.velocity > 0.
        );
        assert!(
            0. < accelerating.position && braking.position < tail.position && tail.position < 80.
        );
        let stopped = sample(300);
        assert_eq!(stopped.position, 80.);
        assert_eq!(stopped.velocity, 0.);
    }

    #[test]
    fn retargeting_carries_the_current_position_and_velocity() {
        let started = Instant::now();
        let motion = Motion::new(MotionSample::at_rest(10.), 90., started, Response::Spring);
        let retargeted_at = started + Duration::from_millis(20);
        let previous = motion.sample_at(retargeted_at);
        let next = motion.retarget(
            190.,
            300.,
            retargeted_at,
            Response::Continuous(MIN_DURATION),
        );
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
    fn spring_brakes_on_reversal_and_settles_without_crossing_the_target() {
        let started = Instant::now();
        let forward = Motion::new(MotionSample::at_rest(100.), 180., started, Response::Spring);
        let at = started + Duration::from_millis(25);
        let reverse = forward.retarget(100., 500., at, Response::Spring);
        assert_eq!(
            reverse.sample_at(at).position,
            forward.sample_at(at).position
        );
        assert!(reverse.sample_at(at + Duration::from_millis(20)).velocity < 0.);
        (0..=300).for_each(|ms| {
            let position = reverse.sample_at(at + Duration::from_millis(ms)).position;
            assert!((100.0..130.0).contains(&position));
        });
        assert_eq!(
            reverse.sample_at(at + Duration::from_secs(1)).position,
            100.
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
            (0, 80., None),
            (100, 80., Some(180_000)),
            (150, 80., Some(135_000)),
            (290, 80., Some(193_500)),
            (491, 80., None),
            (521, 80., Some(100_000)),
            (534, -80., None),
            (703, -80., Some(300_000)),
        ]
        .into_iter()
        .for_each(|(millis, distance, micros)| {
            let (actual, response) =
                sequence.step(distance, started + Duration::from_millis(millis), false);
            assert_eq!(actual, distance);
            let duration = match response {
                Response::Spring => None,
                Response::Continuous(duration) => Some(duration),
            };
            assert_eq!(duration, micros.map(Duration::from_micros));
        });
    }
}
