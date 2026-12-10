use super::{le16, le32};

pub(super) const MAX_BYTES: u64 = 256 * 1024;
const MAX_EDGE: u32 = 512;

pub(super) fn dimensions(bytes: &[u8], path: &str) -> Result<(u32, u32), String> {
    if bytes.is_empty() || bytes.len() as u64 > MAX_BYTES {
        return Err("Plugin brand icon exceeds size limit or is empty".into());
    }
    let (width, height) =
        if path.ends_with(".png") && bytes.len() >= 33 && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            png_dimensions(bytes)?
        } else if path.ends_with(".webp")
            && bytes.len() >= 30
            && bytes.starts_with(b"RIFF")
            && &bytes[8..12] == b"WEBP"
        {
            webp_dimensions(bytes)?
        } else {
            return Err("Brand icons require matching PNG or WebP bytes and extension".into());
        };
    valid_edges(width, height)?;
    Ok((width, height))
}

fn valid_edges(width: u32, height: u32) -> Result<(), String> {
    if !(1..=MAX_EDGE).contains(&width) || !(1..=MAX_EDGE).contains(&height) {
        return Err("Plugin brand icon dimensions exceed 512px or are invalid".into());
    }
    Ok(())
}

fn be32(bytes: &[u8], start: usize) -> u32 {
    u32::from_be_bytes(bytes[start..start + 4].try_into().unwrap())
}

fn png_dimensions(bytes: &[u8]) -> Result<(u32, u32), String> {
    let mut offset = 8;
    let mut dimensions = (0, 0);
    let mut data = false;
    while offset < bytes.len() {
        if offset + 12 > bytes.len() {
            return Err("Invalid PNG chunk".into());
        }
        let size = be32(bytes, offset) as usize;
        let end = offset
            .checked_add(12)
            .and_then(|v| v.checked_add(size))
            .filter(|v| *v <= bytes.len())
            .ok_or("Invalid PNG length")?;
        let kind = &bytes[offset + 4..offset + 8];
        if offset == 8 {
            if kind != b"IHDR" || size != 13 {
                return Err("Invalid PNG header".into());
            }
            dimensions = (be32(bytes, offset + 8), be32(bytes, offset + 12));
        } else {
            match kind {
                b"IHDR" => return Err("Duplicate PNG header".into()),
                b"IDAT" => data = true,
                b"acTL" | b"fcTL" | b"fdAT" => {
                    return Err("Animated brand icons are unsupported".into());
                }
                b"IEND" if size == 0 && end == bytes.len() && data => return Ok(dimensions),
                b"IEND" => break,
                _ => {}
            }
        }
        offset = end;
    }
    Err("Incomplete PNG icon".into())
}

fn webp_dimensions(bytes: &[u8]) -> Result<(u32, u32), String> {
    if u64::from(le32(bytes, 4)) + 8 != bytes.len() as u64 {
        return Err("Invalid WebP length".into());
    }
    let mut offset = 12;
    let mut dimensions = (0, 0);
    let mut image = false;
    while offset < bytes.len() {
        if offset + 8 > bytes.len() {
            return Err("Invalid WebP chunk".into());
        }
        let size = le32(bytes, offset + 4) as usize;
        let start = offset + 8;
        let end = start
            .checked_add(size)
            .and_then(|v| v.checked_add(size % 2))
            .filter(|v| *v <= bytes.len())
            .ok_or("Invalid WebP chunk length")?;
        let chunk = &bytes[start..start + size];
        let kind = &bytes[offset..offset + 4];
        let decoded = match kind {
            b"ANIM" | b"ANMF" => return Err("Animated brand icons are unsupported".into()),
            b"VP8X" if chunk.first().is_some_and(|flags| flags & 2 != 0) => {
                return Err("Animated brand icons are unsupported".into());
            }
            b"VP8X" if size == 10 => {
                let width = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], 0]);
                let height = u32::from_le_bytes([chunk[7], chunk[8], chunk[9], 0]);
                dimensions = (1 + width, 1 + height);
                None
            }
            b"VP8L" if size >= 5 && chunk[0] == 0x2f => {
                let packed = le32(chunk, 1);
                Some((1 + (packed & 0x3fff), 1 + ((packed >> 14) & 0x3fff)))
            }
            b"VP8 " if size >= 10 && chunk[3..6] == [0x9d, 1, 0x2a] => Some((
                u32::from(le16(chunk, 6) & 0x3fff),
                u32::from(le16(chunk, 8) & 0x3fff),
            )),
            _ => None,
        };
        if let Some((width, height)) = decoded {
            // The original also checks actual frame geometry when VP8X supplied
            // an independent canvas size.
            if width > MAX_EDGE || height > MAX_EDGE {
                return Err("WebP image dimensions exceed limit".into());
            }
            if dimensions.0 == 0 {
                dimensions.0 = width;
            }
            if dimensions.1 == 0 {
                dimensions.1 = height;
            }
            image = true;
        }
        offset = end;
    }
    if !image {
        return Err("Missing WebP image".into());
    }
    Ok(dimensions)
}
