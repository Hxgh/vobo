//! Offline QR decoding for pasted or captured subscription codes.
const MAX_SIDE: u32 = 4096;

pub fn decode_luma(width: u32, height: u32, luma: &[u8]) -> Result<String, String> {
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
        return Err("invalid_dimensions".into());
    }
    if luma.len() != (width as usize).saturating_mul(height as usize) {
        return Err("invalid_buffer".into());
    }
    let (w, h) = (width as usize, height as usize);
    let mut image = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| luma[y * w + x]);
    image
        .detect_grids()
        .into_iter()
        .find_map(|grid| grid.decode().ok().map(|(_, text)| text))
        .ok_or_else(|| "no_qr_found".into())
}

#[cfg(test)]
mod tests {
    use super::decode_luma;

    #[test]
    fn rejects_bad_dimensions() {
        assert_eq!(decode_luma(0, 1, &[]).unwrap_err(), "invalid_dimensions");
        assert_eq!(decode_luma(4097, 1, &[0; 4097]).unwrap_err(), "invalid_dimensions");
        assert_eq!(decode_luma(2, 2, &[0; 3]).unwrap_err(), "invalid_buffer");
    }

    #[test]
    fn blank_image_has_no_code() {
        assert_eq!(decode_luma(64, 64, &[255; 64 * 64]).unwrap_err(), "no_qr_found");
    }
}
