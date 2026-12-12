//! Native DOM mutation and pointer regression.

use super::*;
use blitz_dom::Document as _;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

#[derive(Default)]
struct TestClipboard(std::sync::Mutex<Option<String>>);

impl blitz_traits::shell::ShellProvider for TestClipboard {
    fn set_clipboard_text(&self, text: String) -> Result<(), blitz_traits::shell::ClipboardError> {
        *self
            .0
            .lock()
            .map_err(|_| blitz_traits::shell::ClipboardError)? = Some(text);
        Ok(())
    }
    fn get_clipboard_text(&self) -> Result<String, blitz_traits::shell::ClipboardError> {
        self.0
            .lock()
            .map_err(|_| blitz_traits::shell::ClipboardError)?
            .clone()
            .ok_or(blitz_traits::shell::ClipboardError)
    }
}

struct Harness {
    doc: dioxus_native::DioxusDocument,
    state: Signal<State>,
    barrier: Rc<crate::native::LayoutBarrier>,
}

#[test]
fn preview_clicks_dispatch_images_and_keep_text_links() {
    use blitz_traits::events::{MouseEventButtons, UiEvent};
    use render::PreviewAction;
    use url::Url;

    fn preview() -> Element {
        let actions = use_context::<Rc<RefCell<Vec<PreviewAction>>>>();
        let onaction = use_callback(move |action| actions.borrow_mut().push(action));
        let nodes = document::parse(
            "[![local image](<media/still image.png>)](elsewhere.md)\n\n\
             ![remote animation](https://example.com/image?id=1)\n\n\
             [text link](elsewhere.md)",
        );
        rsx! {
            style { "img {{ width: 48px; height: 48px; }}" }
            article { class: "markdown",
                {render::nodes(&nodes, Path::new("/tmp/notes/doc.md"), onaction, "", 0)}
            }
        }
    }

    let actions = Rc::new(RefCell::new(Vec::<PreviewAction>::new()));
    let vdom = VirtualDom::new(preview);
    vdom.provide_root_context(actions.clone());
    let mut doc = dioxus_native::DioxusDocument::new(
        vdom,
        dioxus_native::DocumentConfig {
            viewport: Some(blitz_traits::shell::Viewport::new(
                640,
                480,
                1.,
                blitz_traits::shell::ColorScheme::Light,
            )),
            ..Default::default()
        },
    );
    doc.initial_build();
    doc.inner.borrow_mut().resolve(0.);
    for selector in [".markdown a img", ".markdown p:nth-child(2) img"] {
        let mut pointer = {
            let inner = doc.inner.borrow();
            let id = inner
                .query_selector(selector)
                .expect("selector")
                .expect(selector);
            inner
                .get_node(id)
                .expect("image node")
                .synthetic_click_event_data(Default::default())
        };
        pointer.buttons = MouseEventButtons::Primary;
        doc.handle_ui_event(UiEvent::PointerDown(pointer.clone()));
        pointer.buttons = MouseEventButtons::None;
        doc.handle_ui_event(UiEvent::PointerUp(pointer));
    }
    let mut pointer = pointer_at_text_offset(&doc, ".markdown p:nth-child(3)", 3);
    doc.handle_ui_event(UiEvent::PointerDown(pointer.clone()));
    pointer.buttons = MouseEventButtons::None;
    doc.handle_ui_event(UiEvent::PointerUp(pointer));

    assert_eq!(
        *actions.borrow(),
        [
            PreviewAction::Image(
                Url::from_file_path("/tmp/notes/media/still image.png").expect("absolute path")
            ),
            PreviewAction::Image(Url::parse("https://example.com/image?id=1").expect("image URL")),
            PreviewAction::Link("elsewhere.md".into()),
        ]
    );
}

#[test]
fn standalone_source_shows_syntax_and_search_matches() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let path = directory.path().join("main.rs");
    std::fs::write(&path, "fn main() { let value = 42; }\n").expect("source fixture");
    let Harness {
        mut doc,
        mut state,
        barrier,
    } = harness();
    doc.vdom.in_scope(ScopeId::APP, || {
        let mut state = state.write();
        state.mode = Mode::Source;
        state.document = Some(Arc::new(Document::load(&path).expect("source document")));
    });
    doc.poll(None);
    barrier.flush();
    assert!(
        !doc.inner
            .borrow()
            .query_selector_all("pre.source .syn-keyword")
            .expect("selector")
            .is_empty()
    );
    doc.vdom
        .in_scope(ScopeId::APP, || state.write().find_query = "value".into());
    doc.poll(None);
    barrier.flush();
    assert_eq!(
        doc.inner
            .borrow()
            .query_selector_all("pre.source mark")
            .expect("selector")
            .len(),
        1
    );
    assert!(
        !doc.inner
            .borrow()
            .query_selector_all("pre.source .syn-keyword")
            .expect("selector")
            .is_empty()
    );
    doc.vdom
        .in_scope(ScopeId::APP, || state.write().find_query = "fn main".into());
    doc.poll(None);
    barrier.flush();
    assert!(
        doc.inner
            .borrow()
            .query_selector_all("pre.source mark")
            .expect("selector")
            .len()
            >= 2
    );
    assert_eq!(
        state.peek().document.as_ref().expect("document").source,
        "fn main() { let value = 42; }\n"
    );
}

fn harness() -> Harness {
    harness_with_wheel_boost(true)
}

fn harness_with_wheel_boost(wheel_boost: bool) -> Harness {
    fn fixture() -> Element {
        let slot = use_context::<Rc<Cell<Option<Signal<State>>>>>();
        let state = use_signal(|| {
            let mut state = State::new(
                &Launch {
                    root: PathBuf::from("/tmp"),
                    file: None,
                },
                Theme::Synthwave,
                Mode::Split,
            );
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures/markdown-showcase.md");
            state.document = Some(Arc::new(Document::load(&path).expect("showcase fixture")));
            state
        });
        slot.set(Some(state));
        rsx! {Shell {state}}
    }
    let slot: Rc<Cell<Option<Signal<State>>>> = Rc::new(Cell::new(None));
    let barrier = Rc::new(crate::native::LayoutBarrier::new(wheel_boost));
    let vdom = VirtualDom::new(fixture);
    let clipboard: Arc<dyn blitz_traits::shell::ShellProvider> = Arc::new(TestClipboard::default());
    vdom.provide_root_context(clipboard.clone());
    vdom.provide_root_context(slot.clone());
    vdom.provide_root_context(barrier.clone());
    let mut doc = dioxus_native::DioxusDocument::new(
        vdom,
        dioxus_native::DocumentConfig {
            shell_provider: Some(clipboard),
            html_parser_provider: Some(Arc::new(blitz_html::HtmlProvider)),
            viewport: Some(blitz_traits::shell::Viewport::new(
                960,
                1050,
                1.,
                blitz_traits::shell::ColorScheme::Dark,
            )),
            ..Default::default()
        },
    );
    doc.initial_build();
    doc.inner.borrow_mut().resolve(0.);
    let state = slot.get().expect("mounted state");
    Harness {
        doc,
        state,
        barrier,
    }
}

#[test]
fn tree_pins_ancestors_and_sidebar_can_be_hidden() {
    use blitz_traits::events::{BlitzWheelDelta, BlitzWheelEvent, UiEvent};
    let Harness {
        mut doc,
        mut state,
        barrier,
    } = harness();
    let entry = |path: &str, directory, depth| Entry {
        path: PathBuf::from(path),
        name: path.into(),
        directory,
        depth,
        error: None,
    };
    doc.vdom.in_scope(ScopeId::APP, || {
        let mut state = state.write();
        state.rows = std::iter::once(entry("/a", true, 0))
            .chain(std::iter::once(entry("/a/b", true, 1)))
            .chain((0..100).map(|i| entry(&format!("/a/b/file-{i}"), false, 2)))
            .collect();
        state.expanded = [PathBuf::from("/a"), PathBuf::from("/a/b")]
            .into_iter()
            .collect();
    });
    doc.poll(None);
    barrier.flush();
    let tree = doc
        .inner
        .borrow()
        .query_selector("nav.tree")
        .expect("selector")
        .expect("tree");
    let pointer = doc
        .inner
        .borrow()
        .get_node(tree)
        .expect("tree")
        .synthetic_click_event_data(Default::default());
    doc.handle_ui_event(UiEvent::PointerMove(pointer.clone()));
    doc.handle_ui_event(UiEvent::Wheel(BlitzWheelEvent {
        delta: BlitzWheelDelta::Pixels(0., -240.),
        coords: pointer.coords,
        buttons: Default::default(),
        mods: Default::default(),
        element: Default::default(),
    }));
    assert_eq!(
        doc.inner
            .borrow()
            .get_node(tree)
            .expect("tree")
            .scroll_offset()
            .y,
        960.
    );
    doc.poll(None);
    barrier.flush();
    assert_eq!(
        doc.inner
            .borrow()
            .query_selector_all(".tree-sticky .folder")
            .expect("selector")
            .len(),
        2
    );
    doc.vdom.in_scope(ScopeId::APP, || {
        state.write().layout.sidebar_visible = false
    });
    doc.poll(None);
    barrier.flush();
    assert!(
        doc.inner
            .borrow()
            .query_selector("nav.tree")
            .expect("selector")
            .is_none()
    );
    doc.vdom
        .in_scope(ScopeId::APP, || state.write().layout.sidebar_visible = true);
    doc.poll(None);
    barrier.flush();
    assert_eq!(state.read().expanded.len(), 2);
    assert_eq!(
        doc.inner
            .borrow()
            .query_selector_all("nav.tree .tree-row")
            .expect("selector")
            .len(),
        102
    );
}

#[test]
fn guide_names_animate_in_the_native_style_engine_and_files_have_svg_icons() {
    let Harness {
        mut doc,
        mut state,
        barrier,
    } = harness();
    doc.vdom.in_scope(ScopeId::APP, || {
        state.write().rows = ["AGENTS.md", "SKILL.md", "README.md"]
            .into_iter()
            .map(|name| Entry {
                path: PathBuf::from("/tmp").join(name),
                name: name.into(),
                directory: false,
                depth: 0,
                error: None,
            })
            .collect();
    });
    doc.poll(None);
    barrier.flush();
    let letters = doc
        .inner
        .borrow()
        .query_selector_all(".guide-letter")
        .expect("selector");
    assert_eq!(letters.len(), 17);
    assert_eq!(
        doc.inner
            .borrow()
            .query_selector_all(".file-icon svg")
            .expect("selector")
            .len(),
        3
    );
    assert_eq!(
        doc.inner
            .borrow()
            .query_selector_all(".file-markdown .name")
            .expect("selector")
            .len(),
        1
    );
    let colour = || {
        format!(
            "{:?}",
            doc.inner
                .borrow()
                .get_node(letters[0])
                .expect("letter")
                .primary_styles()
                .expect("style")
                .clone_color()
        )
    };
    doc.inner.borrow_mut().resolve(0.);
    let before = colour();
    doc.inner.borrow_mut().resolve(2.);
    let after = colour();
    assert_ne!(before, after, "guide text must actually animate in Blitz");
}

#[test]
fn selection_copy_uses_selected_text_instead_of_the_whole_source() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            let Harness {
                mut doc,
                state,
                barrier,
            } = harness();
            let heading = doc
                .inner
                .borrow()
                .query_selector("h1")
                .expect("selector")
                .expect("heading");
            doc.inner
                .borrow_mut()
                .set_text_selection(heading, 0, heading, 8);
            let selected = barrier.selected_text().expect("selected heading");
            assert_eq!(selected, "roxidian");
            doc.vdom.in_scope(ScopeId::APP, || {
                copy_text(state, selected, "Selection copied")
            });
            clipboard_receipt(&mut doc, "roxidian").await;
        });
}

#[test]
fn double_click_selects_and_copies_a_word_in_preview_and_source() -> anyhow::Result<()> {
    use blitz_traits::events::{MouseEventButtons, UiEvent};
    let directory = tempfile::tempdir()?;
    let file = directory.path().join("words.md");
    std::fs::write(&file, "привет, второй, третий.\n\nследующая строка.\n")?;
    let document = Arc::new(Document::load(&file)?);
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            for (mode, selector) in [(Mode::Preview, ".preview p"), (Mode::Source, ".source")] {
                let Harness {
                    mut doc,
                    mut state,
                    barrier,
                } = harness();
                doc.vdom.in_scope(ScopeId::APP, || {
                    let mut state = state.write();
                    state.mode = mode;
                    state.document = Some(document.clone());
                });
                doc.poll(None);
                barrier.flush();
                let first = pointer_at_text_offset(&doc, selector, "п".len());
                let second = pointer_at_text_offset(&doc, selector, "привет, в".len());
                let third = pointer_at_text_offset(&doc, selector, "привет, второй, т".len());

                doc.handle_ui_event(UiEvent::PointerDown(first.clone()));
                doc.handle_ui_event(UiEvent::PointerMove(second.clone()));
                assert_eq!(
                    barrier.selected_text().as_deref(),
                    Some("ривет, в"),
                    "{selector} a regular drag uses character boundaries"
                );
                let mut release = second.clone();
                release.buttons = MouseEventButtons::None;
                doc.handle_ui_event(UiEvent::PointerUp(release.clone()));

                doc.handle_ui_event(UiEvent::PointerDown(second.clone()));
                assert_eq!(barrier.selected_text(), None, "{selector} press after drag");
                doc.handle_ui_event(UiEvent::PointerUp(release.clone()));
                assert_eq!(barrier.selected_text(), None, "{selector} single click");
                doc.handle_ui_event(UiEvent::PointerDown(second));
                assert_eq!(
                    barrier.selected_text().as_deref(),
                    Some("второй"),
                    "{selector} second press before release"
                );
                doc.handle_ui_event(UiEvent::PointerMove(third.clone()));
                assert_eq!(
                    barrier.selected_text().as_deref(),
                    Some("второй, третий"),
                    "{selector} forward drag selects entire words"
                );
                if mode == Mode::Preview {
                    let paragraph =
                        pointer_at_text_offset(&doc, ".preview p:nth-child(2)", "с".len());
                    doc.handle_ui_event(UiEvent::PointerMove(paragraph));
                    assert_eq!(
                        barrier.selected_text().as_deref(),
                        Some("второй, третий. следующая"),
                        "drag across paragraphs uses each word's document order"
                    );
                }
                doc.handle_ui_event(UiEvent::PointerMove(first));
                assert_eq!(
                    barrier.selected_text().as_deref(),
                    Some("привет, второй"),
                    "{selector} reverse drag keeps the anchor word"
                );
                let sidebar_visible = state.peek().layout.sidebar_visible;
                let mut toolbar = {
                    let inner = doc.inner.borrow();
                    let id = inner
                        .query_selector(".workspace-toggle")
                        .expect("selector")
                        .expect("workspace toggle");
                    inner
                        .get_node(id)
                        .expect("workspace toggle node")
                        .synthetic_click_event_data(Default::default())
                };
                toolbar.buttons = MouseEventButtons::Primary;
                doc.handle_ui_event(UiEvent::PointerMove(toolbar.clone()));
                assert_eq!(
                    barrier.selected_text().as_deref(),
                    Some("привет, второй"),
                    "{selector} a held drag stays in its pane"
                );
                toolbar.buttons = MouseEventButtons::None;
                doc.handle_ui_event(UiEvent::PointerUp(toolbar));
                assert_eq!(
                    state.peek().layout.sidebar_visible,
                    sidebar_visible,
                    "{selector} releasing a selection over the toolbar does not click it"
                );
                let mut hover = third;
                hover.buttons = MouseEventButtons::None;
                doc.handle_ui_event(UiEvent::PointerMove(hover));
                assert_eq!(barrier.selected_text().as_deref(), Some("привет, второй"));
                doc.vdom
                    .in_scope(ScopeId::APP, || copy_shortcut(state, &barrier, false));
                clipboard_receipt(&mut doc, "привет, второй").await;
            }
        });
    Ok(())
}

fn pointer_at_text_offset(
    doc: &dioxus_native::DioxusDocument,
    selector: &str,
    offset: usize,
) -> blitz_traits::events::BlitzPointerEvent {
    use blitz_traits::events::{MouseEventButtons, PointerCoords};

    let inner = doc.inner.borrow();
    let id = inner
        .query_selector(selector)
        .expect("selector")
        .expect("text");
    let node = inner.get_node(id).expect("reader text node");
    let position = node.absolute_position(0., 0.);
    let layout = node.final_layout();
    let y = position.y + layout.padding.top + 10.;
    let x = (0..layout.content_box_width().floor() as u32)
        .map(|column| position.x + layout.padding.left + column as f32 + 0.5)
        .find(|&x| {
            inner.find_text_position(x, y) == Some((id, offset))
                && inner.hit(x, y).is_some_and(|hit| hit.is_text)
        })
        .unwrap_or_else(|| panic!("no text hit for {selector} at byte {offset}"));
    let mut pointer = node.synthetic_click_event_data(Default::default());
    pointer.coords = PointerCoords {
        page_x: x,
        page_y: y,
        client_x: x,
        client_y: y,
        screen_x: x,
        screen_y: y,
    };
    pointer.buttons = MouseEventButtons::Primary;
    pointer
}

#[test]
fn reader_hit_test_during_mode_changes() {
    let Harness {
        mut doc,
        mut state,
        barrier,
    } = harness();
    [Mode::Source, Mode::Split, Mode::Preview]
        .into_iter()
        .for_each(|mode| {
            let started = std::time::Instant::now();
            doc.vdom
                .in_scope(ScopeId::APP, || state.write().mode = mode);
            doc.poll(None);
            barrier.flush();
            eprintln!("native {mode:?} update/layout: {:?}", started.elapsed());
            (0..1050).step_by(20).for_each(|y| {
                (0..960).step_by(20).for_each(|x| {
                    let _ = doc.inner.borrow().hit(x as f32, y as f32);
                })
            });
            doc.inner.borrow_mut().resolve(0.);
        });
    assert_eq!(
        doc.inner
            .borrow()
            .query_selector_all("thead th")
            .expect("selector")
            .len(),
        2
    );
    assert!(
        doc.inner
            .borrow()
            .query_selector_all("script")
            .expect("selector")
            .is_empty()
    );
    assert!(
        doc.inner
            .borrow()
            .query_selector_all(".code-block .syn-command")
            .expect("selector")
            .len()
            > 5
    );
    assert!(
        doc.inner
            .borrow_mut()
            .scroll_to_fragment("explore-without-editing")
    );
    doc.vdom
        .in_scope(ScopeId::APP, || state.write().find_query = "pacman".into());
    doc.poll(None);
    barrier.flush();
    assert!(
        !doc.inner
            .borrow()
            .query_selector_all(".code-block mark")
            .expect("selector")
            .is_empty()
    );
    doc.vdom
        .in_scope(ScopeId::APP, || state.write().find_query.clear());
    doc.poll(None);
    barrier.flush();
    assert!(
        !doc.inner
            .borrow()
            .query_selector_all(".code-block .syn-command")
            .expect("selector")
            .is_empty()
    );
    let _ = doc.inner.borrow().hit(700., 500.);
}

#[test]
fn changing_workspace_resets_tree_scroll() {
    let Harness {
        mut doc,
        mut state,
        barrier,
    } = harness();
    let rows = |count: usize| {
        (0..count)
            .map(|index| Entry {
                path: PathBuf::from(format!("/tmp/entry-{index}")),
                name: format!("entry-{index}"),
                directory: false,
                depth: 0,
                error: None,
            })
            .collect::<Vec<_>>()
    };
    doc.vdom.in_scope(ScopeId::APP, || {
        let mut state = state.write();
        state.root = PathBuf::from("/tmp/child");
        state.rows = rows(150);
    });
    doc.poll(None);
    barrier.flush();
    let tree = doc
        .inner
        .borrow()
        .query_selector("nav.tree")
        .expect("selector")
        .expect("tree");
    doc.inner
        .borrow_mut()
        .scroll_to(tree, 0., 3000., blitz_dom::ScrollBehavior::Instant);
    assert!(
        doc.inner
            .borrow()
            .get_node(tree)
            .expect("tree node")
            .scroll_offset()
            .y
            > 100.
    );
    doc.vdom.in_scope(ScopeId::APP, || {
        let mut state = state.write();
        state.root = PathBuf::from("/tmp");
        state.rows = rows(3);
    });
    doc.poll(None);
    barrier.flush();
    let tree = doc
        .inner
        .borrow()
        .query_selector("nav.tree")
        .expect("selector")
        .expect("tree");
    assert_eq!(
        doc.inner
            .borrow()
            .get_node(tree)
            .expect("tree node")
            .scroll_offset()
            .y,
        0.
    );
}

#[test]
fn pane_geometry_changes_without_changing_document_padding() {
    let Harness {
        mut doc,
        mut state,
        barrier,
    } = harness();
    doc.vdom.in_scope(ScopeId::APP, || {
        let mut state = state.write();
        state.layout.resize(layout::Boundary::Sidebar, 350., 960.);
        state.layout.split = 0.7;
    });
    doc.poll(None);
    barrier.flush();
    let inner = doc.inner.borrow();
    let sidebar = inner
        .query_selector("aside.sidebar")
        .expect("selector")
        .expect("sidebar");
    let node = inner.get_node(sidebar).expect("sidebar node");
    assert!((node.final_layout().size.width - 350.).abs() < 1.);
    let article = inner
        .query_selector("article.markdown")
        .expect("selector")
        .expect("article");
    let node = inner.get_node(article).expect("article node");
    assert!((node.final_layout().padding.left - 48.).abs() < 1.);
}

#[test]
fn wheel_moves_promptly_and_measures_the_hidden_rail_on_entry() {
    use blitz_traits::events::BlitzWheelDelta;
    use std::time::Duration;
    let Harness {
        mut doc, barrier, ..
    } = harness();
    let (pane, rail) = {
        let inner = doc.inner.borrow();
        let pane = inner
            .query_selector(".preview")
            .expect("selector")
            .expect("preview");
        let rail = inner.query_selector_all(".scrollbar-rail").expect("rails")[1];
        (pane, rail)
    };
    wheel_at(&mut doc, pane, BlitzWheelDelta::Lines(0., -1.));
    let started = barrier.wheel.started_at(pane).expect("animation");
    assert!(barrier.wheel.advance(started + Duration::from_millis(50)));
    let offset = barrier.read_document_scroll().preview.y;
    assert!(
        (40.0..44.0).contains(&offset),
        "first 50 ms moved {offset} px"
    );
    doc.poll(None);
    barrier.flush();
    assert!(
        doc.inner
            .borrow()
            .get_node(rail)
            .expect("rail")
            .children
            .is_empty()
    );

    // A layout shift can put the rail under a stationary pointer without an enter event.
    {
        let mut inner = doc.inner.borrow_mut();
        let point = inner
            .get_node(rail)
            .expect("rail")
            .synthetic_click_event_data(Default::default())
            .coords;
        inner.set_hover_to(point.page_x, point.page_y);
    }
    assert!(barrier.wheel.advance(started + Duration::from_millis(80)));
    doc.poll(None);
    barrier.flush();
    let inner = doc.inner.borrow();
    let thumb = inner.get_node(rail).expect("rail").children[0];
    assert!(
        inner
            .get_node(thumb)
            .expect("thumb")
            .final_layout()
            .location
            .y
            > 0.
    );
    assert!(inner.get_node(pane).expect("pane").scroll_offset().y > offset);
}

#[test]
fn wheel_accumulates_per_pane_and_animates_real_offsets() {
    use blitz_traits::events::BlitzWheelDelta;
    use std::time::Duration;
    let Harness {
        mut doc,
        mut state,
        barrier,
    } = harness_with_wheel_boost(false);
    let (source, preview, rail) = {
        let inner = doc.inner.borrow();
        let source = inner
            .query_selector(".source")
            .expect("selector")
            .expect("source pane");
        let preview = inner
            .query_selector(".preview")
            .expect("selector")
            .expect("preview pane");
        let rails = inner.query_selector_all(".scrollbar-rail").expect("rails");
        (source, preview, rails[1])
    };
    let read = || barrier.read_document_scroll();
    wheel_at(&mut doc, source, BlitzWheelDelta::Lines(-1., 0.));
    assert_eq!(
        read().source.x,
        80.,
        "horizontal wheel input moves instantly"
    );
    assert!(barrier.wheel.started_at(source).is_none());
    (0..3).for_each(|_| wheel_at(&mut doc, source, BlitzWheelDelta::Lines(0., -1.)));
    wheel_at(&mut doc, source, BlitzWheelDelta::Pixels(0., 0.));
    assert!(
        barrier.wheel.started_at(source).is_some(),
        "a zero-delta packet is a no-op"
    );
    wheel_at(&mut doc, rail, BlitzWheelDelta::Lines(0., -1.));
    assert_eq!((read().source.y, read().preview.y), (0., 0.));

    let source_started = barrier.wheel.started_at(source).expect("source animation");
    let preview_started = barrier
        .wheel
        .started_at(preview)
        .expect("preview animation");
    assert!(
        barrier
            .wheel
            .advance(source_started + Duration::from_millis(50))
    );
    let mid = read().source.y;
    assert!(mid > 0. && mid < 240.);
    assert!(
        !barrier
            .wheel
            .advance(source_started.max(preview_started) + Duration::from_secs(1))
    );
    assert_eq!((read().source.y, read().preview.y), (240., 80.));
    assert_eq!(
        read().source.x,
        80.,
        "vertical motion preserves horizontal offset"
    );
    doc.poll(None);
    barrier.flush();

    let thumb_top = {
        let inner = doc.inner.borrow();
        let thumb = inner.get_node(rail).expect("rail").children[0];
        inner
            .get_node(thumb)
            .expect("thumb")
            .final_layout()
            .location
            .y
    };
    assert!(thumb_top > 0., "the rail follows the animated pane");

    wheel_at(&mut doc, source, BlitzWheelDelta::Lines(0., -1.));
    assert!(barrier.wheel.started_at(source).is_some());
    wheel_at(&mut doc, source, BlitzWheelDelta::Pixels(0., -50.));
    assert_eq!(read().source.y, 440., "pixel input moves instantly");
    assert!(
        !barrier
            .wheel
            .advance(std::time::Instant::now() + Duration::from_secs(1))
    );
    assert_eq!((read().source.y, read().preview.y), (440., 80.));

    wheel_at(&mut doc, rail, BlitzWheelDelta::Lines(0., -1.));
    assert!(barrier.wheel.started_at(preview).is_some());
    doc.vdom
        .in_scope(ScopeId::APP, || state.write().mode = Mode::Source);
    doc.poll(None);
    barrier.flush();
    assert!(
        barrier.wheel.started_at(preview).is_none(),
        "unmount drops the pending target"
    );
}

#[test]
fn wheel_boost_follows_the_pane_from_content_to_rail() {
    use blitz_traits::events::BlitzWheelDelta;
    use std::time::Duration;
    let Harness {
        mut doc, barrier, ..
    } = harness();
    let (source, preview, source_rail, preview_rail) = {
        let inner = doc.inner.borrow();
        let source = inner
            .query_selector(".source")
            .expect("selector")
            .expect("source");
        let preview = inner
            .query_selector(".preview")
            .expect("selector")
            .expect("preview");
        let rails = inner.query_selector_all(".scrollbar-rail").expect("rails");
        (source, preview, rails[0], rails[1])
    };
    wheel_at(&mut doc, source, BlitzWheelDelta::Lines(0., -1.));
    let first = barrier.wheel.started_at(source).expect("first step");
    wheel_at(&mut doc, source_rail, BlitzWheelDelta::Pixels(0., 0.));
    wheel_at(&mut doc, source_rail, BlitzWheelDelta::Lines(0., -1.));
    let second = barrier.wheel.started_at(source).expect("second step");
    wheel_at(&mut doc, preview_rail, BlitzWheelDelta::Lines(0., -1.));
    let third = barrier.wheel.started_at(preview).expect("preview step");
    assert!(
        !barrier
            .wheel
            .advance(second.max(third) + Duration::from_secs(1))
    );
    let expected = if second.duration_since(first) < Duration::from_millis(120) {
        180.
    } else {
        160.
    };
    let positions = barrier.read_document_scroll();
    assert_eq!((positions.source.y, positions.preview.y), (expected, 80.));
}

#[test]
fn wheel_reversal_and_edges_keep_the_signed_target() {
    use blitz_traits::events::BlitzWheelDelta;
    use std::time::Duration;
    let Harness {
        mut doc, barrier, ..
    } = harness();
    let (preview, rail, extent) = {
        let inner = doc.inner.borrow();
        let preview = inner
            .query_selector(".preview")
            .expect("selector")
            .expect("preview");
        let rails = inner.query_selector_all(".scrollbar-rail").expect("rails");
        let extent = inner
            .get_node(preview)
            .expect("preview")
            .final_layout()
            .scroll_height();
        (preview, rails[1], f64::from(extent))
    };
    let down = BlitzWheelDelta::Lines(0., -1.);
    wheel_at(&mut doc, rail, down.clone());
    wheel_at(&mut doc, rail, BlitzWheelDelta::Lines(0., 1.));
    assert!(barrier.wheel.started_at(preview).is_none());
    assert_eq!(barrier.read_document_scroll().preview.y, 0.);

    doc.inner.borrow_mut().scroll_to(
        preview,
        0.,
        extent - 20.,
        blitz_dom::ScrollBehavior::Instant,
    );
    wheel_at(&mut doc, rail, down.clone());
    let started = barrier
        .wheel
        .started_at(preview)
        .expect("preview animation");
    wheel_at(&mut doc, rail, down);
    assert_eq!(
        barrier.wheel.started_at(preview),
        Some(started),
        "a bounded target keeps its frame schedule"
    );
    assert!(barrier.wheel.advance(started + Duration::from_millis(100)));
    assert!(barrier.read_document_scroll().preview.y < extent);
    assert!(!barrier.wheel.advance(started + Duration::from_secs(1)));
    assert_eq!(barrier.read_document_scroll().preview.y, extent);
}

fn wheel_at(
    doc: &mut dioxus_native::DioxusDocument,
    hovered: blitz_dom::NodeId,
    delta: blitz_traits::events::BlitzWheelDelta,
) {
    use blitz_traits::events::{BlitzWheelEvent, UiEvent};
    let pointer = doc
        .inner
        .borrow()
        .get_node(hovered)
        .expect("wheel target")
        .synthetic_click_event_data(Default::default());
    doc.handle_ui_event(UiEvent::PointerMove(pointer.clone()));
    doc.handle_ui_event(UiEvent::Wheel(BlitzWheelEvent {
        delta,
        coords: pointer.coords,
        buttons: Default::default(),
        mods: Default::default(),
        element: Default::default(),
    }));
}

#[test]
fn document_scrollbar_reveals_before_wheel_and_drags_each_pane() {
    use blitz_traits::events::{BlitzWheelDelta, BlitzWheelEvent, MouseEventButton, UiEvent};
    [Mode::Preview, Mode::Source, Mode::Split]
        .into_iter()
        .for_each(|mode| {
            let Harness {
                mut doc,
                mut state,
                barrier,
            } = harness();
            doc.vdom
                .in_scope(ScopeId::APP, || state.write().mode = mode);
            doc.poll(None);
            barrier.flush();
            let panes = doc
                .inner
                .borrow()
                .query_selector_all(".document-pane")
                .expect("panes");
            assert_eq!(panes.len(), if mode == Mode::Split { 2 } else { 1 });
            panes.into_iter().for_each(|pane| {
                let (content, rail) = {
                    let inner = doc.inner.borrow();
                    let children = &inner.get_node(pane).expect("pane").children;
                    (children[0], children[1])
                };
                assert_eq!(
                    doc.inner
                        .borrow()
                        .get_node(content)
                        .expect("content")
                        .scroll_offset()
                        .y,
                    0.
                );
                let pointer = doc
                    .inner
                    .borrow()
                    .get_node(rail)
                    .expect("rail")
                    .synthetic_click_event_data(Default::default());
                assert_eq!(
                    doc.inner
                        .borrow()
                        .get_node(rail)
                        .expect("rail")
                        .primary_styles()
                        .expect("style")
                        .clone_opacity(),
                    0.
                );
                doc.handle_ui_event(UiEvent::PointerMove(pointer));
                doc.poll(None);
                barrier.flush();
                assert_eq!(
                    doc.inner
                        .borrow()
                        .get_node(rail)
                        .expect("rail")
                        .primary_styles()
                        .expect("style")
                        .clone_opacity(),
                    1.
                );
                wheel_at(&mut doc, rail, BlitzWheelDelta::Lines(0., -1.));
                assert!(barrier.wheel.started_at(content).is_some());
                let thumb = doc.inner.borrow().get_node(rail).expect("rail").children[0];
                let mut pointer = doc
                    .inner
                    .borrow()
                    .get_node(thumb)
                    .expect("thumb")
                    .synthetic_click_event_data(Default::default());
                pointer.button = MouseEventButton::Main;
                doc.handle_ui_event(UiEvent::PointerDown(pointer.clone()));
                assert!(barrier.wheel.started_at(content).is_none());
                barrier.drag_scrollbar(f64::from(pointer.coords.client_y) + 150.);
                doc.poll(None);
                barrier.flush();
                let offset = doc
                    .inner
                    .borrow()
                    .get_node(content)
                    .expect("content")
                    .scroll_offset()
                    .y;
                assert!(offset > 0., "{mode:?} must scroll when its thumb moves");
                barrier.end_scrollbar_drag();
                barrier.drag_scrollbar(f64::from(pointer.coords.client_y) + 300.);
                assert_eq!(
                    doc.inner
                        .borrow()
                        .get_node(content)
                        .expect("content")
                        .scroll_offset()
                        .y,
                    offset,
                    "release ends dragging"
                );
                doc.handle_ui_event(UiEvent::PointerUp(pointer.clone()));
                doc.handle_ui_event(UiEvent::Wheel(BlitzWheelEvent {
                    delta: BlitzWheelDelta::Pixels(0., -50.),
                    coords: pointer.coords,
                    buttons: Default::default(),
                    mods: Default::default(),
                    element: Default::default(),
                }));
                let inner = doc.inner.borrow();
                let node = inner.get_node(content).expect("content");
                assert_eq!(
                    node.scroll_offset().y,
                    (offset + 200.).min(f64::from(node.final_layout().scroll_height())),
                    "wheel still works over the rail"
                );
            });
        });
}

#[test]
fn external_delete_removes_the_tree_row() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let path = directory.path().join("gone.md");
    std::fs::write(&path, "# Gone\n").expect("fixture");
    let Harness {
        mut doc,
        mut state,
        barrier,
    } = harness();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("runtime");
    let _guard = runtime.enter();
    doc.vdom.in_scope(ScopeId::APP, || {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        state.write().watch = Some(crate::watch::Watch::new(tx).expect("watcher"));
        watch_loop(state, rx);
        load_tree(state, directory.path().to_path_buf());
    });
    let row_present = |doc: &dioxus_native::DioxusDocument| {
        doc.inner
            .borrow()
            .query_selector("nav.tree .tree-row")
            .expect("selector")
            .is_some()
    };
    pump_until(&mut doc, &runtime, &barrier, || {
        state.peek().rows.iter().any(|row| row.path == path)
    });
    assert!(
        row_present(&doc),
        "fixture row must render before the delete"
    );
    std::fs::remove_file(&path).expect("external delete");
    pump_until(&mut doc, &runtime, &barrier, || {
        !state.peek().rows.iter().any(|row| row.path == path)
    });
    assert!(
        !row_present(&doc),
        "deleted row must leave the tree without manual reload"
    );
}

fn pump_until(
    doc: &mut dioxus_native::DioxusDocument,
    runtime: &tokio::runtime::Runtime,
    barrier: &Rc<crate::native::LayoutBarrier>,
    condition: impl Fn() -> bool,
) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !condition() {
        assert!(
            std::time::Instant::now() < deadline,
            "external change never reached the tree"
        );
        doc.poll(None);
        barrier.flush();
        runtime.block_on(tokio::time::sleep(std::time::Duration::from_millis(20)));
    }
    doc.poll(None);
    barrier.flush();
}

#[test]
fn history_back_and_forward_restore_documents_and_truncate() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let a = directory.path().join("a.md");
    let b = directory.path().join("b.md");
    let c = directory.path().join("c.md");
    for path in [&a, &c] {
        std::fs::write(path, "# Doc\n").expect("fixture");
    }
    std::fs::write(&b, "# Doc\n".repeat(200)).expect("tall fixture");
    let Harness {
        mut doc,
        state,
        barrier,
    } = harness();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .build()
        .expect("runtime");
    let _guard = runtime.enter();
    let at = |path: &PathBuf| {
        let path = path.clone();
        move || {
            state
                .peek()
                .document
                .as_ref()
                .is_some_and(|doc| doc.path == path)
        }
    };
    doc.vdom.in_scope(ScopeId::APP, || visit(state, a.clone()));
    pump_until(&mut doc, &runtime, &barrier, at(&a));
    doc.vdom.in_scope(ScopeId::APP, || visit(state, b.clone()));
    pump_until(&mut doc, &runtime, &barrier, at(&b));
    assert!(can_back(&state.peek()));
    assert!(!can_forward(&state.peek()));
    doc.vdom.in_scope(ScopeId::APP, || back(state));
    pump_until(&mut doc, &runtime, &barrier, at(&a));
    assert!(can_forward(&state.peek()));
    doc.vdom.in_scope(ScopeId::APP, || forward(state));
    pump_until(&mut doc, &runtime, &barrier, at(&b));
    let preview = doc
        .inner
        .borrow()
        .query_selector(".preview")
        .expect("selector")
        .expect("preview pane");
    doc.inner
        .borrow_mut()
        .scroll_to(preview, 0., 300., blitz_dom::ScrollBehavior::Instant);
    doc.vdom.in_scope(ScopeId::APP, || back(state));
    pump_until(&mut doc, &runtime, &barrier, at(&a));
    doc.vdom.in_scope(ScopeId::APP, || forward(state));
    pump_until(&mut doc, &runtime, &barrier, at(&b));
    let restored = doc
        .inner
        .borrow()
        .query_selector(".preview")
        .expect("selector")
        .expect("preview pane");
    assert_eq!(
        doc.inner
            .borrow()
            .get_node(restored)
            .expect("pane")
            .scroll_offset()
            .y,
        300.,
        "history restores the pane scroll position"
    );
    doc.vdom.in_scope(ScopeId::APP, || back(state));
    pump_until(&mut doc, &runtime, &barrier, at(&a));
    doc.vdom.in_scope(ScopeId::APP, || visit(state, c.clone()));
    pump_until(&mut doc, &runtime, &barrier, at(&c));
    assert!(
        !can_forward(&state.peek()),
        "a new visit truncates the forward branch"
    );
    assert!(
        doc.inner
            .borrow()
            .query_selector(".document-path button[aria-label=\"Back\"]")
            .expect("selector")
            .is_some()
    );
}

#[test]
fn ctrl_c_without_selection_copies_the_whole_source() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            let Harness {
                mut doc,
                state,
                barrier,
            } = harness();
            assert!(barrier.selected_text().is_none());
            let source = state
                .peek()
                .document
                .as_ref()
                .expect("document")
                .source
                .clone();
            doc.vdom
                .in_scope(ScopeId::APP, || copy_shortcut(state, &barrier, false));
            clipboard_receipt(&mut doc, &source).await;
            assert_eq!(state.peek().notice.as_deref(), Some("Source copied"));
        });
}

async fn clipboard_receipt(doc: &mut dioxus_native::DioxusDocument, expected: &str) {
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            doc.poll(None);
            if doc
                .inner
                .borrow()
                .shell_provider
                .get_clipboard_text()
                .ok()
                .as_deref()
                == Some(expected)
            {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("clipboard receipt");
}

#[test]
fn word_at_boundaries() {
    use crate::native::word_at;
    assert_eq!(word_at("hello world", 0), Some("hello"));
    assert_eq!(word_at("hello world", 2), Some("hello"));
    assert_eq!(word_at("hello world", 5), Some("hello"));
    assert_eq!(word_at("hello world", 7), Some("world"));
    assert_eq!(word_at("hello world", 11), Some("world"));
    assert_eq!(word_at("   ", 1), None);
    assert_eq!(word_at("", 0), None);
    assert_eq!(word_at("привет мир", 8), Some("привет"));
    assert_eq!(word_at("привет мир", 12), Some("привет"));
    assert_eq!(word_at("привет мир", 15), Some("мир"));
}

#[test]
fn ctrl_a_selects_all_rendered_pane_text() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            let Harness {
                mut doc,
                state,
                barrier,
            } = harness();
            let taps = Cell::new((0, std::time::Instant::now()));
            doc.vdom
                .in_scope(ScopeId::APP, || select_shortcut(state, &barrier, &taps));
            assert!(state.peek().select_all);
            assert!(barrier.selected_text().is_some(), "select-all highlights");
            let expected = {
                let inner = doc.inner.borrow();
                inner
                    .query_selector(".panes")
                    .ok()
                    .flatten()
                    .map(|panes| {
                        blitz_dom::traversal::TreeTraverser::new_with_root(&inner, panes)
                            .filter_map(|id| inner.get_node(id))
                            .filter_map(|node| {
                                node.element_data()
                                    .and_then(|element| element.inline_layout_data.as_ref())
                            })
                            .filter(|layout| !layout.text.is_empty())
                            .map(|layout| layout.text.clone())
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default()
                    .join(" ")
            };
            assert!(!expected.is_empty());
            assert_eq!(barrier.all_text().as_deref(), Some(expected.as_str()));
            doc.vdom
                .in_scope(ScopeId::APP, || copy_shortcut(state, &barrier, false));
            clipboard_receipt(&mut doc, &expected).await;
            assert_eq!(state.peek().notice.as_deref(), Some("Selection copied"));
            assert_eq!(taps.get().0, 1);
        });
}

#[test]
fn ctrl_a_double_copies_the_word_under_the_pointer() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            let Harness {
                mut doc,
                mut state,
                barrier,
            } = harness();
            let point = {
                let inner = doc.inner.borrow();
                let heading = inner
                    .query_selector("h1")
                    .expect("selector")
                    .expect("heading");
                let position = inner
                    .get_node(heading)
                    .expect("heading")
                    .absolute_position(0., 0.);
                (f64::from(position.x) + 10., f64::from(position.y) + 10.)
            };
            doc.vdom
                .in_scope(ScopeId::APP, || state.write().pointer = Some(point));
            let taps = Cell::new((1, std::time::Instant::now()));
            doc.vdom
                .in_scope(ScopeId::APP, || select_shortcut(state, &barrier, &taps));
            clipboard_receipt(&mut doc, "roxidian").await;
            assert_eq!(state.peek().notice.as_deref(), Some("Word copied"));
            assert_eq!(taps.get().0, 2);
        });
}

#[test]
fn ctrl_a_triple_copies_the_block_under_the_pointer() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            let Harness {
                mut doc,
                mut state,
                barrier,
            } = harness();
            let (point, expected) = {
                let inner = doc.inner.borrow();
                let paragraph = inner
                    .query_selector(".markdown p")
                    .expect("selector")
                    .expect("paragraph");
                let node = inner.get_node(paragraph).expect("paragraph node");
                let position = node.absolute_position(0., 0.);
                (
                    (f64::from(position.x) + 10., f64::from(position.y) + 10.),
                    node.text_content().trim().to_string(),
                )
            };
            assert_eq!(
                barrier.word_at_pointer(point.0, point.1).as_deref(),
                Some("Markdown"),
                "the same point yields a single word for the double tap"
            );
            doc.vdom
                .in_scope(ScopeId::APP, || state.write().pointer = Some(point));
            let taps = Cell::new((2, std::time::Instant::now()));
            doc.vdom
                .in_scope(ScopeId::APP, || select_shortcut(state, &barrier, &taps));
            clipboard_receipt(&mut doc, &expected).await;
            assert_eq!(state.peek().notice.as_deref(), Some("Line copied"));
            assert_eq!(taps.get().0, 3);
        });
}

#[test]
fn ctrl_a_taps_restart_after_triple_and_after_the_window() {
    let Harness {
        doc,
        state,
        barrier,
    } = harness();
    let taps = Cell::new((3, std::time::Instant::now()));
    doc.vdom
        .in_scope(ScopeId::APP, || select_shortcut(state, &barrier, &taps));
    assert_eq!(taps.get().0, 1, "a triple restarts the ladder");
    taps.set((
        1,
        std::time::Instant::now() - std::time::Duration::from_secs(1),
    ));
    doc.vdom
        .in_scope(ScopeId::APP, || select_shortcut(state, &barrier, &taps));
    assert_eq!(taps.get().0, 1, "a pause longer than the window restarts");
    taps.set((1, std::time::Instant::now()));
    doc.vdom
        .in_scope(ScopeId::APP, || select_shortcut(state, &barrier, &taps));
    assert_eq!(taps.get().0, 2, "a quick second tap escalates");
}

#[test]
fn ctrl_l_copies_the_document_path() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime")
        .block_on(async {
            let Harness {
                mut doc,
                state,
                barrier: _barrier,
            } = harness();
            let path = state
                .peek()
                .document
                .as_ref()
                .expect("document")
                .path
                .display()
                .to_string();
            doc.vdom.in_scope(ScopeId::APP, || copy_path(state));
            clipboard_receipt(&mut doc, &path).await;
            assert_eq!(state.peek().notice.as_deref(), Some("Path copied"));
        });
}

#[test]
fn hover_strip_resolves_link_targets() {
    let Harness {
        mut doc,
        state,
        barrier,
    } = harness();
    doc.inner
        .borrow_mut()
        .scroll_to_fragment("explore-without-editing");
    barrier.flush();
    let link_point = |href: &str| -> (f64, f64) {
        let (position, width, height) = {
            let inner = doc.inner.borrow();
            let paragraph = inner
                .query_selector_all(".markdown p")
                .expect("selector")
                .into_iter()
                .find(|&id| {
                    inner
                        .get_node(id)
                        .expect("paragraph")
                        .text_content()
                        .contains("project introduction")
                })
                .expect("links paragraph");
            let node = inner.get_node(paragraph).expect("paragraph node");
            let position = node.absolute_position(0., 0.);
            (
                position,
                node.final_layout().size.width,
                node.final_layout().size.height,
            )
        };
        (0..=width as i32)
            .step_by(4)
            .find_map(|dx| {
                (0..=height as i32).step_by(8).find_map(|dy| {
                    let point = (
                        f64::from(position.x) + f64::from(dx),
                        f64::from(position.y) + f64::from(dy),
                    );
                    (barrier.link_at_pointer(point.0, point.1).as_deref() == Some(href))
                        .then_some(point)
                })
            })
            .expect("link under the pointer")
    };
    let local = link_point("../../README.md");
    let anchor = link_point("#your-notes-in-focus");
    let document_path = state
        .peek()
        .document
        .as_ref()
        .expect("document")
        .path
        .clone();
    let expected_local = document_path
        .parent()
        .expect("fixtures dir")
        .parent()
        .expect("tests dir")
        .parent()
        .expect("repo root")
        .join("README.md")
        .display()
        .to_string();
    doc.vdom
        .in_scope(ScopeId::APP, || update_hover(state, &barrier, Some(local)));
    assert_eq!(
        state.peek().hover_target.as_deref(),
        Some(expected_local.as_str())
    );
    doc.poll(None);
    barrier.flush();
    let strip = doc
        .inner
        .borrow()
        .query_selector(".hover-target")
        .expect("selector")
        .expect("hover strip");
    assert_eq!(
        doc.inner
            .borrow()
            .get_node(strip)
            .expect("strip")
            .text_content(),
        expected_local
    );
    doc.vdom
        .in_scope(ScopeId::APP, || update_hover(state, &barrier, Some(anchor)));
    let expected_anchor = format!("{}#your-notes-in-focus", document_path.display());
    assert_eq!(
        state.peek().hover_target.as_deref(),
        Some(expected_anchor.as_str())
    );
    assert_eq!(
        hover_target(&state.peek(), "https://example.com/docs").as_deref(),
        Some("https://example.com/docs")
    );
    doc.vdom
        .in_scope(ScopeId::APP, || update_hover(state, &barrier, None));
    assert!(state.peek().hover_target.is_none());
    doc.poll(None);
    barrier.flush();
    assert!(
        doc.inner
            .borrow()
            .query_selector(".hover-target")
            .expect("selector")
            .is_none(),
        "leaving the link clears the strip"
    );
}
