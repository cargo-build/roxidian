//! Dioxus window state; cancellable requests keep blocking reads off the UI executor.

use crate::{
    cli::Launch,
    document::{self, Destination, Document},
    render, search,
    theme::Theme,
    watch,
    workspace::{self, Entry},
};
use dioxus::core::Task;
use dioxus::html::input_data::keyboard_types::NamedKey;
use dioxus::prelude::*;
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
};

struct State {
    root: PathBuf,
    rows: Vec<Entry>,
    expanded: HashSet<PathBuf>,
    document: Option<Arc<Document>>,
    theme: Theme,
    mode: Mode,
    file_error: Option<String>,
    tree_error: Option<String>,
    notice: Option<String>,
    loading: bool,
    tree_loading: bool,
    menu: Option<(PathBuf, f64, f64)>,
    file_task: Option<Task>,
    tree_task: Option<Task>,
    file_generation: u64,
    tree_generation: u64,
    worker: Arc<tokio::sync::Semaphore>,
    panel: Option<SearchPanel>,
    find_query: String,
    find_index: usize,
    layout: layout::Layout,
    drag: Option<layout::Boundary>,
    history: Vec<HistoryEntry>,
    history_index: usize,
    watch: Option<watch::Watch>,
    pointer: Option<(f64, f64)>,
    hover_target: Option<String>,
    select_all: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum SearchPanel {
    Document,
    Workspace,
}

/// One document visit; the mode is snapshotted when the entry is left.
#[derive(Clone)]
struct HistoryEntry {
    path: PathBuf,
    mode: Mode,
    scroll: crate::native::DocumentScroll,
}

#[derive(Clone, Copy)]
enum WindowAction {
    Minimize,
    Fullscreen,
    Close,
}

impl State {
    fn new(launch: &Launch, theme: Theme, mode: Mode) -> Self {
        Self {
            root: launch.root.clone(),
            rows: Vec::new(),
            expanded: HashSet::new(),
            document: None,
            theme,
            mode,
            file_error: None,
            tree_error: None,
            notice: None,
            loading: false,
            tree_loading: false,
            menu: None,
            file_task: None,
            tree_task: None,
            file_generation: 0,
            tree_generation: 0,
            worker: Arc::new(tokio::sync::Semaphore::new(1)),
            panel: None,
            find_query: String::new(),
            find_index: 0,
            layout: layout::Layout::default(),
            drag: None,
            history: Vec::new(),
            history_index: 0,
            watch: None,
            pointer: None,
            hover_target: None,
            select_all: false,
        }
    }
}

fn load_tree(mut state: Signal<State>, root: PathBuf) {
    let (expanded, worker, generation) = {
        let mut state = state.write();
        if let Some(task) = state.tree_task.take() {
            task.cancel();
        }
        state.tree_generation += 1;
        state.tree_loading = true;
        (
            state.expanded.clone(),
            state.worker.clone(),
            state.tree_generation,
        )
    };
    let task = spawn(async move {
        let permit = match worker.acquire_owned().await {
            Ok(permit) => permit,
            Err(_) => return,
        };
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let result = workspace::read(&root, &expanded);
            (root, result)
        })
        .await;
        let mut state = state.write();
        if state.tree_generation != generation {
            return;
        }
        state.tree_loading = false;
        match result {
            Ok((root, Ok(rows))) => {
                state.root = root;
                state.rows = rows;
                state.tree_error = None;
            }
            Ok((_, Err(error))) => state.tree_error = Some(format!("{error:#}")),
            Err(error) => state.tree_error = Some(format!("Directory worker failed: {error}")),
        }
        sync_watch(&mut state);
    });
    state.write().tree_task = Some(task);
}

fn open(mut state: Signal<State>, path: PathBuf, mode: Option<Mode>) {
    let barrier = consume_context::<std::rc::Rc<crate::native::LayoutBarrier>>();
    barrier.wheel.clear();
    barrier.cancel_word_selection();
    let (worker, generation) = {
        let mut state = state.write();
        if let Some(task) = state.file_task.take() {
            task.cancel();
        }
        state.file_generation += 1;
        state.loading = true;
        state.file_error = None;
        state.notice = None;
        state.hover_target = None;
        state.select_all = false;
        (state.worker.clone(), state.file_generation)
    };
    let task = spawn(async move {
        let permit = match worker.acquire_owned().await {
            Ok(permit) => permit,
            Err(_) => return,
        };
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            Document::load(&path)
        })
        .await;
        let mut state = state.write();
        if state.file_generation != generation {
            return;
        }
        state.loading = false;
        match result {
            Ok(Ok(document)) => {
                barrier.wheel.clear();
                barrier.cancel_word_selection();
                state.mode = mode.unwrap_or_else(|| Mode::for_path(&document.path));
                state.document = Some(Arc::new(document));
                state.find_index = 0;
            }
            Ok(Err(error)) => state.file_error = Some(format!("{error:#}")),
            Err(error) => state.file_error = Some(format!("Document worker failed: {error}")),
        }
        sync_watch(&mut state);
    });
    state.write().file_task = Some(task);
}

/// Keep watches on exactly the directories whose rows are visible.
fn sync_watch(state: &mut State) {
    let Some(watch) = state.watch.as_mut() else {
        return;
    };
    let dirs = std::iter::once(state.root.clone())
        .chain(state.expanded.iter().cloned())
        .chain(
            state
                .document
                .as_ref()
                .and_then(|doc| doc.path.parent().map(Path::to_path_buf)),
        );
    if let Err(error) = watch.sync(dirs) {
        state.tree_error = Some(format!("Watch: {error}"));
    }
}

const WATCH_QUIET: std::time::Duration = std::time::Duration::from_millis(200);
const WATCH_BATCH: std::time::Duration = std::time::Duration::from_millis(1000);

/// Debounce external events, then refresh the tree and document they affect.
fn watch_loop(
    state: Signal<State>,
    mut events: tokio::sync::mpsc::UnboundedReceiver<notify::Result<notify::Event>>,
) {
    spawn(async move {
        while let Some(first) = events.recv().await {
            let deadline = tokio::time::Instant::now() + WATCH_BATCH;
            let mut batch = vec![first];
            loop {
                let wait = deadline
                    .saturating_duration_since(tokio::time::Instant::now())
                    .min(WATCH_QUIET);
                match tokio::time::timeout(wait, events.recv()).await {
                    Ok(Some(next)) => batch.push(next),
                    Ok(None) => return apply_watch(state, &batch),
                    Err(_) => break,
                }
            }
            apply_watch(state, &batch);
        }
    });
}

fn apply_watch(mut state: Signal<State>, batch: &[notify::Result<notify::Event>]) {
    let mut events = Vec::new();
    for result in batch {
        match result {
            Ok(event) => events.push(event.clone()),
            Err(error) => state.write().tree_error = Some(format!("Watch: {error}")),
        }
    }
    let refresh = watch::summarize(&events);
    let (root, document, mode) = {
        let state = state.read();
        (
            state.root.clone(),
            state.document.as_ref().map(|doc| doc.path.clone()),
            state.mode,
        )
    };
    if refresh.tree {
        load_tree(state, root);
    }
    if let Some(path) = document.filter(|path| {
        refresh
            .paths
            .iter()
            .any(|event| path == event || path.starts_with(event))
    }) {
        open(state, path, Some(mode));
    }
}

fn workspace(mut state: Signal<State>, root: PathBuf) {
    {
        let mut state = state.write();
        state.expanded.clear();
        state.menu = None;
    }
    load_tree(state, root);
}

fn parent(state: Signal<State>) {
    let path = state.read().root.parent().map(std::path::Path::to_path_buf);
    if let Some(path) = path {
        workspace(state, path);
    }
}

fn reload(state: Signal<State>) {
    let (root, file) = {
        let state = state.read();
        (
            state.root.clone(),
            state.document.as_ref().map(|doc| doc.path.clone()),
        )
    };
    load_tree(state, root);
    if let Some(path) = file {
        open(state, path, None);
    }
}

fn can_back(state: &State) -> bool {
    state.history_index > 0
}

fn can_forward(state: &State) -> bool {
    state.history_index + 1 < state.history.len()
}

/// User navigation: record the visit, then open it.
fn visit(mut state: Signal<State>, path: PathBuf) {
    let barrier = consume_context::<std::rc::Rc<crate::native::LayoutBarrier>>();
    {
        let mut state = state.write();
        let index = state.history_index;
        let mode = state.mode;
        let scroll = barrier.read_document_scroll();
        if let Some(current) = state.history.get_mut(index) {
            current.mode = mode;
            current.scroll = scroll;
        }
        if state
            .history
            .get(index)
            .is_none_or(|entry| entry.path != path)
        {
            state.history.truncate(index + 1);
            state.history.push(HistoryEntry {
                mode: Mode::for_path(&path),
                path: path.clone(),
                scroll: crate::native::DocumentScroll::default(),
            });
            state.history_index = state.history.len() - 1;
        }
    }
    open(state, path, None);
}

fn back(state: Signal<State>) {
    travel(state, -1);
}

fn forward(state: Signal<State>) {
    travel(state, 1);
}

/// Move through the history without recording a new visit.
fn travel(mut state: Signal<State>, step: isize) {
    let barrier = consume_context::<std::rc::Rc<crate::native::LayoutBarrier>>();
    let entry = {
        let mut state = state.write();
        let index = state.history_index;
        let next = index as isize + step;
        if next < 0 || next >= state.history.len() as isize {
            return;
        }
        let mode = state.mode;
        let scroll = barrier.read_document_scroll();
        if let Some(current) = state.history.get_mut(index) {
            current.mode = mode;
            current.scroll = scroll;
        }
        state.history_index = next as usize;
        state.history[next as usize].clone()
    };
    let path = entry.path.clone();
    let scroll = entry.scroll;
    open(state, entry.path, Some(entry.mode));
    restore_scroll(state, barrier, path, scroll);
}

/// Apply a remembered scroll once the target document is mounted and laid out.
fn restore_scroll(
    state: Signal<State>,
    barrier: std::rc::Rc<crate::native::LayoutBarrier>,
    path: PathBuf,
    scroll: crate::native::DocumentScroll,
) {
    spawn(async move {
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let mounted = state
                .peek()
                .document
                .as_ref()
                .is_some_and(|doc| doc.path == path);
            if mounted && barrier.restore_document_scroll(scroll) {
                return;
            }
            if tokio::time::Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    });
}

fn set_mode(mut state: Signal<State>, mode: Mode) {
    let markdown = state
        .peek()
        .document
        .as_ref()
        .is_none_or(|doc| workspace::is_markdown(&doc.path));
    if markdown || mode == Mode::Source {
        let mut state = state.write();
        state.mode = mode;
        state.find_index = 0;
        state.select_all = false;
    }
}

fn copy(state: Signal<State>) {
    let source = state
        .read()
        .document
        .as_ref()
        .map(|doc| doc.source.to_string());
    if let Some(source) = source {
        copy_text(state, source, "Source copied");
    }
}

fn copy_text(mut state: Signal<State>, text: String, notice: &'static str) {
    spawn(async move {
        match crate::native::clipboard(text).await {
            Ok(()) => state.write().notice = Some(notice.into()),
            Err(error) => state.write().file_error = Some(error),
        }
    });
}

/// Ctrl+C: shift copies exact source; otherwise the selection, or the whole
/// document source when nothing is selected.
fn copy_shortcut(
    state: Signal<State>,
    barrier: &std::rc::Rc<crate::native::LayoutBarrier>,
    shift: bool,
) {
    if shift {
        copy(state);
    } else if state.peek().select_all {
        if let Some(text) = barrier.all_text() {
            copy_text(state, text, "Selection copied");
        }
    } else if let Some(text) = barrier.selected_text() {
        copy_text(state, text, "Selection copied");
    } else {
        copy(state);
    }
}

/// Ctrl+L: copy the document path shown in the path bar.
fn copy_path(state: Signal<State>) {
    let path = state
        .read()
        .document
        .as_ref()
        .map(|document| document.path.display().to_string());
    if let Some(path) = path {
        copy_text(state, path, "Path copied");
    }
}

const SELECT_TAP_WINDOW: std::time::Duration = std::time::Duration::from_millis(600);

/// Ctrl+A ladder: first tap selects all rendered text, second copies the word
/// under the pointer, third copies its block; a triple or a pause restarts.
fn select_shortcut(
    mut state: Signal<State>,
    barrier: &std::rc::Rc<crate::native::LayoutBarrier>,
    taps: &std::cell::Cell<(u32, std::time::Instant)>,
) {
    let now = std::time::Instant::now();
    let (count, last) = taps.get();
    let count = match count {
        0 | 3 => 1,
        _ if now.duration_since(last) > SELECT_TAP_WINDOW => 1,
        count => count + 1,
    };
    taps.set((count, now));
    let point = state.peek().pointer;
    match count {
        1 => {
            state.write().select_all = barrier.select_all_text();
        }
        2 => {
            if let Some(word) = point.and_then(|(x, y)| barrier.word_at_pointer(x, y)) {
                copy_text(state, word, "Word copied");
            }
        }
        _ => {
            if let Some(block) = point.and_then(|(x, y)| barrier.block_at_pointer(x, y)) {
                copy_text(state, block, "Line copied");
            }
        }
    }
}

fn follow(mut state: Signal<State>, href: String) {
    let destination = state
        .read()
        .document
        .as_ref()
        .map(|doc| document::destination(&doc.path, &href));
    match destination {
        Some(Ok(Destination::Local(path))) => match path.is_dir() {
            true => workspace(state, path),
            false => visit(state, path),
        },
        Some(Ok(Destination::External(url))) => {
            spawn(async move {
                match tokio::task::spawn_blocking(move || webbrowser::open(&url)).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(error)) => {
                        state.write().file_error = Some(format!("Open link: {error}"))
                    }
                    Err(error) => {
                        state.write().file_error = Some(format!("Link worker failed: {error}"))
                    }
                }
            });
        }
        Some(Ok(Destination::Anchor(_))) => {}
        Some(Err(error)) => state.write().file_error = Some(format!("{error:#}")),
        None => {}
    }
}

/// Resolve the link under the pointer for the status strip; write only on change.
fn update_hover(
    mut state: Signal<State>,
    barrier: &std::rc::Rc<crate::native::LayoutBarrier>,
    point: Option<(f64, f64)>,
) {
    let target = point
        .and_then(|(x, y)| barrier.link_at_pointer(x, y))
        .and_then(|href| hover_target(&state.peek(), &href));
    if state.peek().hover_target != target {
        state.write().hover_target = target;
    }
}

/// Display string for a hovered link: local path, external URL or path#anchor.
fn hover_target(state: &State, href: &str) -> Option<String> {
    let document = state.document.as_ref()?;
    match document::destination(&document.path, href) {
        Ok(Destination::Local(path)) => Some(path.display().to_string()),
        Ok(Destination::External(url)) => Some(url),
        Ok(Destination::Anchor(anchor)) => Some(format!("{}#{anchor}", document.path.display())),
        Err(_) => None,
    }
}

fn activate(mut state: Signal<State>, entry: Entry) {
    state.write().menu = None;
    match (entry.directory, entry.error.is_some()) {
        (true, _) => {
            let root = {
                let mut state = state.write();
                if !state.expanded.remove(&entry.path) {
                    state.expanded.insert(entry.path);
                }
                state.root.clone()
            };
            load_tree(state, root);
        }
        (_, true) => reload(state),
        _ => visit(state, entry.path),
    }
}

fn app(wheel_boost: bool) -> Element {
    let barrier = use_context_provider(move || {
        std::rc::Rc::new(crate::native::LayoutBarrier::new(wheel_boost))
    });
    let launch = use_context::<Launch>();
    let initial_theme = use_context::<Theme>();
    let mut state = use_signal(|| State::new(&launch, initial_theme, Mode::Preview));
    use_future(move || {
        let launch = launch.clone();
        async move {
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            match watch::Watch::new(tx) {
                Ok(watch) => {
                    state.write().watch = Some(watch);
                    watch_loop(state, rx);
                }
                Err(error) => state.write().tree_error = Some(format!("Watch: {error}")),
            }
            load_tree(state, launch.root);
            if let Some(path) = launch.file {
                visit(state, path);
            }
        }
    });
    let modifiers = use_hook(|| {
        std::rc::Rc::new(std::cell::Cell::new(
            dioxus_native::winit::keyboard::ModifiersState::empty(),
        ))
    });
    let taps =
        use_hook(|| std::rc::Rc::new(std::cell::Cell::new((0u32, std::time::Instant::now()))));
    let window = dioxus_native::use_window();
    let chrome_window = window.clone();
    let chrome_shell = use_context::<Arc<dyn blitz_traits::shell::ShellProvider>>();
    dioxus_native::use_window_event(move |event, target| {
        use dioxus_native::winit::{
            event::{ElementState, WindowEvent},
            keyboard::{Key as NativeKey, KeyCode, NamedKey as NativeNamedKey, PhysicalKey},
        };
        match event {
            WindowEvent::PointerMoved { position, .. } => {
                barrier.flush();
                let scale = window.scale_factor();
                let point = (position.x / scale, position.y / scale);
                if state.peek().pointer != Some(point) {
                    state.write().pointer = Some(point);
                }
                update_hover(state, &barrier, Some(point));
                barrier.drag_scrollbar(point.1);
                let drag = state.peek().drag;
                if let Some(boundary) = drag {
                    state.write().layout.resize(
                        boundary,
                        point.0,
                        f64::from(window.surface_size().width) / scale,
                    );
                }
            }
            WindowEvent::PointerLeft { .. } => {
                barrier.cancel_word_selection();
                if state.peek().pointer.is_some() {
                    state.write().pointer = None;
                }
                update_hover(state, &barrier, None);
            }
            WindowEvent::PointerButton {
                state: ElementState::Released,
                ..
            } => {
                barrier.flush();
                barrier.end_scrollbar_drag();
                if state.peek().drag.is_some() {
                    state.write().drag = None;
                }
            }
            WindowEvent::PointerButton {
                state: ElementState::Pressed,
                ..
            } => {
                barrier.wheel.clear();
                if state.peek().select_all {
                    state.write().select_all = false;
                }
                barrier.flush();
            }
            WindowEvent::PointerEntered { .. } => barrier.flush(),
            WindowEvent::Focused(false) | WindowEvent::Occluded(true) => {
                barrier.wheel.clear();
                barrier.cancel_word_selection();
                barrier.end_scrollbar_drag();
            }
            WindowEvent::MouseWheel { .. } => barrier.flush(),
            WindowEvent::RedrawRequested => {
                if barrier.wheel.advance(std::time::Instant::now()) {
                    window.request_redraw();
                }
            }
            WindowEvent::ModifiersChanged(changed) => modifiers.set(changed.state()),
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                barrier.wheel.clear();
                if modifiers.get().control_key()
                    && event.physical_key == PhysicalKey::Code(KeyCode::KeyC)
                {
                    copy_shortcut(state, &barrier, modifiers.get().shift_key());
                    return;
                }
                match &event.logical_key {
                    NativeKey::Character(key) if modifiers.get().control_key() => {
                        match key.to_lowercase().as_str() {
                            "q" => target.exit(),
                            "1" => set_mode(state, Mode::Preview),
                            "2" => set_mode(state, Mode::Source),
                            "3" => set_mode(state, Mode::Split),
                            "t" => {
                                let theme = state.peek().theme.toggle();
                                state.write().theme = theme;
                            }
                            "r" => reload(state),
                            "a" => select_shortcut(state, &barrier, &taps),
                            "l" => copy_path(state),
                            "b" => {
                                let visible = state.peek().layout.sidebar_visible;
                                state.write().layout.sidebar_visible = !visible;
                            }
                            "f" => {
                                state.write().panel = Some(if modifiers.get().shift_key() {
                                    SearchPanel::Workspace
                                } else {
                                    SearchPanel::Document
                                })
                            }
                            _ => {}
                        }
                    }
                    NativeKey::Named(NativeNamedKey::ArrowUp) if modifiers.get().alt_key() => {
                        parent(state)
                    }
                    NativeKey::Named(NativeNamedKey::ArrowLeft) if modifiers.get().alt_key() => {
                        back(state)
                    }
                    NativeKey::Named(NativeNamedKey::ArrowRight) if modifiers.get().alt_key() => {
                        forward(state)
                    }
                    NativeKey::Named(NativeNamedKey::Escape) => {
                        let mut state = state.write();
                        state.menu = None;
                        state.panel = None;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    });
    rsx! { Shell {state, onwindow:move |action|match action {
        WindowAction::Close=>chrome_shell.request_window_close(),
        WindowAction::Minimize=>chrome_window.set_minimized(true),
        WindowAction::Fullscreen=>{let screen=match chrome_window.fullscreen(){Some(_)=>None,None=>Some(dioxus_native::winit::monitor::Fullscreen::Borderless(None))};chrome_window.set_fullscreen(screen);}
    }} }
}

#[component]
fn Shell(mut state: Signal<State>, onwindow: Option<EventHandler<WindowAction>>) -> Element {
    let barrier = crate::native::use_layout_barrier();
    let wheel = barrier.clone();
    let drag_words = barrier.clone();
    let release_words = barrier.clone();
    let cancel_words = barrier.clone();
    let snapshot = state.read();
    let document = snapshot.document.clone();
    let root = snapshot.root.display().to_string();
    let mode = snapshot.mode;
    let theme = snapshot.theme;
    let onaction = use_callback(move |action| match action {
        render::PreviewAction::Link(href) => follow(state, href),
        render::PreviewAction::Image(source) => {
            state.write().file_error = None;
            spawn(async move {
                if let Err(error) = crate::native::image_viewer::open(source).await {
                    state.write().file_error = Some(format!("Open image: {error:#}"));
                }
            });
        }
    });
    let source_only = document
        .as_ref()
        .is_some_and(|doc| !workspace::is_markdown(&doc.path));
    rsx! {
        style { {include_str!("viewer.css")} }
        div { class: theme.class(), tabindex: "-1",
            onkeydown: move |event| {
                use dioxus::html::input_data::keyboard_types::Code;
                if event.modifiers().ctrl() && matches!(event.code(), Code::KeyC | Code::KeyA | Code::KeyL) { event.prevent_default(); }
            },
            onmounted: move |event| barrier.mount(event),
            onpointermove: move |event| drag_words.drag_word_selection(&event),
            onpointerup: move |event| release_words.release_word_selection(&event),
            onpointercancel: move |_| cancel_words.cancel_word_selection(),
            onwheel: move |event| {
                if event.default_action_enabled() { wheel.accelerate_wheel(event.delta()); }
            },
            onclick: move |_| {if state.peek().menu.is_some() {state.write().menu=None;}},
            header { class: "toolbar",
                button { class:"workspace-toggle", title: "Toggle workspace (Ctrl+B)", aria_label: "Toggle workspace", aria_expanded: snapshot.layout.sidebar_visible,
                    onclick: move |_| {let visible=state.peek().layout.sidebar_visible;state.write().layout.sidebar_visible = !visible;},
                    svg {width:"28",height:"28",view_box:"0 0 24 24",fill:"none",stroke:"currentColor",stroke_width:"1.8",stroke_linecap:"round",stroke_linejoin:"round",
                        path {d:if snapshot.layout.sidebar_visible {"M3 6h10M3 12h7M3 18h10M20 8l-4 4 4 4"} else {"M11 6h10M14 12h7M11 18h10M4 8l4 4-4 4"}}
                    }
                }
                span { class: "brand", "◈ roxidian" }
                button { class: if mode==Mode::Preview {"active"} else {""}, disabled: source_only, onclick: move |_| set_mode(state,Mode::Preview), "Preview" }
                button { class: if mode==Mode::Source {"active"} else {""}, onclick: move |_| set_mode(state,Mode::Source), "Source" }
                button { class: if mode==Mode::Split {"active"} else {""}, disabled: source_only, onclick: move |_| set_mode(state,Mode::Split), "Split" }
                span { class: "spacer" }
                button { onclick: move |_| state.write().panel=Some(SearchPanel::Document), "Find" }
                button { onclick: move |_| state.write().panel=Some(SearchPanel::Workspace), "Search workspace" }
                button { onclick: move |_| copy(state), disabled: document.is_none(), "Copy source" }
                button { onclick: move |_| reload(state), "↻ Reload" }
                button { onclick: move |_| state.write().theme=theme.toggle(), "{theme.name()}" }
                div {class:"window-controls",
                    button {class:"window-control minimize",title:"Minimize",aria_label:"Minimize",onclick:move |_|{if let Some(action)=onwindow {action.call(WindowAction::Minimize);}},span {class:"window-dot"}}
                    button {class:"window-control fullscreen",title:"Toggle full screen",aria_label:"Toggle full screen",onclick:move |_|{if let Some(action)=onwindow {action.call(WindowAction::Fullscreen);}},span {class:"window-dot"}}
                    button {class:"window-control close",title:"Close",aria_label:"Close",onclick:move |_|{if let Some(action)=onwindow {action.call(WindowAction::Close);}},span {class:"window-dot"}}
                }
            }
            if let Some(error)=&snapshot.file_error { div { class: "banner error", "{error}" } }
            if let Some(error)=&snapshot.tree_error { div { class: "banner error", "{error}" } }
            if snapshot.loading { div { class: "banner", "Loading document…" } }
            if let Some(notice)=&snapshot.notice { div { class: "banner", "{notice}" } }
            div { class: "layout",
                if snapshot.layout.sidebar_visible {
                aside { class: "sidebar", style: "width: {snapshot.layout.sidebar}px",
                    div { class: "sidebar-heading", span { class: "eyebrow", "WORKSPACE" } button { onclick: move |_| parent(state), disabled: snapshot.root.parent().is_none(), "↑ Parent" } }
                    div { class: "root-path", "{root}" }
                    {rsx! {tree::WorkspaceTree {key:"{root}",state}}}
                    div { class: "sidebar-hint", "Right-click a folder to open it as workspace" }
                }
                div { class: "pane-boundary", role: "separator", aria_label: "Resize workspace sidebar",
                    onpointerdown: move |event| {event.prevent_default();state.write().drag=Some(layout::Boundary::Sidebar);},
                }
                }
                main { class: "reader",
                    if snapshot.panel==Some(SearchPanel::Document) { FindBar {state} }
                    if snapshot.panel==Some(SearchPanel::Workspace) { WorkspaceSearch {state} }
                    div { class: "document-path",
                        button { class: "nav-button", title: "Back (Alt+Left)", aria_label: "Back", disabled: !can_back(&snapshot), onclick: move |_| back(state),
                            svg {width:"20",height:"20",view_box:"0 0 24 24",fill:"none",stroke:"currentColor",stroke_width:"2",stroke_linecap:"round",stroke_linejoin:"round",
                                path {d:"M19 12H5M12 19l-7-7 7-7"}
                            }
                        }
                        button { class: "nav-button", title: "Forward (Alt+Right)", aria_label: "Forward", disabled: !can_forward(&snapshot), onclick: move |_| forward(state),
                            svg {width:"20",height:"20",view_box:"0 0 24 24",fill:"none",stroke:"currentColor",stroke_width:"2",stroke_linecap:"round",stroke_linejoin:"round",
                                path {d:"M5 12h14M12 5l7 7-7 7"}
                            }
                        }
                        span { class: "document-path-text",
                            if let Some(doc)=&document { "{doc.path.display()}" }
                        }
                    }
                    if let Some(doc)=&document {
                        Reader { opened: Opened(doc.clone()), mode, query: snapshot.find_query.clone(), active: snapshot.find_index, onaction, split: snapshot.layout.split, onresize: move |_| state.write().drag=Some(layout::Boundary::Split) }
                        footer { class: "statusbar", span { class: "readonly", "READ ONLY" } span { "{doc.lines} lines · {doc.source.len()} bytes · UTF-8" } }
                    } else {
                        div { class: "empty", h1 { "Read. Explore. Stay in flow." } p { "Choose a Markdown file from the workspace." } p { "Ctrl+1 Preview · Ctrl+2 Source · Ctrl+3 Split · Ctrl+T Theme" } }
                    }
                }
            }
            if let Some((path,x,y))=&snapshot.menu {
                {let path=path.clone();let label=path.display().to_string();
                rsx! { div { class: "context-menu", role: "menu", style: "left: min({x}px, calc(100vw - 260px)); top: min({y}px, calc(100vh - 100px))", onclick: move |event| event.stop_propagation(),
                    div { class: "context-path", "{label}" }
                    button { role: "menuitem", onclick: move |_| workspace(state,path.clone()), "Open as workspace" }
                } }}
            }
            if let Some(target)=&snapshot.hover_target { div { class: "hover-target", "{target}" } }
        }
    }
}

pub fn run(launch: Launch, theme: Theme, wheel_boost: bool) {
    let attributes = dioxus_native::WindowAttributes::default()
        .with_title("roxidian")
        .with_decorations(false)
        .with_surface_size(dioxus_native::LogicalSize::new(1440., 960.))
        .with_min_surface_size(dioxus_native::LogicalSize::new(820., 480.));
    #[cfg(target_os = "linux")]
    let attributes = attributes.with_platform_attributes(Box::new(
        dioxus_native::winit::platform::wayland::WindowAttributesWayland::default()
            .with_name("roxidian", "roxidian"),
    ));
    dioxus_native::launch_cfg_with_props(
        app,
        wheel_boost,
        vec![
            Box::new(move || Box::new(launch.clone())),
            Box::new(move || Box::new(theme)),
        ],
        vec![Box::new(attributes)],
    );
}

mod document_view;
mod file_icons;
mod layout;
mod scrollbar;
mod tree;
use layout::Mode;
#[cfg(test)]
mod tests;
mod workspace_search;
use document_view::{FindBar, Opened, Reader};
use workspace_search::WorkspaceSearch;
