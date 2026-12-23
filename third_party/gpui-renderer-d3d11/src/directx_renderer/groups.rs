//! Compositing groups (third_party/gpui/NEMORA.md, F23): a part of the window drawn into a texture
//! of its own and put into the frame as one picture, moved, scaled, turned, blurred or let through
//! as a whole.
//!
//! The pictures of a scene's groups are drawn before the scene itself, the innermost first, so the
//! buffers of the pipelines hold one scene at a time. A texture is as large as what its group
//! covers, rounded up to a step so the next frame of an animation finds it again.

use std::{ops::Range, slice};

use anyhow::{Context, Result};
use gpui::{Bounds, PaintGroup, RoundedMask, ScaledPixels, Scene};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE,
    D3D11_BLEND_OP_ADD, D3D11_COLOR_WRITE_ENABLE_ALL, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIEWPORT,
    ID3D11BlendState, ID3D11Device, ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11ShaderResourceView,
    ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

use super::backdrop_blur::Frame;
use super::shader_resources::ShaderModule;
use super::{D3D11Renderer, PipelineState, RENDER_TARGET_FORMAT, create_opaque_blend_state};

/// Textures are made this many pixels larger at a time.
const SIZE_STEP: u32 = 64;
/// How many textures wait for the next frame that needs them.
const KEPT: usize = 8;

/// The picture of a group.
pub(super) struct Texture {
    width: u32,
    height: u32,
    texture: ID3D11Texture2D,
    target: Option<ID3D11RenderTargetView>,
    view: [Option<ID3D11ShaderResourceView>; 1],
}

/// The texture being drawn into, and where it begins in the window.
pub(super) struct Canvas {
    texture: Texture,
    origin: [f32; 2],
}

impl Canvas {
    /// The window's viewport as seen from the texture's corner.
    pub(super) fn viewport(&self, window: D3D11_VIEWPORT) -> D3D11_VIEWPORT {
        D3D11_VIEWPORT { TopLeftX: -self.origin[0], TopLeftY: -self.origin[1], ..window }
    }

    pub(super) fn frame(&self) -> Frame<'_> {
        Frame {
            texture: &self.texture.texture,
            target: &self.texture.target,
            depth: None,
            origin: self.origin,
            width: self.texture.width,
            height: self.texture.height,
        }
    }
}

#[repr(C)]
struct GroupInstance {
    source: Bounds<ScaledPixels>,
    content_mask: Bounds<ScaledPixels>,
    rounded_mask: RoundedMask,
    rotation_scale: [[f32; 2]; 2],
    translation: [f32; 2],
    texture_size: [f32; 2],
    opacity: f32,
    _pad: [f32; 3],
}

#[repr(C)]
struct GroupBlur {
    step: [i32; 2],
    sigma: f32,
    _pad: u32,
}

pub(super) struct GroupPipeline {
    groups: PipelineState<GroupInstance>,
    /// How a picture whose light is added is put down.
    lighter: ID3D11BlendState,
    blurs: PipelineState<GroupBlur>,
    kept: Vec<Texture>,
}

impl GroupPipeline {
    pub(super) fn new(device: &ID3D11Device) -> Result<Self> {
        let blend = create_premultiplied_blend_state(device)?;
        let replace = create_opaque_blend_state(device)?;
        let blur = ShaderModule::GroupBlur;
        Ok(Self {
            groups: PipelineState::new(device, "group_pipeline", ShaderModule::Group, 4, blend)?,
            lighter: create_lighter_blend_state(device)?,
            blurs: PipelineState::new(device, "group_blur_pipeline", blur, 2, replace)?,
            kept: Vec::new(),
        })
    }

    pub(super) fn update_buffer(
        &mut self,
        device: &ID3D11Device,
        device_context: &ID3D11DeviceContext,
        groups: &[PaintGroup],
    ) -> Result<()> {
        let instances: Vec<_> = groups
            .iter()
            .map(|group| {
                let [width, height] = texture_size(group);
                GroupInstance {
                    source: group.source,
                    content_mask: group.content_mask.bounds,
                    rounded_mask: group.rounded_mask,
                    rotation_scale: group.transformation.rotation_scale,
                    translation: group.transformation.translation,
                    texture_size: [width as f32, height as f32],
                    opacity: group.opacity,
                    _pad: [0.0; 3],
                }
            })
            .collect();
        self.groups.update_buffer(device, device_context, &instances)
    }

    fn take(&mut self, device: &ID3D11Device, [width, height]: [u32; 2]) -> Result<Texture> {
        let fits = |texture: &Texture| texture.width == width && texture.height == height;
        match self.kept.iter().position(fits) {
            Some(index) => Ok(self.kept.remove(index)),
            None => create_texture(device, width, height),
        }
    }

    /// Gives the textures back once the frame that shows them is drawn.
    pub(super) fn release(&mut self, textures: Vec<Texture>) {
        self.kept.extend(textures);
        let extra = self.kept.len().saturating_sub(KEPT);
        self.kept.drain(..extra);
    }
}

impl D3D11Renderer {
    /// Draws every group of `scene` into a texture of its own, in the scene's order.
    pub(super) fn draw_groups_apart(&mut self, scene: &Scene) -> Result<Vec<Texture>> {
        scene.groups.iter().map(|group| self.draw_group_apart(group)).collect()
    }

    fn draw_group_apart(&mut self, group: &PaintGroup) -> Result<Texture> {
        let inner = self.draw_groups_apart(&group.scene)?;
        let devices = self.devices.clone().context("devices missing")?;
        let context = &devices.device_context;
        let size = texture_size(group);
        let texture = self.pipelines.groups.take(&devices.device, size)?;
        let origin = [group.source.origin.x.0, group.source.origin.y.0];
        self.set_global_params(0.0, true, origin, size.map(|length| length as f32))?;
        unsafe {
            let target = texture.target.as_ref().context("group target missing")?;
            context.ClearRenderTargetView(target, &[0.0; 4]);
            context.OMSetRenderTargets(Some(slice::from_ref(&texture.target)), None);
            let globals = slice::from_ref(&self.globals.global_params_buffer);
            let batches = slice::from_ref(&self.globals.batch_params_buffer);
            context.VSSetConstantBuffers(0, Some(globals));
            context.VSSetConstantBuffers(1, Some(batches));
            context.PSSetConstantBuffers(0, Some(globals));
        }
        self.upload_scene_buffers(&group.scene)?;
        self.group = Some(Canvas { texture, origin });
        let drawn = self.draw_batches(&group.scene, &inner, 0.0);
        let canvas = self.group.take().context("group canvas missing")?;
        self.pipelines.groups.release(inner);
        drawn?;
        if group.blur > 0.0 { self.blur_group(canvas.texture, group.blur) } else { Ok(canvas.texture) }
    }

    fn blur_group(&mut self, sharp: Texture, sigma: f32) -> Result<Texture> {
        let devices = self.devices.clone().context("devices missing")?;
        let context = &devices.device_context;
        let size = [sharp.width, sharp.height];
        let half = self.pipelines.groups.take(&devices.device, size)?;
        let passes = [[1, 0], [0, 1]].map(|step| GroupBlur { step, sigma, _pad: 0 });
        let groups = &mut self.pipelines.groups;
        groups.blurs.update_buffer(&devices.device, context, &passes)?;
        let viewport = D3D11_VIEWPORT {
            Width: sharp.width as f32,
            Height: sharp.height as f32,
            MaxDepth: 1.0,
            ..Default::default()
        };
        let batch_params = self.globals.batch_params_buffer.as_ref();
        let batch_params = batch_params.context("batch params buffer missing")?;
        let sampler = slice::from_ref(&self.globals.sampler);
        for (pass, [from, to]) in [[&sharp, &half], [&half, &sharp]].into_iter().enumerate() {
            unsafe {
                context.OMSetRenderTargets(Some(slice::from_ref(&to.target)), None);
                context.RSSetViewports(Some(slice::from_ref(&viewport)));
            }
            let blurs = &groups.blurs;
            blurs.draw_range_with_texture(context, &from.view, batch_params, sampler, pass as u32, 1)?;
        }
        self.pipelines.groups.release(vec![half]);
        Ok(sharp)
    }

    /// Puts the pictures `range` of the scene's groups where they belong.
    pub(super) fn draw_groups(
        &mut self,
        scene: &Scene,
        pictures: &[Texture],
        range: Range<usize>,
    ) -> Result<()> {
        let devices = self.devices.as_ref().context("devices missing")?;
        let batch_params = self.globals.batch_params_buffer.as_ref();
        let batch_params = batch_params.context("batch params buffer missing")?;
        let pipeline = &self.pipelines.groups;
        for index in range {
            let picture = pictures.get(index).context("a group without its picture")?;
            let is_lighter = scene.groups.get(index).is_some_and(|group| group.lighter);
            pipeline.groups.draw_range_blended(
                &devices.device_context,
                &picture.view,
                batch_params,
                slice::from_ref(&self.globals.sampler),
                index as u32,
                1,
                if is_lighter { &pipeline.lighter } else { &pipeline.groups.blend_state },
            )?;
        }
        Ok(())
    }
}

fn texture_size(group: &PaintGroup) -> [u32; 2] {
    let size = group.source.size;
    [size.width.0, size.height.0].map(|length| (length.max(1.0) as u32).next_multiple_of(SIZE_STEP))
}

/// For pictures whose light is added to what is under them; the target's own range keeps the sum
/// at most 1, as `plus-lighter` does.
fn create_lighter_blend_state(device: &ID3D11Device) -> Result<ID3D11BlendState> {
    let mut desc = D3D11_BLEND_DESC::default();
    let target = &mut desc.RenderTarget[0];
    target.BlendEnable = true.into();
    target.BlendOp = D3D11_BLEND_OP_ADD;
    target.BlendOpAlpha = D3D11_BLEND_OP_ADD;
    target.SrcBlend = D3D11_BLEND_ONE;
    target.SrcBlendAlpha = D3D11_BLEND_ONE;
    target.DestBlend = D3D11_BLEND_ONE;
    target.DestBlendAlpha = D3D11_BLEND_ONE;
    target.RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8;
    let mut state = None;
    unsafe { device.CreateBlendState(&desc, Some(&mut state))? };
    state.context("creating the blend state of lighter groups")
}

/// For pictures whose colours are already multiplied by their alpha.
fn create_premultiplied_blend_state(device: &ID3D11Device) -> Result<ID3D11BlendState> {
    let mut desc = D3D11_BLEND_DESC::default();
    let target = &mut desc.RenderTarget[0];
    target.BlendEnable = true.into();
    target.BlendOp = D3D11_BLEND_OP_ADD;
    target.BlendOpAlpha = D3D11_BLEND_OP_ADD;
    target.SrcBlend = D3D11_BLEND_ONE;
    target.SrcBlendAlpha = D3D11_BLEND_ONE;
    target.DestBlend = D3D11_BLEND_INV_SRC_ALPHA;
    target.DestBlendAlpha = D3D11_BLEND_INV_SRC_ALPHA;
    target.RenderTargetWriteMask = D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8;
    let mut state = None;
    unsafe { device.CreateBlendState(&desc, Some(&mut state))? };
    state.context("creating the blend state of the groups")
}

fn create_texture(device: &ID3D11Device, width: u32, height: u32) -> Result<Texture> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: RENDER_TARGET_FORMAT,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let (mut texture, mut target, mut view) = (None, None, None);
    unsafe {
        device.CreateTexture2D(&desc, None, Some(&mut texture))?;
        let texture: ID3D11Texture2D = texture.context("creating a group's texture")?;
        device.CreateRenderTargetView(&texture, None, Some(&mut target))?;
        device.CreateShaderResourceView(&texture, None, Some(&mut view))?;
        Ok(Texture { width, height, texture, target, view: [view] })
    }
}
