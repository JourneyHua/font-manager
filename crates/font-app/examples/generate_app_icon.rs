//! Regenerate the Windows icon from the selected, original vector source.
//! Run from the workspace: cargo run -p font-app --example generate_app_icon
use std::{error::Error, fs, path::Path};

const SIZES: [u32; 10] = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256];

fn main() -> Result<(), Box<dyn Error>> {
    let tree = resvg::usvg::Tree::from_data(
        include_bytes!("../resources/app-icon.svg"),
        &resvg::usvg::Options::default(),
    )?;
    let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("resources");
    fs::create_dir_all(&directory)?;
    let mut frames = Vec::new();
    for size in SIZES {
        let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size).ok_or("icon size is invalid")?;
        let transform = resvg::tiny_skia::Transform::from_scale(
            size as f32 / tree.size().width(),
            size as f32 / tree.size().height(),
        );
        resvg::render(&tree, transform, &mut pixmap.as_mut());
        frames.push((size, pixmap.encode_png()?));
    }

    // Windows 10/11 supports full-alpha PNG frames in ICO containers at every size.
    let mut ico = Vec::new();
    ico.extend_from_slice(&0_u16.to_le_bytes());
    ico.extend_from_slice(&1_u16.to_le_bytes());
    ico.extend_from_slice(&u16::try_from(frames.len())?.to_le_bytes());
    let mut offset = 6 + 16 * u32::try_from(frames.len())?;
    for (size, png) in &frames {
        let dimension = if *size == 256 {
            0
        } else {
            u8::try_from(*size)?
        };
        ico.extend_from_slice(&[dimension, dimension, 0, 0]);
        ico.extend_from_slice(&1_u16.to_le_bytes());
        ico.extend_from_slice(&32_u16.to_le_bytes());
        let length = u32::try_from(png.len())?;
        ico.extend_from_slice(&length.to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset = offset.checked_add(length).ok_or("icon is too large")?;
    }
    for (_, png) in &frames {
        ico.extend_from_slice(png);
    }
    let output = directory.join("app-icon.ico");
    fs::write(&output, ico)?;
    fs::write(
        directory.join("app-icon.png"),
        &frames.last().ok_or("no frames")?.1,
    )?;
    println!("Generated {} with {} sizes", output.display(), frames.len());
    Ok(())
}
