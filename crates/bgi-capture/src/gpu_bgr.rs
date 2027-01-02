use std::mem::MaybeUninit;
use std::ptr::copy_nonoverlapping;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D11_SRV_DIMENSION_TEXTURE2D, ID3DBlob};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_UNORDERED_ACCESS, D3D11_BOX, D3D11_BUFFER_DESC,
    D3D11_BUFFER_UAV, D3D11_CPU_ACCESS_READ, D3D11_CPU_ACCESS_WRITE, D3D11_MAP_FLAG_DO_NOT_WAIT,
    D3D11_MAP_READ, D3D11_MAP_WRITE_DISCARD, D3D11_MAPPED_SUBRESOURCE,
    D3D11_RESOURCE_MISC_BUFFER_STRUCTURED, D3D11_SHADER_RESOURCE_VIEW_DESC,
    D3D11_SHADER_RESOURCE_VIEW_DESC_0, D3D11_TEX2D_SRV, D3D11_TEXTURE2D_DESC,
    D3D11_UAV_DIMENSION_BUFFER, D3D11_UNORDERED_ACCESS_VIEW_DESC,
    D3D11_UNORDERED_ACCESS_VIEW_DESC_0, D3D11_USAGE_DEFAULT, D3D11_USAGE_DYNAMIC,
    D3D11_USAGE_STAGING, ID3D11Buffer, ID3D11ComputeShader, ID3D11Device, ID3D11DeviceContext,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11UnorderedAccessView,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_WAIT_TIMEOUT, DXGI_ERROR_WAS_STILL_DRAWING};
use windows::core::{Interface, s};

use crate::{CaptureError, RoiPatch, RoiRect};

pub(crate) const MAX_MULTI_ROI: usize = 4;
const MAX_SRV_CACHE_ENTRIES: usize = 8;

/// Compute Shader packing cropped BGRA8 pixels directly into tightly packed BGR24 (12 bytes / 4 pixels).
/// Reduces PCIe readback traffic by 25% and eliminates CPU `COLOR_BGRA2BGR` conversion.
const PACK_BGR24_CS_SRC: &str = r#"
cbuffer cb : register(b0) { uint4 params; } // x=crop_x, y=crop_y, z=out_w, w=total_pixels
Texture2D<float4> src : register(t0);
RWStructuredBuffer<uint> outBuf : register(u0);

[numthreads(64, 1, 1)]
void main_cs(uint3 dt : SV_DispatchThreadID)
{
    uint p = dt.x * 4;
    if (p >= params.w) return;

    uint cx = p % params.z;
    uint cy = p / params.z;
    uint bc[4];
    uint gc[4];
    uint rc[4];
    [unroll]
    for (uint k = 0; k < 4; ++k)
    {
        float4 px = src.Load(int3(params.x + cx, params.y + cy, 0));
        bc[k] = (uint)(saturate(px.z) * 255.0f + 0.5f);
        gc[k] = (uint)(saturate(px.y) * 255.0f + 0.5f);
        rc[k] = (uint)(saturate(px.x) * 255.0f + 0.5f);
        if (p + k + 1 < params.w)
        {
            if (cx + 1 < params.z)
            {
                cx += 1;
            }
            else
            {
                cx = 0;
                cy += 1;
            }
        }
    }

    uint o = (p / 4) * 3;
    outBuf[o + 0] = bc[0] | (gc[0] << 8) | (rc[0] << 16) | (bc[1] << 24);
    outBuf[o + 1] = gc[1] | (rc[1] << 8) | (bc[2] << 16) | (gc[2] << 24);
    outBuf[o + 2] = rc[2] | (bc[3] << 8) | (gc[3] << 16) | (rc[3] << 24);
}
"#;

/// 2D fast-path Compute Shader for widths divisible by 4 (e.g. 1920, 1280, 2560, 3840).
/// Eliminates integer division/modulo per thread and keeps 4-pixel reads on the same row.
const PACK_BGR24_2D_CS_SRC: &str = r#"
cbuffer cb : register(b0) { uint4 params; } // x=crop_x, y=crop_y, z=groups_per_row, w=out_h
Texture2D<float4> src : register(t0);
RWStructuredBuffer<uint> outBuf : register(u0);

[numthreads(8, 8, 1)]
void main_cs_2d(uint3 dt : SV_DispatchThreadID)
{
    if (dt.x >= params.z || dt.y >= params.w) return;
    uint sx = params.x + dt.x * 4;
    int sy = (int)(params.y + dt.y);

    float4 p0 = src.Load(int3(sx + 0, sy, 0));
    float4 p1 = src.Load(int3(sx + 1, sy, 0));
    float4 p2 = src.Load(int3(sx + 2, sy, 0));
    float4 p3 = src.Load(int3(sx + 3, sy, 0));

    uint b0 = (uint)(saturate(p0.z) * 255.0f + 0.5f);
    uint g0 = (uint)(saturate(p0.y) * 255.0f + 0.5f);
    uint r0 = (uint)(saturate(p0.x) * 255.0f + 0.5f);
    uint b1 = (uint)(saturate(p1.z) * 255.0f + 0.5f);
    uint g1 = (uint)(saturate(p1.y) * 255.0f + 0.5f);
    uint r1 = (uint)(saturate(p1.x) * 255.0f + 0.5f);
    uint b2 = (uint)(saturate(p2.z) * 255.0f + 0.5f);
    uint g2 = (uint)(saturate(p2.y) * 255.0f + 0.5f);
    uint r2 = (uint)(saturate(p2.x) * 255.0f + 0.5f);
    uint b3 = (uint)(saturate(p3.z) * 255.0f + 0.5f);
    uint g3 = (uint)(saturate(p3.y) * 255.0f + 0.5f);
    uint r3 = (uint)(saturate(p3.x) * 255.0f + 0.5f);

    uint o = (dt.y * params.z + dt.x) * 3;
    outBuf[o + 0] = b0 | (g0 << 8) | (r0 << 16) | (b1 << 24);
    outBuf[o + 1] = g1 | (r1 << 8) | (b2 << 16) | (g2 << 24);
    outBuf[o + 2] = r2 | (b3 << 8) | (g3 << 16) | (r3 << 24);
}
"#;

/// Compute Shader packing up to 4 ROI rectangles contiguously into one `RWStructuredBuffer<uint>`.
/// Each ROI starts on a 4-pixel / 12-byte boundary so dword packing stays aligned and branch-simple.
const PACK_MULTI_ROI_BGR24_CS_SRC: &str = r#"
cbuffer multi_cb : register(b0) {
    uint4 meta;          // x=roi_count, y=total_groups, z=0, w=0
    uint4 roi_xywh[4];   // x=crop_x, y=crop_y, z=out_w, w=total_pixels
    uint4 roi_layout[4]; // x=group_start, y=group_count, z=out_uint_start, w=0
}
Texture2D<float4> src : register(t0);
RWStructuredBuffer<uint> outBuf : register(u0);

[numthreads(64, 1, 1)]
void main_multi_cs(uint3 dt : SV_DispatchThreadID)
{
    uint g = dt.x;
    if (g >= meta.y) return;

    uint roi_idx = 0;
    [unroll]
    for (uint i = 0; i < 4; ++i)
    {
        if (i < meta.x && g >= roi_layout[i].x && g < roi_layout[i].x + roi_layout[i].y)
        {
            roi_idx = i;
        }
    }

    uint4 xywh = roi_xywh[roi_idx];
    uint4 lay = roi_layout[roi_idx];
    uint p = (g - lay.x) * 4;
    uint out_w = xywh.z;
    uint total_pixels = xywh.w;

    uint cx = p % out_w;
    uint cy = p / out_w;
    uint bc[4];
    uint gc[4];
    uint rc[4];
    [unroll]
    for (uint k = 0; k < 4; ++k)
    {
        if (p + k < total_pixels)
        {
            float4 px = src.Load(int3(xywh.x + cx, xywh.y + cy, 0));
            bc[k] = (uint)(saturate(px.z) * 255.0f + 0.5f);
            gc[k] = (uint)(saturate(px.y) * 255.0f + 0.5f);
            rc[k] = (uint)(saturate(px.x) * 255.0f + 0.5f);
        }
        else
        {
            bc[k] = 0;
            gc[k] = 0;
            rc[k] = 0;
        }
        if (p + k + 1 < total_pixels)
        {
            if (cx + 1 < out_w)
            {
                cx += 1;
            }
            else
            {
                cx = 0;
                cy += 1;
            }
        }
    }

    uint o = lay.z + (g - lay.x) * 3;
    outBuf[o + 0] = bc[0] | (gc[0] << 8) | (rc[0] << 16) | (bc[1] << 24);
    outBuf[o + 1] = gc[1] | (rc[1] << 8) | (bc[2] << 16) | (gc[2] << 24);
    outBuf[o + 2] = rc[2] | (bc[3] << 8) | (gc[3] << 16) | (rc[3] << 24);
}
"#;

/// Crop rectangle in source texture coordinates.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Bgr24Crop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// 固定上限的 LRU SRV 缓存，按 `(ID3D11Texture2D raw ptr, DXGI_FORMAT)` 索引。
///
/// 安全性说明：
/// - 每个缓存的 `ID3D11ShaderResourceView` 对底层 `ID3D11Texture2D` 持有 COM 强引用，
///   因此在条目被淘汰或显式清空前，该纹理对象不会被释放，也不存在原始指针 ABA 复用问题，
///   且 D3D11 纹理的尺寸与格式在生命周期内不可变。
/// - WGC `Direct3D11CaptureFramePool` 依据 `Direct3D11CaptureFrame::Close()` 回收槽位，
///   而非依据纹理 COM 引用计数；且本模块在 `Dispatch` 后立即解绑 SRV 并 `Flush`，
///   再关闭帧对象，不会阻塞帧池回收。
/// - 在帧池 `Recreate`、缓冲区 `reset_buffers` 以及 `WgcCapturer::drop` 销毁前均会显式清空缓存，
///   确保旧帧池纹理及时释放、无显存滞留。
struct BoundedSrvCache<V> {
    entries: Vec<((usize, i32), V)>,
    max_entries: usize,
}

impl<V> BoundedSrvCache<V> {
    fn new(max_entries: usize) -> Self {
        let cap = max_entries.max(1);
        Self {
            entries: Vec::with_capacity(cap),
            max_entries: cap,
        }
    }

    fn get(&mut self, key: (usize, i32)) -> Option<&V> {
        let idx = self.entries.iter().position(|(k, _)| *k == key)?;
        if idx + 1 != self.entries.len() {
            self.entries[idx..].rotate_left(1);
        }
        self.entries.last().map(|(_, v)| v)
    }

    fn insert(&mut self, key: (usize, i32), value: V) {
        if let Some(idx) = self.entries.iter().position(|(k, _)| *k == key) {
            self.entries[idx].1 = value;
            if idx + 1 != self.entries.len() {
                self.entries[idx..].rotate_left(1);
            }
            return;
        }
        if self.entries.len() >= self.max_entries {
            self.entries.remove(0);
        }
        self.entries.push((key, value));
    }

    fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }
}

pub(crate) struct GpuBgr24Packer {
    cs: Option<(ID3D11ComputeShader, ID3D11Buffer)>,
    cs_2d: Option<(ID3D11ComputeShader, ID3D11Buffer)>,
    multi_cs: Option<(ID3D11ComputeShader, ID3D11Buffer)>,
    pack_gpu: Option<ID3D11Buffer>,
    pack_uav: Option<ID3D11UnorderedAccessView>,
    pack_staging: [Option<ID3D11Buffer>; 2],
    pack_bytes: u32,
    fallback_staging: [Option<(u32, u32, ID3D11Texture2D)>; 2],
    multi_fallback_staging: [Option<(u32, u32, ID3D11Texture2D)>; MAX_MULTI_ROI],
    last_multi_patches: Vec<RoiPatch>,
    srv_cache: BoundedSrvCache<ID3D11ShaderResourceView>,
}

impl GpuBgr24Packer {
    pub fn new(device: &ID3D11Device) -> Self {
        let cs = match compile_pack_cs(device) {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::warn!(
                    target: "bgi::capture",
                    shader = "pack_bgr24",
                    error = %e,
                    "D3D11 compute shader 编译失败，回退至 CPU/staging 路径"
                );
                None
            }
        };
        let cs_2d = match compile_pack_2d_cs(device) {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::warn!(
                    target: "bgi::capture",
                    shader = "pack_bgr24_2d",
                    error = %e,
                    "D3D11 compute shader 编译失败，回退至 CPU/staging 路径"
                );
                None
            }
        };
        let multi_cs = match compile_multi_pack_cs(device) {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::warn!(
                    target: "bgi::capture",
                    shader = "pack_multi_roi_bgr24",
                    error = %e,
                    "D3D11 compute shader 编译失败，回退至单 ROI/staging 路径"
                );
                None
            }
        };
        Self {
            cs,
            cs_2d,
            multi_cs,
            pack_gpu: None,
            pack_uav: None,
            pack_staging: [None, None],
            pack_bytes: 0,
            fallback_staging: [None, None],
            multi_fallback_staging: [None, None, None, None],
            last_multi_patches: Vec::new(),
            srv_cache: BoundedSrvCache::new(MAX_SRV_CACHE_ENTRIES),
        }
    }

    pub fn is_gpu_cs_active(&self) -> bool {
        self.cs.is_some()
    }

    /// 清空已缓存的输入纹理 SRV，立即释放对外部纹理（如 WGC 帧池纹理）的 COM 引用。
    pub fn clear_srv_cache(&mut self) {
        self.srv_cache.clear();
    }

    pub fn reset_buffers(&mut self) {
        self.srv_cache.clear();
        self.pack_uav = None;
        self.pack_gpu = None;
        self.pack_staging = [None, None];
        self.pack_bytes = 0;
        self.fallback_staging = [None, None];
        self.multi_fallback_staging = [None, None, None, None];
        self.last_multi_patches.clear();
    }

    fn get_or_create_srv(
        &mut self,
        device: &ID3D11Device,
        src_tex: &ID3D11Texture2D,
        src_format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
        label: &str,
    ) -> Result<ID3D11ShaderResourceView, CaptureError> {
        let key = (src_tex.as_raw() as usize, src_format.0);
        if let Some(cached) = self.srv_cache.get(key) {
            return Ok(cached.clone());
        }
        let srv_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: src_format,
            ViewDimension: D3D11_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: 1,
                },
            },
        };
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        unsafe {
            device
                .CreateShaderResourceView(src_tex, Some(&srv_desc as *const _), Some(&mut srv))
                .map_err(|e| {
                    CaptureError::Api(format!("CreateShaderResourceView({label}) 失败: {e}"))
                })?;
        }
        let srv = srv.ok_or_else(|| CaptureError::Api(format!("{label} SRV 为空")))?;
        self.srv_cache.insert(key, srv.clone());
        Ok(srv)
    }

    /// Stage 1 (GPU side): encodes `(crop_x, crop_y, out_w, out_h)` into staging slot 0.
    pub fn stage_cropped_bgr24(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src_tex: &ID3D11Texture2D,
        src_format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
        crop: Bgr24Crop,
    ) -> Result<bool, CaptureError> {
        self.stage_cropped_bgr24_slot(device, context, src_tex, src_format, crop, 0)
    }

    /// Stage 1 (GPU side, ping-pong slot `0 | 1`): submits Compute Shader + `CopyResource` + `Flush`,
    /// returning immediately without waiting for GPU completion.
    pub fn stage_cropped_bgr24_slot(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src_tex: &ID3D11Texture2D,
        src_format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
        crop: Bgr24Crop,
        slot: usize,
    ) -> Result<bool, CaptureError> {
        let slot_idx = slot & 1;
        let Bgr24Crop {
            x: crop_x,
            y: crop_y,
            width: out_w,
            height: out_h,
        } = crop;
        let out_w = out_w.max(1);
        let out_h = out_h.max(1);
        if let Some((cs, cb)) = self.cs.clone() {
            let total_pixels = out_w.saturating_mul(out_h).max(1);
            // Align buffer ByteWidth to 256 bytes: avoids Intel Arc B580 D3D11 staging
            // readback falling off the fast DMA path (~16x slower when unaligned to 64B).
            let aligned_bytes = align_pack_bytes(total_pixels);
            self.ensure_pack_buffers(device, aligned_bytes, slot_idx)?;

            let srv = self.get_or_create_srv(device, src_tex, src_format, "BGR24")?;

            let use_2d = (out_w & 3) == 0 && self.cs_2d.is_some();
            let (active_cs, active_cb, params, gx, gy) = if use_2d
                && let Some((c2, cb2)) = self.cs_2d.as_ref()
            {
                let groups_per_row = out_w / 4;
                (
                    c2.clone(),
                    cb2.clone(),
                    [crop_x, crop_y, groups_per_row, out_h],
                    groups_per_row.div_ceil(8),
                    out_h.div_ceil(8),
                )
            } else {
                (
                    cs,
                    cb,
                    [crop_x, crop_y, out_w, total_pixels],
                    total_pixels.div_ceil(4).div_ceil(64),
                    1,
                )
            };
            let mut cb_map = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe {
                context
                    .Map(&active_cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut cb_map))
                    .map_err(|e| CaptureError::Api(format!("Map BGR24 cb 失败: {e}")))?;
                let _cb_guard = MapGuard::buffer(context, &active_cb);
                let dst_ptr = verify_mapped_ptr_mut(cb_map.pData, "BGR24 cb")?;
                copy_nonoverlapping(params.as_ptr() as *const u8, dst_ptr, 16);
            }

            let pixel_groups = total_pixels.div_ceil(4);
            let gpu_buf = self
                .pack_gpu
                .as_ref()
                .ok_or_else(|| CaptureError::Api("BGR24 GPU buffer 未初始化".into()))?;
            let uav = self
                .pack_uav
                .as_ref()
                .ok_or_else(|| CaptureError::Api("BGR24 UAV 未初始化".into()))?;
            let staging_buf = self.pack_staging[slot_idx]
                .as_ref()
                .ok_or_else(|| CaptureError::Api("BGR24 staging buffer 未初始化".into()))?;

            unsafe {
                context.CSSetShader(&active_cs, None);
                context.CSSetShaderResources(0, Some(&[Some(srv)]));
                context.CSSetUnorderedAccessViews(0, 1, Some(&Some(uav.clone()) as *const _), None);
                context.CSSetConstantBuffers(0, Some(&[Some(active_cb)]));
                context.Dispatch(gx, gy, 1);
                context.CSSetShaderResources(0, Some(&[None]));
                context.CSSetUnorderedAccessViews(0, 1, Some(&None as *const _), None);
                let copy_bytes = (pixel_groups * 12)
                    .div_ceil(256)
                    .saturating_mul(256)
                    .min(self.pack_bytes);
                if copy_bytes >= self.pack_bytes {
                    context.CopyResource(staging_buf, gpu_buf);
                } else {
                    let copy_box = D3D11_BOX {
                        left: 0,
                        top: 0,
                        front: 0,
                        right: copy_bytes,
                        bottom: 1,
                        back: 1,
                    };
                    context.CopySubresourceRegion(
                        staging_buf,
                        0,
                        0,
                        0,
                        0,
                        gpu_buf,
                        0,
                        Some(&copy_box),
                    );
                }
                // Ensure GPU commands reading WGC/DWM shared texture are submitted before closing frame.
                context.Flush();
            }
            return Ok(true);
        }

        // Fallback: CopySubresourceRegion BGRA to staging texture, then Flush before closing frame.
        ensure_bgra_staging(device, &mut self.fallback_staging[slot_idx], out_w, out_h)?;
        let staging_tex = &self.fallback_staging[slot_idx]
            .as_ref()
            .ok_or_else(|| CaptureError::Api("BGRA fallback staging 未初始化".into()))?
            .2;
        let src_box = D3D11_BOX {
            left: crop_x,
            top: crop_y,
            front: 0,
            right: crop_x + out_w,
            bottom: crop_y + out_h,
            back: 1,
        };
        unsafe {
            context.CopySubresourceRegion(staging_tex, 0, 0, 0, 0, src_tex, 0, Some(&src_box));
            context.Flush();
        }
        Ok(false)
    }

    /// Stage 2 (CPU side): blocking readback from slot 0.
    pub fn map_staged_bgr24(
        &self,
        context: &ID3D11DeviceContext,
        used_cs: bool,
        out_w: u32,
        out_h: u32,
        dst: &mut Vec<u8>,
    ) -> Result<(), CaptureError> {
        let _ = self.try_map_staged_bgr24(context, used_cs, 0, true, out_w, out_h, dst)?;
        Ok(())
    }

    /// Stage 2 (CPU side, ping-pong slot `0 | 1`): when `wait == false`, uses
    /// `D3D11_MAP_FLAG_DO_NOT_WAIT` and returns `Ok(false)` if GPU work is still in flight.
    #[allow(clippy::too_many_arguments)]
    pub fn try_map_staged_bgr24(
        &self,
        context: &ID3D11DeviceContext,
        used_cs: bool,
        slot: usize,
        wait: bool,
        out_w: u32,
        out_h: u32,
        dst: &mut Vec<u8>,
    ) -> Result<bool, CaptureError> {
        let slot_idx = slot & 1;
        let exact_bytes = (out_w as usize)
            .checked_mul(out_h as usize)
            .and_then(|p| p.checked_mul(3))
            .ok_or_else(|| CaptureError::Api("BGR24 输出字节数溢出".into()))?;
        let map_flags = if wait {
            0
        } else {
            D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32
        };

        if used_cs {
            let staging_buf = self.pack_staging[slot_idx]
                .as_ref()
                .ok_or_else(|| CaptureError::Api("BGR24 staging buffer 未初始化".into()))?;
            if exact_bytes > self.pack_bytes as usize {
                return Err(CaptureError::Api(format!(
                    "BGR24 回读越界: need={exact_bytes}, capacity={}",
                    self.pack_bytes
                )));
            }
            // 先执行 Map，避免 DO_NOT_WAIT 返回 Ok(false) 或失败路径上触碰目标缓冲区。
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            let map_res = unsafe {
                context.Map(staging_buf, 0, D3D11_MAP_READ, map_flags, Some(&mut mapped))
            };
            if let Err(e) = map_res {
                if !wait && is_still_drawing_err(&e) {
                    return Ok(false);
                }
                return Err(map_err_to_capture(e));
            }
            let _guard = MapGuard::buffer(context, staging_buf);
            let src_ptr = verify_mapped_ptr(mapped.pData, "BGR24 staging")?;
            // SAFETY: `staging_buf` 至少包含 `self.pack_bytes >= exact_bytes` 字节，
            // 且 D3D11 映射内存与 `dst` 堆缓冲区互不重叠。
            unsafe {
                copy_raw_to_vec(src_ptr, exact_bytes, dst);
            }
            return Ok(true);
        }

        let staging_tex = &self.fallback_staging[slot_idx]
            .as_ref()
            .ok_or_else(|| CaptureError::Api("BGRA fallback staging 未初始化".into()))?
            .2;
        // 先执行 Map，再校验指针与 RowPitch，避免无意义的 6MB 清零填充。
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let map_res =
            unsafe { context.Map(staging_tex, 0, D3D11_MAP_READ, map_flags, Some(&mut mapped)) };
        if let Err(e) = map_res {
            if !wait && is_still_drawing_err(&e) {
                return Ok(false);
            }
            return Err(map_err_to_capture(e));
        }
        let _guard = MapGuard::texture(context, staging_tex);
        let src_base = verify_mapped_ptr(mapped.pData, "BGRA fallback staging")?;
        // SAFETY: `staging_tex` 尺寸覆盖 `out_w x out_h` BGRA32 像素，且已由 D3D11 映射可读。
        unsafe {
            pack_bgra_rows_to_bgr24_vec(
                src_base,
                mapped.RowPitch as usize,
                out_w as usize,
                out_h as usize,
                dst,
            )?;
        }
        Ok(true)
    }

    /// Stage 1 (GPU side, Multi-ROI single-pass): packs up to `MAX_MULTI_ROI` crops contiguously
    /// into a single staging buffer (each ROI padded to a 4-pixel / 12-byte boundary, total aligned
    /// to 256 bytes for fast DMA readback). Falls back to `CopySubresourceRegion` if CS is absent.
    pub fn stage_multi_roi_bgr24(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        src_tex: &ID3D11Texture2D,
        src_format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
        rois: &[Bgr24Crop],
    ) -> Result<(bool, Vec<RoiPatch>, u32), CaptureError> {
        if rois.is_empty() || rois.len() > MAX_MULTI_ROI {
            return Err(CaptureError::Api(format!(
                "Multi-ROI 数量必须在 1..={MAX_MULTI_ROI} 之间，实际 {}",
                rois.len()
            )));
        }

        let mut patches = Vec::with_capacity(rois.len());
        let mut roi_xywh = [[0u32; 4]; MAX_MULTI_ROI];
        let mut roi_layout = [[0u32; 4]; MAX_MULTI_ROI];
        let mut total_groups: u32 = 0;

        for (i, crop) in rois.iter().enumerate() {
            let out_w = crop.width.max(1);
            let out_h = crop.height.max(1);
            let total_pixels = out_w.saturating_mul(out_h).max(1);
            let group_count = total_pixels.div_ceil(4);
            let out_uint_start = total_groups.saturating_mul(3);
            let byte_offset = (out_uint_start as usize).saturating_mul(4);

            roi_xywh[i] = [crop.x, crop.y, out_w, total_pixels];
            roi_layout[i] = [total_groups, group_count, out_uint_start, 0];
            patches.push(RoiPatch {
                rect: RoiRect {
                    x: crop.x,
                    y: crop.y,
                    width: out_w,
                    height: out_h,
                },
                offset: byte_offset,
                stride: (out_w as usize).saturating_mul(3),
            });
            total_groups = total_groups.saturating_add(group_count);
        }

        let total_bytes = total_groups.saturating_mul(12);
        let aligned_bytes = align_pack_bytes(total_groups.saturating_mul(4));
        self.last_multi_patches = patches.clone();

        if let Some((cs, cb)) = self.multi_cs.clone() {
            self.ensure_pack_buffers(device, aligned_bytes, 0)?;

            let srv = self.get_or_create_srv(device, src_tex, src_format, "Multi-ROI")?;

            #[repr(C)]
            #[derive(Clone, Copy)]
            struct MultiCbData {
                meta: [u32; 4],
                roi_xywh: [[u32; 4]; MAX_MULTI_ROI],
                roi_layout: [[u32; 4]; MAX_MULTI_ROI],
            }
            let cb_data = MultiCbData {
                meta: [rois.len() as u32, total_groups, 0, 0],
                roi_xywh,
                roi_layout,
            };

            let mut cb_map = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe {
                context
                    .Map(&cb, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut cb_map))
                    .map_err(|e| CaptureError::Api(format!("Map Multi-ROI cb 失败: {e}")))?;
                let _cb_guard = MapGuard::buffer(context, &cb);
                let dst_ptr = verify_mapped_ptr_mut(cb_map.pData, "Multi-ROI cb")?;
                copy_nonoverlapping(
                    &cb_data as *const MultiCbData as *const u8,
                    dst_ptr,
                    std::mem::size_of::<MultiCbData>(),
                );
            }

            let thread_groups = total_groups.div_ceil(64).max(1);
            let gpu_buf = self
                .pack_gpu
                .as_ref()
                .ok_or_else(|| CaptureError::Api("Multi-ROI GPU buffer 未初始化".into()))?;
            let uav = self
                .pack_uav
                .as_ref()
                .ok_or_else(|| CaptureError::Api("Multi-ROI UAV 未初始化".into()))?;
            let staging_buf = self.pack_staging[0]
                .as_ref()
                .ok_or_else(|| CaptureError::Api("Multi-ROI staging buffer 未初始化".into()))?;

            unsafe {
                context.CSSetShader(&cs, None);
                context.CSSetShaderResources(0, Some(&[Some(srv)]));
                context.CSSetUnorderedAccessViews(0, 1, Some(&Some(uav.clone()) as *const _), None);
                context.CSSetConstantBuffers(0, Some(&[Some(cb)]));
                context.Dispatch(thread_groups, 1, 1);
                context.CSSetShaderResources(0, Some(&[None]));
                context.CSSetUnorderedAccessViews(0, 1, Some(&None as *const _), None);
                let copy_bytes = total_bytes
                    .div_ceil(256)
                    .saturating_mul(256)
                    .min(self.pack_bytes);
                if copy_bytes >= self.pack_bytes {
                    context.CopyResource(staging_buf, gpu_buf);
                } else {
                    let copy_box = D3D11_BOX {
                        left: 0,
                        top: 0,
                        front: 0,
                        right: copy_bytes,
                        bottom: 1,
                        back: 1,
                    };
                    context.CopySubresourceRegion(
                        staging_buf,
                        0,
                        0,
                        0,
                        0,
                        gpu_buf,
                        0,
                        Some(&copy_box),
                    );
                }
                context.Flush();
            }
            return Ok((true, patches, total_bytes));
        }

        // Fallback: CopySubresourceRegion each ROI to its own BGRA staging texture, then Flush.
        for (i, patch) in patches.iter().enumerate() {
            let r = patch.rect;
            ensure_bgra_staging(device, &mut self.multi_fallback_staging[i], r.width, r.height)?;
            let staging_tex = &self.multi_fallback_staging[i]
                .as_ref()
                .ok_or_else(|| CaptureError::Api("Multi-ROI fallback staging 未初始化".into()))?
                .2;
            let src_box = D3D11_BOX {
                left: r.x,
                top: r.y,
                front: 0,
                right: r.x + r.width,
                bottom: r.y + r.height,
                back: 1,
            };
            unsafe {
                context.CopySubresourceRegion(staging_tex, 0, 0, 0, 0, src_tex, 0, Some(&src_box));
            }
        }
        unsafe {
            context.Flush();
        }
        Ok((false, patches, total_bytes))
    }

    /// Stage 2 (CPU side, Multi-ROI): maps packed staging buffer directly into `dst`.
    pub fn map_staged_multi_roi_bgr24(
        &self,
        context: &ID3D11DeviceContext,
        used_cs: bool,
        total_bytes: u32,
        dst: &mut Vec<u8>,
    ) -> Result<(), CaptureError> {
        let exact_bytes = total_bytes as usize;
        if used_cs {
            let staging_buf = self.pack_staging[0]
                .as_ref()
                .ok_or_else(|| CaptureError::Api("Multi-ROI staging buffer 未初始化".into()))?;
            if exact_bytes > self.pack_bytes as usize {
                return Err(CaptureError::Api(format!(
                    "Multi-ROI 回读越界: need={exact_bytes}, capacity={}",
                    self.pack_bytes
                )));
            }
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe {
                context
                    .Map(staging_buf, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .map_err(map_err_to_capture)?;
            }
            let _guard = MapGuard::buffer(context, staging_buf);
            let src_ptr = verify_mapped_ptr(mapped.pData, "Multi-ROI staging")?;
            // SAFETY: `staging_buf` 至少包含 `self.pack_bytes >= exact_bytes` 字节，
            // 且 D3D11 映射内存与 `dst` 堆缓冲区互不重叠。
            unsafe {
                copy_raw_to_vec(src_ptr, exact_bytes, dst);
            }
            return Ok(());
        }

        // Fallback: read each BGRA staging texture and pack BGR24 at its aligned offset.
        // 写入未初始化空闲容量，仅清零各 ROI 之间/尾部的 4 像素对齐填充间隙（<= 9 字节/ROI）。
        if self.last_multi_patches.len() > MAX_MULTI_ROI {
            return Err(CaptureError::Api(format!(
                "Multi-ROI fallback patch 数量超限: {}",
                self.last_multi_patches.len()
            )));
        }
        if self
            .multi_fallback_staging
            .iter()
            .take(self.last_multi_patches.len())
            .any(Option::is_none)
        {
            return Err(CaptureError::Api("Multi-ROI fallback staging 未初始化".into()));
        }

        dst.clear();
        dst.reserve(exact_bytes);
        let spare = &mut dst.spare_capacity_mut()[..exact_bytes];
        let mut cursor = 0usize;
        for (i, patch) in self.last_multi_patches.iter().enumerate() {
            let staging_tex = &self.multi_fallback_staging[i]
                .as_ref()
                .ok_or_else(|| CaptureError::Api("Multi-ROI fallback staging 未初始化".into()))?
                .2;
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe {
                context
                    .Map(staging_tex, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                    .map_err(map_err_to_capture)?;
            }
            let _guard = MapGuard::texture(context, staging_tex);
            let src_base = verify_mapped_ptr(mapped.pData, "Multi-ROI fallback staging")?;
            // SAFETY: `staging_tex` 覆盖 `patch.rect` 对应的 BGRA32 像素区域，且已由 D3D11 映射可读。
            cursor = unsafe {
                pack_multi_roi_patch_into_spare(
                    src_base,
                    mapped.RowPitch as usize,
                    patch,
                    cursor,
                    spare,
                )?
            };
        }
        // 显式清零最后一个 patch 尾部的对齐填充字节，保证 `0..exact_bytes` 全部初始化。
        for b in &mut spare[cursor..exact_bytes] {
            b.write(0);
        }
        // SAFETY: 各 patch 打包与间隙/尾部清零单调推进 `cursor`，已初始化 `spare[0..exact_bytes]`
        // 的全部字节；若中途任意 Map 或校验失败，函数已提前返回 Err 且 `dst.len()` 保持为 0。
        unsafe {
            dst.set_len(exact_bytes);
        }
        Ok(())
    }

    fn ensure_pack_buffers(
        &mut self,
        device: &ID3D11Device,
        bytes: u32,
        slot_idx: usize,
    ) -> Result<(), CaptureError> {
        // Grow-only capacity: avoids tearing down/recreating GPU & staging buffers when
        // switching between nav-only (2 ROIs) and trigger (3-4 ROIs) captures.
        let need_recreate = self.pack_gpu.is_none()
            || self.pack_uav.is_none()
            || self.pack_bytes < bytes;
        if need_recreate {
            self.pack_uav = None;
            self.pack_gpu = None;
            self.pack_staging = [None, None];

            let gpu_desc = D3D11_BUFFER_DESC {
                ByteWidth: bytes,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_UNORDERED_ACCESS.0 as u32,
                CPUAccessFlags: 0,
                MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
                StructureByteStride: 4,
            };
            let mut gpu_buf: Option<ID3D11Buffer> = None;
            unsafe {
                device
                    .CreateBuffer(&gpu_desc, None, Some(&mut gpu_buf))
                    .map_err(|e| CaptureError::Api(format!("CreateBuffer(BGR24 GPU) 失败: {e}")))?;
            }
            let gpu_buf = gpu_buf
                .ok_or_else(|| CaptureError::Api("CreateBuffer(BGR24 GPU) 返回空".into()))?;

            let uav_desc = D3D11_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_UNKNOWN,
                ViewDimension: D3D11_UAV_DIMENSION_BUFFER,
                Anonymous: D3D11_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D11_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: bytes / 4,
                        Flags: 0,
                    },
                },
            };
            let mut uav: Option<ID3D11UnorderedAccessView> = None;
            unsafe {
                device
                    .CreateUnorderedAccessView(&gpu_buf, Some(&uav_desc), Some(&mut uav))
                    .map_err(|e| {
                        CaptureError::Api(format!("CreateUnorderedAccessView(BGR24) 失败: {e}"))
                    })?;
            }
            let uav = uav.ok_or_else(|| {
                CaptureError::Api("CreateUnorderedAccessView(BGR24) 返回空".into())
            })?;

            self.pack_gpu = Some(gpu_buf);
            self.pack_uav = Some(uav);
            self.pack_bytes = bytes;
        }

        // Lazily allocate each staging slot so Sync mode never pays for slot 1.
        if self.pack_staging[slot_idx].is_none() {
            let staging_desc = D3D11_BUFFER_DESC {
                ByteWidth: bytes,
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: D3D11_RESOURCE_MISC_BUFFER_STRUCTURED.0 as u32,
                StructureByteStride: 4,
            };
            let mut staging: Option<ID3D11Buffer> = None;
            unsafe {
                device
                    .CreateBuffer(&staging_desc, None, Some(&mut staging))
                    .map_err(|e| {
                        CaptureError::Api(format!("CreateBuffer(BGR24 Staging{slot_idx}) 失败: {e}"))
                    })?;
            }
            let staging = staging.ok_or_else(|| {
                CaptureError::Api(format!("CreateBuffer(BGR24 Staging{slot_idx}) 返回空"))
            })?;
            self.pack_staging[slot_idx] = Some(staging);
        }
        Ok(())
    }
}

static PACK_CS_BYTECODE: OnceLock<Vec<u8>> = OnceLock::new();

fn compiled_pack_cs_bytecode() -> Result<&'static [u8], CaptureError> {
    if let Some(cached) = PACK_CS_BYTECODE.get() {
        return Ok(cached.as_slice());
    }
    let mut blob: Option<ID3DBlob> = None;
    unsafe {
        D3DCompile(
            PACK_BGR24_CS_SRC.as_ptr() as *const _,
            PACK_BGR24_CS_SRC.len(),
            None,
            None,
            None,
            s!("main_cs"),
            s!("cs_5_0"),
            0,
            0,
            &mut blob,
            None,
        )
        .map_err(|e| CaptureError::Api(format!("D3DCompile(BGR24 CS) 失败: {e}")))?;
    }
    let blob = blob.ok_or_else(|| CaptureError::Api("D3DCompile(BGR24 CS) 返回空".into()))?;
    let compiled = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())
            .to_vec()
    };
    Ok(PACK_CS_BYTECODE.get_or_init(|| compiled).as_slice())
}

enum MappedResource<'a> {
    Buffer(&'a ID3D11Buffer),
    Texture(&'a ID3D11Texture2D),
}

struct MapGuard<'a> {
    context: &'a ID3D11DeviceContext,
    resource: MappedResource<'a>,
}

impl<'a> MapGuard<'a> {
    fn buffer(context: &'a ID3D11DeviceContext, buf: &'a ID3D11Buffer) -> Self {
        Self {
            context,
            resource: MappedResource::Buffer(buf),
        }
    }

    fn texture(context: &'a ID3D11DeviceContext, tex: &'a ID3D11Texture2D) -> Self {
        Self {
            context,
            resource: MappedResource::Texture(tex),
        }
    }
}

impl Drop for MapGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            match self.resource {
                MappedResource::Buffer(b) => self.context.Unmap(b, 0),
                MappedResource::Texture(t) => self.context.Unmap(t, 0),
            }
        }
    }
}

fn verify_mapped_ptr(ptr: *mut std::ffi::c_void, label: &str) -> Result<*const u8, CaptureError> {
    if ptr.is_null() {
        return Err(CaptureError::Api(format!("Map({label}) 返回空指针")));
    }
    Ok(ptr as *const u8)
}

fn verify_mapped_ptr_mut(ptr: *mut std::ffi::c_void, label: &str) -> Result<*mut u8, CaptureError> {
    if ptr.is_null() {
        return Err(CaptureError::Api(format!("Map({label}) 返回空指针")));
    }
    Ok(ptr as *mut u8)
}

/// 将连续原始字节流直接拷贝写入 `dst`，跳过 `dst.resize(len, 0)` 的全量清零。
///
/// # Safety
/// `src` 必须指向至少 `len` 字节的有效可读连续内存，且与 `dst` 内部缓冲区不重叠。
unsafe fn copy_raw_to_vec(src: *const u8, len: usize, dst: &mut Vec<u8>) {
    dst.clear();
    dst.reserve(len);
    if len > 0 {
        let dst_ptr = dst.spare_capacity_mut().as_mut_ptr().cast::<u8>();
        // SAFETY: `dst.reserve(len)` 保证空闲容量 >= `len`；调用方保证 `src` 可读且不重叠；
        // `copy_nonoverlapping` 后 `[0..len]` 全部字节均已初始化。
        unsafe {
            copy_nonoverlapping(src, dst_ptr, len);
            dst.set_len(len);
        }
    }
}

/// 将按行步长 `src_pitch` 排布的 BGRA32 图像直接打包为紧凑 BGR24 写入 `dst`，跳过全量预清零。
///
/// 全部参数校验通过后才修改 `dst`，保证错误路径不触碰缓冲区。
///
/// # Safety
/// 当 `width > 0 && height > 0` 时，`src_base` 必须指向至少
/// `(height - 1) * src_pitch + width * 4` 字节的有效可读内存。
unsafe fn pack_bgra_rows_to_bgr24_vec(
    src_base: *const u8,
    src_pitch: usize,
    width: usize,
    height: usize,
    dst: &mut Vec<u8>,
) -> Result<(), CaptureError> {
    let min_row_src = width
        .checked_mul(4)
        .ok_or_else(|| CaptureError::Api("BGRA fallback 行字节数溢出".into()))?;
    if height > 0 && src_pitch < min_row_src {
        return Err(CaptureError::Api(format!(
            "BGRA staging RowPitch 异常: pitch={src_pitch}, min={min_row_src}"
        )));
    }
    let row_bgr_bytes = width
        .checked_mul(3)
        .ok_or_else(|| CaptureError::Api("BGR24 行字节数溢出".into()))?;
    let exact_bytes = row_bgr_bytes
        .checked_mul(height)
        .ok_or_else(|| CaptureError::Api("BGR24 总字节数溢出".into()))?;

    dst.clear();
    dst.reserve(exact_bytes);
    let spare = &mut dst.spare_capacity_mut()[..exact_bytes];
    for y in 0..height {
        // SAFETY: 调用方保证第 `y` 行 `[y * src_pitch .. y * src_pitch + min_row_src]` 可读。
        let src_row =
            unsafe { std::slice::from_raw_parts(src_base.add(y * src_pitch), min_row_src) };
        let dst_row = &mut spare[y * row_bgr_bytes..(y + 1) * row_bgr_bytes];
        for (src_px, dst_px) in src_row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst_row.as_chunks_mut::<3>().0)
        {
            dst_px[0].write(src_px[0]);
            dst_px[1].write(src_px[1]);
            dst_px[2].write(src_px[2]);
        }
    }
    // SAFETY: 循环已对 `0..height` 每行写入全部 `width * 3` 字节，
    // `spare[0..exact_bytes]` 的每一个字节均已初始化。
    unsafe {
        dst.set_len(exact_bytes);
    }
    Ok(())
}

/// 将单个 Multi-ROI 的 BGRA32 映射数据打包写入 `spare` 对应区间，并仅清零前置对齐间隙。
///
/// 返回本次写入终点游标（`patch.offset + height * patch.stride`），保证 `spare[cursor..end]`
/// 范围内的每个字节均已初始化。
///
/// # Safety
/// 当 `patch.rect.width > 0 && patch.rect.height > 0` 时，`src_base` 必须指向至少
/// `(height - 1) * src_pitch + width * 4` 字节的有效可读内存。
unsafe fn pack_multi_roi_patch_into_spare(
    src_base: *const u8,
    src_pitch: usize,
    patch: &RoiPatch,
    cursor: usize,
    spare: &mut [MaybeUninit<u8>],
) -> Result<usize, CaptureError> {
    let out_w = patch.rect.width as usize;
    let out_h = patch.rect.height as usize;
    let min_row_src = out_w
        .checked_mul(4)
        .ok_or_else(|| CaptureError::Api("Multi-ROI fallback 行字节数溢出".into()))?;
    if out_h > 0 && src_pitch < min_row_src {
        return Err(CaptureError::Api(format!(
            "Multi-ROI fallback staging RowPitch 异常: pitch={src_pitch}, min={min_row_src}"
        )));
    }
    let min_row_dst = out_w
        .checked_mul(3)
        .ok_or_else(|| CaptureError::Api("Multi-ROI fallback BGR 行字节数溢出".into()))?;
    let row_bgr_bytes = patch.stride;
    if row_bgr_bytes < min_row_dst {
        return Err(CaptureError::Api(format!(
            "Multi-ROI fallback stride 异常: stride={row_bgr_bytes}, min={min_row_dst}"
        )));
    }
    if patch.offset < cursor {
        return Err(CaptureError::Api(format!(
            "Multi-ROI fallback patch 偏移重叠或乱序: offset={}, cursor={cursor}",
            patch.offset
        )));
    }
    let patch_bytes = out_h
        .checked_mul(row_bgr_bytes)
        .ok_or_else(|| CaptureError::Api("Multi-ROI fallback patch 大小溢出".into()))?;
    let patch_end = patch
        .offset
        .checked_add(patch_bytes)
        .ok_or_else(|| CaptureError::Api("Multi-ROI fallback 输出偏移溢出".into()))?;
    if patch_end > spare.len() {
        return Err(CaptureError::Api(format!(
            "Multi-ROI fallback 输出越界: end={patch_end}, len={}",
            spare.len()
        )));
    }

    // 仅清零上一 patch 尾部的 4 像素对齐填充间隙（通常 0..=9 字节）。
    for b in &mut spare[cursor..patch.offset] {
        b.write(0);
    }

    for y in 0..out_h {
        // SAFETY: 调用方保证第 `y` 行 `[y * src_pitch .. y * src_pitch + min_row_src]` 可读。
        let src_row =
            unsafe { std::slice::from_raw_parts(src_base.add(y * src_pitch), min_row_src) };
        let d_base = patch.offset + y * row_bgr_bytes;
        let dst_row = &mut spare[d_base..d_base + min_row_dst];
        for (src_px, dst_px) in src_row
            .as_chunks::<4>()
            .0
            .iter()
            .zip(dst_row.as_chunks_mut::<3>().0)
        {
            dst_px[0].write(src_px[0]);
            dst_px[1].write(src_px[1]);
            dst_px[2].write(src_px[2]);
        }
        // 若 stride 大于紧凑行宽，显式清零行尾填充字节，确保整段内存完全初始化。
        for b in &mut spare[d_base + min_row_dst..d_base + row_bgr_bytes] {
            b.write(0);
        }
    }

    Ok(patch_end)
}

fn compile_pack_cs(
    device: &ID3D11Device,
) -> Result<(ID3D11ComputeShader, ID3D11Buffer), CaptureError> {
    let bytes = compiled_pack_cs_bytecode()?;
    let mut cs: Option<ID3D11ComputeShader> = None;
    unsafe {
        device
            .CreateComputeShader(bytes, None, Some(&mut cs))
            .map_err(|e| CaptureError::Api(format!("CreateComputeShader(BGR24) 失败: {e}")))?;
    }

    let cb_desc = D3D11_BUFFER_DESC {
        ByteWidth: 16,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut cb: Option<ID3D11Buffer> = None;
    unsafe {
        device
            .CreateBuffer(&cb_desc, None, Some(&mut cb))
            .map_err(|e| CaptureError::Api(format!("CreateBuffer(BGR24 cb) 失败: {e}")))?;
    }
    Ok((
        cs.ok_or_else(|| CaptureError::Api("CreateComputeShader(BGR24) 返回空".into()))?,
        cb.ok_or_else(|| CaptureError::Api("CreateBuffer(BGR24 cb) 返回空".into()))?,
    ))
}

static PACK_2D_CS_BYTECODE: OnceLock<Vec<u8>> = OnceLock::new();

fn compiled_pack_2d_cs_bytecode() -> Result<&'static [u8], CaptureError> {
    if let Some(cached) = PACK_2D_CS_BYTECODE.get() {
        return Ok(cached.as_slice());
    }
    let mut blob: Option<ID3DBlob> = None;
    unsafe {
        D3DCompile(
            PACK_BGR24_2D_CS_SRC.as_ptr() as *const _,
            PACK_BGR24_2D_CS_SRC.len(),
            None,
            None,
            None,
            s!("main_cs_2d"),
            s!("cs_5_0"),
            0,
            0,
            &mut blob,
            None,
        )
        .map_err(|e| CaptureError::Api(format!("D3DCompile(BGR24 2D CS) 失败: {e}")))?;
    }
    let blob = blob.ok_or_else(|| CaptureError::Api("D3DCompile(BGR24 2D CS) 返回空".into()))?;
    let compiled = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())
            .to_vec()
    };
    Ok(PACK_2D_CS_BYTECODE.get_or_init(|| compiled).as_slice())
}

fn compile_pack_2d_cs(
    device: &ID3D11Device,
) -> Result<(ID3D11ComputeShader, ID3D11Buffer), CaptureError> {
    let bytes = compiled_pack_2d_cs_bytecode()?;
    let mut cs: Option<ID3D11ComputeShader> = None;
    unsafe {
        device
            .CreateComputeShader(bytes, None, Some(&mut cs))
            .map_err(|e| CaptureError::Api(format!("CreateComputeShader(BGR24 2D) 失败: {e}")))?;
    }

    let cb_desc = D3D11_BUFFER_DESC {
        ByteWidth: 16,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut cb: Option<ID3D11Buffer> = None;
    unsafe {
        device
            .CreateBuffer(&cb_desc, None, Some(&mut cb))
            .map_err(|e| CaptureError::Api(format!("CreateBuffer(BGR24 2D cb) 失败: {e}")))?;
    }
    Ok((
        cs.ok_or_else(|| CaptureError::Api("CreateComputeShader(BGR24 2D) 返回空".into()))?,
        cb.ok_or_else(|| CaptureError::Api("CreateBuffer(BGR24 2D cb) 返回空".into()))?,
    ))
}

static MULTI_PACK_CS_BYTECODE: OnceLock<Vec<u8>> = OnceLock::new();

fn compiled_multi_pack_cs_bytecode() -> Result<&'static [u8], CaptureError> {
    if let Some(cached) = MULTI_PACK_CS_BYTECODE.get() {
        return Ok(cached.as_slice());
    }
    let mut blob: Option<ID3DBlob> = None;
    unsafe {
        D3DCompile(
            PACK_MULTI_ROI_BGR24_CS_SRC.as_ptr() as *const _,
            PACK_MULTI_ROI_BGR24_CS_SRC.len(),
            None,
            None,
            None,
            s!("main_multi_cs"),
            s!("cs_5_0"),
            0,
            0,
            &mut blob,
            None,
        )
        .map_err(|e| CaptureError::Api(format!("D3DCompile(Multi-ROI CS) 失败: {e}")))?;
    }
    let blob = blob.ok_or_else(|| CaptureError::Api("D3DCompile(Multi-ROI CS) 返回空".into()))?;
    let compiled = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer() as *const u8, blob.GetBufferSize())
            .to_vec()
    };
    Ok(MULTI_PACK_CS_BYTECODE.get_or_init(|| compiled).as_slice())
}

fn compile_multi_pack_cs(
    device: &ID3D11Device,
) -> Result<(ID3D11ComputeShader, ID3D11Buffer), CaptureError> {
    let bytes = compiled_multi_pack_cs_bytecode()?;
    let mut cs: Option<ID3D11ComputeShader> = None;
    unsafe {
        device
            .CreateComputeShader(bytes, None, Some(&mut cs))
            .map_err(|e| CaptureError::Api(format!("CreateComputeShader(Multi-ROI) 失败: {e}")))?;
    }

    // meta (16) + roi_xywh[4] (64) + roi_layout[4] (64) = 144 bytes.
    let cb_desc = D3D11_BUFFER_DESC {
        ByteWidth: 144,
        Usage: D3D11_USAGE_DYNAMIC,
        BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
        CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let mut cb: Option<ID3D11Buffer> = None;
    unsafe {
        device
            .CreateBuffer(&cb_desc, None, Some(&mut cb))
            .map_err(|e| CaptureError::Api(format!("CreateBuffer(Multi-ROI cb) 失败: {e}")))?;
    }
    Ok((
        cs.ok_or_else(|| CaptureError::Api("CreateComputeShader(Multi-ROI) 返回空".into()))?,
        cb.ok_or_else(|| CaptureError::Api("CreateBuffer(Multi-ROI cb) 返回空".into()))?,
    ))
}

fn align_pack_bytes(total_pixels: u32) -> u32 {
    let min_bytes = total_pixels.div_ceil(4).saturating_mul(12);
    min_bytes.div_ceil(256).saturating_mul(256)
}

fn ensure_bgra_staging(
    device: &ID3D11Device,
    slot: &mut Option<(u32, u32, ID3D11Texture2D)>,
    width: u32,
    height: u32,
) -> Result<(), CaptureError> {
    let aligned_w = width.div_ceil(64) * 64;
    let aligned_h = height.div_ceil(64) * 64;
    if let Some((w, h, _)) = slot
        && *w == aligned_w
        && *h == aligned_h
    {
        return Ok(());
    }
    let desc = D3D11_TEXTURE2D_DESC {
        Width: aligned_w,
        Height: aligned_h,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };
    let mut tex = None;
    unsafe {
        device
            .CreateTexture2D(&desc, None, Some(&mut tex))
            .map_err(|e| CaptureError::Api(format!("CreateTexture2D(staging) 失败: {e}")))?;
    }
    let tex = tex.ok_or_else(|| CaptureError::Api("CreateTexture2D(staging) 返回空".into()))?;
    *slot = Some((aligned_w, aligned_h, tex));
    Ok(())
}

fn is_still_drawing_err(e: &windows::core::Error) -> bool {
    e.code() == DXGI_ERROR_WAS_STILL_DRAWING || e.code() == DXGI_ERROR_WAIT_TIMEOUT
}

fn map_err_to_capture(e: windows::core::Error) -> CaptureError {
    if is_still_drawing_err(&e) {
        CaptureError::FrameNotReady
    } else {
        CaptureError::Api(format!("Map staging 失败: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use windows::Win32::Foundation::HMODULE;
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_11_1,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
        D3D11_SUBRESOURCE_DATA, D3D11CreateDevice,
    };

    fn create_test_d3d11_device() -> Option<(ID3D11Device, ID3D11DeviceContext)> {
        let feature_levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
        for driver_type in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
            let mut dev = None;
            let mut ctx = None;
            if unsafe {
                D3D11CreateDevice(
                    None,
                    driver_type,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    Some(&feature_levels),
                    D3D11_SDK_VERSION,
                    Some(&mut dev),
                    None,
                    Some(&mut ctx),
                )
            }
            .is_ok()
                && let (Some(d), Some(c)) = (dev, ctx)
            {
                return Some((d, c));
            }
        }
        None
    }

    #[test]
    fn pack_bytes_are_256_aligned_and_cover_exact_output() {
        for (w, h) in [(1920u32, 1080u32), (1914, 1063), (3, 2), (1, 1)] {
            let aligned = align_pack_bytes(w * h);
            assert_eq!(aligned % 256, 0, "must be 256-byte aligned for {w}x{h}");
            assert!(aligned >= w * h * 3);
        }
    }

    #[test]
    fn copy_raw_to_vec_overwrites_dirty_capacity_without_realloc_or_leak() {
        let src: Vec<u8> = (1u8..=45).collect();
        // 模拟 FrameBufferPool::checkout_empty：容量内残留非零脏字节，len == 0。
        let mut dst = vec![0xEEu8; 64];
        dst.clear();
        let orig_ptr = dst.as_ptr();

        unsafe {
            copy_raw_to_vec(src.as_ptr(), src.len(), &mut dst);
        }
        assert_eq!(dst.len(), src.len());
        assert_eq!(dst, src);
        assert_eq!(dst.as_ptr(), orig_ptr, "应复用已有容量，不触发重分配");

        // 零长度拷贝应清空且保持合法状态。
        unsafe {
            copy_raw_to_vec(src.as_ptr(), 0, &mut dst);
        }
        assert!(dst.is_empty());
    }

    #[test]
    fn pack_bgra_rows_to_bgr24_vec_handles_strided_pitch_dirty_dst_and_errors() {
        // 3x2 BGRA，每行 12 字节有效像素 + 8 字节行对齐填充（RowPitch = 20）。
        let width = 3usize;
        let height = 2usize;
        let pitch = 20usize;
        let mut src = vec![0xAAu8; pitch * height];
        let mut expected = Vec::with_capacity(width * height * 3);
        for y in 0..height {
            for x in 0..width {
                let b = (y * 30 + x * 7 + 1) as u8;
                let g = (y * 40 + x * 11 + 2) as u8;
                let r = (200 - y * 15 - x * 13) as u8;
                let a = 255u8;
                let off = y * pitch + x * 4;
                src[off..off + 4].copy_from_slice(&[b, g, r, a]);
                expected.extend_from_slice(&[b, g, r]);
            }
        }

        // 预填充脏数据并清空，模拟池化复用缓冲区。
        let mut dst = vec![0xDDu8; 64];
        dst.clear();
        let orig_ptr = dst.as_ptr();
        unsafe {
            pack_bgra_rows_to_bgr24_vec(src.as_ptr(), pitch, width, height, &mut dst).unwrap();
        }
        assert_eq!(dst.len(), width * height * 3);
        assert_eq!(dst, expected);
        assert_eq!(dst.as_ptr(), orig_ptr);

        // 非法 RowPitch 应报错且不破坏既有 dst 内容。
        let sentinel = vec![1u8, 2, 3, 4];
        let mut untouched = sentinel.clone();
        let err = unsafe {
            pack_bgra_rows_to_bgr24_vec(src.as_ptr(), width * 4 - 1, width, height, &mut untouched)
        };
        assert!(err.is_err());
        assert_eq!(untouched, sentinel);
    }

    #[test]
    fn pack_multi_roi_patch_into_spare_fills_pixels_and_zeroes_alignment_gaps() {
        // ROI 0: 3x2 = 6 pixels -> 18 字节像素 + 6 字节 4 像素对齐间隙，offset = 0
        // ROI 1: 5x1 = 5 pixels -> 15 字节像素 + 9 字节尾部对齐间隙，offset = 24
        // total_bytes = (2 + 2) * 12 = 48
        let patch0 = RoiPatch {
            rect: RoiRect {
                x: 0,
                y: 0,
                width: 3,
                height: 2,
            },
            offset: 0,
            stride: 9,
        };
        let patch1 = RoiPatch {
            rect: RoiRect {
                x: 0,
                y: 0,
                width: 5,
                height: 1,
            },
            offset: 24,
            stride: 15,
        };
        let exact_bytes = 48usize;

        let mut src0 = [0x77u8; 16 * 2]; // pitch=16 >= 12
        let mut expected = vec![0u8; exact_bytes];
        for y in 0..2 {
            for x in 0..3 {
                let px = [(y * 10 + x + 1) as u8, (y * 20 + x + 2) as u8, (y * 30 + x + 3) as u8, 255];
                src0[y * 16 + x * 4..y * 16 + x * 4 + 4].copy_from_slice(&px);
                let d = patch0.offset + y * patch0.stride + x * 3;
                expected[d..d + 3].copy_from_slice(&px[..3]);
            }
        }
        let mut src1 = [0x88u8; 24]; // pitch=24 >= 20
        for x in 0..5 {
            let px = [(100 + x) as u8, (150 + x) as u8, (200 + x) as u8, 128];
            src1[x * 4..x * 4 + 4].copy_from_slice(&px);
            let d = patch1.offset + x * 3;
            expected[d..d + 3].copy_from_slice(&px[..3]);
        }

        // 脏容量中全部预填充 0xCC，确保间隙与尾部字节被显式清零。
        let mut dst = vec![0xCCu8; 64];
        dst.clear();
        dst.reserve(exact_bytes);
        {
            let spare = &mut dst.spare_capacity_mut()[..exact_bytes];
            let c1 = unsafe {
                pack_multi_roi_patch_into_spare(src0.as_ptr(), 16, &patch0, 0, spare).unwrap()
            };
            assert_eq!(c1, 18);
            let c2 = unsafe {
                pack_multi_roi_patch_into_spare(src1.as_ptr(), 24, &patch1, c1, spare).unwrap()
            };
            assert_eq!(c2, 39);
            for b in &mut spare[c2..exact_bytes] {
                b.write(0);
            }
        }
        unsafe {
            dst.set_len(exact_bytes);
        }
        assert_eq!(dst.len(), exact_bytes);
        assert_eq!(dst, expected);
        assert!(dst[18..24].iter().all(|&b| b == 0));
        assert!(dst[39..48].iter().all(|&b| b == 0));

        // 错误路径：offset 倒退或越界时返回 Err，dst.len() 保持 0。
        let mut err_dst = Vec::with_capacity(exact_bytes);
        let err = {
            let spare = &mut err_dst.spare_capacity_mut()[..exact_bytes];
            unsafe { pack_multi_roi_patch_into_spare(src1.as_ptr(), 24, &patch1, 25, spare) }
        };
        assert!(err.is_err());
        assert_eq!(err_dst.len(), 0);
    }

    #[test]
    fn bounded_srv_cache_lru_eviction_format_key_and_clear() {
        struct DropTrack(u32, Arc<AtomicUsize>);
        impl Drop for DropTrack {
            fn drop(&mut self) {
                self.1.fetch_add(1, Ordering::Relaxed);
            }
        }

        let drops = Arc::new(AtomicUsize::new(0));
        let mut cache = BoundedSrvCache::new(3);

        cache.insert((0x1000, 87), DropTrack(1, drops.clone()));
        cache.insert((0x2000, 87), DropTrack(2, drops.clone()));
        // 相同纹理指针但不同 DXGI_FORMAT 必须视为不同缓存键。
        cache.insert((0x1000, 28), DropTrack(3, drops.clone()));
        assert_eq!(cache.len(), 3);
        assert_eq!(drops.load(Ordering::Relaxed), 0);

        // 访问 (0x1000, 87) 使其成为最近使用，淘汰时应先淘汰 (0x2000, 87)。
        assert_eq!(cache.get((0x1000, 87)).map(|v| v.0), Some(1));
        cache.insert((0x3000, 87), DropTrack(4, drops.clone()));
        assert_eq!(cache.len(), 3);
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert!(cache.get((0x2000, 87)).is_none());
        assert_eq!(cache.get((0x1000, 87)).map(|v| v.0), Some(1));
        assert_eq!(cache.get((0x1000, 28)).map(|v| v.0), Some(3));
        assert_eq!(cache.get((0x3000, 87)).map(|v| v.0), Some(4));

        // clear() 应立即释放全部条目的底层对象（对应释放 SRV 对纹理的 COM 强引用）。
        cache.clear();
        assert_eq!(cache.len(), 0);
        assert_eq!(drops.load(Ordering::Relaxed), 4);
    }

    #[test]
    fn gpu_cs_packs_bgra_texture_crop_to_tight_bgr24() {
        let Some((dev, ctx)) = create_test_d3d11_device() else {
            return;
        };
        let mut packer = GpuBgr24Packer::new(&dev);
        assert!(packer.is_gpu_cs_active());

        // 4x4 BGRA source texture; crop 3x2 starting at (1, 1) (tests non-multiple-of-4 pixel count = 6).
        let mut pixels = Vec::with_capacity(4 * 4 * 4);
        for y in 0u8..4 {
            for x in 0u8..4 {
                pixels.extend_from_slice(&[
                    x * 30 + y * 5,
                    y * 40 + x * 7,
                    200 - x * 20 - y * 10,
                    128,
                ]);
            }
        }
        let desc = D3D11_TEXTURE2D_DESC {
            Width: 4,
            Height: 4,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init_data = D3D11_SUBRESOURCE_DATA {
            pSysMem: pixels.as_ptr() as *const _,
            SysMemPitch: 16,
            SysMemSlicePitch: 0,
        };
        let mut tex = None;
        unsafe {
            dev.CreateTexture2D(&desc, Some(&init_data), Some(&mut tex))
                .unwrap();
        }
        let tex = tex.unwrap();

        let used_cs = packer
            .stage_cropped_bgr24(
                &dev,
                &ctx,
                &tex,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                Bgr24Crop {
                    x: 1,
                    y: 1,
                    width: 3,
                    height: 2,
                },
            )
            .unwrap();
        assert!(used_cs);
        assert_eq!(packer.srv_cache.len(), 1);
        let first_srv_ptr = packer
            .srv_cache
            .get((tex.as_raw() as usize, DXGI_FORMAT_B8G8R8A8_UNORM.0))
            .expect("SRV should be cached")
            .as_raw() as usize;

        // 模拟池化脏缓冲区（len == 0 但容量内残留非零字节）。
        let mut out_bgr = vec![0xEEu8; 64];
        out_bgr.clear();
        let out_ptr = out_bgr.as_ptr();
        packer
            .map_staged_bgr24(&ctx, used_cs, 3, 2, &mut out_bgr)
            .unwrap();
        assert_eq!(out_bgr.len(), 3 * 2 * 3);
        assert_eq!(out_bgr.as_ptr(), out_ptr);

        let mut expected = Vec::new();
        for y in 1..3 {
            for x in 1..4 {
                let s = (y * 4 + x) * 4;
                expected.extend_from_slice(&pixels[s..s + 3]);
            }
        }
        assert_eq!(out_bgr, expected);

        // Also exercise ping-pong slot 1 + non-blocking DO_NOT_WAIT retry until GPU finishes,
        // and verify the cached SRV is reused for the same texture.
        let used_cs_1 = packer
            .stage_cropped_bgr24_slot(
                &dev,
                &ctx,
                &tex,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                Bgr24Crop {
                    x: 1,
                    y: 1,
                    width: 3,
                    height: 2,
                },
                1,
            )
            .unwrap();
        assert_eq!(packer.srv_cache.len(), 1);
        let reused_srv_ptr = packer
            .srv_cache
            .get((tex.as_raw() as usize, DXGI_FORMAT_B8G8R8A8_UNORM.0))
            .expect("SRV should remain cached")
            .as_raw() as usize;
        assert_eq!(reused_srv_ptr, first_srv_ptr, "相同纹理应命中 SRV 缓存");

        let mut out_bgr_1 = vec![0xAAu8; 64];
        out_bgr_1.clear();
        let mut got = false;
        for _ in 0..200 {
            if packer
                .try_map_staged_bgr24(&ctx, used_cs_1, 1, false, 3, 2, &mut out_bgr_1)
                .unwrap()
            {
                got = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(got, "slot 1 non-blocking readback should complete promptly");
        assert_eq!(out_bgr_1, expected);

        // Exercise 2D fast-path shader (width divisible by 4) + grow-only buffer reuse (shrink keeps pack_bytes).
        let used_cs_2d = packer
            .stage_cropped_bgr24(
                &dev,
                &ctx,
                &tex,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                Bgr24Crop {
                    x: 0,
                    y: 0,
                    width: 4,
                    height: 4,
                },
            )
            .unwrap();
        assert!(used_cs_2d);
        let bytes_after_4x4 = packer.pack_bytes;
        let mut out_2d = Vec::new();
        packer
            .map_staged_bgr24(&ctx, used_cs_2d, 4, 4, &mut out_2d)
            .unwrap();
        let expected_4x4: Vec<u8> = pixels
            .chunks_exact(4)
            .flat_map(|px| [px[0], px[1], px[2]])
            .collect();
        assert_eq!(out_2d, expected_4x4);

        // Smaller crop afterwards must NOT shrink or reallocate pack buffers.
        let used_small = packer
            .stage_cropped_bgr24(
                &dev,
                &ctx,
                &tex,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                Bgr24Crop {
                    x: 1,
                    y: 1,
                    width: 3,
                    height: 2,
                },
            )
            .unwrap();
        assert!(used_small);
        assert_eq!(packer.pack_bytes, bytes_after_4x4);
        let mut out_small = Vec::new();
        packer
            .map_staged_bgr24(&ctx, used_small, 3, 2, &mut out_small)
            .unwrap();
        assert_eq!(out_small, expected);

        // 测试 Multi-ROI CS 路径（使用脏缓冲区）并复用同一个 SRV 缓存。
        let rois = [
            Bgr24Crop {
                x: 1,
                y: 1,
                width: 3,
                height: 2,
            },
            Bgr24Crop {
                x: 0,
                y: 0,
                width: 2,
                height: 2,
            },
        ];
        let (multi_cs_used, patches_cs, total_bytes_cs) = packer
            .stage_multi_roi_bgr24(&dev, &ctx, &tex, DXGI_FORMAT_B8G8R8A8_UNORM, &rois)
            .unwrap();
        assert!(multi_cs_used);
        assert_eq!(packer.srv_cache.len(), 1);
        let mut out_multi_cs = vec![0xBBu8; 128];
        out_multi_cs.clear();
        packer
            .map_staged_multi_roi_bgr24(&ctx, true, total_bytes_cs, &mut out_multi_cs)
            .unwrap();
        assert_eq!(out_multi_cs.len(), total_bytes_cs as usize);

        // 显式禁用 CS 验证单 ROI 与 Multi-ROI BGRA fallback 路径与 CS 路径结果逐字节一致。
        packer.cs = None;
        packer.multi_cs = None;
        let used_fb = packer
            .stage_cropped_bgr24(
                &dev,
                &ctx,
                &tex,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                Bgr24Crop {
                    x: 1,
                    y: 1,
                    width: 3,
                    height: 2,
                },
            )
            .unwrap();
        assert!(!used_fb);
        let mut out_fb = vec![0xCCu8; 64];
        out_fb.clear();
        packer
            .map_staged_bgr24(&ctx, used_fb, 3, 2, &mut out_fb)
            .unwrap();
        assert_eq!(out_fb, expected);

        let (multi_fb_used, patches_fb, total_bytes_fb) = packer
            .stage_multi_roi_bgr24(&dev, &ctx, &tex, DXGI_FORMAT_B8G8R8A8_UNORM, &rois)
            .unwrap();
        assert!(!multi_fb_used);
        assert_eq!(patches_fb, patches_cs);
        assert_eq!(total_bytes_fb, total_bytes_cs);
        let mut out_multi_fb = vec![0xDDu8; 128];
        out_multi_fb.clear();
        packer
            .map_staged_multi_roi_bgr24(&ctx, false, total_bytes_fb, &mut out_multi_fb)
            .unwrap();
        assert_eq!(out_multi_fb, out_multi_cs);

        // clear_srv_cache / reset_buffers 必须清空 SRV 缓存。
        packer.clear_srv_cache();
        assert_eq!(packer.srv_cache.len(), 0);
        packer.reset_buffers();
        assert_eq!(packer.srv_cache.len(), 0);
    }
}
