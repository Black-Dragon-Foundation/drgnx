//! JPEG through `zune-jpeg`: the samples as RGB, no mask.

use super::{CBuf, Error, Image, Params, reserve, size_ok};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

pub const SIGNATURE: [u8; 3] = [0xff, 0xd8, 0xff];

pub fn decode(data: &[u8], p: &Params) -> Result<Image, Error> {
    if !data.starts_with(&SIGNATURE) {
        return Err(Error::NotImage);
    }
    let options = DecoderOptions::default()
        .jpeg_set_out_colorspace(ColorSpace::RGB)
        .set_max_width(usize::from(u16::MAX))
        .set_max_height(usize::from(u16::MAX));
    let mut d = JpegDecoder::new_with_options(ZCursor::new(data), options);
    d.decode_headers()
        .map_err(|e| Error::Decode(format!("{e:?}")))?;
    let (w, h) = d
        .dimensions()
        .ok_or_else(|| Error::Decode("no size in the header".to_owned()))?;
    let (wide, high) = (
        i64::try_from(w).map_err(|_| Error::Size)?,
        i64::try_from(h).map_err(|_| Error::Size)?,
    );
    size_ok(p, wide, high)?;
    // the samples, the pixels and what a progressive file needs for its coefficients
    reserve(w as u64 * h as u64 * 13)?;
    let rgb = d.decode().map_err(|e| Error::Decode(format!("{e:?}")))?;
    if rgb.len() < w * h * 3 {
        return Err(Error::Decode("the picture ends early".to_owned()));
    }
    let mut pixels = CBuf::<u32>::zeroed(w * h)?;
    for (to, s) in pixels.as_mut_slice().iter_mut().zip(rgb.as_chunks::<3>().0) {
        *to = u32::from(s[0]) << 16 | u32::from(s[1]) << 8 | u32::from(s[2]);
    }
    Ok(Image::still(pixels, wide as i32, high as i32))
}
