//! Hover rails expose scrolling before Blitz's wheel-triggered scrollbar appears.

use crate::native::{
    ScrollMetrics, use_layout_barrier,
    wheel::{WHEEL_MULTIPLIER, wheel_pixels},
};
use dioxus::prelude::*;
use dioxus_native::NodeHandle;
use std::time::Instant;

#[component]
pub(super) fn ScrollPane(source: bool, style: String, children: Element) -> Element {
    let barrier = use_layout_barrier();
    let mut handle = use_signal(|| None::<NodeHandle>);
    let mut metrics = use_signal(ScrollMetrics::default);
    let mut dragging = use_signal(|| false);
    let mut rail_handle = use_signal(|| None::<NodeHandle>);
    let measure = use_callback(move |()| {
        // Blitz can update :hover during layout without sending pointerenter/leave.
        if !*dragging.peek()
            && !rail_handle.peek().as_ref().is_some_and(|rail| {
                rail.doc()
                    .get_node(rail.node_id())
                    .is_some_and(|node| node.is_hovered())
            })
        {
            return;
        }
        let current = handle.peek().as_ref().and_then(ScrollMetrics::read);
        if let Some(current) = current
            && *metrics.peek() != current
        {
            metrics.set(current);
        }
    });
    let sync = use_callback(move |active: bool| {
        if *dragging.peek() != active {
            dragging.set(active);
        }
        measure.call(());
    });
    let mounted = move |event: MountedEvent| {
        if let Some(node) = event.downcast::<NodeHandle>() {
            handle.set(Some(node.clone()));
        }
    };
    let cleanup = barrier.clone();
    let word_selection = barrier.clone();
    let animate_wheel = {
        let barrier = barrier.clone();
        move |event: &WheelEvent| {
            let delta = event.delta();
            if delta.is_zero() {
                return true;
            }
            let handle = handle.peek();
            let Some(node) = handle.as_ref() else {
                return false;
            };
            if !*dragging.peek()
                && event.held_buttons().is_empty()
                && barrier.wheel.queue(node, delta, Instant::now(), measure)
            {
                return true;
            }
            barrier.wheel.cancel(node);
            false
        }
    };
    let content_wheel = {
        let animate_wheel = animate_wheel.clone();
        move |event: WheelEvent| {
            if animate_wheel(&event) {
                event.prevent_default();
            }
        }
    };
    use_drop(move || {
        cleanup.cancel_word_selection();
        if let Some(node) = handle.peek().as_ref() {
            cleanup.cancel_scrollbar_drag(node);
            cleanup.wheel.cancel(node);
        }
    });
    let geometry = metrics();
    let rail = match dragging() {
        true => "scrollbar-rail dragging",
        false => "scrollbar-rail",
    };
    rsx! {
        div { class: "document-pane", style,
            onpointerdown: move |event| {
                if let Some(pane) = handle.peek().as_ref() {
                    word_selection.press_word_selection(pane, &event);
                }
            },
            if source {
                pre { class: "source", tabindex: "0", aria_label: "Readonly source",
                    onmounted: mounted, onwheel: content_wheel, onscroll: move |_| measure.call(()), {children} }
            } else {
                section { class: "preview", tabindex: "0", aria_label: "Markdown preview",
                    onmounted: mounted, onwheel: content_wheel, onscroll: move |_| measure.call(()), {children} }
            }
            div { class: rail, aria_hidden: true,
                onmounted: move |event| {
                    if let Some(node) = event.downcast::<NodeHandle>() {
                        rail_handle.set(Some(node.clone()));
                    }
                },
                onpointerenter: move |_| measure.call(()),
                onpointermove: move |_| measure.call(()),
                onwheel: move |event| {
                    event.prevent_default();
                    if animate_wheel(&event) { return; }
                    let (x, y) = wheel_pixels(event.delta(), metrics.peek().viewport);
                    let node = handle.read().clone();
                    if let Some(node) = node {
                        {
                            let mut doc = node.doc_mut();
                            doc.scroll_node_by(node.node_id(), x * WHEEL_MULTIPLIER, y * WHEEL_MULTIPLIER, |_| {});
                        }
                        measure.call(());
                    }
                },
                onpointerdown: move |event| {
                    if event.trigger_button() != Some(dioxus::html::input_data::MouseButton::Primary) { return; }
                    let node = handle.read().clone();
                    if let Some(node) = node {
                        event.prevent_default();
                        event.stop_propagation();
                        barrier.begin_scrollbar_drag(node, event.client_coordinates().y, sync);
                    }
                },
                if geometry.extent > 0.5 {
                    div { class: "scrollbar-thumb", style: "top: {geometry.thumb_top()}px; height: {geometry.thumb_length()}px" }
                }
            }
        }
    }
}
