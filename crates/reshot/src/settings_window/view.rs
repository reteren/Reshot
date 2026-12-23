//! The dialog's layout, rule for rule the 1.2.4 webview's `index.html` + `styles.css`: the same
//! boxes, paddings and line boxes, so the window measures as it did. The one thing gpui
//! cannot do is `text-align: justify`; paragraphs are left-aligned.

use reshot_core::i18n::tr;
use super::vgui::{self, LINE, PARA, button, checkbox, hint, kbd, para, raised, sunken, text};
use super::{Field, PALETTE, Popover, Select, SettingsWindow, Slider, Tab, Toggle};
use crate::theme;
use gpui_kit::prelude::FluentBuilder;
use gpui_kit::{
    AnyElement, Context, Div, Focusable, FontWeight, InteractiveElement, IntoElement,
    KeyDownEvent, MouseButton, ParentElement, Render, SharedString, Stateful,
    StatefulInteractiveElement, Styled, Window, canvas, deferred, div, px,
    relative, rgb, rgba, svg,
};

/// `.column`: a flex column, children 16 px apart, sharing the panel width equally.
fn column() -> Div {
    div().flex_1().min_w_0().flex().flex_col().gap(px(16.))
}

/// `.inputGroup`: a label that takes the spare width, then its control.
fn input_group(label: &'static str) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(8.))
        .child(para(label).flex_grow_1())
}

fn separator() -> Div {
    theme::separator()
}

/// Height of the title strip: the dialog's padding, the title's line and the gap to the tabs.
const TITLE_STRIP: f32 = 16. + 16. + 12.;

fn colour(s: &str) -> Option<gpui_kit::Rgba> {
    let hex = s.strip_prefix('#').filter(|h| h.len() == 6)?;
    u32::from_str_radix(hex, 16).ok().map(rgb)
}

/// Clicks inside a popover or on what opens it must not reach the dialog, which closes
/// popovers on any other click.
fn keep_popover<E: InteractiveElement>(el: E) -> E {
    el.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

impl SettingsWindow {
    fn check(&self, key: Toggle, label: &'static str, enabled: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        checkbox(format!("check-{}", key as usize), self.checked(key), label, enabled).on_click(
            cx.listener(move |this, _, _, cx| {
                if enabled {
                    this.toggle(key);
                    cx.notify();
                }
            }),
        )
    }

    /// `.textInput` / `.numberInput`: a 24 px sunken field. The caret is drawn between two
    /// runs of text so it takes no width, as a real caret does.
    fn field(&self, key: Field, cx: &mut Context<Self>) -> Stateful<Div> {
        let active = self.field == Some(key);
        let value = self.text(key).to_string();
        let hotkey = matches!(key, Field::Hotkey | Field::AudioHotkey);
        let content: AnyElement = if value.is_empty() && key == Field::AudioHotkey && !active {
            text(12., LINE).text_color(vgui::placeholder()).child(tr("Not set")).into_any_element()
        } else if active && (self.select_all || hotkey) && !value.is_empty() {
            // A hotkey field being listened to shows its binding selected: the next
            // combination replaces it.
            text(12., LINE).bg(theme::accent()).child(value).into_any_element()
        } else if active {
            let caret = self.caret.min(value.len());
            let caret = if value.is_char_boundary(caret) { caret } else { value.len() };
            div()
                .flex()
                .child(text(12., LINE).child(value[..caret].to_string()))
                .child(
                    div().w(px(0.)).h(px(LINE)).relative().child(
                        div().absolute().left_0().top(px(0.5)).w(px(1.)).h(px(14.)).bg(theme::text()),
                    ),
                )
                .child(text(12., LINE).child(value[caret..].to_string()))
                .into_any_element()
        } else {
            text(12., LINE).child(value).into_any_element()
        };
        let id: SharedString = format!("field-{}", key as usize).into();
        let el = div()
            .h(px(24.))
            .min_w_0()
            .px(px(5.))
            .flex()
            .items_center()
            .overflow_hidden()
            .whitespace_nowrap()
            .bg(theme::input_bg())
            .child(content);
        sunken(el, &id, theme::input_dark(), theme::input_light())
            .id(gpui_kit::ElementId::Name(id))
            .cursor_text()
            .on_click(cx.listener(move |this, _, window, cx| {
                this.set_field(Some(key), cx);
                this.popover = None;
                this.select_all = false;
                this.caret = this.text(key).len();
                window.focus(&this.focus, cx);
                cx.notify();
            }))
    }

    /// `.slider`: an inset 6 px track with a raised 10×18 thumb, the native range input's
    /// geometry (the thumb travels the track's inside less its own width).
    fn slider_row(&self, key: Slider, name: &'static str, cx: &mut Context<Self>) -> Div {
        let v = self.slider_value(key);
        let (min, max) = Self::slider_range(key);
        let f = (v - min) as f32 / (max - min) as f32;
        let display = match key {
            // The value column fits "100%"; the unit sits in the row's name instead.
            Slider::Quality | Slider::Bitrate => v.to_string(),
            _ => format!("{v}%"),
        };
        let thumb_id: SharedString = format!("thumb-{}", key as usize).into();
        let thumb = div().absolute().top(px(-3.)).left(relative(f)).ml(px(1. - 12. * f)).w(px(10.)).h(px(18.)).bg(theme::btn_bg());
        let thumb = if self.slider == Some(key) { vgui::pressed(thumb, &thumb_id) } else { raised(thumb, &thumb_id, false) };
        let track = div()
            .id(("slider", key as usize))
            .flex_grow_1()
            .flex_basis(px(129.))
            .min_w_0()
            .h(px(12.))
            .relative()
            .cursor_pointer()
            .child(
                canvas(
                    {
                        let cell = self.slider_bounds[key as usize].clone();
                        move |bounds, _, _| cell.set(bounds)
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(sunken(
                div().absolute().left_0().right_0().top(px(3.)).h(px(6.)).bg(theme::input_bg()),
                &format!("track-{}", key as usize).into(),
                theme::input_dark(),
                theme::input_light(),
            ))
            .child(thumb)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &gpui_kit::MouseDownEvent, _, cx| {
                    this.slider = Some(key);
                    this.slider_from_point(key, e.position);
                    cx.notify();
                }),
            )
            .on_scroll(cx.listener(move |this, e: &gpui_kit::ScrollEvent, window, cx| {
                let dy = f32::from(e.delta.pixel_delta(window.line_height()).y);
                if dy != 0.0 {
                    this.set_slider(key, this.slider_value(key) + dy.signum() as i32 * SettingsWindow::slider_step(key));
                    cx.notify();
                }
            }));
        input_group(name).child(track).child(
            text(12., PARA).w(px(34.)).flex_none().text_right().child(display),
        )
    }

    /// Hex field, the colour well, and the 16-swatch palette the well opens.
    fn color_row(&self, key: Field, cx: &mut Context<Self>) -> Div {
        let value = self.text(key).to_string();
        let open = self.popover == Some(Popover::Palette(key));
        let well_id: SharedString = format!("well-{}", key as usize).into();
        let well = sunken(
            div().size(px(24.)).flex_none().when_some(colour(&value), |d, c| d.bg(c)),
            &well_id,
            theme::input_dark(),
            theme::input_light(),
        )
        .id(gpui_kit::ElementId::Name(well_id))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, _, cx| {
            this.popover = if this.popover == Some(Popover::Palette(key)) { None } else { Some(Popover::Palette(key)) };
            this.set_field(None, cx);
            cx.notify();
        }));
        let mut row = input_group(tr("Colour"))
            .relative()
            .child(self.field(key, cx).w(px(66.)).flex_none())
            .child(keep_popover(well));
        if open {
            let mut grid = div().w(px(175.)).p(px(5.)).flex().flex_wrap().gap(px(3.)).bg(theme::input_bg());
            for (i, hex) in PALETTE.iter().copied().enumerate() {
                let id: SharedString = format!("swatch-{}-{i}", key as usize).into();
                let selected = value.eq_ignore_ascii_case(hex);
                let ring = div()
                    .absolute()
                    .top(px(-2.))
                    .left(px(-2.))
                    .right(px(-2.))
                    .bottom(px(-2.))
                    .border_1()
                    .border_color(if selected { theme::text() } else { rgba(0) })
                    .when(!selected, |d| d.group_hover(id.clone(), |s| s.border_color(theme::accent())));
                let swatch = sunken(
                    div().w(px(18.)).h(px(16.)).bg(colour(hex).unwrap_or(rgb(0))).child(ring),
                    &id,
                    theme::input_dark(),
                    theme::input_light(),
                )
                .id(gpui_kit::ElementId::Name(id.clone()))
                .group(id)
                .cursor_pointer()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.set_text(key, hex.into());
                    this.popover = None;
                    cx.notify();
                }));
                grid = grid.child(swatch);
            }
            let palette = sunken(grid, &format!("palette-{}", key as usize).into(), theme::input_dark(), theme::input_light())
                .absolute()
                .top(px(28.))
                .right_0()
                .id(("palette", key as usize));
            row = row.child(deferred(keep_popover(palette)).with_priority(1));
        }
        row
    }

    /// `.select`: a raised value box with a solid triangle, opening an inset list whose
    /// current and hovered rows take the accent.
    fn select(&self, key: Select, width: Option<f32>, cx: &mut Context<Self>) -> Div {
        let selected = self.selected(key);
        let options = self.options(key);
        let current = options
            .iter()
            .find(|(v, _)| *v == selected)
            .or(options.first())
            .map(|(_, name)| name.clone())
            .unwrap_or_default();
        let id: SharedString = format!("select-{}", key as usize).into();
        let value = raised(
            div()
                .size_full()
                .pl(px(5.))
                .pr(px(21.))
                .flex()
                .items_center()
                .bg(theme::btn_bg())
                .child(text(12., LINE).whitespace_nowrap().overflow_hidden().text_ellipsis().child(current))
                .child(svg().path("icons/select-arrow.svg").absolute().right(px(6.)).top(px(10.)).w(px(8.)).h(px(5.)).text_color(theme::text())),
            &id,
            false,
        )
        .id(gpui_kit::ElementId::Name(id))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, _, cx| {
            this.popover = if this.popover == Some(Popover::Select(key)) { None } else { Some(Popover::Select(key)) };
            this.set_field(None, cx);
            cx.notify();
        }));
        let mut root = div().relative().h(px(24.)).min_w_0().child(keep_popover(value));
        root = match width {
            Some(w) => root.w(px(w)).flex_none(),
            None => root.w_full(),
        };
        if self.popover == Some(Popover::Select(key)) {
            let mut list = div().id(("select-list", key as usize)).max_h(px(178.)).overflow_y_scroll();
            for (i, (value, name)) in options.into_iter().enumerate() {
                let is_selected = value == selected;
                list = list.child(
                    text(12., LINE)
                        .id(("select-option", key as usize * 256 + i))
                        .px(px(4.))
                        .py(px(3.))
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .cursor_pointer()
                        .when(is_selected, |d| d.bg(theme::accent()))
                        .hover(|d| d.bg(theme::accent()))
                        .child(name)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_selected(key, value.clone());
                            cx.notify();
                        })),
                );
            }
            let popup = sunken(
                div().absolute().top(px(24.)).left_0().right_0().p(px(1.)).bg(theme::input_bg()).child(list),
                &format!("select-popup-{}", key as usize).into(),
                theme::input_dark(),
                theme::input_light(),
            )
            .id(("select-popup", key as usize));
            root = root.child(deferred(keep_popover(popup)).with_priority(1));
        }
        root
    }

    fn path_rows(&self, name: &'static str, key: Field, cx: &mut Context<Self>) -> [Div; 2] {
        [
            input_group(name),
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(self.field(key, cx).flex_1())
                .child(
                    button(format!("browse-{}", key as usize), "…", true, false)
                        .on_click(cx.listener(move |this, _, _, cx| this.browse(key, cx))),
                ),
        ]
    }

    fn general(&self, cx: &mut Context<Self>) -> Div {
        let left = column()
            .child(para(tr("Global hotkeys:")))
            .child(input_group(tr("Capture")).child(self.field(Field::Hotkey, cx).w(px(130.)).flex_none()))
            .child(input_group(tr("Quick audio record")).child(self.field(Field::AudioHotkey, cx).w(px(130.)).flex_none()))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(hint(tr("Click a field, then press a key combination. Print Screen (PrtScn / Prnt) is supported.")).flex_1().min_w_0())
                    .child(button("clear-audio-hotkey", tr("Clear"), true, false).on_click(cx.listener(|this, _, _, cx| {
                        this.set_text(Field::AudioHotkey, String::new());
                        cx.notify();
                    }))),
            )
            .child(separator())
            .child(para(tr("Radial menu:")))
            .child(self.check(Toggle::RadialGesture, tr("Choose by releasing the key"), true, cx))
            .child(hint(tr("Holding the capture hotkey opens the quick menu. Normally the wheel stays up after you let go and waits for a left click; the centre, or anywhere outside the wheel, cancels. With this on the menu lives only while the key is held: point at a slice and release to run it, and a flick past the rim counts as pointing that way.")).flex_grow_1());
        // The webview's hint here carried `.inputLabel` (flex-grow) inside a column, so it
        // absorbs the spare height and the update checkbox sits at the bottom. Kept as it was.
        let right = column()
            .child(para(tr("Language:")))
            .child(self.select(Select::Language, None, cx))
            .child(separator())
            .child(para(tr("System:")))
            .child(self.check(Toggle::Autostart, tr("Start with Windows"), true, cx))
            .child(self.check(Toggle::Elevated, tr("As administrator"), self.draft.autostart, cx))
            .child(hint(tr("Requires an all-users installation in Program Files. Needed to capture over administrator applications. Windows asks for permission once to create the Reshot startup task.")).flex_grow_1())
            .child(self.check(Toggle::Updates, tr("Check for updates automatically"), true, cx))
            .child(separator())
            .child(hint(self.settings_path.clone()));
        panel().child(left).child(right)
    }

    fn overlay(&self, cx: &mut Context<Self>) -> Div {
        panel()
            .child(
                column()
                    .child(para(tr("Dimming of the non-selected area:")))
                    .child(self.slider_row(Slider::Dim, tr("Opacity"), cx))
                    .child(self.color_row(Field::DimColor, cx)),
            )
            .child(
                column()
                    .child(hint(tr("The overlay dims everything outside the current selection. Opacity 0 disables dimming entirely; the colour accepts any #RRGGBB value.")))
                    .child(separator())
                    .child(para(tr("Screen sharing:")))
                    .child(self.check(Toggle::HideOverlay, tr("Hide the overlay from other applications"), true, cx))
                    .child(hint(tr("Others keep seeing the live desktop.")))
                    .child(self.check(Toggle::HideCursorMovement, tr("Hide cursor movement from other applications"), self.draft.overlay.hide_from_capture, cx))
                    .child(hint(tr("Others see the cursor standing still."))),
            )
    }

    fn output(&self, cx: &mut Context<Self>) -> Div {
        let mut left = column().child(para(tr("Folders:")));
        for (name, key) in [(tr("Screenshots"), Field::Screenshots), (tr("Videos"), Field::Videos), (tr("Audio records"), Field::Records)] {
            left = left.children(self.path_rows(name, key, cx));
        }
        panel().child(left).child(
            column()
                .child(para(tr("Image format:")))
                .child(input_group(tr("Format")).child(self.select(Select::Format, Some(90.), cx)))
                .child(self.slider_row(Slider::Quality, tr("Quality"), cx))
                .child(hint(tr("Quality applies to JPG and WebP only; PNG is always lossless.")))
                .child(separator())
                .child(input_group(tr("Filename")))
                .child(self.field(Field::Filename, cx))
                .child(hint(tr("Placeholders: {date} and {time}."))),
        )
    }

    fn video(&self, cx: &mut Context<Self>) -> Div {
        panel()
            .child(
                column()
                    .child(para(tr("Recording:")))
                    .child(input_group(tr("Frame rate")).child(self.select(Select::Fps, Some(90.), cx)))
                    .child(self.slider_row(Slider::Bitrate, tr("Bitrate, kbps"), cx))
                    .child(hint(tr("The lowest bitrate a recording gets. Larger areas get more on their own; raise it for sharper video of small areas, at the cost of bigger files.")))
                    .child(separator())
                    .child(para(tr("Recording indicator:")))
                    .child(self.check(Toggle::Corners, tr("Show corner brackets"), true, cx))
                    .child(self.color_row(Field::CornersColor, cx))
                    .child(self.slider_row(Slider::Corners, tr("Opacity"), cx)),
            )
            .child(
                column()
                    .child(para(tr("Audio recorded with video:")))
                    .child(self.check(Toggle::VideoSystem, tr("System audio"), true, cx))
                    .child(self.check(Toggle::VideoMic, tr("Microphone"), true, cx))
                    .child(self.check(Toggle::AskTracks, tr("Ask which tracks to keep when saving"), true, cx))
                    .child(hint(tr("Video is encoded as H.264 / MP4, which has no alpha channel, anything outside a non-rectangular selection is filled black."))),
            )
    }

    fn audio(&self, cx: &mut Context<Self>) -> Div {
        panel()
            .child(
                column()
                    .child(para(tr("Standalone audio recorder:")))
                    .child(self.check(Toggle::AudioSystem, tr("System audio"), true, cx))
                    .child(self.check(Toggle::AudioMic, tr("Microphone"), true, cx)),
            )
            .child(
                column()
                    .child(para(tr("Microphone device:")))
                    .child(self.select(Select::Mic, None, cx))
                    .child(hint(tr("Shared with the video recorder. Individual windows can still be picked at capture time by right-clicking the Audio button in the overlay."))),
            )
    }

    /// A column that scrolls on its own, with the Source scrollbar: an inset trough and a
    /// raised thumb, 10 px wide, present only while the content overflows.
    fn scroll_column(&self, i: usize, content: Div, cx: &mut Context<Self>) -> Div {
        let handle = self.scroll[i].clone();
        let flag = self.scroll_overflow[i].clone();
        let overflow = flag.get();
        let mut wrap = div()
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            .child(
                div()
                    .id(("info-scroll", i))
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&handle)
                    .pr(px(if overflow { 16. } else { 6. }))
                    .child(content),
            )
            .child(
                canvas(
                    {
                        let handle = handle.clone();
                        move |_, window, cx| {
                            let over = f32::from(handle.max_offset().y) > 0.5;
                            if over != flag.get() {
                                flag.set(over);
                                // After the frame: a refresh asked for mid-draw can be lost.
                                window.defer(cx, |window, _| window.refresh());
                            }
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_0(),
            );
        if overflow {
            let view = f32::from(handle.bounds().size.height).max(1.);
            let max = f32::from(handle.max_offset().y).max(1.);
            let offset = (-f32::from(handle.offset().y)).clamp(0., max);
            let thumb_h = (view * view / (view + max)).max(18.).min(view);
            let thumb_y = offset / max * (view - thumb_h);
            let thumb_id: SharedString = format!("info-thumb-{i}").into();
            let thumb = raised(
                div().absolute().right_0().top(px(thumb_y)).w(px(10.)).h(px(thumb_h)).bg(theme::btn_bg()),
                &thumb_id,
                false,
            )
            .id(gpui_kit::ElementId::Name(thumb_id))
            .hover(|s| s.bg(theme::accent()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &gpui_kit::MouseDownEvent, _, cx| {
                    this.scroll_drag = Some((i, f32::from(e.position.y), offset, (view - thumb_h).max(1.) / max));
                    cx.stop_propagation();
                }),
            );
            let track = div()
                .id(("info-track", i))
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .w(px(10.))
                .bg(theme::input_bg())
                .border_t_1()
                .border_l_1()
                .border_color(theme::input_dark())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, e: &gpui_kit::MouseDownEvent, _, cx| {
                        // A click in the trough pages towards it, as a native scrollbar does.
                        let top = f32::from(this.scroll[i].bounds().origin.y) + thumb_y;
                        let page = if f32::from(e.position.y) < top { -view } else { view };
                        let next = (offset + page).clamp(0., max);
                        this.scroll[i].set_offset(gpui_kit::point(px(0.), px(-next)));
                        cx.notify();
                    }),
                );
            wrap = wrap.child(track).child(thumb);
        }
        wrap
    }

    fn info(&self, cx: &mut Context<Self>) -> Div {
        let hotkey = self.draft.hotkey.clone();
        let audio = if self.draft.audio_hotkey.is_empty() { tr("not set").to_string() } else { self.draft.audio_hotkey.clone() };
        let mut n = 0usize;
        let mut bind = |keys: &[&str], what: &str| -> Div {
            let mut row = div().flex().items_start().gap(px(8.));
            for key in keys {
                n += 1;
                row = row.child(kbd(format!("kbd-{n}"), key.to_string()));
            }
            row.child(vgui::wrapped(what.to_string(), 12., PARA).mt(px(1.)).opacity(0.85).flex_1())
        };
        fn group(name: &'static str, first: bool) -> Div {
            text(12., PARA)
                .when(!first, |d| d.mt(px(10.)))
                .pb(px(4.))
                .border_b_1()
                .border_color(theme::tab_dark())
                .text_color(theme::accent())
                .child(name)
        }

        let mut binds = div()
            .flex()
            .flex_col()
            .gap(px(7.))
            .child(group(tr("Global (anywhere in Windows)"), true))
            .child(bind(&[&hotkey], tr("Tap: freeze the screen and start a capture")))
            .child(bind(&[&hotkey], tr("Hold: open the radial quick menu")))
            .child(bind(&[&hotkey], tr("While recording: stop and save")))
            .child(bind(&[&audio], tr("Optional second hotkey: start / stop the audio recorder")))
            .child(group(tr("Radial menu (hold the main hotkey)"), false));
        // The two radial modes have different bindings; the list follows the checkbox.
        if self.draft.radial.click_to_choose {
            binds = binds
                .child(bind(&[tr("LMB")], tr("The wheel stays up after you let go: click a slice for quick screen recording, quick audio, or settings")))
                .child(bind(&[tr("LMB")], tr("Click the centre, or anywhere outside the wheel: cancel")));
        } else {
            binds = binds
                .child(bind(&[&hotkey], tr("Point at a slice and release: quick screen recording, quick audio, or settings")))
                .child(bind(&[&hotkey], tr("Release with the cursor still in the middle: cancel")));
        }
        binds = binds.child(bind(&["Esc", tr("RMB")], tr("Cancel, either way round")));
        for (i, (heading, rows)) in self::binds().into_iter().enumerate() {
            binds = binds.child(group(heading, false));
            for (keys, what) in rows {
                binds = binds.child(bind(&keys, what));
            }
            if i == 0 {
                binds = binds.child(hint(tr("Number-pad digits work too. A category resumes whichever sub-tool you used last.")));
            }
        }

        let about = column().child(para(tr("About:"))).child(
            div().flex().flex_col().gap(px(8.))
                .child(para(tr("Reshot is a resident screenshot and screen-recording tool for Windows. It sits in the tray on a global hotkey and does no work at all until you call it.")))
                .child(para(tr("Pressing the hotkey freezes every monitor at once. Select an area of any shape: rectangle, ellipse, triangle, lasso or polygon. Annotate it with brushes, shapes, text, blur and pixelation, then copy it, save it, or record it as video. Anything outside a non-rectangular selection is exported as transparency.")))
                .child(para(tr("Video is written as H.264 / MP4. System audio and the microphone are captured separately, so you can pick which tracks to keep after the recording ends. Right-click the record tool to record only certain windows' sound. There is also a standalone audio recorder that can capture individual windows."))),
        );
        let keys = column().child(para(tr("Keys:"))).child(binds);
        panel()
            .overflow_hidden()
            .child(self.scroll_column(0, about, cx))
            .child(self.scroll_column(1, keys, cx))
    }
}

/// `.panel`: the two columns of a tab, 16 px apart, filling the content box.
fn panel() -> Div {
    div().size_full().min_h_0().flex().gap(px(16.))
}

/// The Info reference past the two groups that follow the settings, in toolbar order.
/// A shortcut line: its key chips and what they do.
type Bind = (Vec<&'static str>, &'static str);

fn binds() -> Vec<(&'static str, Vec<Bind>)> {
    vec![
    (
        tr("Tools, in toolbar order"),
        vec![
            (vec!["1"], tr("Selection")),
            (vec!["2"], tr("Brush")),
            (vec!["3"], tr("Shapes (square, circle, triangle)")),
            (vec!["4"], tr("Lines (line, arrow)")),
            (vec!["5"], tr("Erasers (normal, absolute, filter)")),
            (vec!["6"], tr("Effects (blur, pixelate)")),
            (vec!["7"], tr("Copy text from the image (OCR)")),
            (vec!["8"], tr("Text")),
            (vec!["9"], tr("Record video")),
            (vec!["0"], tr("Record audio")),
        ],
    ),
    (
        tr("Selecting an area"),
        vec![
            (vec![tr("LMB")], tr("Drag: new selection")),
            (vec!["Ctrl", tr("LMB")], tr("Drag: add another selection alongside the first")),
            (vec!["Shift"], tr("Held before dragging: lock to a square / circle")),
            (vec!["Shift"], tr("Pressed mid-drag: keep the ratio it has now")),
            (vec!["Ctrl", "A"], tr("Primary monitor; press again for every monitor")),
            (vec![tr("LMB")], tr("On a handle: resize · on the frame line: move, in any tool")),
            (vec![tr("LMB")], tr("Polygon: place a point; click the first point to close")),
            (vec![tr("RMB")], tr("Polygon: close the outline by the shortest line")),
            (vec!["Esc"], tr("Polygon: abandon the outline")),
        ],
    ),
    (
        tr("Drawing"),
        vec![
            (vec![tr("LMB")], tr("Draw with the current tool (inside the selection)")),
            (vec!["Shift"], tr("Open / close the tool settings panel")),
            (vec!["S", tr("Wheel")], tr("Brush size, with its value shown under the pointer")),
            (vec!["F", tr("Wheel")], tr("Opacity, or strength for blur and pixelate")),
            (vec!["R", tr("Wheel")], tr("Hardness")),
            (vec![tr("LMB")], tr("On the dotted strip: the same panel")),
            (vec![tr("RMB")], tr("Hold on the image: colour picker, release to take the colour")),
            (vec![tr("LMB")], tr("Eyedropper button: stays armed until you right-click a pixel")),
            (vec!["Ctrl", tr("LMB")], tr("Effects: drag a rectangle instead of brushing")),
        ],
    ),
    (
        tr("Toolbar (mouse)"),
        vec![
            (vec![tr("LMB")], tr("On a tab: activate it")),
            (vec![tr("RMB")], tr("On a tab: sub-tool flyout (hovering 0.5 s opens it too)")),
            (vec![tr("RMB")], tr("On record video / record audio: pick the sound sources")),
            (vec![tr("RMB")], tr("On the OCR tab: switch between AUTO and one installed language")),
        ],
    ),
    (
        tr("Text tool"),
        vec![
            (vec![tr("LMB")], tr("Place the caret and start typing")),
            (vec![tr("LMB"), tr("drag")], tr("Move an existing text block (Selection tool works too)")),
            (vec![tr("Double click")], tr("Edit an existing text block")),
            (vec!["Delete"], tr("Remove the selected text block")),
            (vec!["Enter"], tr("New line")),
            (vec!["Backspace"], tr("Delete the last character")),
            (vec!["Esc"], tr("Finish the text and keep it (clicking away does the same)")),
        ],
    ),
    (
        tr("Text recognition (OCR)"),
        vec![
            (vec![tr("LMB")], tr("Drag across words: selects them and copies on release")),
            (vec!["Ctrl", "C"], tr("Copy the selected words")),
            (vec!["Ctrl", "A"], tr("Select and copy all recognised text")),
            (vec!["Esc"], tr("Leave OCR mode")),
        ],
    ),
    (
        tr("History"),
        vec![
            (vec!["Ctrl", "Z"], tr("Undo, 32 steps deep")),
            (vec!["Ctrl", "Shift", "Z"], tr("Redo")),
            (vec!["Ctrl", "Y"], tr("Redo, the same action as Ctrl+Shift+Z")),
        ],
    ),
    (
        tr("Finishing the session"),
        vec![
            (vec!["Enter"], tr("Copy to the clipboard and close")),
            (vec!["Ctrl", "C"], tr("Copy to the clipboard and close")),
            (vec!["Ctrl", "G"], tr("Search the selection with Google Lens in the browser")),
            (vec!["✕"], tr("Toolbar close button: cancel the session (same as Esc when nothing else is open)")),
            (vec!["Esc"], tr("Backs out one layer at a time: armed eyedropper, then the settings panel, then an unfinished polygon, then the session itself")),
        ],
    ),
]
}

impl Focusable for SettingsWindow {
    fn focus_handle(&self, _: &gpui_kit::App) -> gpui_kit::FocusHandle {
        self.focus.clone()
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // `.tab`: grows from its own width (flex-basis auto), so the strip is uneven exactly
        // as the webview's was. The current tab is 2 px taller and open at the bottom.
        let mut tabs = div().flex().items_end().gap(px(1.));
        for tab in Tab::ALL {
            let active = self.tab == tab;
            let id: SharedString = format!("tab-{}", tab as usize).into();
            let label = text(12., LINE)
                .child(tab.label());
            let el = div().flex_grow_1().px(px(17.)).pt(px(if active { 7. } else { 5. })).pb(px(5.)).child(label);
            let (light, dark) = (theme::tab_light(), theme::tab_dark());
            let el = vgui::edges(el, &id, [Some(light), Some(dark), (!active).then_some(light), Some(light)], None);
            tabs = tabs.child(
                el.id(gpui_kit::ElementId::Name(id.clone()))
                    .group(id)
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.tab = tab;
                        this.popover = None;
                        this.set_field(None, cx);
                        cx.notify();
                    })),
            );
        }
        let content: Div = match self.tab {
            Tab::General => self.general(cx),
            Tab::Overlay => self.overlay(cx),
            Tab::Output => self.output(cx),
            Tab::Video => self.video(cx),
            Tab::Audio => self.audio(cx),
            Tab::Info => self.info(cx),
        };
        // `.content`: no top edge of its own, pulled up 1 px under the tabs' bottom edges.
        let body = vgui::edges(
            div().flex_1().min_h(px(300.)).mt(px(-1.)).pl(px(17.)).pr(px(17.)).pt(px(16.)).pb(px(17.)).child(content),
            &"content".into(),
            [None, Some(theme::tab_dark()), Some(theme::tab_dark()), Some(theme::tab_light())],
            None,
        );

        let dirty = self.dirty();
        div()
            .size_full()
            .rounded(px(8.))
            .bg(theme::dialog_bg())
            .p(px(16.))
            .flex()
            .flex_col()
            .gap(px(12.))
            .font_family(vgui::FONT)
            .font_weight(FontWeight::THIN)
            .text_size(px(12.))
            .line_height(px(LINE))
            .text_color(theme::text())
            .track_focus(&self.focus)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.popover = None;
                    this.set_field(None, cx);
                    cx.notify();
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| this.key_down(event, window, cx)))
            .on_mouse_move(cx.listener(|this, event: &gpui_kit::MouseMoveEvent, _, cx| {
                if let Some(key) = this.slider {
                    this.slider_from_point(key, event.position);
                    cx.notify();
                }
                if let Some((i, start_y, start_offset, ratio)) = this.scroll_drag {
                    let max = f32::from(this.scroll[i].max_offset().y);
                    let next = (start_offset + (f32::from(event.position.y) - start_y) / ratio).clamp(0., max);
                    this.scroll[i].set_offset(gpui_kit::point(px(0.), px(-next)));
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.slider = None;
                    this.scroll_drag = None;
                    cx.notify();
                }),
            )
            // The window is dragged by everything above the tabs, not only by the title's line:
            // this strip lies under the title row, from the window's edges down to the tabs.
            .child(
                div()
                    .id("title-drag")
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(TITLE_STRIP))
                    .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| {
                        this.popover = None;
                        this.set_field(None, cx);
                        cx.notify();
                        if let Some(hwnd) = crate::winutil::hwnd(window) {
                            let raw = hwnd.0 as isize;
                            crate::winutil::after_update(cx, move || {
                                reshot_platform::win::begin_window_drag(reshot_platform::win::hwnd(raw));
                            });
                        }
                        cx.stop_propagation();
                    })),
            )
            .child(
                div()
                    .h(px(16.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        // Chrome's half-leading sets the caps 1 px lower than gpui's. The
                        // reference's `letter-spacing: 0.04em` has no gpui equivalent; spacing
                        // glyph by glyph loses kerning and snaps each one to a pixel, so it is
                        // left out (0.4 px a letter).
                        div()
                            .flex_grow_1()
                            .mt(px(2.))
                            .text_size(px(10.))
                            .line_height(px(12.5))
                            .font_weight(FontWeight::BOLD)
                            .child(tr("RESHOT · SETTINGS")),
                    )
                    .child(
                        div()
                            .id("settings-close")
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .size(px(16.))
                            .flex_none()
                            .cursor_pointer()
                            .hover(|s| s.bg(rgba(0x00000026)))
                            .child(svg().path("icons/dialog-close.svg").size(px(16.)).text_color(rgb(0xC1C1C1)))
                            .on_click(cx.listener(|this, _, window, _| this.close(window))),
                    ),
            )
            .child(div().flex_1().min_h_0().flex().flex_col().child(tabs).child(body))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_grow_1()
                            .min_h(px(14.))
                            .text_size(px(11.))
                            .line_height(px(13.75))
                            .opacity(0.75)
                            .child(self.status.clone()),
                    )
                    .child(button("settings-ok", tr("OK"), false, false).on_click(cx.listener(|this, _, window, cx| {
                        this.save(cx);
                        this.close(window);
                    })))
                    .child(button("settings-cancel", tr("Cancel"), false, false).on_click(cx.listener(|this, _, window, _| this.close(window))))
                    .child(button("settings-apply", tr("Apply"), false, !dirty).on_click(cx.listener(|this, _, _, cx| {
                        if this.dirty() {
                            this.save(cx);
                        }
                    }))),
            )
    }
}
