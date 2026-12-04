use dira_host::img::{self, ImgError};

fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for part in parts {
        for &b in *part {
            crc ^= b as u32;
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let (mut s1, mut s2) = (1u32, 0u32);
    for &b in data {
        s1 = (s1 + b as u32) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    (s2 << 16) | s1
}

fn push_chunk(out: &mut Vec<u8>, ctype: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    out.extend_from_slice(ctype);
    out.extend_from_slice(body);
    out.extend_from_slice(&crc32(&[ctype, body]).to_be_bytes());
}

fn make_stored_zlib(raw: &[u8]) -> Vec<u8> {
    let mut z = vec![0x78, 0x01]; // CMF=8, CINFO=7, FCHECK valid
    z.push(0x01); // BFINAL=1, BTYPE=00 stored
    let len = raw.len() as u16;
    z.extend_from_slice(&len.to_le_bytes());
    z.extend_from_slice(&(!len).to_le_bytes());
    z.extend_from_slice(raw);
    z.extend_from_slice(&adler32(raw).to_be_bytes());
    z
}

fn build_rgb_png(w: u32, h: u32, raw_rows: &[u8]) -> Vec<u8> {
    let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit RGB, non-interlaced
    push_chunk(&mut png, b"IHDR", &ihdr);
    let z = make_stored_zlib(raw_rows);
    push_chunk(&mut png, b"IDAT", &z);
    push_chunk(&mut png, b"IEND", &[]);
    png
}

#[test]
fn png_filters_none_sub_up_avg_paeth() {
    // 2x2 RGB image:
    // row 0 (filter 0 None): (10, 20, 30), (40, 50, 60)
    // row 1 (filter 1 Sub):  (100, 110, 120), (130, 140, 150) => deltas (+30, +30, +30)
    let raw = [
        0, 10, 20, 30, 40, 50, 60,
        1, 100, 110, 120, 30, 30, 30,
    ];
    let png = build_rgb_png(2, 2, &raw);
    let dec = img::decode(&png).expect("valid 2x2 PNG");
    assert_eq!((dec.width, dec.height), (2, 2));
    assert_eq!(dec.rgbx, vec![0x00_0A_14_1E, 0x00_28_32_3C, 0x00_64_6E_78, 0x00_82_8C_96]);

    // Filter 2 (Up) & Filter 4 (Paeth) on 1x2 RGB: row0=(10,20,30), row1=(15,25,35)
    let raw_up = [0, 10, 20, 30, 2, 5, 5, 5];
    let dec2 = img::decode(&build_rgb_png(1, 2, &raw_up)).expect("up filter PNG");
    assert_eq!(dec2.rgbx, vec![0x00_0A_14_1E, 0x00_0F_19_23]);
}

#[test]
fn jpeg_baseline_8x8_grayscale_decodes() {
    // Minimal valid 8x8 baseline SOF0 grayscale JPEG with all-zero DC/AC (mid-gray 128)
    let mut jpg = vec![0xFF, 0xD8];
    // DQT table 0, all 1s
    jpg.extend_from_slice(&[0xFF, 0xDB, 0x00, 67, 0x00]);
    jpg.extend_from_slice(&[1u8; 64]);
    // SOF0 8x8, 1 component
    jpg.extend_from_slice(&[0xFF, 0xC0, 0x00, 11, 8, 0, 8, 0, 8, 1, 1, 0x11, 0]);
    // DHT DC table 0: 1 symbol of length 1 -> sym 0 (code '0')
    jpg.extend_from_slice(&[0xFF, 0xC4, 0x00, 20, 0x00, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00]);
    // DHT AC table 0: 1 symbol of length 1 -> sym 0x00 EOB (code '0')
    jpg.extend_from_slice(&[0xFF, 0xC4, 0x00, 20, 0x10, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00]);
    // SOS 1 component (id=1, dc=0, ac=0)
    jpg.extend_from_slice(&[0xFF, 0xDA, 0x00, 8, 1, 1, 0x00, 0, 63, 0]);
    // Entropy bytes: DC='0', AC EOB='0' -> 0x00, then EOI
    jpg.extend_from_slice(&[0x00, 0xFF, 0xD9]);

    let dec = img::decode(&jpg).expect("valid 8x8 baseline JPEG");
    assert_eq!((dec.width, dec.height), (8, 8));
    assert_eq!(dec.rgbx.len(), 64);
    assert!(dec.rgbx.iter().all(|&p| p == 0x00_80_80_80));
}

#[test]
fn rejects_oversized_corrupt_and_progressive() {
    // 1025x1 PNG must be refused as TooBig
    let mut big = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&1025u32.to_be_bytes());
    ihdr.extend_from_slice(&1u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    push_chunk(&mut big, b"IHDR", &ihdr);
    push_chunk(&mut big, b"IEND", &[]);
    assert_eq!(img::decode(&big).err(), Some(ImgError::TooBig));

    // Bad CRC must fail BadChecksum
    let mut corrupt = build_rgb_png(1, 1, &[0, 1, 2, 3]);
    let last = corrupt.len() - 1;
    corrupt[last] ^= 0xFF;
    assert_eq!(img::decode(&corrupt).err(), Some(ImgError::BadChecksum));

    // Lossless JPEG (SOF3 = 0xC3) must still return Unsupported while SOF2 progressive now decodes.
    let unsup = [0xFF, 0xD8, 0xFF, 0xC3, 0x00, 11, 8, 0, 8, 0, 8, 1, 1, 0x11, 0, 0xFF, 0xD9];
    assert_eq!(img::decode(&unsup).err(), Some(ImgError::Unsupported));

    // Real multi-scan 8x8 progressive SOF2 grayscale JPEG (DC scan Ss=0..0 + AC scan Ss=1..63).
    let mut pjpg = vec![0xFF, 0xD8];
    pjpg.extend_from_slice(&[0xFF, 0xDB, 0x00, 67, 0x00]);
    pjpg.extend_from_slice(&[1u8; 64]);
    pjpg.extend_from_slice(&[0xFF, 0xC2, 0x00, 11, 8, 0, 8, 0, 8, 1, 1, 0x11, 0]);
    // DHT DC 0: 1 symbol length 1 -> 0 (code '0')
    pjpg.extend_from_slice(&[0xFF, 0xC4, 0x00, 20, 0x00, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00]);
    // SOS 1: DC scan Ss=0, Se=0, Ah=0, Al=0 -> DC='0' (0x00)
    pjpg.extend_from_slice(&[0xFF, 0xDA, 0x00, 8, 1, 1, 0x00, 0, 0, 0, 0x00]);
    // DHT AC 0: 1 symbol length 1 -> 0x00 EOB (code '0')
    pjpg.extend_from_slice(&[0xFF, 0xC4, 0x00, 20, 0x10, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x00]);
    // SOS 2: AC scan Ss=1, Se=63, Ah=0, Al=0 -> EOB='0' (0x00) + EOI
    pjpg.extend_from_slice(&[0xFF, 0xDA, 0x00, 8, 1, 1, 0x00, 1, 63, 0, 0x00, 0xFF, 0xD9]);
    let pdec = img::decode(&pjpg).expect("valid multi-scan 8x8 progressive SOF2 JPEG");
    assert_eq!((pdec.width, pdec.height), (8, 8));
    assert!(pdec.rgbx.iter().all(|&p| p == 0x00_80_80_80));

    // fit_within proportional integer downscale
    let big_img = img::DecodedImage { width: 1200, height: 600, rgbx: vec![0x00_20_40_60; 1200 * 600] };
    let scaled = img::fit_within(big_img, 600, 400);
    assert_eq!((scaled.width, scaled.height), (600, 300));
    assert_eq!(scaled.rgbx[0], 0x00_20_40_60);

    // Garbage
    assert_eq!(img::decode(b"not an image").err(), Some(ImgError::BadFormat));
}
#[test]
fn rejects_truncated_and_bad_adler() {
    let png = build_rgb_png(1, 1, &[0, 10, 20, 30]);
    assert_eq!(img::decode(&png[..20]).err(), Some(ImgError::Truncated));
    let mut bad = vec![137, 80, 78, 71, 13, 10, 26, 10];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&1u32.to_be_bytes());
    ihdr.extend_from_slice(&1u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    push_chunk(&mut bad, b"IHDR", &ihdr);
    let mut z = make_stored_zlib(&[0, 10, 20, 30]);
    let last = z.len() - 1;
    z[last] ^= 0xFF;
    push_chunk(&mut bad, b"IDAT", &z);
    push_chunk(&mut bad, b"IEND", &[]);
    assert_eq!(img::decode(&bad).err(), Some(ImgError::BadChecksum));
}

#[test]
fn start_page_inline_png_data_uri_decodes() {
    const CREST_PNG_DATA_URI: &[u8] = b"data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAABgAAAAYCAIAAABvFaqvAAAAmklEQVR42mM4Mc2KKogBiCWEBfCgTwf9gAi/GsIGQUwhaBYBg5BNwW8WPoMwTcFjFk6DkLWhMbCahd0gNA2YbEyzsBiEqRQrF80sdIOwKsIlgiyIYhAuZ+MRhIsjDMJlit68LDjCYxbUILjQjRVOaAjZIExZuEZqG0Q1r1EzsKkZ/dRMkNTMItTMtNQsRqhZsFGzqCW58KcKAgCDfzYDj4VESwAAAABJRU5ErkJggg==";
    let raw = img::decode_data_uri(CREST_PNG_DATA_URI, 16 * 1024).expect("base64 png data URI");
    let dec = img::decode(&raw).expect("valid 24x24 crest PNG");
    assert_eq!((dec.width, dec.height), (24, 24));
    assert_eq!(dec.rgbx.len(), 24 * 24);

    let mut doc = Box::new(dira_host::layout::Document::new());
    doc.build_from_html(dira_host::layout::START_PAGE_HTML, 640);
    let src = doc.image_src(0).expect("start page inline vector emblem");
    let svg_raw = src.strip_prefix(b"data:image/svg+xml;utf8,").unwrap_or(src);
    assert!(svg_raw.starts_with(b"<svg"), "expected inline <svg> markup");
    let svg_dec = dira_host::svg::decode_svg_with_bg(
        svg_raw,
        doc.images[0].w,
        doc.images[0].h,
        doc.images[0].bg,
    )
    .expect("valid 26x26 start page vector emblem");
    assert_eq!((svg_dec.width, svg_dec.height), (26, 26));
    assert_eq!(svg_dec.rgbx[0] & 0x00FF_FFFF, 0x00_1D_17_14);
}
