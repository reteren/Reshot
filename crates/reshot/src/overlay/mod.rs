//! The capture session window (SPEC §3-§12): one borderless topmost window over the whole
//! virtual desktop showing the frozen frame dimmed, with the selection cut out at full
//! brightness, the toolbar, and every editing tool.
//!
//! Coordinates: selections and the document live in frame pixels, (0,0) being the virtual
//! desktop's top-left. gpui lays out in logical pixels; `scale` converts. Tolerances the C#
//! build expressed in DIPs are multiplied by `scale`.
//!
//! Input routing, highest priority first (ARCHITECTURE §8): open panels and flyouts (their
//! elements occlude the canvas, so the canvas never sees those clicks), context modifiers,
//! then the active tool.

mod adjust;
mod chrome;
mod frame_image;
mod ocr;
mod panel;
mod surface;
mod toolbar;
mod text_input;
mod text_tool;
mod view;

use reshot_core::i18n::{tr, trf};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui_kit::{
    App, AppContext, Context, FocusHandle, Focusable, KeyDownEvent, Modifiers, ModifiersChangedEvent, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, RenderImage, Window, WindowHandle,
};
use reshot_capture::CapturedFrame;
use reshot_core::editor::{DrawTool, Editor};
use reshot_core::export::{self, ImageFormat, Raster};
use reshot_core::selection::{self, Handle, RatioLock, Selection, SelectionSet, ShapeKind};
use reshot_core::settings::AppSettings;
use reshot_core::skia::{Color, IRect, Path, Point as SkPoint, Rect};
use reshot_platform::win::{self, PxRect};

use crate::winutil;

pub use panel::PanelState;

/// Resize handle size in DIPs.
const HANDLE_SIZE: f32 = 9.0;
/// Width of the move band along a selection's edge, in DIPs.
const EDGE_TOLERANCE: f32 = 8.0;
/// The same band while a drawing tool is active: narrower, so a stroke started just inside
/// the edge still draws.
const DRAW_EDGE_TOLERANCE: f32 = 4.0;
/// Clicking this close to a polygon's first vertex closes it, in DIPs.
const POLYGON_CLOSE: f32 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Select,
    Draw(DrawTool),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Drag {
    None,
    New,
    Move(Rect),
    Resize(Handle, Rect),
}

impl Drag {
    /// Moving or resizing an existing selection, which works in every mode.
    fn is_frame(self) -> bool {
        matches!(self, Drag::Move(_) | Drag::Resize(..))
    }
}

/// What the pointer is over on a selection's frame.
#[derive(Clone, Copy, Debug, PartialEq)]
enum FrameHit {
    Handle(Handle),
    /// The edge of the active selection.
    Edge,
    /// The edge of committed selection `i`.
    Committed(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flyout {
    Select,
    Shapes,
    Lines,
    Eraser,
    Effects,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CtrlA {
    None,
    Primary,
    All,
}

pub struct FlyoutState {
    pub kind: Flyout,
    pub by_hover: bool,
    pub opened: Instant,
}

pub struct Overlay {
    /// Pointer points of the live stroke that arrived since the last frame. A 1000 Hz mouse
    /// sends a move every millisecond; drawing each one as it came starved the frames, so the
    /// stroke lagged behind the pointer. The frame draws them in one batch.
    pending: Vec<SkPoint>,
    /// S, F or R held for a wheel adjustment, with whether the value readout is up.
    adjust: Option<adjust::Adjust>,
    focus: FocusHandle,
    frame_image: Arc<RenderImage>,
    editor: Editor,
    surface: surface::Surface,
    settings: AppSettings,
    /// Virtual-desktop origin of the frame.
    origin: (i32, i32),
    /// Monitors in frame pixels, with the primary flag.
    monitors: Vec<(Rect, bool)>,
    scale: f32,

    sel: SelectionSet,
    shape: ShapeKind,
    mode: Mode,
    shapes_sub: DrawTool,
    lines_sub: DrawTool,
    eraser_sub: DrawTool,
    effects_sub: DrawTool,

    drag: Drag,
    drag_start: SkPoint,
    ratio: RatioLock,
    lasso: Vec<SkPoint>,
    polygon: Option<Vec<SkPoint>>,
    polygon_cursor: SkPoint,
    ctrl_a: CtrlA,
    /// Last cursor position in frame pixels, for the brush ring.
    cursor: Option<SkPoint>,
    shift_down: bool,
    /// Shift went down on its own while typing and nothing else happened yet: releasing it
    /// toggles the tool settings, while Shift+letter stays a capital.
    shift_tap: bool,

    pub(crate) flyout: Option<FlyoutState>,
    /// A flyout fading out after being closed, and when it started to.
    closing_flyout: Option<(Flyout, Instant)>,
    flyout_hovered: bool,
    hover_generation: u64,
    source_menu: Option<toolbar::SourceMenu>,
    /// Pointer position while idle in Select mode, for the hover cursor.
    hover: Option<SkPoint>,
    pub(crate) panel: PanelState,

    eyedropping: bool,
    eyedropper_armed: bool,
    eyedrop: Option<(SkPoint, Color)>,

    caret: text_tool::Caret,
    ocr: ocr::OcrState,
    notice: Option<String>,
    /// True while the window is hidden for a clipboard write: an invisible overlay is then
    /// a legitimate state, not a stuck one.
    pub exporting: bool,
    /// Another thread is building an effect source.
    preparing_effect: bool,
    closing: bool,
    /// Shared virtual cursor when `hide_from_capture && hide_cursor_movement` is active.
    pub(super) virtual_cursor: Option<Arc<reshot_platform::cursor_freeze::VirtualCursor>>,
}

impl Overlay {
    pub fn open(mut frame: CapturedFrame, settings: AppSettings, cx: &mut App) -> Option<WindowHandle<Overlay>> {
        let r = PxRect {
            left: frame.virtual_left,
            top: frame.virtual_top,
            right: frame.virtual_left + frame.width as i32,
            bottom: frame.virtual_top + frame.height as i32,
        };
        let scale = winutil::primary_scale(cx);
        let (width, height) = (frame.width as i32, frame.height as i32);
        let frame_image = frame_image::render_image(&mut frame);
        // The editor's own copy is made while the window is, and is there when the window needs it.
        let pixels = frame_image.clone();
        let base = std::thread::spawn(move || {
            export::raster_from_bgra(width, height, width as usize * 4, pixels.as_bytes(0).unwrap_or_default())
        });
        let origin = (frame.virtual_left, frame.virtual_top);
        let monitors = frame
            .monitors
            .iter()
            .map(|m| {
                let l = (m.left - origin.0) as f32;
                let t = (m.top - origin.1) as f32;
                (Rect::from_xywh(l, t, m.width as f32, m.height as f32), m.is_primary)
            })
            .collect();
        drop(frame);
        reshot_core::fonts::warmup();
        // Decided before the window appears: afterwards the foreground is ours and the answer
        // is always no. Every unlock and input-queue trick exists for the game case alone.
        let game = winutil::over_game();
        if game {
            // After the frame is frozen, so the capture still saw the game.
            win::unlock_input_from_game();
        }

        let options = winutil::popup_options(winutil::logical(r, scale), true);
        // Explicit dev previews are discoverable by Windows UI automation. Normal hotkey
        // captures and release builds retain their popup semantics.
        #[cfg(debug_assertions)]
        let options = {
            let mut options = options;
            if std::env::args().any(|arg| arg == "--capture") {
                options.kind = gpui_kit::WindowKind::Normal;
            }
            options
        };
        let handle = cx
            .open_window_sync(options, move |window, cx| {
                // Apply capture exclusion and cursor policy before the first frame or WM_SETCURSOR
                // so a hidden overlay never flashes on a screen share or switches to a crosshair.
                let mut virtual_cursor = None;
                if let Some(h) = winutil::hwnd(window) {
                    if settings.overlay.hide_from_capture {
                        win::exclude_from_capture(h, true);
                        if settings.overlay.hide_cursor_movement {
                            virtual_cursor = reshot_platform::cursor_freeze::install(h, r);
                            if virtual_cursor.is_none() {
                                win::use_arrow_cursor(h);
                            }
                        } else {
                            win::use_arrow_cursor(h);
                        }
                    } else {
                        win::use_outlined_crosshair(h);
                    }
                }
                let base = base.join().expect("copying the frame cannot fail").into_bitmap();
                cx.new(|cx| {
                    let focus = cx.focus_handle();
                    window.focus(&focus, cx);
                    let mut overlay = Overlay {
                        focus,
                        frame_image,
                        editor: Editor::new(base),
                        surface: Default::default(),
                        settings,
                        origin,
                        monitors,
                        scale,
                        sel: SelectionSet::default(),
                        shape: ShapeKind::Rectangle,
                        mode: Mode::Select,
                        shapes_sub: DrawTool::Square,
                        lines_sub: DrawTool::Arrow,
                        eraser_sub: DrawTool::Eraser,
                        effects_sub: DrawTool::Pixelize,
                        pending: Vec::new(),
                        adjust: None,
                        drag: Drag::None,
                        drag_start: SkPoint::default(),
                        ratio: RatioLock::default(),
                        lasso: Vec::new(),
                        polygon: None,
                        polygon_cursor: SkPoint::default(),
                        ctrl_a: CtrlA::None,
                        cursor: None,
                        shift_down: false,
                        shift_tap: false,
                        flyout: None,
                        closing_flyout: None,
                        flyout_hovered: false,
                        hover_generation: 0,
                        source_menu: None,
                        hover: None,
                        panel: PanelState::default(),
                        eyedropping: false,
                        eyedropper_armed: false,
                        eyedrop: None,
                        caret: Default::default(),
                        ocr: Default::default(),
                        notice: None,
                        exporting: false,
                        preparing_effect: false,
                        closing: false,
                        virtual_cursor,
                    };
                    overlay.panel.load(overlay.editor.settings(DrawTool::Brush));
                    overlay.recall_text_style();
                    overlay
                })
            })
            .map_err(|e| log::error!("Overlay: failed to open: {e}"))
            .ok()?;

        // Placement and focus run after this update returns; see `winutil::after_update`.
        let (hwnd, virtual_cursor) = handle
            .update(cx, |this, window, _| {
                this.scale = window.scale_factor();
                (winutil::hwnd(window), this.virtual_cursor.clone())
            })
            .ok()?;
        if let Some(h) = hwnd {
            let raw = h.0 as isize;
            let freezes = virtual_cursor.is_some();
            let won = Rc::new(Cell::new(true));
            let answer = won.clone();
            winutil::after_update(cx, move || {
                let h = win::hwnd(raw);
                win::place_topmost(h, r);
                // The invasive tier gets its single shot here, over a game only.
                let won = win::force_foreground(h, game);
                if freezes {
                    reshot_platform::cursor_freeze::engage(h);
                }
                answer.set(won);
                log::info!("Overlay shown over {}; foreground = {}.", if game { "a game" } else { "desktop" }, if won { "ours" } else { "theirs" });
            });
            if game {
                winutil::keep_over_game(cx, handle, raw, freezes);
            } else {
                // Tasks of the main thread run in the order they were started: the answer is in.
                cx.spawn(async move |cx| {
                    if !won.get() {
                        cx.update(|cx| winutil::insist_on_foreground(cx, handle, raw, freezes));
                    }
                })
                .detach();
            }
        }
        Some(handle)
    }

    // ---- Small helpers -------------------------------------------------------------------

    fn to_frame(&self, p: Point<Pixels>) -> SkPoint {
        SkPoint::new(f32::from(p.x) * self.scale, f32::from(p.y) * self.scale)
    }

    fn tol(&self, dip: f32) -> f32 {
        dip * self.scale
    }

    fn frame_rect(&self) -> Rect {
        Rect::from_wh(self.editor.width() as f32, self.editor.height() as f32)
    }

    fn clip(&self) -> Option<Path> {
        self.sel.clip_path()
    }

    fn has_selection(&self) -> bool {
        !self.sel.is_empty()
    }

    /// The monitor a rect mostly lives on: where its chrome goes. Falls back to the whole
    /// frame in the gaps between misaligned screens.
    fn anchor_screen(&self, r: Rect) -> Rect {
        let mut best = (0.0, self.frame_rect());
        for (m, _) in &self.monitors {
            let mut hit = *m;
            if hit.intersect(r) {
                let area = hit.width() * hit.height();
                if area > best.0 {
                    best = (area, *m);
                }
            }
        }
        best.1
    }

    fn primary_monitor(&self) -> Rect {
        self.monitors.iter().find(|(_, p)| *p).or(self.monitors.first()).map_or(self.frame_rect(), |(r, _)| *r)
    }

    pub fn tool(&self) -> Option<DrawTool> {
        match self.mode {
            Mode::Draw(t) => Some(t),
            Mode::Select => None,
        }
    }

    /// Draws the stroke points queued since the last frame.
    pub(crate) fn flush_pending(&mut self, cx: &mut Context<Self>) {
        if self.pending.is_empty() {
            return;
        }
        let points = std::mem::take(&mut self.pending);
        self.with_live(cx, |this| this.editor.extend_all(&points));
    }

    /// Repaints whatever the live gesture touches before and after `f`, plus anything `f`
    /// committed.
    fn with_live<R>(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut Self) -> R) -> R {
        let before = self.editor.live_bounds();
        let r = f(self);
        let after = self.editor.live_bounds();
        let dirty = self.editor.take_dirty();
        self.surface.damage([before, after, dirty].into_iter().flatten().chain(self.editor.live_damage()));
        cx.notify();
        r
    }

    /// Closes the open flyout; it fades and sinks back into its tab.
    pub(crate) fn close_flyout(&mut self) {
        if let Some(f) = self.flyout.take() {
            self.closing_flyout = Some((f.kind, Instant::now()));
        }
    }

    // ---- Session end ----------------------------------------------------------------------

    fn close(&mut self, window: &mut Window, _: &mut Context<Self>) {
        if self.closing {
            return;
        }
        self.closing = true;
        self.remember_text_style();
        if let Some(vc) = &self.virtual_cursor {
            vc.release();
        }
        self.surface.release(window);
        let _ = window.drop_image(self.frame_image.clone());
        // `app::on_window_closed` hears of every closed window, however it was closed.
        window.remove_window();
    }

    /// Debug builds: ends the session as Escape would (`--bench-cycles`).
    #[cfg(debug_assertions)]
    pub(crate) fn bench_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close(window, cx);
    }

    // ---- Tools ----------------------------------------------------------------------------

    fn finish_editing(&mut self, cx: &mut Context<Self>) {
        self.flush_pending(cx);
        self.with_live(cx, |this| {
            this.editor.commit_text();
            this.editor.finish_gesture();
        });
    }

    pub(crate) fn set_select(&mut self, cx: &mut Context<Self>) {
        self.exit_ocr(cx);
        self.finish_editing(cx);
        self.mode = Mode::Select;
        self.panel.close();
        self.close_flyout();
        self.cursor = None;
        log::info!("Tool → Select.");
        cx.notify();
    }

    pub(crate) fn set_draw(&mut self, tool: DrawTool, cx: &mut Context<Self>) {
        self.exit_ocr(cx);
        self.finish_editing(cx);
        // Picking a different tool folds the panel away: its contents belong to the tool that
        // was active when it opened.
        if self.tool() != Some(tool) {
            self.panel.close();
        }
        match tool {
            DrawTool::Square | DrawTool::Circle | DrawTool::Triangle => self.shapes_sub = tool,
            DrawTool::Line | DrawTool::Arrow => self.lines_sub = tool,
            DrawTool::Eraser | DrawTool::AbsoluteEraser | DrawTool::FilterEraser => self.eraser_sub = tool,
            DrawTool::Blur | DrawTool::Pixelize => self.effects_sub = tool,
            _ => {}
        }
        self.mode = Mode::Draw(tool);
        self.panel.load(self.editor.settings(tool));
        log::info!("Draw sub-tool → {tool:?}.");
        cx.notify();
        self.prepare_effect(cx);
    }

    /// Builds the blurred or pixelated copy of the whole frame on another thread, as soon as an
    /// effect or its strength is picked: it takes tens of milliseconds, which the first frame of
    /// the first stroke would have to wait for.
    fn prepare_effect(&mut self, cx: &mut Context<Self>) {
        let Some(tool) = self.tool().filter(|t| t.is_effect() && !self.preparing_effect) else { return };
        let Some(job) = self.editor.effect_job(tool) else { return };
        self.preparing_effect = true;
        cx.spawn(async move |this, cx| {
            let made = cx.background_spawn(async move { job.run() }).await;
            let _ = this.update(cx, |this, cx| {
                this.preparing_effect = false;
                // A stroke that could not wait has built it meanwhile, or the strength has
                // moved on and another one is needed.
                if this.editor.effect_job(tool).is_some() {
                    this.editor.keep_effect(made);
                    this.prepare_effect(cx);
                }
            });
        })
        .detach();
    }

    pub(crate) fn set_shape(&mut self, kind: ShapeKind, cx: &mut Context<Self>) {
        self.shape = kind;
        log::info!("Selection shape → {kind:?}.");
        if kind != ShapeKind::Polygon {
            self.polygon = None;
        }
        // Convert an existing box-shaped selection in place (rectangle ⇄ ellipse ⇄ triangle).
        if !matches!(kind, ShapeKind::Lasso | ShapeKind::Polygon)
            && let Some(s) = self.sel.active.as_mut().filter(|s| !s.is_freeform())
        {
            s.kind = kind;
            s.normalized.clear();
        }
        self.set_select(cx);
    }

    /// Digits 1-0 activate toolbar slots left to right, exactly as clicking the tab would.
    pub(crate) fn activate_slot(&mut self, slot: u8, window: &mut Window, cx: &mut Context<Self>) {
        self.close_flyout();
        match slot {
            1 => self.set_select(cx),
            2 => self.set_draw(DrawTool::Brush, cx),
            3 => self.set_draw(self.shapes_sub, cx),
            4 => self.set_draw(self.lines_sub, cx),
            5 => self.set_draw(self.eraser_sub, cx),
            6 => self.set_draw(self.effects_sub, cx),
            7 => self.run_ocr(cx),
            8 => self.set_draw(DrawTool::Text, cx),
            9 => self.request_recording(None, window, cx),
            10 => self.start_audio_defaults(window, cx),
            _ => {}
        }
    }

    // ---- Mouse -------------------------------------------------------------------------------

    fn on_left_down(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let p = self.to_frame(e.position);
        self.cancel_shift_tap();
        self.notice = None;
        self.close_flyout();
        self.source_menu = None;
        self.panel.blur_fields();

        if self.ocr.active {
            self.ocr.start_select(p);
            cx.notify();
            return;
        }
        if self.polygon.is_some() {
            self.polygon_click(p, e.click_count, cx);
            return;
        }
        // The text being typed or selected lies over everything, its frame included.
        if self.active_text_down(p, e, window, cx) {
            return;
        }
        // Editing a selection (handle → resize, edge → move) beats a new one, and in a
        // drawing tool beats a stroke, so the area can be moved without leaving the tool.
        if let Some(hit) = self.frame_hit(p) {
            // Text being typed is finished first, as a click anywhere else would.
            if self.mode != Mode::Select {
                self.finish_editing(cx);
            }
            self.grab_frame(hit, p, e.modifiers);
            cx.notify();
            return;
        }
        if self.kept_text_down(p, cx) {
            return;
        }
        if let Mode::Draw(tool) = self.mode {
            if !self.has_selection() {
                return; // drawing only works inside a selection (SPEC §3)
            }
            if tool == DrawTool::Text {
                return self.empty_text_down(p, window, cx);
            }
            let clip = self.clip();
            self.with_live(cx, |this| match tool {
                DrawTool::Brush => this.editor.begin_brush(p, clip),
                t if t.is_region() => this.editor.begin_region(t, p, e.modifiers.control, clip),
                t => this.editor.begin_shape(t, p, clip),
            });
            return;
        }
        self.editor.deselect_text();

        // Empty space: with Ctrl, keep the current selection as another region.
        self.sel.commit_active(e.modifiers.control);
        if self.shape == ShapeKind::Polygon {
            self.polygon = Some(vec![p]);
            self.polygon_cursor = p;
            cx.notify();
            return;
        }
        self.begin_gesture(p, e.modifiers);
        self.drag = Drag::New;
        self.lasso.clear();
        if self.shape == ShapeKind::Lasso {
            self.lasso.push(p);
        }
        self.sel.active = Some(Selection::new(self.shape, Rect::from_xywh(p.x, p.y, 0.0, 0.0)));
        cx.notify();
    }

    /// The handle or edge of a selection under `p`, if any. The interior is excluded so a new
    /// selection, or a stroke, can start inside an existing one.
    fn frame_hit(&self, p: SkPoint) -> Option<FrameHit> {
        if self.ocr.active || self.polygon.is_some() {
            return None;
        }
        let edge = self.tol(if self.mode == Mode::Select { EDGE_TOLERANCE } else { DRAW_EDGE_TOLERANCE });
        if let Some(b) = self.sel.active.as_ref().filter(|s| s.has_area()).map(|s| s.bounds) {
            if let Some(h) = selection::hit_test_handle(p, b, self.tol(HANDLE_SIZE / 2.0 + 3.0)) {
                return Some(FrameHit::Handle(h));
            }
            if selection::is_on_edge(b, p, edge) {
                return Some(FrameHit::Edge);
            }
        }
        self.sel.hit_committed(p, edge).map(FrameHit::Committed)
    }

    fn grab_frame(&mut self, hit: FrameHit, p: SkPoint, m: Modifiers) {
        if let FrameHit::Committed(i) = hit {
            // Grabbing a committed selection's edge makes it the active one.
            self.sel.activate(i);
        }
        let b = self.sel.active.as_ref().map(|s| s.bounds).unwrap_or_default();
        self.begin_gesture(p, m);
        self.drag = match hit {
            FrameHit::Handle(h) => Drag::Resize(h, b),
            FrameHit::Edge | FrameHit::Committed(_) => Drag::Move(b),
        };
    }

    fn begin_gesture(&mut self, p: SkPoint, m: Modifiers) {
        self.drag_start = p;
        self.ratio = RatioLock::start(m.shift);
        self.ctrl_a = CtrlA::None;
    }

    fn on_move(&mut self, e: &MouseMoveEvent, cx: &mut Context<Self>) {
        let p = self.to_frame(e.position);
        if self.editor.is_dragging_text() {
            self.cursor = Some(p);
            self.with_live(cx, |this| this.editor.extend(p));
            return;
        }
        if self.ocr.active {
            if self.ocr.selecting {
                self.ocr.extend_select(p);
                cx.notify();
            }
            return;
        }
        if self.eyedropping || self.eyedropper_armed {
            self.eyedrop = Some((p, self.editor.sample_color(p)));
            cx.notify();
            return;
        }
        if self.polygon.is_some() {
            self.polygon_cursor = p;
            cx.notify();
            return;
        }
        if self.mode != Mode::Select && !self.drag.is_frame() {
            self.cursor = Some(p);
            if self.editor.is_drawing() {
                self.pending.push(p);
                cx.notify();
            } else {
                cx.notify();
            }
            return;
        }
        if self.drag == Drag::None {
            self.hover = Some(p);
        }
        let area = self.frame_rect();
        let shift = e.modifiers.shift;
        let current = self.sel.active.as_ref().map(|s| s.bounds).unwrap_or_default();
        let new_bounds = match self.drag {
            Drag::None => {
                cx.notify(); // the hover cursor follows handles and edges
                return;
            }
            Drag::New if self.shape == ShapeKind::Lasso => {
                self.lasso.push(p);
                if self.lasso.len() >= 2 {
                    self.sel.active = Some(Selection::from_points(ShapeKind::Lasso, &self.lasso));
                }
                None
            }
            Drag::New => {
                let ratio = self.ratio.ratio(shift, current);
                Some(selection::clamp_rect(selection::rect_from_anchor(self.drag_start, p, ratio), area))
            }
            Drag::Move(rect) => {
                Some(selection::clamp_move(rect, p.x - self.drag_start.x, p.y - self.drag_start.y, area))
            }
            Drag::Resize(h, rect) => {
                let ratio = if h.is_corner() { self.ratio.ratio(shift, current) } else { None };
                Some(selection::clamp_rect(selection::resize_rect(h, rect, p, ratio), area))
            }
        };
        if let (Some(b), Some(s)) = (new_bounds, self.sel.active.as_mut()) {
            s.bounds = b;
        }
        cx.notify();
    }

    fn on_left_up(&mut self, cx: &mut Context<Self>) {
        if self.ocr.active {
            if self.ocr.selecting {
                self.ocr.selecting = false;
                // Selecting a span drops it straight onto the clipboard.
                self.copy_ocr(cx);
            }
            return;
        }
        if self.editor.is_drawing() {
            self.flush_pending(cx);
            self.with_live(cx, |this| this.editor.end_gesture());
            self.text_click(cx);
            return;
        }
        if self.drag == Drag::None {
            return;
        }
        let was_new = self.drag == Drag::New;
        self.drag = Drag::None;
        // A stray click while starting a new selection clears it.
        let min = 3.0 * self.scale;
        if was_new && !self.sel.active.as_ref().is_some_and(|s| s.bounds.width() >= min && s.bounds.height() >= min) {
            self.sel.active = None;
        }
        cx.notify();
    }

    fn on_right_down(&mut self, e: &MouseDownEvent, cx: &mut Context<Self>) {
        let p = self.to_frame(e.position);
        // Right-click closes an in-progress polygon by the shortest line (SPEC §4.2).
        if self.polygon.is_some() {
            self.close_polygon(cx);
            return;
        }
        // Armed from the panel button: this right-click is the pick, and it ends the mode.
        if self.eyedropper_armed {
            self.pick_color(p, cx);
            self.arm_eyedropper(false, cx);
            return;
        }
        // Draw mode: holding the right button picks a colour.
        if self.mode != Mode::Select {
            self.eyedropping = true;
            self.eyedrop = Some((p, self.editor.sample_color(p)));
            cx.notify();
        }
    }

    fn on_right_up(&mut self, e: &MouseUpEvent, cx: &mut Context<Self>) {
        if !self.eyedropping {
            return;
        }
        self.eyedropping = false;
        self.pick_color(self.to_frame(e.position), cx);
        self.eyedrop = None;
        cx.notify();
    }

    fn polygon_click(&mut self, p: SkPoint, clicks: usize, cx: &mut Context<Self>) {
        if clicks >= 2 {
            self.close_polygon(cx);
            return;
        }
        let close = self.tol(POLYGON_CLOSE);
        let closes = self.polygon.as_ref().is_some_and(|pts| pts.len() >= 3 && (p - pts[0]).length() <= close);
        if closes {
            // Clicking back on the first vertex closes the outline.
            self.close_polygon(cx);
            return;
        }
        if let Some(pts) = &mut self.polygon {
            pts.push(p);
        }
        self.polygon_cursor = p;
        cx.notify();
    }

    fn close_polygon(&mut self, cx: &mut Context<Self>) {
        if let Some(pts) = self.polygon.take()
            && pts.len() >= 3
        {
            self.sel.active = Some(Selection::from_points(ShapeKind::Polygon, &pts));
        }
        cx.notify();
    }

    // ---- Keyboard ---------------------------------------------------------------------------

    fn on_key(&mut self, e: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        let ctrl = k.modifiers.control;
        let key = k.key.as_str();
        self.cancel_shift_tap();

        // A focused text field in the panel owns its keys.
        if let Some(tool) = self.tool()
            && self.panel.on_key(e, &mut self.editor, tool, cx)
        {
            self.after_panel_edit(cx);
            return;
        }

        if ctrl && !k.modifiers.alt && matches!(key, "z" | "y") {
            if key == "y" || k.modifiers.shift { self.redo(cx); } else { self.undo(cx); }
            return;
        }

        if self.editor.is_typing() {
            return self.typing_key(e, window, cx);
        }

        // OCR mode owns copy, select-all and exit.
        if self.ocr.active {
            match key {
                "c" if ctrl => return self.copy_ocr(cx),
                "a" if ctrl => {
                    self.ocr.select_all();
                    return self.copy_ocr(cx);
                }
                "escape" => return self.exit_ocr(cx),
                _ => {}
            }
        }

        if !ctrl && !k.modifiers.alt && self.adjust_key_down(key, cx) {
            return;
        }

        if !ctrl && self.nudge_key(key, k.modifiers.shift, cx) {
            return;
        }

        if !ctrl && let Some(slot) = digit_slot(key) {
            return self.activate_slot(slot, window, cx);
        }

        match key {
            "delete" | "backspace" if self.editor.selected_text_bounds().is_some() => {
                self.with_live(cx, |this| { this.editor.delete_selected_text(); });
            }
            "a" if ctrl => self.apply_ctrl_a(cx),
            "c" if ctrl && self.has_selection() => self.export(ExportKind::Copy, window, cx),
            "s" if ctrl && self.has_selection() => self.export(ExportKind::Save, window, cx),
            "g" if ctrl && self.has_selection() => self.export(ExportKind::Lens, window, cx),
            "z" if ctrl && k.modifiers.shift => self.redo(cx),
            "z" if ctrl => self.undo(cx),
            "y" if ctrl => self.redo(cx),
            "escape" => {
                // Esc backs out one layer at a time.
                if self.source_menu.take().is_some() {
                    cx.notify();
                } else if self.eyedropper_armed {
                    self.arm_eyedropper(false, cx);
                } else if self.panel.is_open() {
                    self.panel.close();
                    cx.notify();
                } else if self.polygon.is_some() {
                    self.polygon = None;
                    cx.notify();
                } else if self.editor.deselect_text() {
                    cx.notify();
                } else {
                    self.close(window, cx);
                }
            }
            "enter" => {
                if self.polygon.is_some() {
                    self.close_polygon(cx);
                } else if self.sel.active.as_ref().is_some_and(Selection::has_area) {
                    self.export(ExportKind::Copy, window, cx);
                }
            }
            _ => {}
        }
    }

    fn on_modifiers(&mut self, e: &ModifiersChangedEvent, cx: &mut Context<Self>) {
        // Shift toggles the tool settings while drawing (SPEC §6.5), but not as part of a
        // chord such as Ctrl+Shift+Z.
        let m = e.modifiers;
        let pressed = m.shift && !self.shift_down;
        let released = !m.shift && self.shift_down;
        self.shift_down = m.shift;
        let chord = m.control || m.alt || m.platform;
        // While typing into the text, the hex field or the font search Shift also makes
        // capitals and extends selections, so there it toggles on a bare tap: on release,
        // when no key, click or other modifier came in between.
        let typing = self.editor.is_typing() || self.panel.has_field();
        if pressed && !chord && self.mode != Mode::Select {
            if typing {
                self.shift_tap = true;
            } else {
                self.toggle_panel(cx);
            }
        } else if released && std::mem::take(&mut self.shift_tap) && !chord {
            self.toggle_panel(cx);
        } else if chord {
            self.shift_tap = false;
        }
    }

    /// Anything typed or clicked while Shift is held makes it a modifier, not a tap.
    pub(crate) fn cancel_shift_tap(&mut self) {
        self.shift_tap = false;
    }

    pub(crate) fn toggle_panel(&mut self, cx: &mut Context<Self>) {
        if self.mode == Mode::Select || self.ocr.active {
            return;
        }
        self.close_flyout();
        if self.panel.is_open() {
            self.panel.close();
        } else {
            self.panel.open();
        }
        cx.notify();
    }

    fn apply_ctrl_a(&mut self, cx: &mut Context<Self>) {
        // Replacing the selection under a live stroke would leave it clipped to a rectangle
        // that no longer exists, so the stroke lands first.
        self.flush_pending(cx);
        self.with_live(cx, |this| this.editor.finish_gesture());
        self.ctrl_a = if self.ctrl_a == CtrlA::Primary { CtrlA::All } else { CtrlA::Primary };
        let bounds = if self.ctrl_a == CtrlA::All { self.frame_rect() } else { self.primary_monitor() };
        self.sel = SelectionSet { active: Some(Selection::new(ShapeKind::Rectangle, bounds)), committed: Vec::new() };
        self.drag = Drag::None;
        log::info!("Ctrl+A → {:?} monitor selection.", self.ctrl_a);
        cx.notify();
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        self.with_live(cx, |this| {
            this.editor.undo();
        });
    }

    fn redo(&mut self, cx: &mut Context<Self>) {
        self.with_live(cx, |this| {
            this.editor.redo();
        });
    }

    // ---- Colour ------------------------------------------------------------------------------

    fn pick_color(&mut self, p: SkPoint, cx: &mut Context<Self>) {
        let c = self.editor.sample_color(p);
        if let Some(tool) = self.tool() {
            self.panel.set_color(c, &mut self.editor, tool);
        }
        log::info!("Eyedropper: color picked.");
        self.after_panel_edit(cx);
    }

    pub(crate) fn arm_eyedropper(&mut self, armed: bool, cx: &mut Context<Self>) {
        self.eyedropper_armed = armed;
        if !armed {
            self.eyedrop = None;
        }
        log::info!("Eyedropper: {}.", if armed { "armed (right-click to pick)" } else { "disarmed" });
        cx.notify();
    }

    /// Applies a panel change to whatever is live: the text being typed follows its tool's
    /// colour, size and family.
    pub(crate) fn after_panel_edit(&mut self, cx: &mut Context<Self>) {
        if let Some(DrawTool::Text) = self.tool() {
            let s = self.editor.settings(DrawTool::Text).clone();
            self.with_live(cx, |this| this.editor.restyle_text(&s));
        }
        self.prepare_effect(cx);
        cx.notify();
    }

    // ---- Export ------------------------------------------------------------------------------

    fn export_raster(&mut self, area: IRect) -> Raster {
        self.editor.commit_text();
        let clip = self.sel.clip_path();
        export::crop_masked(self.editor.base(), self.editor.document(), area, clip.as_ref())
    }

    /// Takes the overlay off the screen while the result is made and handed over, so that it
    /// appears to close at once. [`Self::return_with`] brings it back if that fails.
    fn step_aside(&mut self, window: &Window, cx: &App) {
        self.exporting = true;
        if let Some(vc) = &self.virtual_cursor {
            vc.release();
        }
        self.show_window(false, window, cx);
    }

    fn return_with(&mut self, notice: String, window: &Window, cx: &mut Context<Self>) {
        self.exporting = false;
        self.notice = Some(notice);
        self.show_window(true, window, cx);
        cx.notify();
    }

    fn show_window(&self, visible: bool, window: &Window, cx: &App) {
        if let Some(raw) = winutil::hwnd(window).map(|h| h.0 as isize) {
            winutil::after_update(cx, move || win::show(win::hwnd(raw), visible));
        }
    }

    pub(crate) fn export(&mut self, kind: ExportKind, window: &mut Window, cx: &mut Context<Self>) {
        log::info!("Export requested: {kind:?}; shape={:?}.", self.sel.active.as_ref().map(|s| s.kind));
        self.notice = None;
        let Some(area) = self.sel.pixel_union(self.editor.width(), self.editor.height()).filter(|_| !self.exporting) else {
            log::warn!("Export: no valid selection to export.");
            return;
        };
        match kind {
            ExportKind::Copy => {
                self.step_aside(window, cx);
                cx.spawn_in(window, async move |this, cx| {
                    // On the turn after the window has gone: a whole desktop takes a moment.
                    let Ok(raster) = this.update(cx, |this, _| this.export_raster(area)) else { return };
                    let result = cx
                        .background_spawn(async move {
                            let bitmap = raster.into_bitmap();
                            let png = export::encode_quickly(&bitmap)?;
                            let bgra = export::to_unpremul_bgra(&bitmap);
                            Some(reshot_platform::clipboard::set_image(&reshot_platform::clipboard::ClipboardImage {
                                width: bitmap.width() as u32,
                                height: bitmap.height() as u32,
                                bgra: &bgra,
                                png: &png,
                            }))
                        })
                        .await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        let holder = match result {
                            Some(Ok(())) => return this.close(window, cx),
                            Some(Err(busy)) => busy.holder,
                            None => None,
                        };
                        log::warn!("Export: copy failed; selection remains open.");
                        let notice = match holder {
                            Some(h) => trf(
                                "Clipboard is held by {app} — copy failed. Ctrl+S saves to a file instead, Esc cancels.",
                                &[("app", &h)],
                            ),
                            None => tr("Clipboard is busy — copy failed. Ctrl+S saves to a file instead, Esc cancels.").into(),
                        };
                        this.return_with(notice, window, cx);
                    });
                })
                .detach();
            }
            ExportKind::Save => {
                let settings = self.settings.clone();
                let raster = self.export_raster(area);
                self.close(window, cx);
                cx.background_spawn(async move {
                    if let Err(e) = crate::export::save(&raster.into_bitmap(), &settings) {
                        log::error!("Export: save failed: {e:#}");
                    }
                })
                .detach();
            }
            ExportKind::Lens => {
                // The overlay is topmost over every monitor and would cover the browser.
                self.step_aside(window, cx);
                cx.spawn_in(window, async move |this, cx| {
                    let Ok(raster) = this.update(cx, |this, _| this.export_raster(area)) else { return };
                    let result = cx
                        .background_spawn(async move {
                            let bitmap = export::fit_within(&raster.into_bitmap(), crate::lens::MAX_SIDE);
                            let png = export::encode(&bitmap, ImageFormat::Png, 100)
                                .ok_or_else(|| anyhow::anyhow!("the image could not be encoded"))?;
                            crate::lens::search(&png)
                        })
                        .await;
                    let _ = this.update_in(cx, |this, window, cx| {
                        let Err(e) = result else { return this.close(window, cx) };
                        log::error!("Export: Google Lens failed: {e:#}");
                        let notice = trf("Google Lens could not be opened: {error}", &[("error", &e.to_string())]);
                        this.return_with(notice, window, cx);
                    });
                })
                .detach();
            }
            ExportKind::SaveAs => {
                let settings = self.settings.clone();
                let raster = self.export_raster(area);
                let parent = winutil::hwnd(window).map(|h| h.0 as isize);
                cx.spawn_in(window, async move |this, cx| {
                    let Some(path) = crate::export::ask_save_path(&settings, parent).await else { return };
                    let quality = settings.format.quality;
                    let saved = cx
                        .background_spawn(async move { crate::export::write(&raster.into_bitmap(), &path, quality) })
                        .await;
                    let _ = this.update_in(cx, |this, window, cx| match saved {
                        Ok(()) => this.close(window, cx),
                        Err(e) => {
                            log::error!("Export: save as failed: {e:#}");
                            this.notice = Some(trf("Save failed: {error}", &[("error", &e.to_string())]));
                            cx.notify();
                        }
                    });
                })
                .detach();
            }
        }
    }

    // ---- Recording -----------------------------------------------------------------------------

    pub(crate) fn request_recording(
        &mut self,
        sources: Option<reshot_recording::AudioSources>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (w, h) = (self.editor.width(), self.editor.height());
        let Some(union) = self.sel.pixel_union(w, h).filter(|u| u.width() >= 2 && u.height() >= 2) else {
            return;
        };
        let mask = self.sel.recording_mask(union);
        let rect = PxRect {
            left: self.origin.0 + union.left,
            top: self.origin.1 + union.top,
            right: self.origin.0 + union.right,
            bottom: self.origin.1 + union.bottom,
        };
        // The recording stream must never see the overlay: excluded from capture and hidden
        // before the recorder opens its stream.
        if let Some(h) = winutil::hwnd(window) {
            win::exclude_from_capture(h, true);
            let raw = h.0 as isize;
            winutil::after_update(cx, move || win::show(win::hwnd(raw), false));
        }
        self.close(window, cx);
        cx.defer(move |cx| crate::recording::start_video_with(cx, rect, mask, sources));
    }

    pub(crate) fn start_audio_defaults(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Left click records everything; narrowing it down is what the right-click picker is for.
        let sources = reshot_recording::AudioSources {
            mic: true,
            mic_device: Some(self.settings.audio.mic_device.clone()),
            system_full: true,
            include_pids: Vec::new(),
        };
        self.start_audio(sources, window, cx);
    }

    pub(crate) fn start_audio(
        &mut self,
        sources: reshot_recording::AudioSources,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close(window, cx);
        cx.defer(move |cx| crate::recording::start_audio(cx, sources));
    }

    // ---- OCR ------------------------------------------------------------------------------------

    pub(crate) fn run_ocr(&mut self, cx: &mut Context<Self>) {
        if self.ocr.busy {
            return;
        }
        if !reshot_ocr::is_available() {
            self.ocr.hint = Some(tr("No OCR language pack installed (Windows Settings ▸ Time & language ▸ Language ▸ add an OCR feature).").into());
            cx.notify();
            return;
        }
        let (w, h) = (self.editor.width(), self.editor.height());
        let Some(region) = self.sel.pixel_union(w, h) else {
            self.ocr.hint = Some(tr("Select an area first, then press the OCR tool.").into());
            cx.notify();
            return;
        };
        self.finish_editing(cx);
        self.panel.close();
        let run = self.ocr.begin();
        let lang = self.ocr.lang.clone();
        // The interface language first, then English, then everything else installed.
        let priority = reshot_core::i18n::ocr_priority();
        let crop = crop_bgra(self.editor.base(), region);
        let (tx, rx) = async_channel::unbounded();
        cx.background_spawn(async move {
            let (w, h) = (region.width() as u32, region.height() as u32);
            reshot_ocr::recognize_staged(&crop, w, h, w as usize * 4, &lang, &priority, |lines, last| {
                let _ = tx.send_blocking((lines, last));
            });
        })
        .detach();
        cx.spawn(async move |this, cx| {
            while let Ok((lines, last)) = rx.recv().await {
                let gone = this
                    .update(cx, |this, cx| {
                        this.ocr.finish(run, lines, region, last);
                        cx.notify();
                    })
                    .is_err();
                if gone || last {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn toggle_ocr_language(&mut self, cx: &mut Context<Self>) {
        self.ocr.cycle_language(&reshot_ocr::available_language_tags());
        if self.ocr.active {
            // A run still reading would answer for the previous language.
            self.ocr.busy = false;
            self.run_ocr(cx);
        } else {
            self.ocr.hint = Some(trf("OCR mode: {mode}", &[("mode", &self.ocr.mode_label())]));
            cx.notify();
        }
    }

    fn copy_ocr(&mut self, cx: &mut Context<Self>) {
        let Some((text, all)) = self.ocr.text_to_copy() else { return };
        let count = text.chars().count().to_string();
        let message = if all {
            trf("Copied all text. Characters: {count}.", &[("count", &count)])
        } else {
            trf("Copied the selection. Characters: {count}.", &[("count", &count)])
        };
        match reshot_platform::clipboard::set_text(&text) {
            Ok(()) => self.ocr.hint = Some(message),
            Err(_) => log::error!("OCR copy failed."),
        }
        cx.notify();
    }

    fn exit_ocr(&mut self, cx: &mut Context<Self>) {
        if self.ocr.active || self.ocr.hint.is_some() {
            self.ocr.reset();
            cx.notify();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportKind {
    Copy,
    Save,
    SaveAs,
    /// Search the result with Google Lens in the browser.
    Lens,
}

fn digit_slot(key: &str) -> Option<u8> {
    match key {
        "0" => Some(10),
        d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() => Some(d.as_bytes()[0] - b'0'),
        _ => None,
    }
}

/// Tight BGRA copy of `r` from the base frame.
fn crop_bgra(base: &reshot_core::skia::Bitmap, r: IRect) -> Vec<u8> {
    let rb = base.row_bytes();
    let src = reshot_core::document::pixels(base);
    let row = r.width() as usize * 4;
    let mut out = Vec::with_capacity(row * r.height() as usize);
    for y in r.top as usize..r.bottom as usize {
        let s = y * rb + r.left as usize * 4;
        out.extend_from_slice(&src[s..s + row]);
    }
    out
}

impl Focusable for Overlay {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}
