pub const BANNER_MAX_BYTES: usize = 400 * 1024;
pub const BANNER_MAX_SIDE: u32 = 1600;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BannerMime {
    Png,
    Jpeg,
    Webp,
}

impl BannerMime {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckedBanner {
    pub bytes: Vec<u8>,
    pub mime: BannerMime,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BannerRefusal {
    Format,
    Size,
    Dimensions,
    Animated,
    Damaged,
}

impl BannerRefusal {
    pub fn message(&self) -> &'static str {
        match self {
            Self::Format => "Use a PNG, JPEG or WebP picture.",
            Self::Size => "Use a picture of 400 KB or less.",
            Self::Dimensions => "Use a picture of at most 1600 pixels across.",
            Self::Animated => "Use a still picture.",
            Self::Damaged => "That picture couldn't be read. Try another one.",
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Format => "format",
            Self::Size => "size",
            Self::Dimensions => "dimensions",
            Self::Animated => "animated",
            Self::Damaged => "damaged",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BannerCheck {
    Ok(CheckedBanner),
    Refused(BannerRefusal),
}

impl BannerCheck {
    pub fn is_ok(&self) -> bool {
        matches!(self, Self::Ok(_))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredBanner {
    pub name: String,
    pub width: u32,
    pub height: u32,
}

pub fn banner_side_is_valid(value: u32) -> bool {
    value > 0 && value <= BANNER_MAX_SIDE
}

pub fn banner_name_is_valid(name: &str) -> bool {
    let Some((stem, extension)) = name.rsplit_once('.') else {
        return false;
    };
    !stem.is_empty()
        && stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        && matches!(extension, "png" | "jpg" | "webp")
}

pub fn valid_stored_banner(name: &str, width: u32, height: u32) -> Option<StoredBanner> {
    if banner_name_is_valid(name) && banner_side_is_valid(width) && banner_side_is_valid(height) {
        Some(StoredBanner {
            name: name.to_owned(),
            width,
            height,
        })
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug)]
enum CleanError {
    Damaged,
    Animated,
}

const PNG_SIGNATURE: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];

pub fn banner_mime(bytes: &[u8]) -> Option<BannerMime> {
    if bytes.len() >= 8 && bytes[..8] == PNG_SIGNATURE {
        Some(BannerMime::Png)
    } else if bytes.len() >= 3 && bytes[0] == 0xff && bytes[1] == 0xd8 && bytes[2] == 0xff {
        Some(BannerMime::Jpeg)
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(BannerMime::Webp)
    } else {
        None
    }
}

fn be_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn be_u16(bytes: &[u8], at: usize) -> u32 {
    u16::from_be_bytes([bytes[at], bytes[at + 1]]) as u32
}

fn le_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

fn le_u16(bytes: &[u8], at: usize) -> u32 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]]) as u32
}

fn le_u24(bytes: &[u8], at: usize) -> u32 {
    bytes[at] as u32 | (bytes[at + 1] as u32) << 8 | (bytes[at + 2] as u32) << 16
}

const PNG_KEEP: [&str; 10] = [
    "IHDR", "PLTE", "tRNS", "gAMA", "cHRM", "sRGB", "sBIT", "bKGD", "IDAT", "IEND",
];

fn clean_png(bytes: &[u8], keep_profile: bool) -> Result<CheckedBanner, CleanError> {
    let mut kept: Vec<u8> = PNG_SIGNATURE.to_vec();
    let (mut at, mut width, mut height) = (8usize, 0u32, 0u32);
    let (mut ended, mut first) = (false, true);
    while at < bytes.len() {
        if at + 12 > bytes.len() {
            return Err(CleanError::Damaged);
        }
        let length = be_u32(bytes, at) as usize;
        let type_bytes = &bytes[at + 4..at + 8];
        if !type_bytes.iter().all(|byte| byte.is_ascii_alphabetic()) {
            return Err(CleanError::Damaged);
        }
        let chunk_type = std::str::from_utf8(type_bytes).map_err(|_| CleanError::Damaged)?;
        let end = at + 12 + length;
        if length > bytes.len() || end > bytes.len() {
            return Err(CleanError::Damaged);
        }
        if first && chunk_type != "IHDR" {
            return Err(CleanError::Damaged);
        }
        if chunk_type == "IHDR" {
            if length != 13 {
                return Err(CleanError::Damaged);
            }
            width = be_u32(bytes, at + 8);
            height = be_u32(bytes, at + 12);
        }
        if matches!(chunk_type, "acTL" | "fcTL" | "fdAT") {
            return Err(CleanError::Animated);
        }
        if PNG_KEEP.contains(&chunk_type) || (keep_profile && chunk_type == "iCCP") {
            kept.extend_from_slice(&bytes[at..end]);
        } else if type_bytes[0].is_ascii_uppercase() {
            return Err(CleanError::Damaged);
        }
        first = false;
        at = end;
        if chunk_type == "IEND" {
            ended = true;
            break;
        }
    }
    if !ended || width == 0 || height == 0 {
        return Err(CleanError::Damaged);
    }
    Ok(CheckedBanner {
        bytes: kept,
        mime: BannerMime::Png,
        width,
        height,
    })
}

fn is_jpeg_sof(marker: u8) -> bool {
    matches!(
        marker,
        0xc0 | 0xc1 | 0xc2 | 0xc3 | 0xc5 | 0xc6 | 0xc7 | 0xc9 | 0xca | 0xcb | 0xcd | 0xce | 0xcf
    )
}

fn drop_jpeg_segment(marker: u8) -> bool {
    marker == 0xfe || ((0xe1..=0xef).contains(&marker) && marker != 0xee)
}

fn clean_jpeg(bytes: &[u8], keep_profile: bool) -> Result<CheckedBanner, CleanError> {
    const ICC_PROFILE: &[u8] = b"ICC_PROFILE\0";
    let mut kept: Vec<u8> = bytes[..2].to_vec();
    let (mut at, mut width, mut height) = (2usize, 0u32, 0u32);
    let (mut ended, mut frames) = (false, 0u32);
    while at < bytes.len() {
        if bytes[at] != 0xff {
            return Err(CleanError::Damaged);
        }
        while at < bytes.len() && bytes[at] == 0xff {
            at += 1;
        }
        if at >= bytes.len() {
            return Err(CleanError::Damaged);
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
            return Err(CleanError::Damaged);
        }
        let length = be_u16(bytes, at) as usize;
        let end = at + length;
        if length < 2 || end > bytes.len() {
            return Err(CleanError::Damaged);
        }
        if is_jpeg_sof(marker) {
            if length < 7 {
                return Err(CleanError::Damaged);
            }
            height = be_u16(bytes, at + 3);
            width = be_u16(bytes, at + 5);
            frames += 1;
        }
        let profile = keep_profile
            && marker == 0xe2
            && bytes
                .get(at + 2..at + 2 + ICC_PROFILE.len())
                .is_some_and(|part| part == ICC_PROFILE);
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
        return Err(CleanError::Damaged);
    }
    Ok(CheckedBanner {
        bytes: kept,
        mime: BannerMime::Jpeg,
        width,
        height,
    })
}

const WEBP_ICC: u8 = 0x20;
const WEBP_EXIF: u8 = 0x08;
const WEBP_XMP: u8 = 0x04;
const WEBP_ANIMATION: u8 = 0x02;

fn clean_webp(bytes: &[u8], keep_profile: bool) -> Result<CheckedBanner, CleanError> {
    if bytes.len() < 8 {
        return Err(CleanError::Damaged);
    }
    let riff = le_u32(bytes, 4) as usize;
    if riff + 8 > bytes.len() || riff < 4 {
        return Err(CleanError::Damaged);
    }
    let riff_end = riff + 8;
    let mut kept: Vec<u8> = Vec::new();
    let (mut at, mut width, mut height) = (12usize, 0u32, 0u32);
    let mut image = false;
    while at + 8 <= riff_end {
        let fourcc = &bytes[at..at + 4];
        let size = le_u32(bytes, at + 4) as usize;
        let end = at + 8 + size + (size % 2);
        if end > riff_end + (size % 2) || at + 8 + size > bytes.len() {
            return Err(CleanError::Damaged);
        }
        let data = &bytes[at + 8..at + 8 + size];
        if fourcc == b"ANIM" || fourcc == b"ANMF" {
            return Err(CleanError::Animated);
        }
        if fourcc == b"VP8X" {
            if size < 10 {
                return Err(CleanError::Damaged);
            }
            if data[0] & WEBP_ANIMATION != 0 {
                return Err(CleanError::Animated);
            }
            width = le_u24(data, 4) + 1;
            height = le_u24(data, 7) + 1;
            let mut header = bytes[at..end.min(bytes.len())].to_vec();
            header[8] =
                data[0] & !((if keep_profile { 0 } else { WEBP_ICC }) | WEBP_EXIF | WEBP_XMP);
            kept.extend_from_slice(&header);
        } else if fourcc == b"VP8 " {
            if size < 10 || data[3] != 0x9d || data[4] != 0x01 || data[5] != 0x2a {
                return Err(CleanError::Damaged);
            }
            if width == 0 {
                width = le_u16(data, 6) & 0x3fff;
                height = le_u16(data, 8) & 0x3fff;
            }
            image = true;
            kept.extend_from_slice(&bytes[at..end.min(bytes.len())]);
        } else if fourcc == b"VP8L" {
            if size < 5 || data[0] != 0x2f {
                return Err(CleanError::Damaged);
            }
            if width == 0 {
                let bits = le_u32(data, 1);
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
        return Err(CleanError::Damaged);
    }
    let mut out = Vec::with_capacity(12 + kept.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((kept.len() + 4) as u32).to_le_bytes());
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(&kept);
    Ok(CheckedBanner {
        bytes: out,
        mime: BannerMime::Webp,
        width,
        height,
    })
}

fn clean(bytes: &[u8], mime: BannerMime, keep_profile: bool) -> Result<CheckedBanner, CleanError> {
    match mime {
        BannerMime::Png => clean_png(bytes, keep_profile),
        BannerMime::Jpeg => clean_jpeg(bytes, keep_profile),
        BannerMime::Webp => clean_webp(bytes, keep_profile),
    }
}

pub fn without_picture_metadata(bytes: &[u8]) -> Option<Vec<u8>> {
    let mime = banner_mime(bytes)?;
    clean(bytes, mime, true).ok().map(|checked| checked.bytes)
}

pub fn check_banner(bytes: &[u8]) -> BannerCheck {
    let Some(mime) = banner_mime(bytes) else {
        return BannerCheck::Refused(BannerRefusal::Format);
    };
    if bytes.len() > BANNER_MAX_BYTES {
        return BannerCheck::Refused(BannerRefusal::Size);
    }
    let checked = match clean(bytes, mime, false) {
        Ok(checked) => checked,
        Err(CleanError::Animated) => return BannerCheck::Refused(BannerRefusal::Animated),
        Err(CleanError::Damaged) => return BannerCheck::Refused(BannerRefusal::Damaged),
    };
    if checked.width > BANNER_MAX_SIDE || checked.height > BANNER_MAX_SIDE {
        return BannerCheck::Refused(BannerRefusal::Dimensions);
    }
    BannerCheck::Ok(checked)
}

#[cfg(test)]
mod tests {
    use super::*;

    const JPEG_WITH_METADATA: &[u8] =
        include_bytes!("../../../server/testing/fixtures/banner-metadata.jpg");
    const WEBP_WITH_METADATA: &[u8] =
        include_bytes!("../../../server/testing/fixtures/banner-metadata.webp");
    const PNG_WITH_METADATA: &[u8] =
        include_bytes!("../../../server/testing/fixtures/banner-metadata.png");

    fn has(bytes: &[u8], text: &str) -> bool {
        bytes
            .windows(text.len())
            .any(|window| window == text.as_bytes())
    }

    fn kept(bytes: &[u8]) -> CheckedBanner {
        match check_banner(bytes) {
            BannerCheck::Ok(checked) => checked,
            BannerCheck::Refused(refusal) => panic!("refused: {}", refusal.as_str()),
        }
    }

    fn chunk(chunk_type: &str, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(12 + data.len());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(chunk_type.as_bytes());
        out.extend_from_slice(data);
        out.extend_from_slice(&[0; 4]);
        out
    }

    fn with_chunk(png: &[u8], extra: &[u8]) -> Vec<u8> {
        let mut out = png[..33].to_vec();
        out.extend_from_slice(extra);
        out.extend_from_slice(&png[33..]);
        out
    }

    fn riff_chunk(fourcc: &str, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + data.len() + (data.len() % 2));
        out.extend_from_slice(fourcc.as_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
        if data.len() % 2 == 1 {
            out.push(0);
        }
        out
    }

    fn riff(chunks: &[&[u8]]) -> Vec<u8> {
        let body: Vec<u8> = chunks.iter().flat_map(|chunk| *chunk).copied().collect();
        let mut out = Vec::with_capacity(12 + body.len());
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&((body.len() + 4) as u32).to_le_bytes());
        out.extend_from_slice(b"WEBP");
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn fixtures_keep_pixels_and_lose_metadata() {
        for (sample, mime) in [
            (JPEG_WITH_METADATA, BannerMime::Jpeg),
            (WEBP_WITH_METADATA, BannerMime::Webp),
            (PNG_WITH_METADATA, BannerMime::Png),
        ] {
            assert!(
                has(sample, "Secret"),
                "{} sample carries metadata",
                mime.as_str()
            );
            let result = kept(sample);
            assert_eq!((result.mime, result.width, result.height), (mime, 12, 6));
            for word in [
                "Secret",
                "Exif",
                "EXIF",
                "XMP",
                "ICC_PROFILE",
                "ICCP",
                "iCCP",
                "tEXt",
                "iTXt",
                "eXIf",
            ] {
                assert!(!has(&result.bytes, word), "{}: {word}", mime.as_str());
            }
            assert!(result.bytes.len() < sample.len());
        }
        let jpeg = kept(JPEG_WITH_METADATA);
        assert_eq!(&jpeg.bytes[..2], &[0xff, 0xd8]);
        assert_eq!(&jpeg.bytes[jpeg.bytes.len() - 2..], &[0xff, 0xd9]);
        assert!(has(&jpeg.bytes, "JFIF"));
        let webp = kept(WEBP_WITH_METADATA);
        assert_eq!(le_u32(&webp.bytes, 4) as usize + 8, webp.bytes.len());
        assert!(has(&webp.bytes, "VP8"));
    }

    #[test]
    fn without_metadata_keeps_profile_and_drops_trailing_bytes() {
        for (sample, profile) in [
            (JPEG_WITH_METADATA, "ICC_PROFILE"),
            (WEBP_WITH_METADATA, "ICCP"),
            (PNG_WITH_METADATA, "iCCP"),
        ] {
            let mut input = sample.to_vec();
            input.extend_from_slice(b"TRAILING GPS 37.7749,-122.4194");
            let clean = without_picture_metadata(&input).expect("cleaned picture");
            assert!(has(&clean, profile), "{profile}");
            for word in [
                "Secret", "Exif", "EXIF", "XMP", "tEXt", "iTXt", "eXIf", "GPS", "TRAILING",
            ] {
                assert!(!has(&clean, word), "{profile}: {word}");
            }
        }
        let webp = without_picture_metadata(WEBP_WITH_METADATA).unwrap();
        assert_eq!(le_u32(&webp, 4) as usize + 8, webp.len());
        assert_eq!(webp[20] & 0x20, 0x20);
        for (sample, profile) in [
            (JPEG_WITH_METADATA, "ICC_PROFILE"),
            (WEBP_WITH_METADATA, "ICCP"),
            (PNG_WITH_METADATA, "iCCP"),
        ] {
            assert!(!has(&kept(sample).bytes, profile));
        }
        assert_eq!(without_picture_metadata(b"<svg/>"), None);
        assert_eq!(without_picture_metadata(&JPEG_WITH_METADATA[..40]), None);
    }

    #[test]
    fn refusals_match_node_oracle() {
        let gif = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;";
        let svg = b"<svg xmlns='http://www.w3.org/2000/svg'><script>alert(1)</script></svg>";
        for bytes in [&gif[..], &svg[..], b"not a picture", b""] {
            assert_eq!(
                check_banner(bytes),
                BannerCheck::Refused(BannerRefusal::Format)
            );
        }
        assert_eq!(
            BannerRefusal::Format.message(),
            "Use a PNG, JPEG or WebP picture."
        );
        assert_eq!(
            BannerRefusal::Size.message(),
            "Use a picture of 400 KB or less."
        );
        assert_eq!(
            BannerRefusal::Dimensions.message(),
            "Use a picture of at most 1600 pixels across."
        );
        assert_eq!(BannerRefusal::Animated.message(), "Use a still picture.");
        assert_eq!(
            BannerRefusal::Damaged.message(),
            "That picture couldn't be read. Try another one."
        );

        let mut oversized = PNG_WITH_METADATA.to_vec();
        oversized.resize(PNG_WITH_METADATA.len() + BANNER_MAX_BYTES, 0);
        assert_eq!(
            check_banner(&oversized),
            BannerCheck::Refused(BannerRefusal::Size)
        );

        let mut wide = PNG_WITH_METADATA.to_vec();
        wide[16..20].copy_from_slice(&1601u32.to_be_bytes());
        assert_eq!(
            check_banner(&wide),
            BannerCheck::Refused(BannerRefusal::Dimensions)
        );
        let mut tall = PNG_WITH_METADATA.to_vec();
        tall[20..24].copy_from_slice(&4000u32.to_be_bytes());
        assert_eq!(
            check_banner(&tall),
            BannerCheck::Refused(BannerRefusal::Dimensions)
        );
        let mut at_limit = PNG_WITH_METADATA.to_vec();
        at_limit[16..20].copy_from_slice(&1600u32.to_be_bytes());
        assert!(check_banner(&at_limit).is_ok());

        assert_eq!(
            check_banner(&with_chunk(PNG_WITH_METADATA, &chunk("acTL", &[0; 8]))),
            BannerCheck::Refused(BannerRefusal::Animated)
        );
        let mut vp8x = [0u8; 10];
        vp8x[0] = 0x02;
        vp8x[4..7].copy_from_slice(&99u32.to_le_bytes()[..3]);
        vp8x[7..10].copy_from_slice(&49u32.to_le_bytes()[..3]);
        let vp8x_chunk = riff_chunk("VP8X", &vp8x);
        let anim_chunk = riff_chunk("ANIM", &[0; 6]);
        assert_eq!(
            check_banner(&riff(&[&vp8x_chunk, &anim_chunk])),
            BannerCheck::Refused(BannerRefusal::Animated)
        );
        let mut still = vp8x;
        still[0] = 0;
        let still_chunk = riff_chunk("VP8X", &still);
        let anmf_chunk = riff_chunk("ANMF", &[0; 16]);
        assert_eq!(
            check_banner(&riff(&[&still_chunk, &anim_chunk, &anmf_chunk])),
            BannerCheck::Refused(BannerRefusal::Animated)
        );

        assert_eq!(
            check_banner(&PNG_WITH_METADATA[..40]),
            BannerCheck::Refused(BannerRefusal::Damaged)
        );
        assert_eq!(
            check_banner(&JPEG_WITH_METADATA[..JPEG_WITH_METADATA.len() - 2]),
            BannerCheck::Refused(BannerRefusal::Damaged)
        );
        assert_eq!(
            check_banner(&with_chunk(PNG_WITH_METADATA, &chunk("ZZZZ", &[]))),
            BannerCheck::Refused(BannerRefusal::Damaged)
        );
        let exif_chunk = riff_chunk("EXIF", b"Secret");
        assert_eq!(
            check_banner(&riff(&[&exif_chunk])),
            BannerCheck::Refused(BannerRefusal::Damaged)
        );
    }

    #[test]
    fn mime_comes_from_first_bytes() {
        assert_eq!(banner_mime(PNG_WITH_METADATA), Some(BannerMime::Png));
        assert_eq!(banner_mime(JPEG_WITH_METADATA), Some(BannerMime::Jpeg));
        assert_eq!(banner_mime(WEBP_WITH_METADATA), Some(BannerMime::Webp));
        assert_eq!(banner_mime(b"RIFF\0\0\0\0WAVE"), None);
    }

    #[test]
    fn stored_banner_validation_matches_banner_record_rules() {
        assert_eq!(
            valid_stored_banner("banner-1.png", 1600, 1),
            Some(StoredBanner {
                name: "banner-1.png".to_owned(),
                width: 1600,
                height: 1,
            })
        );
        for (name, width, height) in [
            ("../banner.png", 12, 6),
            ("banner.PNG", 12, 6),
            ("banner.gif", 12, 6),
            ("banner.png", 0, 6),
            ("banner.png", 12, 1601),
        ] {
            assert_eq!(valid_stored_banner(name, width, height), None);
        }
    }
}
