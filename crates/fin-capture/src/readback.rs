use fin_core::error::{FinError, FinResult};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, D3D11_CPU_ACCESS_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};

use crate::d3d::D3dContext;

/// Copies captured GPU textures into tightly packed BGRA bytes.
///
/// A WGC frame's texture is only valid until the frame object is released
/// (i.e. the end of the `FrameArrived` callback), so this must run inside
/// that callback. One staging texture is kept and reused between frames;
/// it is recreated only when the capture size changes.
pub struct FrameReader {
    staging: Option<ID3D11Texture2D>,
    width: u32,
    height: u32,
}

impl FrameReader {
    pub fn new() -> Self {
        Self { staging: None, width: 0, height: 0 }
    }

    pub fn read(
        &mut self,
        d3d: &D3dContext,
        texture: &ID3D11Texture2D,
    ) -> FinResult<(Vec<u8>, u32, u32)> {
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);

            if self.staging.is_none() || self.width != desc.Width || self.height != desc.Height {
                let staging_desc = D3D11_TEXTURE2D_DESC {
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                    ..desc
                };
                let mut staging: Option<ID3D11Texture2D> = None;
                d3d.device
                    .CreateTexture2D(&staging_desc, None, Some(&mut staging))
                    .map_err(|e| FinError::Internal(format!("staging texture creation failed: {e}")))?;
                self.staging = staging;
                self.width = desc.Width;
                self.height = desc.Height;
            }
            let staging = self
                .staging
                .as_ref()
                .ok_or_else(|| FinError::Internal("staging texture was null".into()))?;

            d3d.context.CopyResource(staging, texture);

            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            d3d.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(|e| FinError::Internal(format!("texture map failed: {e}")))?;

            let (w, h) = (desc.Width as usize, desc.Height as usize);
            let pitch = mapped.RowPitch as usize;
            let tight = w * 4;
            let mut out = Vec::with_capacity(tight * h);
            let src = mapped.pData as *const u8;
            for row in 0..h {
                out.extend_from_slice(std::slice::from_raw_parts(src.add(row * pitch), tight));
            }
            d3d.context.Unmap(staging, 0);

            Ok((out, desc.Width, desc.Height))
        }
    }
}

impl Default for FrameReader {
    fn default() -> Self {
        Self::new()
    }
}
