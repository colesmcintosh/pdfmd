//! Image XObject discovery and extraction.
//!
//! PDF embeds images as Stream objects. Some filters already match a common
//! file format (`DCTDecode` = JPEG, `JPXDecode` = JPEG 2000), so those bytes
//! can be written directly. Decoded DeviceGray, DeviceRGB, DeviceCMYK, and
//! `/Indexed` rasters — including 1/2/4-bit samples, 16-bit samples, and
//! `/ImageMask` stencils — are converted into PNG with a tiny in-crate encoder.

use std::collections::HashMap;

use crate::pdf::{Dictionary, Document, Object, ObjectId};

mod png;

use png::{encode_indexed_png, encode_png};

/// Per-side cap on `/Width` and `/Height`. Wider than any page we emit as
/// PNG, and small enough that unpacking 1-bit samples cannot expand a
/// declared size into gigabytes.
const MAX_IMAGE_DIM: usize = 65_536;
/// 64 megapixels is above a 600 DPI letter page (~33 MP).
const MAX_IMAGE_PIXELS: usize = 64 * 1024 * 1024;

/// An image extracted from the PDF, ready to be written to disk.
///
/// `filename` is `img-NNN.ext` (`jpg`, `jp2`, or `png`). The caller writes
/// `bytes` to `image_dir/filename`; the Markdown already references that path.
///
/// ```
/// use pdfmd::{convert_pdf_to_markdown, ConvertOptions};
///
/// # let pdf_bytes = b"%PDF-1.4
/// # 1 0 obj <</Type/Catalog/Pages 2 0 R>> endobj
/// # 2 0 obj <</Type/Pages/Kids[3 0 R]/Count 1>> endobj
/// # 3 0 obj <</Type/Page/Parent 2 0 R/Resources<</XObject<</Im1 4 0 R>>>>/MediaBox[0 0 200 200]/Contents 5 0 R>> endobj
/// # 4 0 obj <</Type/XObject/Subtype/Image/Filter/DCTDecode/Length 3>>
/// # stream
/// # JPG
/// # endstream
/// # endobj
/// # 5 0 obj <</Length 7>>
/// # stream
/// # /Im1 Do
/// # endstream
/// # endobj
/// # ";
/// let result = convert_pdf_to_markdown(
///     pdf_bytes,
///     &ConvertOptions {
///         image_dir: Some("figs"),
///         ..ConvertOptions::default()
///     },
/// )?;
/// let image = &result.images[0];
/// assert_eq!(image.filename, "img-001.jpg");
/// assert_eq!(image.bytes, b"JPG");
/// assert!(result.markdown.contains("![](figs/img-001.jpg)"));
/// # Ok::<(), pdfmd::Error>(())
/// ```
pub struct ExtractedImage {
    /// File name to write under [`crate::ConvertOptions::image_dir`], such as
    /// `img-001.jpg`.
    pub filename: String,
    /// Encoded image bytes (`jpg`, `jp2`, or `png`).
    pub bytes: Vec<u8>,
}

/// Map from a page's XObject-resource name (e.g. `b"Im1"`) to the filename
/// chosen for the extracted image. Names absent from this map either point
/// at a Form XObject or an image in a filter we don't pass through.
#[cfg(test)]
pub type PageImages<'a> = HashMap<Vec<u8>, &'a str>;

/// Walk a page's `/Resources/XObject` dictionary and collect
/// `name → ObjectId` entries, mirroring `page_font_refs`.
pub fn page_xobject_refs(doc: &Document<'_>, resources: &Dictionary) -> HashMap<Vec<u8>, ObjectId> {
    super::resource_name_refs(doc, resources, b"XObject")
}

/// If the object is an image XObject in a supported representation, return its
/// file extension and encoded bytes. Form XObjects and unsupported colour
/// spaces or bit depths return `None`.
pub fn extract_image(doc: &Document<'_>, obj_id: ObjectId) -> Option<(&'static str, Vec<u8>)> {
    let stream = doc.get_object(obj_id)?.as_stream()?;
    let dict = &stream.dict;

    let subtype = dict.get(b"Subtype")?.as_name_str()?;
    if subtype != "Image" {
        return None;
    }

    let filters = crate::pdf::collect_filters(dict);
    if let Some(&last) = filters.last() {
        if last == b"DCTDecode" || last == b"DCT" || last == b"JPXDecode" {
            let bytes = if filters.len() == 1 {
                doc.stream_content(stream).to_vec()
            } else {
                doc.decode_stream(stream).ok()?
            };
            let ext = if last == b"JPXDecode" { "jp2" } else { "jpg" };
            return Some((ext, bytes));
        }
    }

    // Refuse declared raster sizes before inflate/unpack so a tiny
    // FlateDecode payload cannot expand into a gigabyte sample buffer.
    let _ = image_size(dict)?;
    let pixels = doc.decode_stream(stream).ok()?;
    let png = encode_raster_png(doc, dict, &pixels)?;
    Some(("png", png))
}

fn encode_raster_png(doc: &Document<'_>, dict: &Dictionary, data: &[u8]) -> Option<Vec<u8>> {
    let (width, height) = image_size(dict)?;

    if is_image_mask(doc, dict) {
        return encode_image_mask(doc, dict, data, width, height);
    }

    let bpc = bits_per_component(dict)?;
    match resolve_color_space(doc, dict)? {
        ResolvedCs::Indexed {
            base,
            hival,
            lookup,
        } => encode_indexed(
            doc,
            dict,
            IndexedRaster {
                data,
                width,
                height,
                bpc,
                base,
                hival,
                lookup: &lookup,
            },
        ),
        ResolvedCs::Device(cs) => encode_device(doc, dict, data, width, height, bpc, cs),
    }
}

fn encode_image_mask(
    doc: &Document<'_>,
    dict: &Dictionary,
    data: &[u8],
    width: usize,
    height: usize,
) -> Option<Vec<u8>> {
    let bpc = dict
        .get(b"BitsPerComponent")
        .or_else(|| dict.get(b"BPC"))
        .map(|o| doc.deref(o))
        .and_then(Object::as_integer)
        .unwrap_or(1);
    if bpc != 1 {
        return None;
    }
    let samples = unpack_samples(data, width, height, 1, 1)?;
    let decode = decode_ranges(doc, dict, 1)?;
    let gray = map_samples_to_u8(&samples, 1, &decode);
    Some(encode_png(width, height, 0, &gray))
}

fn encode_device(
    doc: &Document<'_>,
    dict: &Dictionary,
    data: &[u8],
    width: usize,
    height: usize,
    bpc: u8,
    cs: ColorSpace,
) -> Option<Vec<u8>> {
    let components = cs.components();
    let samples = unpack_samples(data, width, height, components, bpc)?;
    let decode = decode_ranges(doc, dict, components)?;
    let mapped = map_samples_to_u8(&samples, bpc, &decode);
    match cs {
        ColorSpace::Gray => Some(encode_png(width, height, 0, &mapped)),
        ColorSpace::Rgb => Some(encode_png(width, height, 2, &mapped)),
        ColorSpace::Cmyk => Some(encode_png(width, height, 2, &cmyk_to_rgb(&mapped)?)),
    }
}

struct IndexedRaster<'a> {
    data: &'a [u8],
    width: usize,
    height: usize,
    bpc: u8,
    base: ColorSpace,
    hival: usize,
    lookup: &'a [u8],
}

fn encode_indexed(
    doc: &Document<'_>,
    dict: &Dictionary,
    img: IndexedRaster<'_>,
) -> Option<Vec<u8>> {
    if img.bpc == 16 {
        return None;
    }
    let palette = indexed_palette(img.base, img.hival, img.lookup)?;
    let row_bytes = packed_row_bytes(img.width, 1, img.bpc)?;
    let expected = row_bytes.checked_mul(img.height)?;
    if img.data.len() < expected {
        return None;
    }
    if indexed_decode_is_identity(doc, dict, img.bpc) {
        return Some(encode_indexed_png(
            img.width,
            img.height,
            img.bpc,
            &img.data[..expected],
            &palette,
        ));
    }

    let samples = unpack_samples(img.data, img.width, img.height, 1, img.bpc)?;
    // Indexed Decode maps onto palette indices, not the 0–1 colour range.
    let decode = indexed_decode_ranges(doc, dict, img.bpc)?;
    let mut rgb = Vec::with_capacity(img.width.checked_mul(img.height)?.checked_mul(3)?);
    let max_index = img.hival as f32;
    let max_sample = ((1u32 << img.bpc) - 1) as f32;
    for &sample in &samples {
        let t = sample as f32 / max_sample;
        let mapped = decode.0 + t * (decode.1 - decode.0);
        let index = mapped.round().clamp(0.0, max_index) as usize;
        let off = index.checked_mul(3)?;
        rgb.extend_from_slice(palette.get(off..off + 3)?);
    }
    Some(encode_png(img.width, img.height, 2, &rgb))
}

fn image_size(dict: &Dictionary) -> Option<(usize, usize)> {
    let width = image_dim(dict, b"Width", b"W")?;
    let height = image_dim(dict, b"Height", b"H")?;
    let pixels = width.checked_mul(height)?;
    (pixels <= MAX_IMAGE_PIXELS).then_some((width, height))
}

fn image_dim(dict: &Dictionary, key: &[u8], short: &[u8]) -> Option<usize> {
    let n = dict
        .get(key)
        .or_else(|| dict.get(short))
        .and_then(Object::as_integer)?;
    usize::try_from(n)
        .ok()
        .filter(|n| *n > 0 && *n <= MAX_IMAGE_DIM)
}

fn bits_per_component(dict: &Dictionary) -> Option<u8> {
    let bpc = dict
        .get(b"BitsPerComponent")
        .or_else(|| dict.get(b"BPC"))
        .and_then(Object::as_integer)
        .unwrap_or(8);
    match bpc {
        1 | 2 | 4 | 8 | 16 => Some(bpc as u8),
        _ => None,
    }
}

fn is_image_mask(doc: &Document<'_>, dict: &Dictionary) -> bool {
    dict.get(b"ImageMask")
        .or_else(|| dict.get(b"IM"))
        .map(|o| doc.deref(o))
        .and_then(Object::as_boolean)
        == Some(true)
}

#[derive(Clone, Copy)]
enum ColorSpace {
    Gray,
    Rgb,
    Cmyk,
}

impl ColorSpace {
    fn components(self) -> usize {
        match self {
            ColorSpace::Gray => 1,
            ColorSpace::Rgb => 3,
            ColorSpace::Cmyk => 4,
        }
    }
}

enum ResolvedCs {
    Device(ColorSpace),
    Indexed {
        base: ColorSpace,
        hival: usize,
        lookup: Vec<u8>,
    },
}

fn resolve_color_space(doc: &Document<'_>, dict: &Dictionary) -> Option<ResolvedCs> {
    let obj = dict.get(b"ColorSpace").or_else(|| dict.get(b"CS"))?;
    resolve_cs_object(doc, obj)
}

fn resolve_cs_object(doc: &Document<'_>, obj: &Object) -> Option<ResolvedCs> {
    match doc.deref(obj) {
        Object::Name(n) => device_cs_from_name(n).map(ResolvedCs::Device),
        Object::Array(arr) => {
            let name = doc.deref(arr.first()?).as_name_str()?;
            match name {
                "DeviceGray" | "G" => Some(ResolvedCs::Device(ColorSpace::Gray)),
                "DeviceRGB" | "RGB" => Some(ResolvedCs::Device(ColorSpace::Rgb)),
                "DeviceCMYK" | "CMYK" => Some(ResolvedCs::Device(ColorSpace::Cmyk)),
                "ICCBased" => icc_based_cs(doc, arr).map(ResolvedCs::Device),
                "Indexed" | "I" => resolve_indexed(doc, arr),
                _ => None,
            }
        }
        _ => None,
    }
}

fn device_cs_from_name(name: &[u8]) -> Option<ColorSpace> {
    match std::str::from_utf8(name).ok()? {
        "DeviceGray" | "G" => Some(ColorSpace::Gray),
        "DeviceRGB" | "RGB" => Some(ColorSpace::Rgb),
        "DeviceCMYK" | "CMYK" => Some(ColorSpace::Cmyk),
        _ => None,
    }
}

fn icc_based_cs(doc: &Document<'_>, arr: &[Object]) -> Option<ColorSpace> {
    let stream = doc.deref(arr.get(1)?).as_stream()?;
    let n = stream
        .dict
        .get(b"N")
        .map(|o| doc.deref(o))
        .and_then(Object::as_integer)?;
    match n {
        1 => Some(ColorSpace::Gray),
        3 => Some(ColorSpace::Rgb),
        4 => Some(ColorSpace::Cmyk),
        _ => None,
    }
}

fn resolve_indexed(doc: &Document<'_>, arr: &[Object]) -> Option<ResolvedCs> {
    let base = match resolve_cs_object(doc, arr.get(1)?)? {
        ResolvedCs::Device(cs) => cs,
        ResolvedCs::Indexed { .. } => return None,
    };
    let hival = doc.deref(arr.get(2)?).as_integer()?;
    let hival = usize::try_from(hival).ok().filter(|n| *n <= 255)?;
    let lookup = lookup_bytes(doc, arr.get(3)?)?;
    let needed = (hival + 1).checked_mul(base.components())?;
    if lookup.len() < needed {
        return None;
    }
    Some(ResolvedCs::Indexed {
        base,
        hival,
        lookup,
    })
}

fn lookup_bytes(doc: &Document<'_>, obj: &Object) -> Option<Vec<u8>> {
    match doc.deref(obj) {
        Object::String(s) => Some(s.clone()),
        Object::Stream(s) => doc.decode_stream(s).ok(),
        _ => None,
    }
}

fn indexed_palette(base: ColorSpace, hival: usize, lookup: &[u8]) -> Option<Vec<u8>> {
    let n = base.components();
    let entries = hival.checked_add(1)?;
    let needed = entries.checked_mul(n)?;
    let table = lookup.get(..needed)?;
    let mut palette = Vec::with_capacity(entries.checked_mul(3)?);
    match base {
        ColorSpace::Gray => {
            for &g in table {
                palette.extend_from_slice(&[g, g, g]);
            }
        }
        ColorSpace::Rgb => palette.extend_from_slice(table),
        ColorSpace::Cmyk => palette.extend_from_slice(&cmyk_to_rgb(table)?),
    }
    Some(palette)
}

fn decode_ranges(
    doc: &Document<'_>,
    dict: &Dictionary,
    components: usize,
) -> Option<Vec<(f32, f32)>> {
    let Some(obj) = dict.get(b"Decode").or_else(|| dict.get(b"D")) else {
        return Some(vec![(0.0, 1.0); components]);
    };
    let arr = doc.deref(obj).as_array()?;
    if arr.len() < components.checked_mul(2)? {
        return None;
    }
    let mut out = Vec::with_capacity(components);
    for i in 0..components {
        let dmin = number(doc, &arr[i * 2])?;
        let dmax = number(doc, &arr[i * 2 + 1])?;
        out.push((dmin, dmax));
    }
    Some(out)
}

fn indexed_decode_is_identity(doc: &Document<'_>, dict: &Dictionary, bpc: u8) -> bool {
    match indexed_decode_ranges(doc, dict, bpc) {
        Some((dmin, dmax)) => {
            let max = ((1u32 << bpc) - 1) as f32;
            dmin == 0.0 && dmax == max
        }
        None => false,
    }
}

fn indexed_decode_ranges(doc: &Document<'_>, dict: &Dictionary, bpc: u8) -> Option<(f32, f32)> {
    let max = ((1u32 << bpc) - 1) as f32;
    let Some(obj) = dict.get(b"Decode").or_else(|| dict.get(b"D")) else {
        return Some((0.0, max));
    };
    let arr = doc.deref(obj).as_array()?;
    if arr.len() < 2 {
        return None;
    }
    Some((number(doc, &arr[0])?, number(doc, &arr[1])?))
}

fn number(doc: &Document<'_>, obj: &Object) -> Option<f32> {
    match doc.deref(obj) {
        Object::Integer(i) => Some(*i as f32),
        Object::Real(r) => Some(*r),
        _ => None,
    }
}

fn packed_row_bytes(width: usize, components: usize, bpc: u8) -> Option<usize> {
    let bits = width.checked_mul(components)?.checked_mul(bpc as usize)?;
    Some(bits.checked_add(7)? / 8)
}

fn unpack_samples(
    data: &[u8],
    width: usize,
    height: usize,
    components: usize,
    bpc: u8,
) -> Option<Vec<u16>> {
    let row_bytes = packed_row_bytes(width, components, bpc)?;
    let expected = row_bytes.checked_mul(height)?;
    if data.len() < expected {
        return None;
    }
    let per_row = width.checked_mul(components)?;
    let mut out = Vec::with_capacity(per_row.checked_mul(height)?);
    for row in 0..height {
        let row_data = &data[row * row_bytes..(row + 1) * row_bytes];
        if bpc == 8 {
            for &b in row_data.iter().take(per_row) {
                out.push(b as u16);
            }
        } else if bpc == 16 {
            for sample in row_data.chunks_exact(2).take(per_row) {
                out.push(u16::from_be_bytes([sample[0], sample[1]]));
            }
        } else {
            let mut bit = 0usize;
            for _ in 0..per_row {
                out.push(read_bits(row_data, bit, bpc)?);
                bit += bpc as usize;
            }
        }
    }
    Some(out)
}

fn read_bits(row: &[u8], bit: usize, bpc: u8) -> Option<u16> {
    let mut value = 0u16;
    for i in 0..bpc as usize {
        let pos = bit + i;
        let byte = *row.get(pos / 8)?;
        let shift = 7 - (pos % 8);
        value = (value << 1) | u16::from((byte >> shift) & 1);
    }
    Some(value)
}

fn map_samples_to_u8(samples: &[u16], bpc: u8, decode: &[(f32, f32)]) -> Vec<u8> {
    let max = ((1u32 << bpc) - 1) as f32;
    let components = decode.len();
    let mut out = Vec::with_capacity(samples.len());
    for (i, &sample) in samples.iter().enumerate() {
        let (dmin, dmax) = decode[i % components];
        let t = sample as f32 / max;
        let y = dmin + t * (dmax - dmin);
        out.push((y.clamp(0.0, 1.0) * 255.0).round() as u8);
    }
    out
}

fn cmyk_to_rgb(data: &[u8]) -> Option<Vec<u8>> {
    let pixels = data.len().checked_div(4)?;
    let mut out = Vec::with_capacity(pixels.checked_mul(3)?);
    for cmyk in data.chunks_exact(4) {
        let c = cmyk[0] as u16;
        let m = cmyk[1] as u16;
        let y = cmyk[2] as u16;
        let k = cmyk[3] as u16;
        out.push((255u16.saturating_sub((c + k).min(255))) as u8);
        out.push((255u16.saturating_sub((m + k).min(255))) as u8);
        out.push((255u16.saturating_sub((y + k).min(255))) as u8);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf::test_pdf::{load_minimal_doc, load_minimal_doc_str, zlib_stored};

    struct DecodedPng {
        width: usize,
        height: usize,
        bit_depth: u8,
        color_type: u8,
        palette: Vec<u8>,
        packed: Vec<u8>,
    }

    fn decode_png(bytes: &[u8]) -> DecodedPng {
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
        let mut i = 8usize;
        let mut width = 0usize;
        let mut height = 0usize;
        let mut bit_depth = 0u8;
        let mut color_type = 0u8;
        let mut palette = Vec::new();
        let mut idat = Vec::new();
        while i + 8 <= bytes.len() {
            let len = u32::from_be_bytes(bytes[i..i + 4].try_into().unwrap()) as usize;
            let kind = &bytes[i + 4..i + 8];
            let data = &bytes[i + 8..i + 8 + len];
            match kind {
                b"IHDR" => {
                    width = u32::from_be_bytes(data[0..4].try_into().unwrap()) as usize;
                    height = u32::from_be_bytes(data[4..8].try_into().unwrap()) as usize;
                    bit_depth = data[8];
                    color_type = data[9];
                }
                b"PLTE" => palette = data.to_vec(),
                b"IDAT" => idat.extend_from_slice(data),
                b"IEND" => break,
                _ => {}
            }
            i += 12 + len;
        }
        let inflated = inflate_stored_zlib(&idat);
        let row_len = png_row_bytes(width, bit_depth, color_type);
        let mut packed = Vec::with_capacity(row_len * height);
        for row in 0..height {
            let start = row * (row_len + 1);
            assert_eq!(inflated[start], 0);
            packed.extend_from_slice(&inflated[start + 1..start + 1 + row_len]);
        }
        DecodedPng {
            width,
            height,
            bit_depth,
            color_type,
            palette,
            packed,
        }
    }

    fn png_row_bytes(width: usize, bit_depth: u8, color_type: u8) -> usize {
        let bits = match color_type {
            2 => width * 3 * bit_depth as usize,
            _ => width * bit_depth as usize,
        };
        (bits + 7) / 8
    }

    fn inflate_stored_zlib(data: &[u8]) -> Vec<u8> {
        assert!(data.len() >= 6);
        let mut i = 2usize;
        let mut out = Vec::new();
        loop {
            let hdr = data[i];
            i += 1;
            let len = u16::from_le_bytes(data[i..i + 2].try_into().unwrap()) as usize;
            i += 4;
            out.extend_from_slice(&data[i..i + len]);
            i += len;
            if hdr & 1 == 1 {
                break;
            }
        }
        out
    }

    fn png_gray8(png: &DecodedPng) -> Vec<u8> {
        assert_eq!(png.color_type, 0);
        assert_eq!(png.bit_depth, 8);
        png.packed.clone()
    }

    fn png_rgb8(png: &DecodedPng) -> Vec<u8> {
        match png.color_type {
            2 => {
                assert_eq!(png.bit_depth, 8);
                png.packed.clone()
            }
            3 => expand_indexed(png),
            0 => {
                let gray = if png.bit_depth == 8 {
                    png.packed.clone()
                } else {
                    unpack_png_gray(png)
                };
                let mut rgb = Vec::with_capacity(gray.len() * 3);
                for g in gray {
                    rgb.extend_from_slice(&[g, g, g]);
                }
                rgb
            }
            other => panic!("unexpected color type {other}"),
        }
    }

    fn unpack_png_gray(png: &DecodedPng) -> Vec<u8> {
        let samples = unpack_samples(&png.packed, png.width, png.height, 1, png.bit_depth).unwrap();
        map_samples_to_u8(&samples, png.bit_depth, &[(0.0, 1.0)])
    }

    fn expand_indexed(png: &DecodedPng) -> Vec<u8> {
        let samples = unpack_samples(&png.packed, png.width, png.height, 1, png.bit_depth).unwrap();
        let mut rgb = Vec::with_capacity(samples.len() * 3);
        for sample in samples {
            let off = sample as usize * 3;
            rgb.extend_from_slice(&png.palette[off..off + 3]);
        }
        rgb
    }

    fn extract_png(doc: &Document<'_>, id: ObjectId) -> DecodedPng {
        let (ext, bytes) = extract_image(doc, id).unwrap();
        assert_eq!(ext, "png");
        decode_png(&bytes)
    }

    fn raw_image(dict: &str, data: &[u8]) -> Vec<u8> {
        let mut obj = format!("<<{dict}/Length {}>>\nstream\n", data.len()).into_bytes();
        obj.extend_from_slice(data);
        obj.extend_from_slice(b"\nendstream");
        obj
    }

    #[test]
    fn page_xobject_refs_handles_direct_dict() {
        let mut res = Dictionary::new();
        let mut xobj = Dictionary::new();
        xobj.insert(b"Im1".to_vec(), Object::Reference(ObjectId(7, 0)));
        res.insert(b"XObject".to_vec(), Object::Dictionary(xobj));
        let doc = load_minimal_doc_str(&[]);
        let refs = page_xobject_refs(&doc, &res);
        assert_eq!(refs.get(b"Im1".as_slice()), Some(&ObjectId(7, 0)));
    }

    #[test]
    fn page_xobject_refs_handles_indirect_dict() {
        let doc = load_minimal_doc_str(&[(4, "<</Im1 7 0 R>>")]);
        let mut res = Dictionary::new();
        res.insert(b"XObject".to_vec(), Object::Reference(ObjectId(4, 0)));
        let refs = page_xobject_refs(&doc, &res);
        assert_eq!(refs.get(b"Im1".as_slice()), Some(&ObjectId(7, 0)));
    }

    #[test]
    fn page_xobject_refs_returns_empty_when_missing_or_wrong_shape() {
        let doc = load_minimal_doc_str(&[]);
        assert!(page_xobject_refs(&doc, &Dictionary::new()).is_empty());
        let mut res = Dictionary::new();
        res.insert(b"XObject".to_vec(), Object::Integer(0));
        assert!(page_xobject_refs(&doc, &res).is_empty());
        // Reference to a non-dict object also yields empty.
        let mut res = Dictionary::new();
        res.insert(b"XObject".to_vec(), Object::Reference(ObjectId(999, 0)));
        assert!(page_xobject_refs(&doc, &res).is_empty());
    }

    #[test]
    fn extract_image_passes_through_jpeg() {
        // 5-byte stream pretending to be JPEG bytes.
        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Filter/DCTDecode/Length 5>>\nstream\nHELLO\nendstream",
        )]);
        let (ext, bytes) = extract_image(&doc, ObjectId(7, 0)).unwrap();
        assert_eq!(ext, "jpg");
        assert_eq!(bytes, b"HELLO");
    }

    #[test]
    fn extract_image_passes_through_jpx_in_array_filter() {
        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Filter [/JPXDecode]/Length 5>>\nstream\nHELLO\nendstream",
        )]);
        let (ext, _bytes) = extract_image(&doc, ObjectId(7, 0)).unwrap();
        assert_eq!(ext, "jp2");
    }

    #[test]
    fn extract_image_rejects_form_xobject() {
        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Form/Filter/DCTDecode/Length 0>>\nstream\n\nendstream",
        )]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());
    }

    #[test]
    fn extract_image_rejects_unsupported_filter() {
        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Filter/FlateDecode/Length 0>>\nstream\n\nendstream",
        )]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());
    }

    #[test]
    fn extract_image_converts_raw_rgb_raster_to_png() {
        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Width 2/Height 1/ColorSpace/DeviceRGB/BitsPerComponent 8/Length 6>>\nstream\nABCDEF\nendstream",
        )]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png.color_type, 2);
        assert_eq!(png_rgb8(&png), b"ABCDEF");
    }

    #[test]
    fn extract_image_converts_flate_gray_raster_to_png() {
        let pixels = b"ABCD";
        let zlib = zlib_stored(pixels);
        let mut obj = format!(
            "<</Subtype/Image/Width 2/Height 2/ColorSpace/DeviceGray/BitsPerComponent 8/Filter/FlateDecode/Length {}>>\nstream\n",
            zlib.len()
        )
        .into_bytes();
        obj.extend_from_slice(&zlib);
        obj.extend_from_slice(b"\nendstream");
        let doc = load_minimal_doc(&[(7, &obj)]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png.color_type, 0);
        assert_eq!(png_gray8(&png), b"ABCD");
    }

    #[test]
    fn extract_image_decodes_filter_chain_before_jpeg_passthrough() {
        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Filter [/ASCIIHexDecode /DCTDecode]/Length 5>>\nstream\n4869>\nendstream",
        )]);
        let (ext, bytes) = extract_image(&doc, ObjectId(7, 0)).unwrap();
        assert_eq!(ext, "jpg");
        assert_eq!(bytes, b"Hi");
    }

    #[test]
    fn extract_image_converts_cmyk_raster_to_rgb_png() {
        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/W 1/H 1/CS/DeviceCMYK/BPC 8/Length 4>>\nstream\nAAAA\nendstream",
        )]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png.color_type, 2);
        // A=65; 255-min(65+65,255)=125
        assert_eq!(png_rgb8(&png), vec![125, 125, 125]);
    }

    #[test]
    fn extract_image_decodes_one_bit_rgb() {
        // One RGB pixel, 1 bit/component: R=1,G=0,B=1 packed into 0b1010_0000.
        let obj = raw_image(
            "/Subtype/Image/Width 1/Height 1/ColorSpace/DeviceRGB/BitsPerComponent 1",
            &[0b1010_0000],
        );
        let doc = load_minimal_doc(&[(7, &obj)]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png_rgb8(&png), vec![255, 0, 255]);
    }

    #[test]
    fn extract_image_decodes_two_bit_gray() {
        // Four 2-bit samples 0,1,2,3 packed as 0b00_01_10_11.
        let obj = raw_image(
            "/Subtype/Image/Width 4/Height 1/ColorSpace/DeviceGray/BitsPerComponent 2",
            &[0b0001_1011],
        );
        let doc = load_minimal_doc(&[(7, &obj)]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png_gray8(&png), vec![0, 85, 170, 255]);
    }

    #[test]
    fn extract_image_decodes_four_bit_gray_with_row_padding() {
        // Width 3 at 4-bit needs 12 bits, so each row is 2 bytes with a pad nibble.
        let obj = raw_image(
            "/Subtype/Image/Width 3/Height 2/ColorSpace/DeviceGray/BitsPerComponent 4",
            &[0x0F, 0xA0, 0x12, 0x30],
        );
        let doc = load_minimal_doc(&[(7, &obj)]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png_gray8(&png), vec![0, 255, 170, 17, 34, 51]);
    }

    #[test]
    fn extract_image_downsamples_sixteen_bit_gray_and_rgb() {
        let gray = raw_image(
            "/Subtype/Image/Width 3/Height 1/ColorSpace/DeviceGray/BitsPerComponent 16",
            &[0x00, 0x00, 0x80, 0x00, 0xFF, 0xFF],
        );
        let doc = load_minimal_doc(&[(7, &gray)]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png_gray8(&png), vec![0, 128, 255]);

        let rgb = raw_image(
            "/Subtype/Image/Width 1/Height 1/ColorSpace/DeviceRGB/BitsPerComponent 16",
            &[0xFF, 0xFF, 0x00, 0x00, 0x80, 0x00],
        );
        let doc = load_minimal_doc(&[(7, &rgb)]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png_rgb8(&png), vec![255, 0, 128]);
    }

    #[test]
    fn extract_image_honors_decode_array_on_gray() {
        let obj = raw_image(
            "/Subtype/Image/Width 2/Height 1/ColorSpace/DeviceGray/BitsPerComponent 8/Decode [1 0]",
            &[0, 255],
        );
        let doc = load_minimal_doc(&[(7, &obj)]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png_gray8(&png), vec![255, 0]);
    }

    #[test]
    fn extract_image_renders_image_mask_as_grayscale() {
        let obj = raw_image(
            "/Subtype/Image/Width 8/Height 1/ImageMask true/BitsPerComponent 1",
            &[0b0100_1110],
        );
        let doc = load_minimal_doc(&[(7, &obj)]);
        let png = extract_png(&doc, ObjectId(7, 0));
        // Default Decode [0 1]: 0 paints black, 1 stays white.
        assert_eq!(png_gray8(&png), vec![0, 255, 0, 0, 255, 255, 255, 0]);

        let obj = raw_image(
            "/Subtype/Image/Width 8/Height 1/ImageMask true/Decode [1 0]",
            &[0b0100_1110],
        );
        let doc = load_minimal_doc(&[(7, &obj)]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png_gray8(&png), vec![255, 0, 255, 255, 0, 0, 0, 255]);
    }

    #[test]
    fn extract_image_decodes_indexed_rgb_string_lookup() {
        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Width 2/Height 1/ColorSpace [/Indexed /DeviceRGB 1 <000000FF0000>]/BitsPerComponent 8/Length 2>>\nstream\n\x00\x01\nendstream",
        )]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png.color_type, 3);
        assert_eq!(png.palette, vec![0, 0, 0, 255, 0, 0]);
        assert_eq!(png_rgb8(&png), vec![0, 0, 0, 255, 0, 0]);
    }

    #[test]
    fn extract_image_decodes_indexed_stream_lookup_and_subbyte_indices() {
        let lookup = zlib_stored(&[0, 0, 0, 0, 255, 0, 0, 0, 255]);
        let mut pal =
            format!("<</Filter/FlateDecode/Length {}>>\nstream\n", lookup.len()).into_bytes();
        pal.extend_from_slice(&lookup);
        pal.extend_from_slice(b"\nendstream");

        // 4-bit indices 0,1,2,0 packed as 0x01 0x20.
        let img = raw_image(
            "/Subtype/Image/Width 4/Height 1/ColorSpace [/Indexed /DeviceRGB 2 8 0 R]/BitsPerComponent 4",
            &[0x01, 0x20],
        );
        let doc = load_minimal_doc(&[(7, &img), (8, &pal)]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png.color_type, 3);
        assert_eq!(png.bit_depth, 4);
        assert_eq!(png_rgb8(&png), vec![0, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0]);
    }

    #[test]
    fn extract_image_decodes_indexed_gray_and_cmyk_bases() {
        let gray = raw_image(
            "/Subtype/Image/Width 2/Height 1/ColorSpace [/Indexed /DeviceGray 1 <00FF>]/BitsPerComponent 8",
            &[0, 1],
        );
        let doc = load_minimal_doc(&[(7, &gray)]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png.palette, vec![0, 0, 0, 255, 255, 255]);
        assert_eq!(png_rgb8(&png), vec![0, 0, 0, 255, 255, 255]);

        // CMYK cyan and white.
        let cmyk = raw_image(
            "/Subtype/Image/Width 2/Height 1/ColorSpace [/I /DeviceCMYK 1 <FF000000 00000000>]/BitsPerComponent 8",
            &[0, 1],
        );
        let doc = load_minimal_doc(&[(7, &cmyk)]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png_rgb8(&png), vec![0, 255, 255, 255, 255, 255]);
    }

    #[test]
    fn extract_image_expands_indexed_when_decode_remaps_indices() {
        let obj = raw_image(
            "/Subtype/Image/Width 2/Height 1/ColorSpace [/Indexed /DeviceRGB 1 <000000FF0000>]/BitsPerComponent 8/Decode [255 0]",
            &[0, 255],
        );
        let doc = load_minimal_doc(&[(7, &obj)]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png.color_type, 2);
        assert_eq!(png_rgb8(&png), vec![255, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn extract_image_maps_iccbased_n_to_device_spaces() {
        let icc_rgb = b"<</N 3/Length 0>>\nstream\n\nendstream";
        let img = raw_image(
            "/Subtype/Image/Width 1/Height 1/ColorSpace [/ICCBased 8 0 R]/BitsPerComponent 8",
            b"RGB",
        );
        let doc = load_minimal_doc(&[(7, &img), (8, icc_rgb)]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png_rgb8(&png), b"RGB");

        let icc_cmyk = b"<</N 4/Length 0>>\nstream\n\nendstream";
        let img = raw_image(
            "/Subtype/Image/Width 1/Height 1/ColorSpace [/ICCBased 8 0 R]/BitsPerComponent 8",
            &[0, 0, 0, 0],
        );
        let doc = load_minimal_doc(&[(7, &img), (8, icc_cmyk)]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png_rgb8(&png), vec![255, 255, 255]);

        let icc_gray = b"<</N 1/Length 0>>\nstream\n\nendstream";
        let img = raw_image(
            "/Subtype/Image/Width 1/Height 1/ColorSpace [/ICCBased 8 0 R]/BitsPerComponent 8",
            b"G",
        );
        let doc = load_minimal_doc(&[(7, &img), (8, icc_gray)]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png_gray8(&png), b"G");
    }

    #[test]
    fn extract_image_decodes_one_and_two_bit_indexed() {
        // 1-bit indices 0,1,1,0
        let obj = raw_image(
            "/Subtype/Image/Width 4/Height 1/ColorSpace [/Indexed /DeviceRGB 1 <000000FFFFFF>]/BitsPerComponent 1",
            &[0b0110_0000],
        );
        let doc = load_minimal_doc(&[(7, &obj)]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png.bit_depth, 1);
        assert_eq!(
            png_rgb8(&png),
            vec![0, 0, 0, 255, 255, 255, 255, 255, 255, 0, 0, 0]
        );

        // 2-bit indices 0,1,2,3 with a four-entry gray palette.
        let obj = raw_image(
            "/Subtype/Image/Width 4/Height 1/ColorSpace [/Indexed /DeviceGray 3 <00 55 AA FF>]/BitsPerComponent 2",
            &[0b0001_1011],
        );
        let doc = load_minimal_doc(&[(7, &obj)]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png.bit_depth, 2);
        assert_eq!(
            png_rgb8(&png),
            vec![0, 0, 0, 0x55, 0x55, 0x55, 0xAA, 0xAA, 0xAA, 255, 255, 255]
        );
    }

    #[test]
    fn extract_image_resolves_indirect_color_space() {
        let img = raw_image(
            "/Subtype/Image/Width 1/Height 1/ColorSpace 8 0 R/BitsPerComponent 8",
            b"Z",
        );
        let doc = load_minimal_doc(&[(7, &img), (8, b"/DeviceGray")]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png_gray8(&png), b"Z");

        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Width 1/Height 1/ColorSpace [/DeviceRGB]/BitsPerComponent 8/Length 3>>\nstream\nRGB\nendstream",
        )]);
        let png = extract_png(&doc, ObjectId(7, 0));
        assert_eq!(png_rgb8(&png), b"RGB");
    }

    #[test]
    fn extract_image_rejects_unsupported_raster_shapes() {
        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Width 1/Height 1/ColorSpace/DeviceRGB/BitsPerComponent 3/Length 1>>\nstream\nA\nendstream",
        )]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());

        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Width 1/Height 1/ColorSpace/Indexed/BitsPerComponent 8/Length 1>>\nstream\nA\nendstream",
        )]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());

        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Width 1/Height 1/ColorSpace [/Indexed /Lab 1 <000000>]/BitsPerComponent 8/Length 1>>\nstream\n\x00\nendstream",
        )]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());

        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Width 1/Height 1/ColorSpace/DeviceGray/BitsPerComponent 16/Length 1>>\nstream\nA\nendstream",
        )]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());

        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Width 1/Height 1/ImageMask true/BitsPerComponent 8/Length 1>>\nstream\nA\nendstream",
        )]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());

        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Width 1/Height 1/ColorSpace [/Indexed /DeviceRGB 1 <0000>]/BitsPerComponent 8/Length 1>>\nstream\n\x00\nendstream",
        )]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());

        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Width 1/Height 1/ColorSpace [/Indexed /DeviceRGB 1 <000000FF0000>]/BitsPerComponent 16/Length 2>>\nstream\nAA\nendstream",
        )]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());

        let icc = b"<</N 2/Length 0>>\nstream\n\nendstream";
        let img = raw_image(
            "/Subtype/Image/Width 1/Height 1/ColorSpace [/ICCBased 8 0 R]/BitsPerComponent 8",
            b"AB",
        );
        let doc = load_minimal_doc(&[(7, &img), (8, icc)]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());

        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Width 1/Height 1/ColorSpace [/Indexed /DeviceRGB 1 42]/BitsPerComponent 8/Length 1>>\nstream\n\x00\nendstream",
        )]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());

        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Width 1/Height 1/ColorSpace/DeviceGray/BitsPerComponent 8/Decode [0]/Length 1>>\nstream\nA\nendstream",
        )]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());

        let icc = b"<</Length 0>>\nstream\n\nendstream";
        let img = raw_image(
            "/Subtype/Image/Width 1/Height 1/ColorSpace [/ICCBased 8 0 R]/BitsPerComponent 8",
            b"A",
        );
        let doc = load_minimal_doc(&[(7, &img), (8, icc)]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());

        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Width 1/Height 1/ColorSpace [/Indexed /DeviceRGB 256 <00>]/BitsPerComponent 8/Length 1>>\nstream\n\x00\nendstream",
        )]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());

        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Width 1/Height 1/ColorSpace [/Indexed [/Indexed /DeviceRGB 0 <000000>] 0 <00>]/BitsPerComponent 8/Length 1>>\nstream\n\x00\nendstream",
        )]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());

        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Width 1/Height 1/ColorSpace/DeviceGray/BitsPerComponent 8/Decode /Bad/Length 1>>\nstream\nA\nendstream",
        )]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());

        let obj = raw_image(
            "/Subtype/Image/Width 9/Height 1/ImageMask true",
            &[0b1000_0000],
        );
        let doc = load_minimal_doc(&[(7, &obj)]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());
    }

    #[test]
    fn extract_image_rejects_declared_size_before_unpack() {
        // 70_000×1 8-bit gray needs 70_000 packed bytes. Without the dim
        // cap that would unpack; the cap must refuse before decode.
        let data = vec![0u8; 70_000];
        let obj = raw_image(
            "/Subtype/Image/Width 70000/Height 1/ColorSpace/DeviceGray/BitsPerComponent 8",
            &data,
        );
        let doc = load_minimal_doc(&[(7, &obj)]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());

        let mut dict = Dictionary::new();
        dict.insert(b"Width".to_vec(), Object::Integer(10_000));
        dict.insert(b"Height".to_vec(), Object::Integer(10_000));
        dict.insert(b"ColorSpace".to_vec(), Object::Name(b"DeviceGray".to_vec()));
        dict.insert(b"BitsPerComponent".to_vec(), Object::Integer(8));
        // 10_000² = 100 MP, over MAX_IMAGE_PIXELS.
        assert!(encode_raster_png(&doc, &dict, &[]).is_none());
    }

    #[test]
    fn extract_image_rejects_invalid_raster_metadata() {
        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Width 2/Height 1/ColorSpace/DeviceRGB/BitsPerComponent 8/Length 3>>\nstream\nABC\nendstream",
        )]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());

        let doc = load_minimal_doc_str(&[]);
        let mut dict = Dictionary::new();
        dict.insert(b"Width".to_vec(), Object::Integer(u32::MAX as i64 + 1));
        dict.insert(b"Height".to_vec(), Object::Integer(1));
        dict.insert(b"ColorSpace".to_vec(), Object::Name(b"DeviceGray".to_vec()));
        assert!(encode_raster_png(&doc, &dict, &[]).is_none());

        let mut dict = Dictionary::new();
        dict.insert(b"Width".to_vec(), Object::Integer(1));
        dict.insert(b"Height".to_vec(), Object::Integer(1));
        dict.insert(
            b"ColorSpace".to_vec(),
            Object::Array(vec![Object::Integer(0)]),
        );
        assert!(encode_raster_png(&doc, &dict, &[0]).is_none());

        let mut dict = Dictionary::new();
        dict.insert(b"Width".to_vec(), Object::Integer(1));
        dict.insert(b"Height".to_vec(), Object::Integer(1));
        dict.insert(b"ColorSpace".to_vec(), Object::Integer(0));
        assert!(encode_raster_png(&doc, &dict, &[0]).is_none());
    }

    #[test]
    fn png_helpers_handle_empty_payloads() {
        let png = encode_png(0, 0, 0, &[]);
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"));
        assert_eq!(
            zlib_stored(&[]),
            vec![0x78, 0x01, 1, 0, 0, 0xFF, 0xFF, 0, 0, 0, 1]
        );
    }

    #[test]
    fn extract_image_accepts_multi_element_jpx_filter_chain() {
        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Filter [/ASCIIHexDecode /JPXDecode]/Length 5>>\nstream\n4869>\nendstream",
        )]);
        let (ext, bytes) = extract_image(&doc, ObjectId(7, 0)).unwrap();
        assert_eq!(ext, "jp2");
        assert_eq!(bytes, b"Hi");
    }

    #[test]
    fn extract_image_returns_none_for_missing_object() {
        let doc = load_minimal_doc_str(&[]);
        assert!(extract_image(&doc, ObjectId(99, 0)).is_none());
    }

    #[test]
    fn extract_image_returns_none_when_object_is_not_a_stream() {
        // Object exists but is a plain dictionary, not a stream.
        let doc = load_minimal_doc_str(&[(7, "<</Subtype/Image>>")]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());
    }

    #[test]
    fn extract_image_returns_none_without_subtype() {
        // Stream object missing /Subtype — second `?` chain bails.
        let doc =
            load_minimal_doc_str(&[(7, "<</Filter/DCTDecode/Length 0>>\nstream\n\nendstream")]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());
    }

    #[test]
    fn extract_image_returns_none_without_filter() {
        // Image XObject with no /Filter — the pass-through path requires one.
        let doc = load_minimal_doc_str(&[(7, "<</Subtype/Image/Length 0>>\nstream\n\nendstream")]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());
    }

    #[test]
    fn extract_image_returns_none_when_filter_array_first_is_not_name() {
        // /Filter is a single-element array but the element isn't a Name.
        let doc = load_minimal_doc_str(&[(
            7,
            "<</Subtype/Image/Filter [42]/Length 0>>\nstream\n\nendstream",
        )]);
        assert!(extract_image(&doc, ObjectId(7, 0)).is_none());
    }
}
