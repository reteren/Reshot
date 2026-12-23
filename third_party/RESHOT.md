# GPUI in Reshot

Reshot depends on `gpui-kit` and uses GPUI as `gpui_kit::*`. The kit asks for the official
GPUI 0.3.0 crates; `[patch.crates-io]` in the root `Cargo.toml` puts these three folders in
their place:

| Folder | Crate |
|---|---|
| `gpui` | `gpui` 0.3.0 |
| `gpui-platform-windows` | `gpui_platform_windows` 0.3.0 |
| `gpui-renderer-d3d11` | `gpui_renderer_d3d11` 0.3.0 |

They are a copy of the fork made for Nemora, with its changes F1–F36. `gpui/NEMORA.md` lists
each one with its reason and how it is switched on. All three are under the Apache License 2.0
(`LICENSE-APACHE` in each folder).

Left out of the copy: the examples, tests, benches and test fonts of `gpui`, with their entries
in its `Cargo.toml`, and the lockfiles. That is why `third_party` is excluded from the workspace:
the crates' own tests cannot be built here.

## Reshot's changes

| ID | Change | Files |
|---|---|---|
| R1 | `App::open_window_sync` is public. A window then exists when the call returns, so the overlay can be hidden from capture and its cursor frozen before its first frame. | `gpui/src/app.rs` |
| R2 | `CursorStyle::OpenHand` and `ClosedHand` show the move cursor (`IDC_SIZEALL`). Upstream shows a plain arrow, as Windows has no hands, and nothing told that a text or a selection could be moved. | `gpui-platform-windows/src/util.rs` |

## What Reshot uses of the fork

- F36 needs no switch: a window that shows nothing new costs no frames. The overlay lies still
  most of the time it is open, and the recording indicator all but twice a second.
- F18, F19, F20, F28 and F30 (how text is kerned, broken, cut and blended) need none either.
- F26 and F32, the wheel that glides and the middle button that scrolls, are switched on in
  `app::init_look`. The wheel moves at once when Windows is set to show no animations.
- F15, `Window::render_to_image`, draws the pictures of `reshot --stand`
  (`crates/reshot/src/stand.rs`).
- F1, fractional layout, stays off. The one-pixel bevels of the VGUI look need every length on a
  whole device pixel.

## Taking a newer copy

1. Copy the three folders over these, without what is listed above as left out.
2. Make the changes R1 and R2 again. Each is marked `Reshot` in the code.
3. Set `rust-toolchain.toml` and `rust-version` to what the copy needs.
4. Run the tests, then draw every window with `reshot --stand` and look at the pictures.
