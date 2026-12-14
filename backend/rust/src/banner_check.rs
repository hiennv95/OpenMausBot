pub(crate) const MAX_BYTES: usize = 400 * 1024;
const MAX_SIDE: u32 = 1600;

const PNG_SIGNATURE: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const PNG_KEEP: &[&str] = &[
    "IHDR", "PLTE", "tRNS", "gAMA", "cHRM", "sRGB", "sBIT", "bKGD", "IDAT", "IEND",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BannerRefusal {
    Format,
    Size,
    Dimensions,
    Animated,
    Damaged,
}

#[derive(Debug, PartialEq)]
pub(crate) struct CheckedBanner {
    pub bytes: Vec<u8>,
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
}

enum Failure {
    Animated,
    Damaged,
}

pub(crate) fn banner_mime(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(PNG_SIGNATURE) {
        Some("image/png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("image/jpeg")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

fn u32be(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().expect("checked bounds"))
}

fn u16be(bytes: &[u8], at: usize) -> u32 {
    u32::from(u16::from_be_bytes(
        bytes[at..at + 2].try_into().expect("checked bounds"),
    ))
}

fn u32le(bytes: &[u8], at: usize) -> usize {
    u32::from_le_bytes(bytes[at..at + 4].try_into().expect("checked bounds")) as usize
}

fn clean_png(bytes: &[u8], keep_profile: bool) -> Result<CheckedBanner, Failure> {
    let mut kept: Vec<u8> = PNG_SIGNATURE.to_vec();
    let (mut at, mut width, mut height, mut ended, mut first) = (8, 0, 0, false, true);
    while at < bytes.len() {
        if at + 12 > bytes.len() {
            return Err(Failure::Damaged);
        }
        let length = u32be(bytes, at) as usize;
        let kind = &bytes[at + 4..at + 8];
        if !kind.iter().all(|byte| byte.is_ascii_alphabetic()) {
            return Err(Failure::Damaged);
        }
        let end = at + 12 + length;
        if length > bytes.len() || end > bytes.len() {
            return Err(Failure::Damaged);
        }
        let kind = std::str::from_utf8(kind).expect("ascii chunk type");
        if first && kind != "IHDR" {
            return Err(Failure::Damaged);
        }
        if kind == "IHDR" {
            if length != 13 {
                return Err(Failure::Damaged);
            }
            width = u32be(bytes, at + 8);
            height = u32be(bytes, at + 12);
        }
        if matches!(kind, "acTL" | "fcTL" | "fdAT") {
            return Err(Failure::Animated);
        }
        if PNG_KEEP.contains(&kind) || (keep_profile && kind == "iCCP") {
            kept.extend_from_slice(&bytes[at..end]);
        } else if kind.as_bytes()[0].is_ascii_uppercase() {
            return Err(Failure::Damaged);
        }
        first = false;
        at = end;
        if kind == "IEND" {
            ended = true;
            break;
        }
    }
    if !ended || width == 0 || height == 0 {
        return Err(Failure::Damaged);
    }
    Ok(CheckedBanner {
        bytes: kept,
        mime: "image/png",
        width,
        height,
    })
}

fn drop_jpeg_segment(marker: u8) -> bool {
    marker == 0xfe || ((0xe1..=0xef).contains(&marker) && marker != 0xee)
}

fn clean_jpeg(bytes: &[u8], keep_profile: bool) -> Result<CheckedBanner, Failure> {
    const SOF: &[u8] = &[
        0xc0, 0xc1, 0xc2, 0xc3, 0xc5, 0xc6, 0xc7, 0xc9, 0xca, 0xcb, 0xcd, 0xce, 0xcf,
    ];
    let mut kept: Vec<u8> = bytes[..2].to_vec();
    let (mut at, mut width, mut height, mut ended, mut frames) = (2, 0, 0, false, 0);
    while at < bytes.len() {
        if bytes[at] != 0xff {
            return Err(Failure::Damaged);
        }
        while at < bytes.len() && bytes[at] == 0xff {
            at += 1;
        }
        if at >= bytes.len() {
            return Err(Failure::Damaged);
        }
        let marker = bytes[at];
        at += 1;
        if marker == 0xd9 {
            kept.extend_from_slice(&[0xff, 0xd9]);
            ended = true;
            break;
        }
        if (0xd0..=0xd7).contains(&marker) || marker == 0x01 {
            kept.extend_from_slice(&[0xff, marker]);
            continue;
        }
        if at + 2 > bytes.len() {
            return Err(Failure::Damaged);
        }
        let length = u16be(bytes, at) as usize;
        let end = at + length;
        if length < 2 || end > bytes.len() {
            return Err(Failure::Damaged);
        }
        if SOF.contains(&marker) {
            if length < 7 {
                return Err(Failure::Damaged);
            }
            height = u16be(bytes, at + 3);
            width = u16be(bytes, at + 5);
            frames += 1;
        }
        let profile =
            keep_profile && marker == 0xe2 && bytes[at + 2..].starts_with(b"ICC_PROFILE\0");
        if profile || !drop_jpeg_segment(marker) {
            kept.extend_from_slice(&[0xff, marker]);
            kept.extend_from_slice(&bytes[at..end]);
        }
        at = end;
        if marker != 0xda {
            continue;
        }
        let start = at;
        while at < bytes.len() {
            if bytes[at] == 0xff
                && at + 1 < bytes.len()
                && bytes[at + 1] != 0x00
                && !(0xd0..=0xd7).contains(&bytes[at + 1])
            {
                break;
            }
            at += 1;
        }
        kept.extend_from_slice(&bytes[start..at]);
    }
    if !ended || width == 0 || height == 0 || frames != 1 {
        return Err(Failure::Damaged);
    }
    Ok(CheckedBanner {
        bytes: kept,
        mime: "image/jpeg",
        width,
        height,
    })
}

fn clean_webp(bytes: &[u8], keep_profile: bool) -> Result<CheckedBanner, Failure> {
    const ICC: u8 = 0x20;
    const EXIF: u8 = 0x08;
    const XMP: u8 = 0x04;
    const ANIMATION: u8 = 0x02;
    let riff = u32le(bytes, 4);
    if riff + 8 > bytes.len() || riff < 4 {
        return Err(Failure::Damaged);
    }
    let mut kept: Vec<u8> = Vec::new();
    let (mut at, mut width, mut height, mut image) = (12, 0u32, 0u32, false);
    while at + 8 <= riff + 8 {
        let fourcc = &bytes[at..at + 4];
        let size = u32le(bytes, at + 4);
        let end = at + 8 + size + (size % 2);
        if end > riff + 8 + (size % 2) || at + 8 + size > bytes.len() {
            return Err(Failure::Damaged);
        }
        let data = &bytes[at + 8..at + 8 + size];
        if fourcc == b"ANIM" || fourcc == b"ANMF" {
            return Err(Failure::Animated);
        }
        if fourcc == b"VP8X" {
            if size < 10 {
                return Err(Failure::Damaged);
            }
            if data[0] & ANIMATION != 0 {
                return Err(Failure::Animated);
            }
            width = ((u32le(data, 4) & 0x00ff_ffff) + 1) as u32;
            height = (((u32le(data, 6) >> 8) & 0x00ff_ffff) + 1) as u32;
            let mut header = bytes[at..end.min(bytes.len())].to_vec();
            header[8] = data[0] & !((if keep_profile { 0 } else { ICC }) | EXIF | XMP);
            kept.extend_from_slice(&header);
        } else if fourcc == b"VP8 " {
            if size < 10 || data[3] != 0x9d || data[4] != 0x01 || data[5] != 0x2a {
                return Err(Failure::Damaged);
            }
            if width == 0 {
                width = u32::from(u16::from_le_bytes([data[6], data[7]])) & 0x3fff;
                height = u32::from(u16::from_le_bytes([data[8], data[9]])) & 0x3fff;
            }
            image = true;
            kept.extend_from_slice(&bytes[at..end.min(bytes.len())]);
        } else if fourcc == b"VP8L" {
            if size < 5 || data[0] != 0x2f {
                return Err(Failure::Damaged);
            }
            if width == 0 {
                let bits = u32le(data, 1) as u32;
                width = (bits & 0x3fff) + 1;
                height = ((bits >> 14) & 0x3fff) + 1;
            }
            image = true;
            kept.extend_from_slice(&bytes[at..end.min(bytes.len())]);
        } else if fourcc == b"ALPH" || (keep_profile && fourcc == b"ICCP") {
            kept.extend_from_slice(&bytes[at..end.min(bytes.len())]);
        }
        at = end;
    }
    if !image || width == 0 || height == 0 {
        return Err(Failure::Damaged);
    }
    let mut out = Vec::with_capacity(kept.len() + 12);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((kept.len() + 4) as u32).to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(&kept);
    Ok(CheckedBanner {
        bytes: out,
        mime: "image/webp",
        width,
        height,
    })
}

fn clean(bytes: &[u8], mime: &str, keep_profile: bool) -> Result<CheckedBanner, Failure> {
    match mime {
        "image/png" => clean_png(bytes, keep_profile),
        "image/jpeg" => clean_jpeg(bytes, keep_profile),
        _ => clean_webp(bytes, keep_profile),
    }
}

pub(crate) fn check_banner(bytes: &[u8]) -> Result<CheckedBanner, BannerRefusal> {
    let Some(mime) = banner_mime(bytes) else {
        return Err(BannerRefusal::Format);
    };
    if bytes.len() > MAX_BYTES {
        return Err(BannerRefusal::Size);
    }
    let checked = clean(bytes, mime, false).map_err(|failure| match failure {
        Failure::Animated => BannerRefusal::Animated,
        Failure::Damaged => BannerRefusal::Damaged,
    })?;
    if checked.width > MAX_SIDE || checked.height > MAX_SIDE {
        return Err(BannerRefusal::Dimensions);
    }
    Ok(checked)
}

// Kept for the template export port, which cleans avatar pictures the same way.
#[allow(dead_code)]
pub(crate) fn without_picture_metadata(bytes: &[u8]) -> Option<Vec<u8>> {
    let mime = banner_mime(bytes)?;
    clean(bytes, mime, true).ok().map(|checked| checked.bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(kind: &str, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len() + 12);
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind.as_bytes());
        out.extend_from_slice(data);
        out.extend_from_slice(&[0; 4]);
        out
    }

    fn png(width: u32, height: u32, extra: Vec<u8>) -> Vec<u8> {
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&width.to_be_bytes());
        ihdr.extend_from_slice(&height.to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        let mut out = PNG_SIGNATURE.to_vec();
        out.extend_from_slice(&chunk("IHDR", &ihdr));
        out.extend_from_slice(&extra);
        out.extend_from_slice(&chunk("IDAT", b"pixels"));
        out.extend_from_slice(&chunk("IEND", &[]));
        out
    }

    #[test]
    fn png_keeps_picture_chunks_and_drops_text() {
        let picture = png(12, 6, chunk("tEXt", b"Secret"));
        let checked = check_banner(&picture).unwrap();
        assert_eq!(
            (checked.mime, checked.width, checked.height),
            ("image/png", 12, 6)
        );
        assert!(!checked.bytes.windows(6).any(|w| w == b"Secret"));

        let profiled = png(12, 6, chunk("iCCP", b"profile"));
        let kept = without_picture_metadata(&profiled).unwrap();
        assert!(kept.windows(4).any(|w| w == b"iCCP"));
        let banner = check_banner(&profiled).unwrap();
        assert!(!banner.bytes.windows(4).any(|w| w == b"iCCP"));

        let animated = png(12, 6, chunk("acTL", &[0; 8]));
        assert_eq!(check_banner(&animated), Err(BannerRefusal::Animated));
        let critical = png(12, 6, chunk("XYZW", &[]));
        assert_eq!(check_banner(&critical), Err(BannerRefusal::Damaged));
        let ancillary = png(12, 6, chunk("abCD", &[]));
        assert!(check_banner(&ancillary).is_ok());
        let huge = png(1601, 6, Vec::new());
        assert_eq!(check_banner(&huge), Err(BannerRefusal::Dimensions));
    }

    #[test]
    fn jpeg_drops_metadata_segments_and_reads_the_frame() {
        let mut jpeg = vec![0xff, 0xd8];
        jpeg.extend_from_slice(&[0xff, 0xe1, 0x00, 0x08]);
        jpeg.extend_from_slice(b"Exif\0\0");
        jpeg.extend_from_slice(&[
            0xff, 0xc0, 0x00, 0x0b, 0x08, 0x00, 0x06, 0x00, 0x0c, 0x01, 0x01, 0x11, 0x00,
        ]);
        jpeg.extend_from_slice(&[0xff, 0xda, 0x00, 0x04, 0x00, 0x00]);
        jpeg.extend_from_slice(&[0x11, 0xff, 0x00, 0x22]);
        jpeg.extend_from_slice(&[0xff, 0xd9]);
        let checked = check_banner(&jpeg).unwrap();
        assert_eq!(
            (checked.mime, checked.width, checked.height),
            ("image/jpeg", 12, 6)
        );
        assert!(!checked.bytes.windows(4).any(|w| w == b"Exif"));
        assert_eq!(&checked.bytes[checked.bytes.len() - 2..], &[0xff, 0xd9]);

        let mut no_frame = vec![0xff, 0xd8, 0xff, 0xd9];
        assert_eq!(check_banner(&no_frame), Err(BannerRefusal::Damaged));
        no_frame.truncate(3);
        assert_eq!(check_banner(&no_frame), Err(BannerRefusal::Damaged));
    }

    #[test]
    fn webp_reads_lossless_size_and_drops_metadata() {
        let bits: u32 = (12 - 1) | ((6 - 1) << 14);
        let mut vp8l = vec![0x2f];
        vp8l.extend_from_slice(&bits.to_le_bytes());
        let riff_chunk = |fourcc: &str, data: &[u8]| {
            let mut out = Vec::new();
            out.extend_from_slice(fourcc.as_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(data);
            if data.len() % 2 == 1 {
                out.push(0);
            }
            out
        };
        let body = [riff_chunk("EXIF", b"Secret"), riff_chunk("VP8L", &vp8l)].concat();
        let mut webp = Vec::new();
        webp.extend_from_slice(b"RIFF");
        webp.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
        webp.extend_from_slice(b"WEBP");
        webp.extend_from_slice(&body);

        let checked = check_banner(&webp).unwrap();
        assert_eq!(
            (checked.mime, checked.width, checked.height),
            ("image/webp", 12, 6)
        );
        assert!(!checked.bytes.windows(6).any(|w| w == b"Secret"));
        assert_eq!(u32le(&checked.bytes, 4) + 8, checked.bytes.len());

        let mut animated = webp.clone();
        animated[12..16].copy_from_slice(b"ANIM");
        assert_eq!(check_banner(&animated), Err(BannerRefusal::Animated));
    }

    #[test]
    fn format_and_size_refusals_come_first() {
        assert_eq!(check_banner(b"GIF89a"), Err(BannerRefusal::Format));
        assert_eq!(banner_mime(b"GIF89a"), None);
        let oversized = png(12, 6, chunk("tEXt", &vec![b'x'; MAX_BYTES]));
        assert_eq!(check_banner(&oversized), Err(BannerRefusal::Size));
        assert_eq!(without_picture_metadata(b"GIF89a"), None);
    }

    #[test]
    fn real_encoder_samples_match_the_node_golden() {
        let root = crate::test_upstream::root().join("server/testing/fixtures");
        for (name, mime, profile) in [
            ("banner-metadata.jpg", "image/jpeg", "ICC_PROFILE"),
            ("banner-metadata.png", "image/png", "iCCP"),
            ("banner-metadata.webp", "image/webp", "ICCP"),
        ] {
            let sample = std::fs::read(root.join(name)).unwrap();
            assert!(
                sample.windows(6).any(|w| w == b"Secret"),
                "{name} carries metadata"
            );
            let checked = check_banner(&sample).unwrap();
            assert_eq!(
                (checked.mime, checked.width, checked.height),
                (mime, 12, 6),
                "{name}"
            );
            assert!(!checked.bytes.windows(6).any(|w| w == b"Secret"), "{name}");
            assert!(
                !checked
                    .bytes
                    .windows(profile.len())
                    .any(|bytes| bytes == profile.as_bytes()),
                "{name} banner must drop the color profile"
            );

            let mut trailing = sample;
            trailing.extend_from_slice(b"TRAILING GPS");
            let kept = without_picture_metadata(&trailing).unwrap();
            assert!(
                kept.windows(profile.len())
                    .any(|bytes| bytes == profile.as_bytes()),
                "{name} export must retain the color profile"
            );
            for marker in [
                "Secret",
                "Exif",
                "EXIF",
                "XMP",
                "tEXt",
                "iTXt",
                "eXIf",
                "TRAILING GPS",
            ] {
                assert!(
                    !kept
                        .windows(marker.len())
                        .any(|bytes| bytes == marker.as_bytes()),
                    "{name} export must drop {marker}"
                );
            }
            if mime == "image/webp" {
                assert_eq!(u32le(&kept, 4) + 8, kept.len());
                assert_eq!(kept[20] & 0x20, 0x20);
            }
        }
    }
}
