//! Animate the actual Blitz scroll offsets of the reader panes.

use dioxus::{html::geometry::WheelDelta, prelude::EventHandler};
use dioxus_native::NodeHandle;
use std::{
    cell::RefCell,
    time::{Duration, Instant},
};

pub(crate) const WHEEL_MULTIPLIER: f64 = 4.;
const LINE_PIXELS: f64 = 20.;
const SCROLL_DURATION: Duration = Duration::from_millis(100);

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
struct Motion {
    start: f64,
    target: f64,
    started: Instant,
}

impl Motion {
    fn position_at(self, now: Instant) -> f64 {
        let elapsed = now.saturating_duration_since(self.started);
        let progress = (elapsed.as_secs_f64() / SCROLL_DURATION.as_secs_f64()).min(1.);
        self.target + (self.start - self.target) * (1. - progress).powi(3)
    }
}

struct PaneAnimation {
    pane: NodeHandle,
    motion: Motion,
    measure: EventHandler<()>,
}

impl PaneAnimation {
    fn advance(&self, now: Instant) -> Option<(bool, bool)> {
        let mut doc = self.pane.doc_mut();
        let id = self.pane.node_id();
        let node = doc.get_node(id)?;
        let extent = f64::from(node.final_layout().scroll_height());
        let target = self.motion.target.min(extent);
        let position = self.motion.position_at(now).clamp(0., extent);
        let changed = node.scroll_offset().y != position;
        if changed {
            let x = node.scroll_offset().x;
            doc.scroll_to(id, x, position, blitz_dom::ScrollBehavior::Instant);
        }
        Some((changed, position != target))
    }
}

#[derive(Default)]
pub(crate) struct WheelAnimations {
    panes: RefCell<Vec<PaneAnimation>>,
}

impl WheelAnimations {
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

        // Sampling the curve between frames keeps rapid input from restarting at a stale offset.
        let start = previous
            .map_or(position, |motion| motion.position_at(now))
            .clamp(0., extent);
        let animation = PaneAnimation {
            pane: pane.clone(),
            motion: Motion {
                start,
                target,
                started: now,
            },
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
            panes.retain(|animation| {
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
        self.panes
            .borrow_mut()
            .retain(|animation| animation.pane.node_id() != pane.node_id());
    }

    pub(crate) fn clear(&self) {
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
