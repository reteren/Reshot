use crate::{
    AnyElement, AnyEntity, AnyWeakEntity, App, AvailableSpace, Bounds, ContentMask, Context,
    Element, ElementId, Entity, EntityId, GlobalElementId, InspectorElementId, IntoElement,
    LayoutId, PaintIndex, Painted, Pixels, PrepaintStateIndex, Render, RenderOnce, Size, Style,
    StyleRefinement, TextStyle, WeakEntity,
};
use crate::{Empty, Window};
use anyhow::Result;
use gpui_util::collections::FxHashSet;
use refineable::Refineable;
use std::mem;
use std::{
    any::{TypeId, type_name},
    fmt,
    ops::Range,
};

/// A dynamically-typed view handle that can be downcast to a specific `Entity<V>`.
///
/// This is the type-erased counterpart to [`ViewElement`]: it holds an entity plus
/// a function pointer to its render, and is itself a [`View`], so embedding it as an
/// element goes through the same [`ViewElement`] machinery as any other view.
#[derive(Clone, Debug)]
pub struct AnyView {
    entity: AnyEntity,
    render: fn(&AnyView, &mut Window, &mut App) -> AnyElement,
    view_type_name: &'static str,
}

impl<V: Render> From<Entity<V>> for AnyView {
    fn from(value: Entity<V>) -> Self {
        AnyView {
            entity: value.into_any(),
            render: any_view::render::<V>,
            view_type_name: type_name::<V>(),
        }
    }
}

impl AnyView {
    /// Embed this view as a cached [`ViewElement`] laid out at `style`.
    ///
    /// The rendered subtree is recycled from the previous frame unless
    /// [Context::notify] was called on the backing entity since it was rendered
    /// (or [Window::refresh] is called, which ignores caching).
    pub fn cached(self, style: StyleRefinement) -> ViewElement<AnyView> {
        self.into_element().cached(style)
    }

    /// Like [`Self::cached`], for a view whose height comes from its contents: while it is
    /// reused it keeps the height it had when it was last drawn (NEMORA.md, F33).
    pub fn cached_measured(self, style: StyleRefinement) -> ViewElement<AnyView> {
        self.into_element().cached_measured(style)
    }

    /// Convert this to a weak handle.
    pub fn downgrade(&self) -> AnyWeakView {
        AnyWeakView {
            entity: self.entity.downgrade(),
            render: self.render,
            view_type_name: self.view_type_name,
        }
    }

    /// Convert this to a [Entity] of a specific type.
    /// If this handle does not contain a view of the specified type, returns itself in an `Err` variant.
    pub fn downcast<T: 'static>(self) -> Result<Entity<T>, Self> {
        match self.entity.downcast() {
            Ok(entity) => Ok(entity),
            Err(entity) => Err(Self {
                entity,
                render: self.render,
                view_type_name: self.view_type_name,
            }),
        }
    }

    /// Gets the [TypeId] of the underlying view.
    pub fn entity_type(&self) -> TypeId {
        self.entity.entity_type
    }

    /// The [`EntityId`] of this view.
    pub fn entity_id(&self) -> EntityId {
        self.entity.entity_id()
    }
}

impl PartialEq for AnyView {
    fn eq(&self, other: &Self) -> bool {
        self.entity == other.entity
    }
}

impl Eq for AnyView {}

/// `AnyView` is the type-erased [`View`]: its `render` is a function pointer rather
/// than a concrete type, but it participates in the reactive graph exactly like any
/// other view via [`ViewElement`].
impl View for AnyView {
    fn entity_id(&self) -> Option<EntityId> {
        Some(self.entity.entity_id())
    }

    #[cfg(not(gpui_hot_reload))]
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        (self.render)(&self, window, cx)
    }

    // The stored function pointer was captured from the original binary, so it must be looked up
    // in the jump table to reach the patched render.
    #[cfg(gpui_hot_reload)]
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        subsecond::HotFn::current(self.render).call((&self, window, cx))
    }
}

impl<V: 'static + Render> IntoElement for Entity<V> {
    type Element = ViewElement<Entity<V>>;

    fn into_element(self) -> Self::Element {
        ViewElement::with_type_name(self, type_name::<V>())
    }

    #[inline(never)]
    fn into_any_element(self) -> AnyElement {
        self.into_element().into_any()
    }
}

impl IntoElement for AnyView {
    type Element = ViewElement<AnyView>;

    fn into_element(self) -> Self::Element {
        let view_type_name = self.view_type_name;
        ViewElement::with_type_name(self, view_type_name)
    }
}

/// A weak, dynamically-typed view handle.
pub struct AnyWeakView {
    entity: AnyWeakEntity,
    render: fn(&AnyView, &mut Window, &mut App) -> AnyElement,
    view_type_name: &'static str,
}

impl AnyWeakView {
    /// Upgrade to a strong `AnyView` handle, if the view is still alive.
    pub fn upgrade(&self) -> Option<AnyView> {
        let entity = self.entity.upgrade()?;
        Some(AnyView {
            entity,
            render: self.render,
            view_type_name: self.view_type_name,
        })
    }
}

impl<V: 'static + Render> From<WeakEntity<V>> for AnyWeakView {
    fn from(view: WeakEntity<V>) -> Self {
        AnyWeakView {
            entity: view.into(),
            render: any_view::render::<V>,
            view_type_name: type_name::<V>(),
        }
    }
}

impl PartialEq for AnyWeakView {
    fn eq(&self, other: &Self) -> bool {
        self.entity == other.entity
    }
}

impl std::fmt::Debug for AnyWeakView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnyWeakView")
            .field("entity_id", &self.entity.entity_id)
            .finish_non_exhaustive()
    }
}

mod any_view {
    use crate::{AnyElement, AnyView, App, IntoElement, Render, Window};

    pub(crate) fn render<V: 'static + Render>(
        view: &AnyView,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyElement {
        let view = view.clone().downcast::<V>().unwrap();
        // Record the view's Render type name so the accessibility debug dump can
        // attribute nodes to the view that produced them.
        #[cfg(debug_assertions)]
        window
            .a11y
            .view_type_names
            .insert(view.entity_id(), std::any::type_name::<V>());
        view.update(cx, |view, cx| view.render(window, cx).into_any_element())
    }
}

/// A renderable that participates in GPUI's reactive graph — the unifying model
/// behind [`Render`] and [`RenderOnce`].
///
/// When `entity_id()` returns `Some`, that id becomes the view's identity: it gets
/// a unique element-id space (so internal `use_state` / `.id(..)` never collide
/// across siblings) and `cx.notify()` on that entity re-renders only this view's
/// subtree. `None` behaves like a stateless component.
///
/// You rarely implement `View` directly. `Entity<T: Render>` and any `T: RenderOnce`
/// get a blanket impl below; implement it by hand only when a component needs both
/// parent-supplied props *and* a backing entity for identity.
pub trait View: 'static + Sized {
    /// This view's identity, if it has one. A view typically holds the backing
    /// entity as a field and returns its [`EntityId`] here.
    ///
    /// The id becomes this view's [`ElementId`], so two views keyed on the same
    /// entity must not be rendered at the same position in the element tree
    /// (e.g. as siblings under the same parent): their internal element state
    /// (`use_state`, scroll offsets, etc.) would silently collide. Nesting is
    /// fine — the id is scoped by the parent path.
    fn entity_id(&self) -> Option<EntityId>;

    /// Render this view into an element tree, consuming `self`.
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement;
}

/// A stateless component (`RenderOnce`) is a `View` with no identity.
impl<T: RenderOnce> View for T {
    fn entity_id(&self) -> Option<EntityId> {
        None
    }

    #[inline]
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        RenderOnce::render(self, window, cx)
    }
}

/// An entity that renders itself (`Render`) is a `View` keyed on its own id.
impl<T: Render> View for Entity<T> {
    fn entity_id(&self) -> Option<EntityId> {
        Some(Entity::entity_id(self))
    }

    #[inline]
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.update(cx, |this, cx| {
            Render::render(this, window, cx).into_any_element()
        })
    }
}

impl<T: Render> Entity<T> {
    /// Embed this entity as a cached [`ViewElement`] laid out at `style`.
    ///
    /// The rendered subtree is reused until the entity is notified (or the
    /// cached bounds / text style change). Caching requires a definite size:
    /// a cached view is laid out from `style` and is *not* measured from its
    /// contents. Use [`ViewElement::new`] (or `.child(entity)`) for the
    /// uncached case.
    #[track_caller]
    pub fn cached(self, style: StyleRefinement) -> ViewElement<Entity<T>> {
        ViewElement::with_type_name(self, type_name::<T>()).cached(style)
    }

    /// Like [`Self::cached`], for a view whose height comes from its contents: while it is
    /// reused it keeps the height it had when it was last drawn, and `style` gives the rest of
    /// its place, as the view's own outermost element would (NEMORA.md, F33).
    #[track_caller]
    pub fn cached_measured(self, style: StyleRefinement) -> ViewElement<Entity<T>> {
        ViewElement::with_type_name(self, type_name::<T>()).cached_measured(style)
    }
}

/// The element type for [`View`] implementations. Wraps a `View` and hooks it
/// into layout, prepaint, and paint. Constructed via [`ViewElement::new`].
#[doc(hidden)]
pub struct ViewElement<V: View> {
    view: Option<V>,
    entity_id: Option<EntityId>,
    cached_style: Option<StyleRefinement>,
    /// The height comes from the contents (F33).
    measures: bool,
    #[cfg(feature = "profiler")]
    view_type_name: &'static str,
    #[cfg(debug_assertions)]
    source: &'static core::panic::Location<'static>,
}

impl<V: View> ViewElement<V> {
    /// Wrap a [`View`] as an element.
    #[track_caller]
    pub fn new(view: V) -> Self {
        Self::with_type_name(view, type_name::<V>())
    }

    /// Wraps a view whose draw time profiling attributes to `view_type_name`,
    /// such as an entity's type rather than [`Entity`]'s.
    #[track_caller]
    #[cfg_attr(not(feature = "profiler"), expect(unused_variables))]
    pub(crate) fn with_type_name(view: V, view_type_name: &'static str) -> Self {
        let entity_id = view.entity_id();
        ViewElement {
            entity_id,
            cached_style: None,
            measures: false,
            #[cfg(feature = "profiler")]
            view_type_name,
            view: Some(view),
            #[cfg(debug_assertions)]
            source: core::panic::Location::caller(),
        }
    }

    /// Enable caching of this view's rendered subtree, laid out at `style`.
    /// The composer supplies the layout style because caching skips rendering
    /// the contents to measure them.
    ///
    /// Crate-private on purpose: caching is only sound for entity-backed views,
    /// where [`Context::notify`] is the contract that busts the cache. A stateless
    /// view has no such contract, so a frozen subtree could never be invalidated.
    /// Reach this through [`Entity::cached`] or [`AnyView::cached`], which are
    /// entity-backed by construction.
    pub(crate) fn cached(mut self, style: StyleRefinement) -> Self {
        self.cached_style = Some(style);
        self
    }

    /// Caching for a view whose height comes from its contents (F33).
    pub(crate) fn cached_measured(mut self, style: StyleRefinement) -> Self {
        self.cached_style = Some(style);
        self.measures = true;
        self
    }
}

struct ViewElementState {
    prepaint_range: Range<PrepaintStateIndex>,
    paint_range: Range<PaintIndex>,
    cache_key: ViewElementCacheKey,
    /// The entities the view accessed while it was last drawn, in any phase,
    /// restored when its prepaint is reused so the window stays subscribed.
    /// A notification of any of them draws the view anew (F33).
    accessed_entities: FxHashSet<EntityId>,
    /// What elements painted in the view kept of themselves for a picture: moved along when
    /// the view's paint is reused (F33).
    kept: Vec<Painted>,
}

/// The height a view measured from its contents had when it was last drawn (F33).
struct ViewHeight(Option<Pixels>);

/// What laying out a view gives its prepaint.
#[derive(Default)]
#[doc(hidden)]
pub struct ViewLayout {
    /// The view, drawn now.
    element: Option<AnyElement>,
    /// For a cached view drawn while it was laid out (F33): what it accessed then.
    accessed: Option<FxHashSet<EntityId>>,
    /// For a view measured from its contents (F33): its node, whose size before the edges are
    /// snapped is the height it keeps.
    measured: Option<LayoutId>,
}

struct ViewElementCacheKey {
    bounds: Bounds<Pixels>,
    content_mask: ContentMask<Pixels>,
    text_style: TextStyle,
    opacity: f32,
}

#[cfg(not(gpui_hot_reload))]
#[inline]
fn render_view<V: View>(view: V, window: &mut Window, cx: &mut App) -> AnyElement {
    view.render(window, cx).into_any_element()
}

/// Every view and component render passes through this hot-patchable boundary, so the
/// patched code for that render and everything it calls runs on the next frame.
#[cfg(gpui_hot_reload)]
fn render_view<V: View>(view: V, window: &mut Window, cx: &mut App) -> AnyElement {
    #[inline(never)]
    fn render_view_impl<V: View>(view: V, window: &mut Window, cx: &mut App) -> AnyElement {
        view.render(window, cx).into_any_element()
    }

    subsecond::HotFn::current(render_view_impl::<V>).call((view, window, cx))
}

impl<V: View> Element for ViewElement<V> {
    type RequestLayoutState = ViewLayout;
    type PrepaintState = Option<AnyElement>;

    fn id(&self) -> Option<ElementId> {
        self.entity_id.map(ElementId::View)
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        #[cfg(debug_assertions)]
        return Some(self.source);

        #[cfg(not(debug_assertions))]
        return None;
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        if let Some(entity_id) = self.entity_id {
            // Stateful path: create a reactive boundary.
            #[cfg(feature = "profiler")]
            let start = window.window_profiler.begin_view();
            let view = &mut self.view;
            let layout = request_layout_view(
                entity_id,
                id,
                self.cached_style.as_ref(),
                self.measures,
                window,
                cx,
                &mut |window, cx| render_view(view.take().unwrap(), window, cx),
            );
            #[cfg(feature = "profiler")]
            window.window_profiler.end_view(
                start,
                self.view_type_name,
                crate::profiler::ViewPhase::RequestLayout,
            );
            layout
        } else {
            // Stateless path: isolate subtree via type name (no entity identity).
            let (layout_id, element) =
                request_layout_component(type_name::<V>(), window, cx, &mut |window, cx| {
                    render_view(self.view.take().unwrap(), window, cx)
                });
            (
                layout_id,
                ViewLayout {
                    element,
                    accessed: None,
                    measured: None,
                },
            )
        }
    }

    fn prepaint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        element: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement> {
        if let Some(entity_id) = self.entity_id {
            // Stateful path.
            #[cfg(feature = "profiler")]
            let start = window.window_profiler.begin_view();
            let prepainted = prepaint_view(
                entity_id,
                global_id,
                bounds,
                element,
                window,
                cx,
                &mut |window, cx| render_view(self.view.take().unwrap(), window, cx),
            );
            #[cfg(feature = "profiler")]
            window.window_profiler.end_view(
                start,
                self.view_type_name,
                crate::profiler::ViewPhase::Prepaint,
            );
            prepainted
        } else {
            // Stateless path: just prepaint the element.
            prepaint_component(type_name::<V>(), &mut element.element, window, cx)
        }
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        element: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(entity_id) = self.entity_id {
            // Stateful path.
            #[cfg(feature = "profiler")]
            let start = window.window_profiler.begin_view();
            paint_view(
                entity_id,
                self.cached_style.is_some(),
                global_id,
                element,
                window,
                cx,
            );
            #[cfg(feature = "profiler")]
            window.window_profiler.end_view(
                start,
                self.view_type_name,
                crate::profiler::ViewPhase::Paint,
            );
        } else {
            // Stateless path: just paint the element.
            paint_component(std::any::type_name::<V>(), element, window, cx);
        }
    }
}

/// A view that renders nothing
pub struct EmptyView;

impl Render for EmptyView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

#[inline(never)]
fn request_layout_view(
    entity_id: EntityId,
    global_id: Option<&GlobalElementId>,
    cached_style: Option<&StyleRefinement>,
    measures: bool,
    window: &mut Window,
    cx: &mut App,
    render: &mut dyn FnMut(&mut Window, &mut App) -> AnyElement,
) -> (LayoutId, ViewLayout) {
    window.with_rendered_view(entity_id, |window| {
        let caching_disabled = window.is_inspector_picking(cx);
        match cached_style {
            Some(style) if !caching_disabled => {
                let mut root_style = Style::default();
                root_style.refine(style);
                if measures {
                    // Reused, it stands at the height it had; drawn anew, its contents say.
                    let is_current =
                        !window.refreshing && !window.dirty_views.contains(&entity_id);
                    let height = global_id
                        .and_then(|global_id| last_height(global_id, window))
                        .filter(|_| is_current);
                    let Some(height) = height else {
                        let ((element, layout_id), accessed) =
                            cx.detect_accessed_entities(|cx| {
                                let mut element = render(window, cx);
                                let layout_id = element.request_layout(window, cx);
                                (element, layout_id)
                            });
                        return (
                            layout_id,
                            ViewLayout {
                                element: Some(element),
                                accessed: Some(accessed),
                                measured: Some(layout_id),
                            },
                        );
                    };
                    root_style.size.height = height.into();
                    root_style.min_size.height = height.into();
                    root_style.flex_shrink = 0.0;
                }
                let layout_id = window.request_layout(root_style, None, cx);
                let measured = measures.then_some(layout_id);
                (
                    layout_id,
                    ViewLayout {
                        measured,
                        ..ViewLayout::default()
                    },
                )
            }
            _ => {
                let mut element = render(window, cx);
                let layout_id = element.request_layout(window, cx);
                (
                    layout_id,
                    ViewLayout {
                        element: Some(element),
                        accessed: None,
                        measured: None,
                    },
                )
            }
        }
    })
}

/// The height a view measured from its contents had when it was last drawn (F33).
fn last_height(global_id: &GlobalElementId, window: &mut Window) -> Option<Pixels> {
    window.with_element_state::<ViewHeight, _>(global_id, |height, _| {
        let height = height.and_then(|height| height.0);
        (height, ViewHeight(height))
    })
}

fn keep_height(global_id: &GlobalElementId, height: Option<Pixels>, window: &mut Window) {
    window.with_element_state::<ViewHeight, _>(global_id, |_, _| ((), ViewHeight(height)));
}

#[inline(never)]
fn request_layout_component(
    name: &'static str,
    window: &mut Window,
    cx: &mut App,
    render: &mut dyn FnMut(&mut Window, &mut App) -> AnyElement,
) -> (LayoutId, Option<AnyElement>) {
    window.with_id(ElementId::from(name), |window| {
        let mut element = render(window, cx);
        let layout_id = element.request_layout(window, cx);
        (layout_id, Some(element))
    })
}

#[inline(never)]
fn prepaint_view(
    entity_id: EntityId,
    global_id: Option<&GlobalElementId>,
    bounds: Bounds<Pixels>,
    layout: &mut ViewLayout,
    window: &mut Window,
    cx: &mut App,
    render: &mut dyn FnMut(&mut Window, &mut App) -> AnyElement,
) -> Option<AnyElement> {
    // The height a measured view stands at, before the edges are snapped: what follows it is
    // laid out from that, so a height kept snapped would move it by part of a pixel (F33).
    let measured = layout
        .measured
        .map(|layout_id| window.unsnapped_layout_size(layout_id).height);
    window.set_view_id(entity_id);
    window.with_rendered_view(entity_id, |window| {
        if let Some(mut element) = layout.element.take() {
            let Some(rendered) = layout.accessed.take() else {
                element.prepaint(window, cx);
                return Some(element);
            };
            // A cached view measured from its contents, drawn anew while it was laid out: what
            // it drew is kept for the frames that reuse it.
            let content_mask = window.content_mask();
            let text_style = window.text_style();
            let opacity = window.element_opacity();
            let global_id = global_id.unwrap();
            keep_height(global_id, measured, window);
            return window.with_element_state::<ViewElementState, _>(global_id, |_, window| {
                let prepaint_start = window.prepaint_index();
                let (_, mut accessed_entities) =
                    cx.detect_accessed_entities(|cx| element.prepaint(window, cx));
                let prepaint_end = window.prepaint_index();
                accessed_entities.extend(rendered);
                (
                    Some(element),
                    ViewElementState {
                        accessed_entities,
                        prepaint_range: prepaint_start..prepaint_end,
                        paint_range: PaintIndex::default()..PaintIndex::default(),
                        cache_key: ViewElementCacheKey {
                            bounds,
                            content_mask,
                            text_style,
                            opacity,
                        },
                        kept: Vec::new(),
                    },
                )
            });
        }

        window.with_element_state::<ViewElementState, _>(
            global_id.unwrap(),
            |element_state, window| {
                let content_mask = window.content_mask();
                let text_style = window.text_style();
                let opacity = window.element_opacity();

                // Opacity is compared by bits so that a NaN opacity still matches itself
                // and the view keeps using its cache.
                if let Some(mut element_state) = element_state
                    && element_state.cache_key.bounds == bounds
                    && element_state.cache_key.content_mask == content_mask
                    && element_state.cache_key.text_style == text_style
                    && element_state.cache_key.opacity.to_bits() == opacity.to_bits()
                    && !window.dirty_views.contains(&entity_id)
                    && !window.refreshing
                {
                    let prepaint_start = window.prepaint_index();
                    window.reuse_prepaint(element_state.prepaint_range.clone());
                    cx.entities
                        .extend_accessed(element_state.accessed_entities.iter().copied());
                    let prepaint_end = window.prepaint_index();
                    element_state.prepaint_range = prepaint_start..prepaint_end;

                    return (None, element_state);
                }

                let refreshing = mem::replace(&mut window.refreshing, true);
                let prepaint_start = window.prepaint_index();
                let ((element, size), accessed_entities) = cx.detect_accessed_entities(|cx| {
                    let mut element = render(window, cx);
                    let size = element.layout_as_root(
                        Size::<AvailableSpace>::from(bounds.size),
                        window,
                        cx,
                    );
                    element.prepaint_at(bounds.origin, window, cx);
                    (element, size)
                });

                let prepaint_end = window.prepaint_index();
                window.refreshing = refreshing;
                // Its contents no longer fit the height it was laid out at: the next frame lays it
                // out by them (F33).
                if measured.is_some_and(|height| height != size.height) {
                    window.request_animation_frame();
                }

                (
                    Some(element),
                    ViewElementState {
                        accessed_entities,
                        prepaint_range: prepaint_start..prepaint_end,
                        paint_range: PaintIndex::default()..PaintIndex::default(),
                        cache_key: ViewElementCacheKey {
                            bounds,
                            content_mask,
                            text_style,
                            opacity,
                        },
                        kept: Vec::new(),
                    },
                )
            },
        )
    })
}

#[inline(never)]
fn prepaint_component(
    name: &'static str,
    element: &mut Option<AnyElement>,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    window.with_id(ElementId::from(name), |window| {
        element.as_mut().unwrap().prepaint(window, cx);
    });
    Some(element.take().unwrap())
}

#[inline(never)]
fn paint_view(
    entity_id: EntityId,
    cached: bool,
    global_id: Option<&GlobalElementId>,
    element: &mut Option<AnyElement>,
    window: &mut Window,
    cx: &mut App,
) {
    window.with_rendered_view(entity_id, |window| {
        let caching_disabled = window.is_inspector_picking(cx);
        if cached && !caching_disabled {
            window.with_element_state::<ViewElementState, _>(
                global_id.unwrap(),
                |element_state, window| {
                    let mut element_state = element_state.unwrap();

                    let paint_start = window.paint_index();
                    let opacity = window.element_opacity();
                    let kept_start = window.kept_count();

                    // Prepaint can only predict the opacity paint applies: an ancestor's
                    // hover or drag-over style depends on this frame's hit test, which
                    // isn't known until prepaint finishes. The key records what was
                    // actually painted, and output replayed under a different opacity is
                    // redrawn on the next frame.
                    if let Some(element) = element {
                        let refreshing = mem::replace(&mut window.refreshing, true);
                        let ((), accessed_entities) =
                            cx.detect_accessed_entities(|cx| element.paint(window, cx));
                        element_state.accessed_entities.extend(accessed_entities);
                        window.refreshing = refreshing;
                        element_state.cache_key.opacity = opacity;
                        element_state.kept = window.kept_since(kept_start);
                    } else {
                        window.reuse_paint(element_state.paint_range.clone());
                        window.replay_kept(
                            &element_state.kept,
                            &element_state.paint_range.start,
                            &paint_start,
                        );
                        if element_state.cache_key.opacity.to_bits() != opacity.to_bits() {
                            window.request_animation_frame();
                        }
                    }
                    window.note_readers(entity_id, &element_state.accessed_entities);

                    let paint_end = window.paint_index();
                    element_state.paint_range = paint_start..paint_end;
                    // What is painted in a group is not in the window's own scene, where the next
                    // frame would look for it (NEMORA.md, F23).
                    if window.is_painting_group() {
                        element_state.cache_key.bounds.size.width = crate::px(-1.0);
                    }

                    ((), element_state)
                },
            )
        } else {
            element.as_mut().unwrap().paint(window, cx);
        }
    });
}

#[inline(never)]
fn paint_component(
    name: &'static str,
    element: &mut Option<AnyElement>,
    window: &mut Window,
    cx: &mut App,
) {
    window.with_id(ElementId::Name(name.into()), |window| {
        element.as_mut().unwrap().paint(window, cx);
    });
}

/// Cached views that stay current (NEMORA.md, F33).
#[cfg(test)]
mod cached_tests {
    use crate::{
        AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, Painted,
        ParentElement as _, Pixels,
        Render, StyleRefinement, Styled as _, TestAppContext, Window, WindowHandle, div, group,
        px,
    };

    struct Count(usize);

    struct Shown {
        count: Entity<Count>,
        renders: usize,
        height: Pixels,
        painted: Painted,
    }

    impl Render for Shown {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            let count = self.count.read(cx).0;
            div()
                .w_full()
                .h(self.height)
                .child(group(div().size(px(10. + count as f32))).keep(&self.painted))
        }
    }

    struct Root {
        shown: Entity<Shown>,
        measured: bool,
        width: Pixels,
        above: Pixels,
    }

    impl Render for Root {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let shown = if self.measured {
                self.shown
                    .clone()
                    .cached_measured(StyleRefinement::default().w_full())
                    .into_any_element()
            } else {
                self.shown
                    .clone()
                    .cached(StyleRefinement::default().w_full().h(px(50.)))
                    .into_any_element()
            };
            div()
                .w(self.width)
                .flex()
                .flex_col()
                .child(div().h(self.above).w_full())
                .child(shown)
                .child(
                    div()
                        .debug_selector(|| "below".into())
                        .h(px(10.))
                        .w_full()
                        .pt(px(0.3))
                        .child(div().debug_selector(|| "inside".into()).h(px(2.)).w_full()),
                )
        }
    }

    fn open(measured: bool, cx: &mut TestAppContext) -> (WindowHandle<Root>, Entity<Shown>, Entity<Count>) {
        open_at(measured, px(0.), px(50.), cx)
    }

    /// The view `height` high under something `above` high.
    fn open_at(
        measured: bool,
        above: Pixels,
        height: Pixels,
        cx: &mut TestAppContext,
    ) -> (WindowHandle<Root>, Entity<Shown>, Entity<Count>) {
        let count = cx.new(|_| Count(0));
        let shown = cx.new(|_| Shown {
            count: count.clone(),
            renders: 0,
            height,
            painted: Painted::default(),
        });
        let window = cx.add_window(|_, _| Root {
            shown: shown.clone(),
            measured,
            width: px(200.),
            above,
        });
        draw(window, cx);
        (window, shown, count)
    }

    /// Draws until no frame is asked for; where the element under the view stands.
    fn draw(window: WindowHandle<Root>, cx: &mut TestAppContext) -> Pixels {
        for _ in 0..4 {
            let (below, asked) = cx
                .update_window(window.into(), |_, window, cx| {
                    window.draw(cx).clear(cx);
                    let below = window.rendered_frame.debug_bounds["below"].origin.y;
                    (below, window.simulate_next_frame(cx))
                })
                .unwrap();
            if asked == 0 {
                return below;
            }
        }
        panic!("the window kept asking for frames");
    }

    /// Draws one frame, everything anew if `refresh`; where what stands inside the element under
    /// the view was drawn.
    fn draw_once(window: WindowHandle<Root>, refresh: bool, cx: &mut TestAppContext) -> Pixels {
        cx.update_window(window.into(), |_, window, cx| {
            if refresh {
                window.refresh();
            }
            window.draw(cx).clear(cx);
            window.rendered_frame.debug_bounds["inside"].origin.y
        })
        .unwrap()
    }

    fn renders(shown: &Entity<Shown>, cx: &mut TestAppContext) -> usize {
        cx.update(|cx| shown.read(cx).renders)
    }

    #[gpui::test]
    fn a_cached_view_is_drawn_anew_when_what_it_read_changes(cx: &mut TestAppContext) {
        let (window, shown, count) = open(false, cx);
        assert_eq!(renders(&shown, cx), 1);
        window.update(cx, |_, _, cx| cx.notify()).unwrap();
        draw(window, cx);
        assert_eq!(renders(&shown, cx), 1, "reused while nothing it read changed");
        count.update(cx, |count, cx| {
            count.0 = 1;
            cx.notify();
        });
        draw(window, cx);
        assert_eq!(renders(&shown, cx), 2, "drawn anew once what it read was notified");
    }

    #[gpui::test]
    fn a_view_measured_from_its_contents_keeps_its_height_while_reused(cx: &mut TestAppContext) {
        let (window, shown, _) = open(true, cx);
        assert_eq!(draw(window, cx), px(50.));
        window.update(cx, |_, _, cx| cx.notify()).unwrap();
        assert_eq!(draw(window, cx), px(50.));
        assert_eq!(renders(&shown, cx), 1, "reused at the height it had");
        shown.update(cx, |shown, cx| {
            shown.height = px(80.);
            cx.notify();
        });
        assert_eq!(draw(window, cx), px(80.), "laid out by its contents when drawn anew");
        assert_eq!(renders(&shown, cx), 2);
    }

    #[gpui::test]
    fn what_follows_a_reused_view_between_pixels_stands_where_it_stood(cx: &mut TestAppContext) {
        // Laid out in fractions of a pixel, as Nemora is: the view ends between two device pixels,
        // and what follows it is laid out from where it ends before the edges are snapped.
        let _fractional = crate::taffy::FractionalLayoutInTest::on();
        let (window, shown, _) = open_at(true, px(7.1), px(50.3), cx);
        let renders_before = renders(&shown, cx);
        let fresh = draw_once(window, true, cx);
        assert_eq!(renders(&shown, cx), renders_before + 1, "laid out by its contents");
        assert_eq!(draw_once(window, false, cx), fresh);
        assert_eq!(renders(&shown, cx), renders_before + 1, "reused");
    }

    #[gpui::test]
    fn a_measured_view_between_pixels_drawn_anew_at_its_height_asks_for_no_frame(
        cx: &mut TestAppContext,
    ) {
        let _fractional = crate::taffy::FractionalLayoutInTest::on();
        let (window, shown, _) = open_at(true, px(7.1), px(50.3), cx);
        let renders_before = renders(&shown, cx);
        // Another width: the view is drawn anew where it stands, and its contents are as high.
        window
            .update(cx, |root, _, cx| {
                root.width = px(120.);
                cx.notify();
            })
            .unwrap();
        draw(window, cx);
        assert_eq!(renders(&shown, cx), renders_before + 1);
    }

    #[gpui::test]
    fn a_measured_view_given_another_width_is_laid_out_again(cx: &mut TestAppContext) {
        let (window, shown, _) = open(true, cx);
        shown.update(cx, |shown, _| shown.height = px(30.));
        window
            .update(cx, |root, _, cx| {
                root.width = px(120.);
                cx.notify();
            })
            .unwrap();
        // Drawn anew at the new width, the view finds its contents 30 high and lays out by them.
        assert_eq!(draw(window, cx), px(30.));
    }

    #[gpui::test]
    fn what_a_reused_view_kept_of_itself_is_of_the_last_frame(cx: &mut TestAppContext) {
        let (window, shown, _) = open(false, cx);
        for _ in 0..2 {
            window.update(cx, |_, _, cx| cx.notify()).unwrap();
            draw(window, cx);
        }
        assert_eq!(renders(&shown, cx), 1);
        let painted = cx.update(|cx| shown.read(cx).painted.clone());
        let picture = cx
            .update_window(window.into(), |_, window, _| window.picture_of(&painted))
            .unwrap();
        let picture = picture.expect("the picture of the frame before");
        assert_eq!(picture.bounds().size.width, px(10.));
    }
}
