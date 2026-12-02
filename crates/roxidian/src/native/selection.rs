//! Recognize a primary double press and keep the original word anchored during drag.

use super::{LayoutBarrier, inline_text};
use blitz_dom::{BaseDocument, NodeId};
use dioxus::{
    html::{geometry::PagePoint, input_data::MouseButton},
    prelude::{InteractionLocation, PointerEvent, PointerInteraction},
};
use std::{
    cell::Cell,
    iter::successors,
    time::{Duration, Instant},
};
use unicode_segmentation::UnicodeSegmentation;

const DOUBLE_CLICK_INTERVAL: Duration = Duration::from_millis(500);
const CLICK_SLOP: f64 = 2.;

#[derive(Clone, Copy)]
struct Press {
    pane: NodeId,
    point: PagePoint,
    at: Instant,
}

impl Press {
    fn is_near(self, point: PagePoint) -> bool {
        (self.point.x - point.x).abs() <= CLICK_SLOP && (self.point.y - point.y).abs() <= CLICK_SLOP
    }

    fn precedes(self, next: Self) -> bool {
        self.pane == next.pane
            && next.at.duration_since(self.at) < DOUBLE_CLICK_INTERVAL
            && self.is_near(next.point)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct WordRange {
    node: NodeId,
    start: usize,
    end: usize,
}

impl WordRange {
    fn at_point(doc: &BaseDocument, pane: NodeId, point: PagePoint) -> Option<Self> {
        let hit = doc
            .hit(point.x as f32, point.y as f32)
            .filter(|hit| hit.is_text)?;
        let root = doc.get_node(hit.node_id)?.inline_root_ancestor()?;
        if !successors(Some(root), |node| doc.get_node(node.parent?)).any(|node| node.id == pane) {
            return None;
        }
        let offset = root.text_offset_at_point(hit.x, hit.y)?;
        // The trailing half of a glyph may map to the end of its word.
        inline_text(root)?
            .unicode_word_indices()
            .take_while(|(start, _)| *start <= offset)
            .filter_map(|(start, word)| {
                let end = start + word.len();
                (offset <= end).then_some(Self {
                    node: root.id,
                    start,
                    end,
                })
            })
            .last()
    }

    fn select_through(self, doc: &mut BaseDocument, focus: Self) {
        let order = doc
            .compare_document_order(focus.node, self.node)
            .then_with(|| focus.start.cmp(&self.start));
        let (start, end) = match order.is_lt() {
            true => (focus, self),
            false => (self, focus),
        };
        doc.set_text_selection(start.node, start.start, end.node, end.end);
        doc.shell_provider.request_redraw();
    }
}

#[derive(Clone, Copy, Default)]
enum Gesture {
    #[default]
    Idle,
    Pressed(Press),
    Clicked(Press),
    Dragging {
        pane: NodeId,
        anchor: WordRange,
        focus: WordRange,
    },
}

#[derive(Default)]
pub(super) struct WordSelection(Cell<Gesture>);

impl LayoutBarrier {
    /// Select on the second press so the word is visible throughout the hold. @req DECL0004
    pub(crate) fn press_word_selection(
        &self,
        pane: &dioxus_native::NodeHandle,
        event: &PointerEvent,
    ) {
        if !event.is_primary()
            || event.trigger_button() != Some(MouseButton::Primary)
            || !event.default_action_enabled()
        {
            return;
        }
        let press = Press {
            pane: pane.node_id(),
            point: event.page_coordinates(),
            at: Instant::now(),
        };
        let Gesture::Clicked(previous) = self.word_selection.0.replace(Gesture::Pressed(press))
        else {
            return;
        };
        if !previous.precedes(press) {
            return;
        }

        self.flush();
        let mut doc = pane.doc_mut();
        if let Some(word) = WordRange::at_point(&doc, press.pane, press.point) {
            word.select_through(&mut doc, word);
            self.word_selection.0.set(Gesture::Dragging {
                pane: press.pane,
                anchor: word,
                focus: word,
            });
            event.prevent_default();
        }
    }

    pub(crate) fn drag_word_selection(&self, event: &PointerEvent) {
        if !event.is_primary() {
            return;
        }
        let point = event.page_coordinates();
        match self.word_selection.0.get() {
            Gesture::Pressed(press) if !press.is_near(point) => self.cancel_word_selection(),
            Gesture::Dragging {
                pane,
                anchor,
                focus,
            } if event.held_buttons().contains(MouseButton::Primary) => {
                event.prevent_default();
                self.flush();
                let mounted = self.mounted.borrow();
                let Some(handle) = mounted.as_ref() else {
                    return;
                };
                let mut doc = handle.doc_mut();
                let Some(word) =
                    WordRange::at_point(&doc, pane, point).filter(|word| *word != focus)
                else {
                    return;
                };
                if !doc
                    .get_node(anchor.node)
                    .and_then(inline_text)
                    .is_some_and(|text| {
                        text.is_char_boundary(anchor.start) && text.is_char_boundary(anchor.end)
                    })
                {
                    self.cancel_word_selection();
                    return;
                }
                anchor.select_through(&mut doc, word);
                self.word_selection.0.set(Gesture::Dragging {
                    pane,
                    anchor,
                    focus: word,
                });
            }
            Gesture::Dragging { .. } => self.cancel_word_selection(),
            _ => {}
        }
    }

    pub(crate) fn release_word_selection(&self, event: &PointerEvent) {
        if !event.is_primary() || event.trigger_button() != Some(MouseButton::Primary) {
            return;
        }
        match self.word_selection.0.replace(Gesture::Idle) {
            Gesture::Pressed(press) if press.is_near(event.page_coordinates()) => {
                self.word_selection.0.set(Gesture::Clicked(press));
            }
            Gesture::Dragging { .. } => event.prevent_default(),
            _ => {}
        }
    }

    pub(crate) fn cancel_word_selection(&self) {
        self.word_selection.0.set(Gesture::Idle);
    }
}
