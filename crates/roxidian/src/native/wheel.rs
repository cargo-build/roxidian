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
const RESPONSE_RATE: f64 = 40.;
const SETTLE_DISTANCE: f64 = 0.25;
const SETTLE_SPEED: f64 = 8.;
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

    fn settled(self, target: f64) -> bool {
        (self.position - target).abs() <= SETTLE_DISTANCE && self.velocity.abs() <= SETTLE_SPEED
    }
}

#[derive(Clone, Copy)]
struct Motion {
    start: MotionSample,
    target: f64,
    started: Instant,
}

impl Motion {
    fn sample_at(self, now: Instant) -> MotionSample {
        let elapsed = now.saturating_duration_since(self.started).as_secs_f64();
        let displacement = self.start.position - self.target;
        // The critically damped solution carries position and velocity across a new target.
        let linear = self.start.velocity + RESPONSE_RATE * displacement;
        let decay = (-RESPONSE_RATE * elapsed).exp();
        MotionSample {
            position: self.target + (displacement + linear * elapsed) * decay,
            velocity: (self.start.velocity - RESPONSE_RATE * linear * elapsed) * decay,
        }
    }

    fn retarget(self, target: f64, extent: f64, now: Instant) -> Self {
        Self {
            start: self.sample_at(now).clamped(extent),
            target,
            started: now,
        }
    }
}

#[derive(Default)]
struct WheelBurst {
    last: Option<(Instant, bool)>,
    level: u8,
}

impl WheelBurst {
    fn distance(&mut self, distance: f64, now: Instant) -> f64 {
        let forward = distance.is_sign_positive();
        let consecutive = self.last.is_some_and(|(at, direction)| {
            direction == forward && now.saturating_duration_since(at) < BURST_WINDOW
        });
        self.level = match consecutive {
            true => (self.level + 1).min(MAX_BOOST_LEVEL),
            false => 0,
        };
        self.last = Some((now, forward));
        distance * (1. + f64::from(self.level) * BOOST_PER_LEVEL)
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
            self.motion = Motion {
                start: bounded,
                target,
                started: now,
            };
        }
        let settled = bounded.settled(target);
        let position = match settled {
            true => target,
            false => bounded.position,
        };
        let changed = node.scroll_offset().y != position;
        if changed {
            let x = node.scroll_offset().x;
            doc.scroll_to(id, x, position, blitz_dom::ScrollBehavior::Instant);
        }
        Some((changed, !settled))
    }
}

pub(crate) struct WheelAnimations {
    panes: RefCell<Vec<PaneAnimation>>,
    bursts: Option<RefCell<HashMap<NodeId, WheelBurst>>>,
}

impl WheelAnimations {
    pub(crate) fn new(boost_enabled: bool) -> Self {
        Self {
            panes: RefCell::default(),
            bursts: boost_enabled.then(RefCell::default),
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
        let distance = self.bursts.as_ref().map_or(distance, |bursts| {
            bursts
                .borrow_mut()
                .entry(node.id)
                .or_default()
                .distance(distance, now)
        });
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
            Some(motion) => motion.retarget(target, extent, now),
            None => Motion {
                start: MotionSample::at_rest(position),
                target,
                started: now,
            },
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
        if let Some(bursts) = &self.bursts {
            bursts.borrow_mut().remove(&pane.node_id());
        }
        self.panes
            .borrow_mut()
            .retain(|animation| animation.pane.node_id() != pane.node_id());
    }

    pub(crate) fn clear(&self) {
        if let Some(bursts) = &self.bursts {
            bursts.borrow_mut().clear();
        }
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
    fn motion_accelerates_and_brakes_before_settling() {
        let started = Instant::now();
        let motion = Motion {
            start: MotionSample::at_rest(0.),
            target: 80.,
            started,
        };
        let sample = |millis| motion.sample_at(started + Duration::from_millis(millis));
        assert_eq!(sample(0).velocity, 0.);
        let accelerating = sample(10);
        let peak = sample(25);
        let braking = sample(80);
        let tail = sample(150);
        assert!(accelerating.velocity > 0. && peak.velocity > accelerating.velocity);
        assert!(
            peak.velocity > braking.velocity
                && braking.velocity > tail.velocity
                && tail.velocity > 0.
        );
        assert!(
            0. < accelerating.position && braking.position < tail.position && tail.position < 80.
        );
        assert!(!tail.settled(80.));
        assert!(sample(225).settled(80.));
    }

    #[test]
    fn retargeting_carries_the_current_position_and_velocity() {
        let started = Instant::now();
        let motion = Motion {
            start: MotionSample::at_rest(10.),
            target: 90.,
            started,
        };
        let retargeted_at = started + Duration::from_millis(20);
        let previous = motion.sample_at(retargeted_at);
        let next = motion.retarget(190., 300., retargeted_at);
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
        let mut burst = WheelBurst::default();
        let mut step =
            |millis, distance| burst.distance(distance, started + Duration::from_millis(millis));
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
}
