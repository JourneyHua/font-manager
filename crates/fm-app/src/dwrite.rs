//! Windows DirectWrite + Direct2D + WIC exact-file font renderer.
//! Supports:
//! - Zero-install exact-file loading via IDWriteFontSetBuilder1::AddFontFile
//! - ClearType native antialiasing on opaque canvas
//! - Color fonts (COLR / CPAL / SVG / Bitmap emoji) via D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT
//! - Live variable font axes via IDWriteTextFormat3::SetFontAxisValues

#![cfg(windows)]

use anyhow::{Context, Result, ensure};
use std::path::Path;
use windows::{
    Win32::{
        Graphics::{
            Direct2D::{
                Common::{
                    D2D_POINT_2F, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
                },
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_FACTORY_TYPE_SINGLE_THREADED,
                D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
                D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE, D2D1CreateFactory, ID2D1Factory,
            },
            DirectWrite::{
                DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_AXIS_TAG, DWRITE_FONT_AXIS_VALUE,
                DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_REGULAR,
                DWRITE_TEXT_METRICS, DWriteCreateFactory, IDWriteFactory5, IDWriteFontCollection,
                IDWriteTextFormat3,
            },
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
            Imaging::{
                CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
                WICBitmapCacheOnDemand, WICBitmapLockRead, WICRect,
            },
        },
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        },
    },
    core::{HSTRING, Interface},
};

const PADDING: f32 = 16.0;

pub struct DirectWriteBitmap {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

fn make_axis_tag(tag: [u8; 4]) -> DWRITE_FONT_AXIS_TAG {
    // DirectWrite packs OpenType 4-byte tags in little-endian (DWRITE_MAKE_FONT_AXIS_TAG).
    DWRITE_FONT_AXIS_TAG(u32::from_le_bytes(tag))
}

pub fn render_directwrite(
    path: &Path,
    family_name: &str,
    text: &str,
    font_size: f32,
    max_width: u32,
    dark: bool,
    variations: &[([u8; 4], f32)],
) -> Result<DirectWriteBitmap> {
    ensure!(path.is_file(), "字体文件不存在：{}", path.display());
    let sample = if text.trim().is_empty() {
        "字里行间，皆有风景。Abc 0123"
    } else {
        text
    };
    let width = max_width.clamp(320, 1200);

    unsafe {
        // Safe to call per-thread; ignore RPC_E_CHANGED_MODE if already initialized on STA.
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);

        let dw_factory: IDWriteFactory5 =
            DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).context("DWriteCreateFactory 失败")?;

        let font_file = dw_factory
            .CreateFontFileReference(&HSTRING::from(path.as_os_str()), None)
            .context("DirectWrite 加载字体文件失败")?;

        let builder = dw_factory
            .CreateFontSetBuilder()
            .context("CreateFontSetBuilder 失败")?;
        builder
            .AddFontFile(&font_file)
            .context("AddFontFile 到自定义字体集失败")?;
        let font_set = builder.CreateFontSet().context("CreateFontSet 失败")?;
        let collection1 = dw_factory
            .CreateFontCollectionFromFontSet(&font_set)
            .context("CreateFontCollectionFromFontSet 失败")?;
        let collection: IDWriteFontCollection = collection1.cast()?;

        // Resolve exact family name from the loaded collection if available
        let resolved_family = if collection.GetFontFamilyCount() > 0 {
            collection
                .GetFontFamily(0)
                .ok()
                .and_then(|fam| fam.GetFamilyNames().ok())
                .and_then(|names| {
                    let len = names.GetStringLength(0).ok()? as usize;
                    let mut buf = vec![0u16; len + 1];
                    names.GetString(0, &mut buf).ok()?;
                    Some(String::from_utf16_lossy(&buf[..len]))
                })
                .unwrap_or_else(|| family_name.to_string())
        } else {
            family_name.to_string()
        };

        let text_format = dw_factory
            .CreateTextFormat(
                &HSTRING::from(resolved_family.as_str()),
                &collection,
                DWRITE_FONT_WEIGHT_REGULAR,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                font_size,
                &HSTRING::from("zh-CN"),
            )
            .context("CreateTextFormat 失败")?;

        if !variations.is_empty()
            && let Ok(fmt3) = text_format.cast::<IDWriteTextFormat3>()
        {
            let axis_values: Vec<DWRITE_FONT_AXIS_VALUE> = variations
                .iter()
                .map(|(tag, val)| DWRITE_FONT_AXIS_VALUE {
                    axisTag: make_axis_tag(*tag),
                    value: *val,
                })
                .collect();
            let _ = fmt3.SetFontAxisValues(&axis_values);
        }

        let wide_text: Vec<u16> = sample.encode_utf16().collect();
        let layout_w = (width as f32 - PADDING * 2.0).max(64.0);
        let text_layout = dw_factory
            .CreateTextLayout(&wide_text, &text_format, layout_w, 900.0)
            .context("CreateTextLayout 失败")?;

        let mut metrics = DWRITE_TEXT_METRICS::default();
        text_layout
            .GetMetrics(&mut metrics)
            .context("GetMetrics 失败")?;
        let height = ((metrics.height + PADDING * 2.0).ceil() as u32).clamp(64, 900);

        let wic_factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)
                .context("创建 WICImagingFactory 失败")?;
        let wic_bitmap = wic_factory
            .CreateBitmap(
                width,
                height,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapCacheOnDemand,
            )
            .context("创建 WICBitmap 失败")?;

        let d2d_factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
            .context("D2D1CreateFactory 失败")?;
        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let rt = d2d_factory
            .CreateWicBitmapRenderTarget(&wic_bitmap, &rt_props)
            .context("CreateWicBitmapRenderTarget 失败")?;

        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);

        let (bg_color, fg_color) = if dark {
            (
                D2D1_COLOR_F {
                    r: 28.0 / 255.0,
                    g: 31.0 / 255.0,
                    b: 38.0 / 255.0,
                    a: 1.0,
                },
                D2D1_COLOR_F {
                    r: 240.0 / 255.0,
                    g: 242.0 / 255.0,
                    b: 246.0 / 255.0,
                    a: 1.0,
                },
            )
        } else {
            (
                D2D1_COLOR_F {
                    r: 1.0,
                    g: 1.0,
                    b: 1.0,
                    a: 1.0,
                },
                D2D1_COLOR_F {
                    r: 28.0 / 255.0,
                    g: 32.0 / 255.0,
                    b: 46.0 / 255.0,
                    a: 1.0,
                },
            )
        };

        let brush = rt
            .CreateSolidColorBrush(&fg_color, None)
            .context("CreateSolidColorBrush 失败")?;

        rt.BeginDraw();
        rt.Clear(Some(&bg_color));
        rt.DrawTextLayout(
            D2D_POINT_2F {
                x: PADDING,
                y: PADDING,
            },
            &text_layout,
            &brush,
            D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
        );
        rt.EndDraw(None, None).context("Direct2D EndDraw 失败")?;

        let rect = WICRect {
            X: 0,
            Y: 0,
            Width: width as i32,
            Height: height as i32,
        };
        let lock = wic_bitmap
            .Lock(&rect, WICBitmapLockRead.0 as u32)
            .context("锁定 WICBitmap 失败")?;
        let stride = lock.GetStride()? as usize;
        let mut buf_size = 0u32;
        let mut data_ptr = std::ptr::null_mut();
        lock.GetDataPointer(&mut buf_size, &mut data_ptr)?;
        let src = std::slice::from_raw_parts(data_ptr, buf_size as usize);

        let mut rgba = vec![0u8; (width * height * 4) as usize];
        for y in 0..height as usize {
            let row_src = &src[y * stride..y * stride + width as usize * 4];
            let row_dst = &mut rgba[y * width as usize * 4..(y + 1) * width as usize * 4];
            for (s, d) in row_src
                .as_chunks::<4>()
                .0
                .iter()
                .zip(row_dst.as_chunks_mut::<4>().0.iter_mut())
            {
                // BGRA -> RGBA (opaque canvas)
                d[0] = s[2];
                d[1] = s[1];
                d[2] = s[0];
                d[3] = 255;
            }
        }

        Ok(DirectWriteBitmap {
            width,
            height,
            rgba,
        })
    }
}
