// SPDX-License-Identifier: GPL-3.0-only

//! The app library's layer surface, drawn with GPUI.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use cosmic_gpui::{
    Activation, Button, ButtonKind, CosmicTheme, TextInput, TextInputEvent, icon, lookup_icon, rgba,
};
use cosmic_launch::gpu;
use cosmic_services::applications::{self, Application};
use futures::StreamExt;
use futures::channel::mpsc::UnboundedReceiver;
use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
use gpui::prelude::*;
use gpui::{
    AnyElement, AnyWindowHandle, App, Bounds, Context, Entity, ExternalDragPayload, ExternalPaths,
    FileDragPaths, FocusHandle, Focusable, KeyDownEvent, MouseButton, MouseDownEvent, Pixels,
    Point, Rgba, ScrollHandle, SharedString, Size, Subscription, WeakEntity, Window,
    WindowBackgroundAppearance, WindowBounds, WindowHandle, WindowKind, WindowOptions, anchored,
    deferred, div, img, px, svg,
};

use crate::config::APP_ID;
use crate::groups::AppGroup;
use crate::state::{COLUMNS, Library, Overlay, Step};
use crate::{Task, fl, settings, source};

const WIDTH: f32 = 1200.0;
const HEIGHT: f32 = 690.0;
const TOP_MARGIN: f32 = 16.0;
const TOP_ROW: f32 = 96.0;
const CELL: f32 = 136.0;
const APP_ICON: f32 = 72.0;
const GROUP_WIDTH: f32 = 128.0;
/// A toggle this soon after losing focus is the click that took it away, such
/// as on the panel button, so the library stays closed.
const REOPEN_DELAY: Duration = Duration::from_millis(100);
/// Focus can leave for an instant, as when another keyboard takes over, so it
/// has to stay away this long before the library closes.
const FOCUS_GRACE: Duration = Duration::from_millis(150);

pub struct Services {
    /// Used to start apps as systemd units. `None` without a session bus.
    pub session: Option<zbus::Connection>,
    /// Later launches. `None` for a standalone instance.
    pub activations: Option<UnboundedReceiver<Activation>>,
    pub gpus: Arc<[gpu::Descriptor]>,
}

/// An icon from the theme. Only symbolic icons take the text colour; app icons
/// keep their own.
fn themed_icon(path: PathBuf, size: Pixels, color: Rgba) -> AnyElement {
    let symbolic = path
        .file_stem()
        .is_some_and(|stem| stem.to_string_lossy().ends_with("-symbolic"));
    if symbolic {
        icon(path, size, color)
    } else {
        img(path).size(size).flex_none().into_any_element()
    }
}

/// Long-lived state. It is also the root view of the surface, which only exists
/// while the library is on screen.
pub struct AppLibrary {
    library: Library,
    search: Entity<TextInput>,
    /// The folder name being typed, for a new folder or a rename.
    name: Entity<TextInput>,
    session: Option<zbus::Connection>,
    gpus: Arc<[gpu::Descriptor]>,
    pinned: Vec<String>,
    surface: Surface,
    /// Where the context menu was asked for.
    menu_at: Point<Pixels>,
    scroll: ScrollHandle,
    icons: HashMap<String, Option<PathBuf>>,
    unfocused_at: Option<Instant>,
    /// Where keys go inside a folder, which has no search box.
    focus: FocusHandle,
    standalone: bool,
    _inputs: [Subscription; 2],
}

#[derive(Default)]
enum Surface {
    #[default]
    Closed,
    /// Asked for but not yet created.
    Opening,
    Open {
        window: WindowHandle<AppLibrary>,
        _activation: Subscription,
    },
}

/// An app being dragged from the grid.
#[derive(Clone)]
struct DraggedApp {
    id: String,
    path: Option<PathBuf>,
}

/// A folder being dragged along the folder row.
#[derive(Clone, Copy)]
struct DraggedGroup(usize);

/// What follows the pointer during a drag.
struct DragLabel {
    icon: Option<PathBuf>,
    name: SharedString,
}

impl Render for DragLabel {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = CosmicTheme::get(cx);
        let color = rgba(theme.on_bg_color());
        div()
            .flex()
            .flex_col()
            .items_center()
            .font_family(CosmicTheme::font_family(cx))
            .text_sm()
            .text_color(color)
            .children(
                self.icon
                    .clone()
                    .map(|path| themed_icon(path, px(APP_ICON), color)),
            )
            .child(self.name.clone())
    }
}

impl AppLibrary {
    pub fn new(services: Services, cx: &mut Context<Self>) -> Self {
        let search =
            cx.new(|cx| TextInput::new(fl!("search-placeholder"), cx).keep_text_on_escape());
        let name =
            cx.new(|cx| TextInput::new(fl!("new-group-placeholder"), cx).keep_text_on_escape());
        let _inputs = [
            cx.subscribe(&search, |this, input, event, cx| match event {
                TextInputEvent::Changed => {
                    let text = input.read(cx).text().to_string();
                    this.library.search(&text);
                    this.scroll.scroll_to_item(0);
                    cx.notify();
                }
                TextInputEvent::Submitted => this.launch_selected(cx),
            }),
            cx.subscribe(&name, |this, _, event, cx| {
                if *event == TextInputEvent::Submitted {
                    this.submit_name(cx);
                }
            }),
        ];

        if let Some(mut activations) = services.activations {
            cx.spawn(async move |this: WeakEntity<Self>, cx| {
                while let Some(activation) = activations.next().await {
                    if this
                        .update(cx, |this, cx| this.activation(activation, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .detach();
        }

        let mut changes = applications::watch().boxed();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            while changes.next().await.is_some() {
                // Package installs change many files at once.
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if this.update(cx, |this, cx| this.load_apps(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        let mut this = Self {
            library: Library::default(),
            search,
            name,
            session: services.session,
            gpus: services.gpus,
            pinned: Vec::new(),
            surface: Surface::Closed,
            menu_at: Point::default(),
            scroll: ScrollHandle::new(),
            icons: HashMap::new(),
            unfocused_at: None,
            focus: cx.focus_handle(),
            standalone: false,
            _inputs,
        };
        this.load_apps(cx);
        this
    }

    fn load_apps(&mut self, cx: &mut Context<Self>) {
        let loading = cx.background_executor().spawn(async {
            let desktop = std::env::var("XDG_CURRENT_DESKTOP").ok();
            let locales: Vec<String> = ["LC_ALL", "LC_MESSAGES", "LANG"]
                .iter()
                .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
                .map(|locale| locale.split('.').next().unwrap_or_default().to_string())
                .into_iter()
                .collect();
            applications::load(&locales, desktop.as_deref())
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let apps = loading.await;
            this.update(cx, |this, cx| {
                this.library.set_apps(apps);
                this.icons.clear();
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Opens at once and quits when closed.
    pub fn open_standalone(&mut self, cx: &mut Context<Self>) {
        self.standalone = true;
        self.show(cx);
    }

    fn activation(&mut self, activation: Activation, cx: &mut Context<Self>) {
        let task = match activation {
            Activation::Activate { .. } => None,
            Activation::Action { action, .. } => match serde_json::from_str::<Task>(&action) {
                Ok(task) => Some(task),
                Err(error) => {
                    tracing::warn!(%error, action, "unknown action");
                    return;
                }
            },
        };
        match task {
            None => match self.surface {
                Surface::Closed => {
                    if self
                        .unfocused_at
                        .is_none_or(|at| at.elapsed() > FOCUS_GRACE + REOPEN_DELAY)
                    {
                        self.show(cx);
                    }
                }
                _ => self.hide(cx),
            },
            Some(Task::Input { input }) => {
                if matches!(self.surface, Surface::Closed) {
                    self.show(cx);
                }
                if let Some(input) = input {
                    self.search
                        .update(cx, |search, cx| search.set_text(&input, cx));
                }
            }
            Some(Task::Close) => self.hide(cx),
            // Handled at startup.
            Some(Task::Run) => {}
        }
    }

    fn show(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.surface, Surface::Closed) {
            return;
        }
        self.surface = Surface::Opening;
        // Both may have been changed elsewhere since it was last open.
        self.library.config = settings::load_groups();
        self.library.reset();
        self.pinned = settings::pinned().unwrap_or_else(|error| {
            tracing::warn!(%error, "could not read the pinned apps");
            Vec::new()
        });
        self.scroll.scroll_to_item(0);
        self.load_apps(cx);
        let this = cx.entity();
        cx.defer(move |cx| open_surface(this, cx));
    }

    fn hide(&mut self, cx: &mut Context<Self>) {
        let surface = std::mem::take(&mut self.surface);
        if let Surface::Open { window, .. } = surface {
            // Deferred, since this can run while the surface is being updated.
            cx.defer(move |cx| {
                window
                    .update(cx, |_, window, _| window.remove_window())
                    .ok();
            });
        }
        self.search.update(cx, |search, cx| search.clear(cx));
        self.library.reset();
        if self.standalone {
            cx.defer(|cx| cx.quit());
        }
    }

    fn lost_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let at = Instant::now();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(FOCUS_GRACE).await;
            this.update_in(cx, |this, window, cx| {
                if !window.is_window_active() {
                    this.unfocused_at = Some(at);
                    this.hide(cx);
                }
            })
        })
        .detach();
    }

    fn window(&self) -> Option<AnyWindowHandle> {
        match &self.surface {
            Surface::Open { window, .. } => Some((*window).into()),
            _ => None,
        }
    }

    fn focus_input(&self, input: &Entity<TextInput>, window: &mut Window, cx: &mut Context<Self>) {
        let focus = input.read(cx).focus_handle(cx);
        window.focus(&focus, cx);
    }

    /// Where focus rests when nothing is open over the grid.
    fn resting_focus(&self, cx: &App) -> FocusHandle {
        match self.library.group() {
            None => self.search.read(cx).focus_handle(cx),
            Some(_) => self.focus.clone(),
        }
    }

    fn launch_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(app) = self.library.shown().get(self.library.selected).cloned() {
            self.launch(app, None, None, cx);
        }
    }

    fn launch(
        &mut self,
        app: Arc<Application>,
        action: Option<String>,
        gpu_override: Option<gpu::Preference>,
        cx: &mut Context<Self>,
    ) {
        match self.session.clone() {
            Some(session) => {
                let preference = gpu_override.unwrap_or(if app.prefers_dgpu {
                    gpu::Preference::NonDefault
                } else {
                    gpu::Preference::Default
                });
                let gpu_id = preference.select(&self.gpus).map(gpu::Preference::Id);
                let gpus = self.gpus.clone();
                // Asked for while the surface and the input that chose the app
                // are still there, so the app may take focus. This entity is the
                // window's root view, hence the untyped handle.
                let token = self.window().and_then(|window| {
                    window
                        .update(cx, |_, window, _| window.request_activation_token())
                        .ok()
                        .flatten()
                });
                tokio::spawn(async move {
                    let token = match token {
                        Some(token) => token.await.ok(),
                        None => None,
                    };
                    let env = token.into_iter().flat_map(|token| {
                        [
                            ("XDG_ACTIVATION_TOKEN".to_string(), token.clone()),
                            ("DESKTOP_STARTUP_ID".to_string(), token),
                        ]
                    });
                    if let Err(error) = cosmic_launch::spawn(
                        &session,
                        &*app,
                        action.as_deref(),
                        &gpus,
                        gpu_id,
                        env.collect(),
                        &[] as &[String],
                    )
                    .await
                    {
                        tracing::error!(?error, "failed to start the app");
                    }
                });
            }
            None => tracing::error!("cannot start apps without a session bus"),
        }
        self.hide(cx);
    }

    fn save_if(&mut self, changed: bool, cx: &mut Context<Self>) {
        if changed {
            settings::save_groups(&self.library.config);
        }
        cx.notify();
    }

    fn select_group(&mut self, group: Option<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |search, cx| search.clear(cx));
        self.library.select_group(group);
        self.scroll.scroll_to_item(0);
        window.focus(&self.resting_focus(cx), cx);
        cx.notify();
    }

    fn start_new_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.library.renaming = false;
        self.library.overlay = Overlay::NewGroup;
        self.name.update(cx, |name, cx| name.clear(cx));
        self.focus_input(&self.name.clone(), window, cx);
        cx.notify();
    }

    fn start_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.library.renaming = true;
        let current = self.library.current_group().name();
        self.name.update(cx, |name, cx| name.set_text(&current, cx));
        self.focus_input(&self.name.clone(), window, cx);
        cx.notify();
    }

    fn submit_name(&mut self, cx: &mut Context<Self>) {
        let text = self.name.read(cx).text().to_string();
        let changed = if self.library.overlay == Overlay::NewGroup {
            self.library.add_group(&text)
        } else if self.library.renaming {
            self.library.rename_group(&text)
        } else {
            false
        };
        self.restore_focus(cx);
        self.save_if(changed, cx);
    }

    /// Takes focus back after a dialog or a rename.
    fn restore_focus(&mut self, cx: &mut Context<Self>) {
        let Some(window) = self.window() else {
            return;
        };
        let focus = self.resting_focus(cx);
        cx.defer(move |cx| {
            window
                .update(cx, |_, window, cx| window.focus(&focus, cx))
                .ok();
        });
    }

    /// Closes whatever is on top, and with nothing there the library itself.
    fn escape(&mut self, cx: &mut Context<Self>) {
        if self.library.overlay != Overlay::None || self.library.renaming {
            self.library.overlay = Overlay::None;
            self.library.renaming = false;
            self.restore_focus(cx);
            cx.notify();
        } else {
            self.hide(cx);
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = event.keystroke.key.as_str();
        let modifiers = event.keystroke.modifiers;
        let control = modifiers.control;
        if key == "tab" && !control {
            if modifiers.shift {
                window.focus_prev(cx);
            } else {
                window.focus_next(cx);
            }
            cx.stop_propagation();
            return;
        }
        if key == "escape" {
            cx.stop_propagation();
            self.escape(cx);
            return;
        }
        if self.library.overlay != Overlay::None || self.library.renaming {
            return;
        }
        if key == "tab" {
            self.library.cycle_group(!modifiers.shift);
            self.search.update(cx, |search, cx| search.clear(cx));
            self.scroll.scroll_to_item(0);
            window.focus(&self.resting_focus(cx), cx);
        } else {
            let step = match key {
                "enter" if self.focus.is_focused(window) => {
                    cx.stop_propagation();
                    self.launch_selected(cx);
                    return;
                }
                "up" => Step::Up,
                "down" => Step::Down,
                // These only arrive if the text field did not use them.
                "left" => Step::Left,
                "right" => Step::Right,
                "p" | "k" if control => Step::Up,
                "n" | "j" if control => Step::Down,
                "b" | "h" if control => Step::Left,
                "f" | "l" if control => Step::Right,
                _ => return,
            };
            self.library.step(step);
            self.scroll.scroll_to_item(self.library.selected / COLUMNS);
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn icon_path(&mut self, name: &str) -> Option<PathBuf> {
        self.icons
            .entry(name.to_string())
            .or_insert_with(|| {
                lookup_icon(name)
                    .or_else(|| lookup_icon("application-default"))
                    .or_else(|| lookup_icon("application-x-executable"))
            })
            .clone()
    }

    fn cell(
        &mut self,
        index: usize,
        app: &Application,
        ambiguous: &HashSet<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = self.icon_path(&app.icon);
        let source = ambiguous
            .contains(&app.name.trim().to_lowercase())
            .then(|| app.source().map(source::describe))
            .flatten();
        let theme = CosmicTheme::get(cx);
        let color = rgba(theme.on_bg_color());
        let hover = rgba(theme.text_button.hover);
        let ring = rgba(theme.accent_color());
        let card = rgba(theme.background(false).component.base);
        let radius = px(theme.radius_m()[0]);
        let selected = index == self.library.selected;
        let dragged = DraggedApp {
            id: app.id.clone(),
            path: app.path.clone(),
        };
        let name: SharedString = match &source {
            Some((source, _)) => format!("{} ({source})", app.name).into(),
            None => app.name.clone().into(),
        };
        let label = (path.clone(), name.clone());

        div()
            .id(("app", index))
            .relative()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h(px(CELL))
            .items_center()
            .gap_2()
            .p_2()
            .border_2()
            .rounded(radius)
            .cursor_pointer()
            .when(selected, |cell| cell.border_color(ring).bg(hover))
            .when(!selected, |cell| {
                cell.border_color(gpui::transparent_black())
            })
            .hover(|cell| cell.bg(hover))
            .children(path.map(|path| themed_icon(path, px(APP_ICON), color)))
            .child(div().w_full().text_center().truncate().child(name))
            .children(source.map(|(_, badge)| {
                div()
                    .absolute()
                    .top(px(4.))
                    .right(px(16.))
                    .p_1()
                    .rounded_full()
                    .bg(card)
                    .child(svg().path(badge).size(px(16.)).text_color(color))
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.library.overlay != Overlay::None {
                    this.library.overlay = Overlay::None;
                    cx.notify();
                    return;
                }
                if let Some(app) = this.library.shown().get(index).cloned() {
                    this.launch(app, None, None, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.menu_at = event.position;
                    this.library.selected = index;
                    this.library.overlay = Overlay::Menu(index);
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_drag(dragged, move |_, _, _, cx| {
                let (icon, name) = label.clone();
                cx.new(|_| DragLabel { icon, name })
            })
            // Offered to other surfaces, so an app can be dragged to the dock.
            .external_drag_payload(|dragged: &DraggedApp, _, _| {
                let path = dragged.path.clone()?;
                Some(ExternalDragPayload::Files(FileDragPaths::new([(
                    path, false,
                )])))
            })
            .into_any_element()
    }

    fn grid(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let apps = self.library.shown().to_vec();
        let ambiguous = self.library.ambiguous_names();
        let cells: Vec<_> = apps
            .iter()
            .enumerate()
            .map(|(index, app)| self.cell(index, app, &ambiguous, cx))
            .collect();
        let mut cells = cells.into_iter();
        let rows = (0..apps.len().div_ceil(COLUMNS)).map(|_| {
            let mut row: Vec<_> = cells.by_ref().take(COLUMNS).collect();
            // Keeps the columns of a short row in line.
            row.resize_with(COLUMNS, || div().flex_1().into_any_element());
            div().flex().flex_none().gap_2().children(row)
        });
        div()
            .id("apps")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_2()
            .px(px(64.))
            .py_1()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .children(rows)
            .into_any_element()
    }

    fn top_row(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let row = div()
            .flex()
            .flex_none()
            .h(px(TOP_ROW))
            .items_center()
            .justify_center()
            .gap_2()
            .px(px(32.));
        let Some(group) = self.library.group() else {
            return row
                .child(div().w(px(400.)).child(self.search.clone()))
                .into_any_element();
        };
        let title = if self.library.renaming {
            div().w(px(200.)).child(self.name.clone())
        } else {
            div()
                .text_2xl()
                .child(SharedString::from(self.library.current_group().name()))
        };
        row.child(div().flex_1())
            .child(title)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("rename", fl!("rename"))
                            .kind(ButtonKind::Text)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.start_rename(window, cx)),
                            ),
                    )
                    .child(
                        Button::new("delete", fl!("delete"))
                            .kind(ButtonKind::Text)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.library.overlay = Overlay::ConfirmDelete(group);
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }

    /// A button in the folder row. `group` is `None` for the library's home.
    fn group_button(
        &mut self,
        group: Option<usize>,
        folder: &AppGroup,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let path = self.icon_path(&folder.icon);
        let theme = CosmicTheme::get(cx);
        let color = rgba(theme.on_bg_color());
        let hover = rgba(theme.text_button.hover);
        let pressed = rgba(theme.text_button.pressed);
        let ring = rgba(theme.accent_color());
        let radius = px(theme.radius_m()[0]);
        let name: SharedString = folder.name().into();
        let label = (path.clone(), name.clone());
        let id = group.map_or(0, |i| i + 1);

        div()
            .id(("group", id))
            .tab_index(0)
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .w(px(GROUP_WIDTH))
            .p_2()
            .border_2()
            .border_color(gpui::transparent_black())
            .focus_visible(move |style| style.border_color(ring))
            .rounded(radius)
            .cursor_pointer()
            .when(self.library.group() == group, |button| {
                button.bg(pressed).text_color(ring)
            })
            .hover(move |style| style.bg(hover))
            .drag_over::<DraggedApp>(move |style, _, _, _| style.bg(pressed).border_color(ring))
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(pressed).border_color(ring))
            .children(path.map(|path| themed_icon(path, px(32.), color)))
            .child(div().w_full().text_center().truncate().child(name))
            .on_click(cx.listener(move |this, _, window, cx| this.select_group(group, window, cx)))
            .on_drop(cx.listener(move |this, app: &DraggedApp, _, cx| {
                let changed = this.library.drop_app(group, &app.id);
                this.save_if(changed, cx);
            }))
            // Desktop files dragged in from elsewhere.
            .on_drop(cx.listener(move |this, files: &ExternalPaths, _, cx| {
                let mut changed = false;
                for file in files.paths() {
                    if let Some(app) = applications::Application::load(file, &[]) {
                        changed |= this.library.drop_app(group, &app.id);
                    }
                }
                this.save_if(changed, cx);
            }))
            .when_some(group, |button, index| {
                button
                    .on_drag(DraggedGroup(index), move |_, _, _, cx| {
                        let (icon, name) = label.clone();
                        cx.new(|_| DragLabel { icon, name })
                    })
                    .drag_over::<DraggedGroup>(move |style, _, _, _| style.border_color(ring))
                    .on_drop(cx.listener(move |this, from: &DraggedGroup, _, cx| {
                        let changed = this.library.move_group(from.0, index);
                        this.save_if(changed, cx);
                    }))
            })
            .into_any_element()
    }

    fn add_group_button(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let path = self.icon_path("folder-new-symbolic");
        let theme = CosmicTheme::get(cx);
        let color = rgba(theme.on_bg_color());
        let hover = rgba(theme.text_button.hover);
        let ring = rgba(theme.accent_color());
        let radius = px(theme.radius_m()[0]);
        div()
            .id("add-group")
            .tab_index(0)
            .flex()
            .flex_col()
            .flex_none()
            .items_center()
            .w(px(GROUP_WIDTH))
            .p_2()
            .border_2()
            .border_color(gpui::transparent_black())
            .focus_visible(move |style| style.border_color(ring))
            .rounded(radius)
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .children(path.map(|path| themed_icon(path, px(32.), color)))
            .child(SharedString::from(fl!("add-group")))
            .on_click(cx.listener(|this, _, window, cx| this.start_new_group(window, cx)))
            .into_any_element()
    }

    fn group_row(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let home = crate::groups::AppLibraryConfig::home();
        let mut buttons = vec![self.group_button(None, home, cx)];
        for (index, group) in self.library.config.groups.clone().iter().enumerate() {
            buttons.push(self.group_button(Some(index), group, cx));
        }
        buttons.push(self.add_group_button(cx));
        div()
            .id("groups")
            .flex()
            .flex_none()
            .gap_2()
            .p_4()
            .overflow_x_scroll()
            // Centred while they fit.
            .child(div().flex_1())
            .children(buttons)
            .child(div().flex_1())
            .into_any_element()
    }

    fn menu(&mut self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let app = self.library.shown().get(index)?.clone();
        let theme = CosmicTheme::get(cx);
        let layer = theme.background(false);
        let hover = rgba(theme.text_button.hover);
        let (background, color, divider) = (rgba(layer.base), rgba(layer.on), rgba(layer.divider));
        let radius = px(theme.radius_m()[0]);
        let entry = move |id: usize, label: String| {
            div()
                .id(("menu", id))
                .tab_index(0)
                .flex()
                .items_center()
                .h(px(32.))
                .px_4()
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .focus_visible(move |style| style.bg(hover))
                .child(SharedString::from(label))
        };
        let rule = move || div().h(px(1.)).my_1().bg(divider);
        let mut entries: Vec<AnyElement> = Vec::new();
        let mut id = 0;
        let mut run = |label: String, gpu: Option<gpu::Preference>, cx: &mut Context<Self>| {
            id += 1;
            let app = app.clone();
            entry(id, label)
                .on_click(
                    cx.listener(move |this, _, _, cx| this.launch(app.clone(), None, gpu, cx)),
                )
                .into_any_element()
        };
        if self.gpus.is_empty() {
            entries.push(run(fl!("run"), None, cx));
        } else {
            let preference = if app.prefers_dgpu {
                gpu::Preference::NonDefault
            } else {
                gpu::Preference::Default
            };
            let default = preference.preferred(&self.gpus);
            for (number, gpu) in self.gpus.iter().enumerate() {
                let mut label = fl!("run-on", gpu = gpu.name.as_str());
                if Some(number) == default {
                    label = format!("{label} {}", fl!("run-on-default"));
                }
                entries.push(run(label, Some(gpu::Preference::Id(number)), cx));
            }
        }
        if !app.actions.is_empty() {
            entries.push(rule().into_any_element());
            for (number, action) in app.actions.iter().enumerate() {
                let (app, action_name) = (app.clone(), action.name.clone());
                entries.push(
                    entry(100 + number, action.name.clone())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.launch(app.clone(), Some(action_name.clone()), None, cx)
                        }))
                        .into_any_element(),
                );
            }
        }
        entries.push(rule().into_any_element());
        let pinned = self.pinned.contains(&app.id);
        let pin = fl!("pin-to-app-tray");
        let pin = if pinned { format!("✓ {pin}") } else { pin };
        let app_id = app.id.clone();
        entries.push(
            entry(200, pin)
                .on_click(cx.listener(move |this, _, _, cx| {
                    match settings::set_pinned(&app_id, !pinned) {
                        Ok(apps) => this.pinned = apps,
                        Err(error) => tracing::error!(%error, "could not change the pinned apps"),
                    }
                    this.library.overlay = Overlay::None;
                    cx.notify();
                }))
                .into_any_element(),
        );
        if self.library.group().is_some() {
            let app_id = app.id.clone();
            entries.push(rule().into_any_element());
            entries.push(
                entry(201, fl!("remove"))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let changed = this.library.remove_from_group(&app_id);
                        this.save_if(changed, cx);
                    }))
                    .into_any_element(),
            );
        }
        let menu = div()
            .occlude()
            .min_w(px(200.))
            .max_w(px(300.))
            .py_2()
            .bg(background)
            .text_color(color)
            .border_1()
            .border_color(divider)
            .rounded(radius)
            .shadow_lg()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(entries);
        Some(
            deferred(
                anchored()
                    .position(self.menu_at)
                    .snap_to_window()
                    .child(menu),
            )
            .into_any_element(),
        )
    }

    /// The new-folder and delete-folder dialogs.
    fn dialog(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (title, body, confirm, kind) = match self.library.overlay {
            Overlay::NewGroup => (
                fl!("create-new"),
                div().child(self.name.clone()),
                fl!("save"),
                ButtonKind::Suggested,
            ),
            Overlay::ConfirmDelete(_) => (
                fl!("delete-folder"),
                div().child(SharedString::from(fl!("delete-folder", "msg"))),
                fl!("delete"),
                ButtonKind::Destructive,
            ),
            Overlay::None | Overlay::Menu(_) => return None,
        };
        let theme = CosmicTheme::get(cx);
        let layer = theme.background(false);
        let panel = div()
            .occlude()
            .flex()
            .flex_col()
            .gap_4()
            .w(px(432.))
            .p_6()
            .bg(rgba(layer.base))
            .border_1()
            .border_color(rgba(layer.divider))
            .rounded(px(theme.radius_m()[0]))
            .shadow_lg()
            .child(div().text_xl().child(SharedString::from(title)))
            .child(body)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        Button::new("cancel", fl!("cancel"))
                            .on_click(cx.listener(|this, _, _, cx| this.escape(cx))),
                    )
                    .child(
                        Button::new("confirm", confirm)
                            .kind(kind)
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.library.overlay == Overlay::NewGroup {
                                    this.submit_name(cx);
                                } else {
                                    let changed = this.library.confirm_delete();
                                    this.restore_focus(cx);
                                    this.save_if(changed, cx);
                                }
                            })),
                    ),
            );
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                // Nothing beneath can be used until the dialog is answered.
                .occlude()
                .bg(gpui::black().opacity(0.4))
                .child(panel)
                .into_any_element(),
        )
    }
}

impl Render for AppLibrary {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let width = px(WIDTH).min(viewport.width);
        let height = px(HEIGHT).min(viewport.height - px(TOP_MARGIN));
        let top_row = self.top_row(cx);
        let grid = self.grid(cx);
        let groups = self.group_row(cx);
        let menu = match self.library.overlay {
            Overlay::Menu(index) => self.menu(index, cx),
            _ => None,
        };
        let dialog = self.dialog(cx);
        let theme = CosmicTheme::get(cx);
        let radius = theme.radius_s()[0];
        let radius = if radius < 4.0 { radius } else { radius + 4.0 };
        let divider = rgba(theme.bg_divider());

        let panel = div()
            .occlude()
            .flex()
            .flex_col()
            .w(width)
            .h(height)
            .mt(px(TOP_MARGIN))
            .bg(rgba(theme.background(false).base))
            .border_1()
            .border_color(divider)
            .rounded(px(radius))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    if matches!(this.library.overlay, Overlay::Menu(_)) {
                        this.library.overlay = Overlay::None;
                        cx.notify();
                    }
                }),
            )
            .child(top_row)
            .child(grid)
            .child(div().h(px(1.)).flex_none().mx(px(64.)).bg(divider))
            .child(groups);

        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .font_family(CosmicTheme::font_family(cx))
            .text_sm()
            .text_color(rgba(theme.on_bg_color()))
            // A click beside the panel closes the library.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.hide(cx)),
            )
            .child(panel)
            .children(menu)
            .children(dialog)
    }
}

fn open_surface(library: Entity<AppLibrary>, cx: &mut App) {
    if !matches!(library.read(cx).surface, Surface::Opening) {
        return;
    }
    let options = WindowOptions {
        titlebar: None,
        // Zero leaves the size to the compositor: all the space that panels
        // and docks have not reserved.
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: Point::default(),
            size: Size::default(),
        })),
        app_id: Some(APP_ID.to_string()),
        window_background: WindowBackgroundAppearance::Transparent,
        kind: WindowKind::LayerShell(LayerShellOptions {
            namespace: "app-library".to_string(),
            layer: Layer::Top,
            anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            keyboard_interactivity: KeyboardInteractivity::Exclusive,
            ..Default::default()
        }),
        ..Default::default()
    };
    let root = library.clone();
    let opening = cx.open_window(options, move |_, _| root);
    cx.spawn(async move |cx| {
        let opened = opening.await;
        cx.update(|cx| {
            let handle = match opened {
                Ok(handle) => handle,
                Err(error) => {
                    library.update(cx, |library, _| library.surface = Surface::Closed);
                    return Err(error);
                }
            };
            let activation = handle.update(cx, |_, window, cx| {
                cx.observe_window_activation(window, |this, window, cx| {
                    if !window.is_window_active() {
                        this.lost_focus(window, cx);
                    }
                })
            })?;
            handle.update(cx, |this, window, cx| {
                // Hidden again while the window was opening.
                if !matches!(this.surface, Surface::Opening) {
                    window.remove_window();
                    return;
                }
                this.focus_input(&this.search.clone(), window, cx);
                this.surface = Surface::Open {
                    window: handle,
                    _activation: activation,
                };
            })
        })
    })
    .detach_and_log_err(cx);
}
