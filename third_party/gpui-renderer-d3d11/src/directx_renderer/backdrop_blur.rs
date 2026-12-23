//! CSS `backdrop-filter: blur() saturate()` (third_party/gpui/NEMORA.md, F8).
//!
//! For each blur, in drawing order: the frame under the element's border box is copied to a
//! texture, blurred horizontally into a scratch texture, and blurred vertically back into the
//! frame, saturated and cut to the rounded border box. Both textures begin at the border box's
//! corner and are as large as the largest border box drawn with them, in steps of `SIZE_STEP`,
//! so a blur under a small button takes no more memory than the button (F35); a few sizes are
//! kept, for the window and the groups that blur what is in them (F23).

use std::slice;

use anyhow::{Context, Result};
use gpui::BackdropBlur;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_BOX, D3D11_DEPTH_WRITE_MASK_ZERO,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIEWPORT, ID3D11BlendState, ID3D11Buffer,
    ID3D11DepthStencilState, ID3D11DepthStencilView, ID3D11Device, ID3D11DeviceContext,
    ID3D11PixelShader, ID3D11RenderTargetView, ID3D11ShaderResourceView, ID3D11Texture2D,
    ID3D11VertexShader,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

use super::shader_resources::{ShaderModule, ShaderStage, shader_bytes};
use super::{
    RENDER_TARGET_FORMAT, StructuredBuffer, create_blend_state, create_depth_stencil_state,
    create_fragment_shader, create_opaque_blend_state, create_vertex_shader, update_batch,
};

/// How many sizes of textures are kept.
const KEPT_SIZES: usize = 4;
/// Textures are made this many pixels larger at a time.
const SIZE_STEP: u32 = 64;

struct Textures {
    width: u32,
    height: u32,
    copy: ID3D11Texture2D,
    copy_view: Option<ID3D11ShaderResourceView>,
    scratch_target: Option<ID3D11RenderTargetView>,
    scratch_view: Option<ID3D11ShaderResourceView>,
}

/// The frame the blurs read from and draw into.
pub(super) struct Frame<'a> {
    pub texture: &'a ID3D11Texture2D,
    pub target: &'a Option<ID3D11RenderTargetView>,
    pub depth: Option<&'a ID3D11DepthStencilView>,
    /// Where the frame begins in the window.
    pub origin: [f32; 2],
    pub width: u32,
    pub height: u32,
}

pub(super) struct BackdropBlurPipeline {
    horizontal_vertex: ID3D11VertexShader,
    horizontal_fragment: ID3D11PixelShader,
    vertical_vertex: ID3D11VertexShader,
    vertical_fragment: ID3D11PixelShader,
    instances: StructuredBuffer<BackdropBlur>,
    replace: ID3D11BlendState,
    blend: ID3D11BlendState,
    depth_stencil_state: ID3D11DepthStencilState,
    textures: Vec<Textures>,
}

impl BackdropBlurPipeline {
    pub(super) fn new(device: &ID3D11Device) -> Result<Self> {
        let stage = |module, stage| shader_bytes(module, stage);
        Ok(Self {
            horizontal_vertex: create_vertex_shader(
                device,
                stage(ShaderModule::BackdropBlurH, ShaderStage::Vertex)?,
            )?,
            horizontal_fragment: create_fragment_shader(
                device,
                stage(ShaderModule::BackdropBlurH, ShaderStage::Fragment)?,
            )?,
            vertical_vertex: create_vertex_shader(
                device,
                stage(ShaderModule::BackdropBlurV, ShaderStage::Vertex)?,
            )?,
            vertical_fragment: create_fragment_shader(
                device,
                stage(ShaderModule::BackdropBlurV, ShaderStage::Fragment)?,
            )?,
            instances: StructuredBuffer::new(device, "backdrop_blur_pipeline", 4)?,
            replace: create_opaque_blend_state(device)?,
            blend: create_blend_state(device)?,
            depth_stencil_state: create_depth_stencil_state(device, D3D11_DEPTH_WRITE_MASK_ZERO)?,
            textures: Vec::new(),
        })
    }

    pub(super) fn update_buffer(
        &mut self,
        device: &ID3D11Device,
        device_context: &ID3D11DeviceContext,
        blurs: &[BackdropBlur],
    ) -> Result<()> {
        self.instances.write(device, device_context, blurs)
    }

    /// Brings textures at least this large to the end of the list.
    fn choose_textures(&mut self, device: &ID3D11Device, width: u32, height: u32) -> Result<()> {
        let fits = |textures: &Textures| textures.width >= width && textures.height >= height;
        let textures = match self.textures.iter().position(fits) {
            Some(index) => self.textures.remove(index),
            None => create_textures(
                device,
                width.next_multiple_of(SIZE_STEP),
                height.next_multiple_of(SIZE_STEP),
            )?,
        };
        self.textures.push(textures);
        if self.textures.len() > KEPT_SIZES {
            self.textures.remove(0);
        }
        Ok(())
    }

    /// Draws the blurs `range` of the scene's `blurs`, one after another, so each one sees the
    /// ones drawn before it.
    pub(super) fn draw(
        &mut self,
        device: &ID3D11Device,
        device_context: &ID3D11DeviceContext,
        batch_params: &ID3D11Buffer,
        blurs: &[BackdropBlur],
        range: std::ops::Range<usize>,
        frame: Frame<'_>,
    ) -> Result<()> {
        anyhow::ensure!(
            range.end <= self.instances.capacity,
            "DirectX instance range exceeds the backdrop blur buffer"
        );
        let regions: Vec<(usize, D3D11_BOX)> = range
            .filter_map(|index| Some((index, region(&blurs[index], &frame)?)))
            .collect();
        let width = regions.iter().map(|(_, region)| region.right - region.left).max();
        let height = regions.iter().map(|(_, region)| region.bottom - region.top).max();
        let (Some(width), Some(height)) = (width, height) else {
            return Ok(());
        };
        self.choose_textures(device, width, height)?;
        let textures = self.textures.last().context("backdrop textures missing")?;
        let unbound: [Option<ID3D11ShaderResourceView>; 1] = [None];
        let mut viewport = D3D11_VIEWPORT::default();
        unsafe { device_context.RSGetViewports(&mut 1, Some(&mut viewport)) };
        for (index, region) in regions {
            let offset = [region.left as i32, region.top as i32];
            update_batch(device_context, batch_params, index as u32, offset)?;
            // The frame as seen from the border box's corner, where both textures begin.
            let from_corner = D3D11_VIEWPORT {
                TopLeftX: viewport.TopLeftX - region.left as f32,
                TopLeftY: viewport.TopLeftY - region.top as f32,
                ..viewport
            };
            unsafe {
                device_context.CopySubresourceRegion(
                    &textures.copy,
                    0,
                    0,
                    0,
                    0,
                    frame.texture,
                    0,
                    Some(&region),
                );
                device_context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                device_context.VSSetShaderResources(1, Some(slice::from_ref(&self.instances.view)));
                device_context.PSSetShaderResources(1, Some(slice::from_ref(&self.instances.view)));

                // Horizontal: the copy into the scratch texture.
                device_context
                    .OMSetRenderTargets(Some(slice::from_ref(&textures.scratch_target)), None);
                device_context.RSSetViewports(Some(slice::from_ref(&from_corner)));
                device_context.VSSetShader(&self.horizontal_vertex, None);
                device_context.PSSetShader(&self.horizontal_fragment, None);
                device_context.OMSetBlendState(&self.replace, None, 0xFFFFFFFF);
                device_context.PSSetShaderResources(0, Some(slice::from_ref(&textures.copy_view)));
                device_context.DrawInstanced(4, 1, 0, 0);
                device_context.PSSetShaderResources(0, Some(&unbound));

                // Vertical: the scratch texture into the frame.
                device_context.OMSetRenderTargets(Some(slice::from_ref(frame.target)), frame.depth);
                device_context.RSSetViewports(Some(slice::from_ref(&viewport)));
                device_context.VSSetShader(&self.vertical_vertex, None);
                device_context.PSSetShader(&self.vertical_fragment, None);
                device_context.OMSetBlendState(&self.blend, None, 0xFFFFFFFF);
                device_context.OMSetDepthStencilState(&self.depth_stencil_state, 0);
                device_context
                    .PSSetShaderResources(0, Some(slice::from_ref(&textures.scratch_view)));
                device_context.DrawInstanced(4, 1, 0, 0);
                device_context.PSSetShaderResources(0, Some(&unbound));
            }
        }
        Ok(())
    }
}

/// The blur's border box in frame pixels, or `None` when it is outside the frame.
fn region(blur: &BackdropBlur, frame: &Frame<'_>) -> Option<D3D11_BOX> {
    let [x, y] = frame.origin;
    let (x, y) = (blur.bounds.origin.x.0 - x, blur.bounds.origin.y.0 - y);
    let left = x.round().max(0.0) as u32;
    let top = y.round().max(0.0) as u32;
    let right = ((x + blur.bounds.size.width.0).round().max(0.0) as u32).min(frame.width);
    let bottom = ((y + blur.bounds.size.height.0).round().max(0.0) as u32).min(frame.height);
    (left < right && top < bottom).then_some(D3D11_BOX {
        left,
        top,
        front: 0,
        right,
        bottom,
        back: 1,
    })
}

fn create_textures(device: &ID3D11Device, width: u32, height: u32) -> Result<Textures> {
    let desc = |bind_flags: u32| D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: RENDER_TARGET_FORMAT,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind_flags,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    unsafe {
        let mut copy = None;
        device.CreateTexture2D(
            &desc(D3D11_BIND_SHADER_RESOURCE.0 as u32),
            None,
            Some(&mut copy),
        )?;
        let copy: ID3D11Texture2D = copy.context("creating the backdrop copy")?;
        let mut copy_view = None;
        device.CreateShaderResourceView(&copy, None, Some(&mut copy_view))?;

        let mut scratch = None;
        device.CreateTexture2D(
            &desc((D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32),
            None,
            Some(&mut scratch),
        )?;
        let scratch: ID3D11Texture2D = scratch.context("creating the backdrop scratch texture")?;
        let mut scratch_target = None;
        device.CreateRenderTargetView(&scratch, None, Some(&mut scratch_target))?;
        let mut scratch_view = None;
        device.CreateShaderResourceView(&scratch, None, Some(&mut scratch_view))?;

        Ok(Textures {
            width,
            height,
            copy,
            copy_view,
            scratch_target,
            scratch_view,
        })
    }
}
