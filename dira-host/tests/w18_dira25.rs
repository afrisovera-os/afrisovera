//! Wave 18 W18-B Dira 2.5 engine unit tests (gzip, deflate, GIF89a, SVG, CookieJar, POST, CSS Grid/var/calc/@media/:hover, forms, tabs).

use dira_host::cookie::CookieJar;
use dira_host::http::{self, ContentEncoding, Method, ReqOpts, Resp};
use dira_host::img::{self, ImgError};
use dira_host::layout::{self, Document, HitTarget, CHROME_H, NAV_BAR_H, START_PAGE_HTML};
use dira_host::style::{Display, Sheet, Style};
use dira_host::svg;
use dira_host::url;

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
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

fn make_stored_deflate(payload: &[u8]) -> Vec<u8> {
    let len = payload.len() as u16;
    let nlen = !len;
    let mut v = vec![0x01]; // BFINAL=1, BTYPE=00 (stored)
    v.extend_from_slice(&len.to_le_bytes());
    v.extend_from_slice(&nlen.to_le_bytes());
    v.extend_from_slice(payload);
    v
}

fn make_gzip(payload: &[u8], fname: Option<&[u8]>) -> Vec<u8> {
    let flg = if fname.is_some() { 0x08 } else { 0x00 };
    let mut gz = vec![0x1F, 0x8B, 8, flg, 0, 0, 0, 0, 0, 3];
    if let Some(n) = fname {
        gz.extend_from_slice(n);
        gz.push(0);
    }
    gz.extend_from_slice(&make_stored_deflate(payload));
    gz.extend_from_slice(&crc32(payload).to_le_bytes());
    gz.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    gz
}

#[test]
fn gunzip_and_deflate_roundtrip_and_security_caps() {
    let plain = b"<h1>Dira 2.5 Gzip Test</h1><p>Fast pure-Rust decompression.</p>";
    let gz = make_gzip(plain, Some(b"index.html"));
    let got = img::gunzip_bounded(&gz, 4096).expect("valid gzip");
    assert_eq!(got, plain);

    // Corrupt CRC32 must fail cleanly.
    let mut bad_crc = gz.clone();
    let n = bad_crc.len();
    bad_crc[n - 8] ^= 0xFF;
    assert_eq!(img::gunzip_bounded(&bad_crc, 4096), Err(ImgError::BadChecksum));

    // Bomb cap violation must abort cleanly.
    assert_eq!(img::gunzip_bounded(&gz, 16), Err(ImgError::ZipBomb));

    // Zlib-wrapped deflate roundtrip and raw deflate fallback.
    let def = make_stored_deflate(plain);
    assert_eq!(img::zlib_or_raw_inflate(&def, 4096).unwrap(), plain);
    let mut z = vec![0x78, 0x9C];
    z.extend_from_slice(&def);
    z.extend_from_slice(&adler32(plain).to_be_bytes());
    assert_eq!(img::zlib_or_raw_inflate(&z, 4096).unwrap(), plain);
}

#[test]
fn gif89a_lzw_decode_and_transparency() {
    // 2x2 GIF89a with GCT (red index 0, green index 1), GCE transparent index 1, LZW min code size 2.
    let mut gif = Vec::new();
    gif.extend_from_slice(b"GIF89a");
    gif.extend_from_slice(&2u16.to_le_bytes());
    gif.extend_from_slice(&2u16.to_le_bytes());
    gif.push(0x80); // GCT present, 2 colors
    gif.push(0);    // bg idx
    gif.push(0);
    gif.extend_from_slice(&[200, 30, 40, 20, 180, 60]); // red, green
    // GCE: delay 0, trans_idx=1
    gif.extend_from_slice(&[0x21, 0xF9, 4, 0x01, 0, 0, 1, 0]);
    // Image descriptor 2x2
    gif.push(0x2C);
    gif.extend_from_slice(&[0, 0, 0, 0, 2, 0, 2, 0, 0]);
    gif.push(2); // min code size
    // Bits (LSB first, 3-bit codes): Clear(4)=100, 0=000, 1=001, 0=000, 0=000, EOI(5)=101 => bytes: 0x04, 0x10, 0x05 -> let's pack explicitly:
    // codes: [4, 0, 1, 0, 0, 5] -> 18 bits: 100 | 000<<3 | 001<<6 | 000<<9 | 000<<12 | 101<<15
    let bits: u32 = 4 | (0 << 3) | (1 << 6) | (0 << 9) | (0 << 12) | (5 << 15);
    gif.push(3);
    gif.push((bits & 0xFF) as u8);
    gif.push(((bits >> 8) & 0xFF) as u8);
    gif.push(((bits >> 16) & 0xFF) as u8);
    gif.push(0); // block terminator
    gif.push(0x3B); // trailer

    let dec = img::decode(&gif).expect("GIF89a decode");
    assert_eq!(dec.width, 2);
    assert_eq!(dec.height, 2);
    assert_eq!(dec.rgbx[0], (200 << 16) | (30 << 8) | 40);
    assert_eq!(dec.rgbx[1], (200 << 16) | (30 << 8) | 40); // transparent pixel keeps canvas bg (index 0 = red)
}

#[test]
fn svg_rasterizer_shapes_path_and_bounds() {
    let markup = br##"<svg width="40" height="40" viewBox="0 0 40 40"><rect x="0" y="0" width="40" height="40" fill="#102030"/><polygon points="20,4 36,20 20,36 4,20" fill="#F2C14E"/><circle cx="20" cy="20" r="6" fill="red"/><path d="M 4 4 L 36 4" stroke="white" stroke-width="2"/></svg>"##;
    assert!(svg::looks_like_svg(markup));
    let dec = svg::decode_svg(markup, 24, 24).expect("svg rasterize");
    assert_eq!((dec.width, dec.height), (40, 40));
    // Center pixel at (20,20) inside circle should be red.
    assert_eq!(dec.rgbx[20 * 40 + 20], 0x00FF_0000);
    // Corner background (1,1) should be dark #102030.
    assert_eq!(dec.rgbx[1 * 40 + 1], 0x0010_2030);
    // Data URI SVG decode works cleanly.
    let uri = b"data:image/svg+xml,%3Csvg%20width%3D%2216%22%20height%3D%2216%22%3E%3Crect%20width%3D%2216%22%20height%3D%2216%22%20fill%3D%22gold%22/%3E%3C/svg%3E";
    let raw = img::decode_data_uri(uri, 4096).expect("svg data uri");
    assert!(svg::looks_like_svg(&raw));
}

#[test]
fn cookie_jar_partition_security_and_persona_wipe() {
    let mut jar = CookieJar::new();
    let u_shop = url::parse(b"https://sub.shop.example.com/cart/view").unwrap();
    let u_other = url::parse(b"https://other.example.net/").unwrap();

    // Valid host-only and Domain= parent cookies under https.
    assert!(jar.store_set_cookie(b"shop.example.com", &u_shop, b"sid=abc123; Path=/cart; HttpOnly; Secure"));
    assert!(jar.store_set_cookie(b"shop.example.com", &u_shop, b"pref=dark; Domain=shop.example.com; Path=/"));

    // Reject cross-site Domain, single-label suffix, CRLF control chars, __Host- violations, and SameSite=None without Secure.
    assert!(!jar.store_set_cookie(b"shop.example.com", &u_shop, b"x=1; Domain=evil.com"));
    assert!(!jar.store_set_cookie(b"shop.example.com", &u_shop, b"x=1; Domain=com"));
    assert!(!jar.store_set_cookie(b"shop.example.com", &u_shop, b"x=1\r\nInjected: bad"));
    assert!(!jar.store_set_cookie(b"shop.example.com", &u_shop, b"__Host-id=9; Domain=shop.example.com; Secure"));
    assert!(!jar.store_set_cookie(b"shop.example.com", &u_shop, b"s=9; SameSite=None"));

    let mut hdr = [0u8; 256];
    let n = jar.write_cookie_header(b"shop.example.com", &u_shop, true, &mut hdr);
    let sent = core::str::from_utf8(&hdr[..n]).unwrap();
    assert!(sent.contains("sid=abc123") && sent.contains("pref=dark"));

    // Different top-level site partition gets zero cookies!
    let n_other = jar.write_cookie_header(b"other.example.net", &u_shop, true, &mut hdr);
    assert_eq!(n_other, 0);
    let _ = u_other;

    // Max-Age=0 deletes cookie.
    assert!(jar.store_set_cookie(b"shop.example.com", &u_shop, b"sid=gone; Path=/cart; Max-Age=0"));
    let n2 = jar.write_cookie_header(b"shop.example.com", &u_shop, true, &mut hdr);
    assert_eq!(&hdr[..n2], b"pref=dark");

    // AfriMask persona change wipes all cookies immediately.
    assert!(jar.sync_persona(2, 999));
    assert_eq!(jar.count(), 0);
}

#[test]
fn http_compression_opt_in_post_and_cookies() {
    // Plain M1 Resp rejects gzip by default (preserves dira-test contract).
    let mut m1 = Box::new(Resp::new());
    let raw_gz_resp = b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\n\r\nabc";
    let mut noop = |_r: &Resp, _b: &[u8]| {};
    let _ = m1.feed(raw_gz_resp, &mut noop);
    assert_eq!(m1.error, Some("the server compressed the page, and Dira cannot read compressed pages yet"));

    // Opt-in Dira 2.5 Resp accepts gzip + captures Set-Cookie headers.
    let mut w2 = Box::new(Resp::new());
    w2.set_allow_compressed(true);
    let raw_w2 = b"HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nSet-Cookie: a=1; Path=/\r\nSet-Cookie: b=2; Path=/\r\n\r\nabc";
    let _ = w2.feed(raw_w2, &mut noop);
    assert_eq!(w2.error, None);
    assert_eq!(w2.content_encoding, ContentEncoding::Gzip);
    assert_eq!(w2.n_set_cookies, 2);

    // POST request_with + form_urlencode.
    let mut body = [0u8; 128];
    let blen = http::form_urlencode(&[(b"user", b"ada lovelace"), (b"note", b"a&b=c")], &mut body).unwrap();
    assert_eq!(&body[..blen], b"user=ada+lovelace&note=a%26b%3Dc");
    let u = url::parse(b"http://example.local:8080/submit").unwrap();
    let mut req = [0u8; 1024];
    let rlen = http::request_with(
        &u,
        &ReqOpts {
            method: Method::Post,
            accept: b"text/html",
            allow_gzip: true,
            cookie: b"a=1",
            form_body: &body[..blen],
            mask: 0,
            seed: 0,
        },
        &mut req,
    ).unwrap();
    let req_s = core::str::from_utf8(&req[..rlen]).unwrap();
    assert!(req_s.starts_with("POST /submit HTTP/1.1\r\n"));
    assert!(req_s.contains("Accept-Encoding: gzip, deflate\r\n"));
    assert!(req_s.contains("Cookie: a=1\r\n"));
    assert!(req_s.ends_with("user=ada+lovelace&note=a%26b%3Dc"));
}

#[test]
fn css_grid_var_calc_media_hover_forms_and_tabs() {
    let mut sheet = Box::new(Sheet::new());
    sheet.parse_css_for_viewport(
        b":root { --accent: #F2C14E; } .g { display: grid; grid-template-columns: repeat(3, 1fr); gap: 8px; } .c { width: calc(50% - 4px); } .c:hover { color: var(--accent); } @media (min-width: 700px) { .wide { padding: 12px; } }",
        760,
    );
    let mut st = Style::default_body();
    sheet.apply_matching(b"div", b"", b"g", &mut st);
    assert_eq!(st.display, Display::Grid);
    assert_eq!(st.grid_cols, 3);
    assert_eq!(st.gap, 8);

    let mut cst = Style::default_body();
    sheet.apply_matching(b"div", b"", b"c", &mut cst);
    assert_eq!(cst.width_pct, 50);
    assert_eq!(cst.width_calc_px, -4);
    assert!(sheet.apply_matching_hover(b"div", b"", b"c", &[], &mut cst));
    assert_eq!(cst.fg, 0xFF_F2_C1_4E);

    let mut wst = Style::default_body();
    sheet.apply_matching(b"div", b"", b"wide", &mut wst);
    assert_eq!(wst.pad_left, 12);

    // Dira 2.5 START_PAGE_HTML includes CSS Grid, inline SVG, search form, and validates for SYS_CELL_DRAW.
    let mut doc = Box::new(Document::new());
    doc.parse_css_and_html(START_PAGE_HTML, &[], &[(1, 28, 28)], 720);
    assert!(doc.nimages >= 1);
    assert!(doc.nforms >= 1);
    assert!(doc.ninputs >= 2);
    let mut stream = vec![0u8; layout::MAX_STREAM_BYTES];
    let n = doc.encode_frame_full(
        b"dira://start",
        false,
        false,
        720,
        520,
        0,
        &[b"Dira 2.5", b"Tab 2"],
        0,
        Some(0),
        &[b"africa"],
        Some((150, 200)),
        &mut stream,
    );
    assert!(layout::validate_stream(&stream[..n]).is_ok());

    // Tab strip hits sit inside y = NAV_BAR_H..CHROME_H, and input box hits inside doc coordinates.
    assert_eq!(doc.hit_test_full(40, NAV_BAR_H + 8, 720, 520, 0, 2), HitTarget::TabSelect(0));
    assert_eq!(doc.hit_test_full(260, NAV_BAR_H + 8, 720, 520, 0, 2), HitTarget::TabSelect(1));
    assert_eq!(doc.hit_test_full(370, NAV_BAR_H + 8, 720, 520, 0, 2), HitTarget::TabNew);
    let inp0 = doc.inputs[0];
    assert!(matches!(doc.hit_test_full(inp0.x + 8, CHROME_H + (inp0.y as u16) + 6, 720, 520, 0, 2), HitTarget::FormInput(0)));
}

#[test]
fn audit_b1_b2_m1_m3_overflow_and_isolation_guards() {
    // B1: huge relative SVG path subpaths (~53 KiB < MAX_SVG_BYTES) saturate cleanly past i32::MAX without overflow or CPU blowup.
    let mut big_d = Vec::from(&b"<svg width=\"32\" height=\"32\"><path d=\""[..]);
    for _ in 0..1400 {
        big_d.extend_from_slice(b"m 1048576 1048576 l 1048576 1048576 z ");
    }
    big_d.extend_from_slice(b"\"/></svg>");
    let dec = svg::decode_svg(&big_d, 32, 32).expect("saturated svg path decodes safely");
    assert_eq!((dec.width, dec.height), (32, 32));

    // B2: non-wrapping wide flex_row saturating u16 x + nested flex-wrap + border clip does not panic.
    let mut wide_html = Vec::from(&b"<style>.r{display:flex;flex-direction:row}.b{width:300px;border:2px solid #fff}.w{display:flex;flex-direction:row;flex-wrap:wrap}</style><div class=\"r\">"[..]);
    for _ in 0..240 {
        wide_html.extend_from_slice(b"<div class=\"b\">box</div>");
    }
    wide_html.extend_from_slice(b"<div class=\"w\">wrapped text item</div></div>");
    let mut wide_doc = Box::new(Document::new());
    wide_doc.parse_css_and_html(&wide_html, &[], &[], 720);
    let mut stream = vec![0u8; layout::MAX_STREAM_BYTES];
    let n = wide_doc.encode_frame_full(b"about:wide", false, false, 720, 400, 12, &[b"T"], 0, None, &[], None, &mut stream);
    assert!(layout::validate_stream(&stream[..n]).is_ok());

    // M1: 1xx Early Hints must reset Content-Encoding and Set-Cookie before final 200 OK.
    let mut r = Box::new(Resp::new());
    r.set_allow_compressed(true);
    let mut noop = |_rr: &Resp, _b: &[u8]| {};
    let _ = r.feed(
        b"HTTP/1.1 103 Early Hints\r\nContent-Encoding: gzip\r\nSet-Cookie: hint=1\r\n\r\nHTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi",
        &mut noop,
    );
    assert_eq!(r.status, 200);
    assert_eq!(r.content_encoding, ContentEncoding::Identity);
    assert_eq!(r.n_set_cookies, 0);

    // M3: <svg> inside <noscript> must be ignored cleanly.
    let mut noscript_doc = Box::new(Document::new());
    noscript_doc.parse_css_and_html(b"<noscript><svg width=\"32\" height=\"32\"><circle cx=\"16\" cy=\"16\" r=\"8\"/></svg></noscript><p>ok</p>", &[], &[], 720);
    assert_eq!(noscript_doc.nimages, 0);
}

#[test]
fn start_page_flex_grid_and_svg_bg_polish() {
    for &vw in &[360u16, 800, 900, 1860] {
        let mut doc = Box::new(Document::new());
        doc.parse_css_and_html(START_PAGE_HTML, &[], &[(1, 26, 26)], vw);
        assert!(doc.nboxes >= 5);
        assert!(doc.ninputs >= 2);
        let lim = vw.saturating_sub(layout::SCROLLBAR_W);
        for inp in &doc.inputs[..doc.ninputs] {
            if inp.kind != layout::InputKind::Hidden {
                assert!(
                    inp.x.saturating_add(inp.w) <= lim,
                    "input/button overflow at vw={vw}: x={} w={} lim={lim}",
                    inp.x,
                    inp.w
                );
            }
        }
        for b in &doc.boxes[..doc.nboxes] {
            assert!(
                b.x.saturating_add(b.w) <= lim,
                "box overflow at vw={vw}: x={} w={} lim={lim}",
                b.x,
                b.w
            );
        }
        assert_eq!(doc.images[0].bg, 0x00_1D_17_14, "hero svg inherits card bg");
    }

    // Long text inside narrow 3-col grid cards must wrap cleanly within each card.
    let mut gdoc = Box::new(Document::new());
    let ghtml = b"<style>.g{display:grid;grid-template-columns:repeat(3,1fr);gap:8px}.c{border:1px solid #fff;padding:4px}</style><div class=\"g\"><div class=\"c\">SuperLongUnbrokenHeadingWithoutSpacesForGridCardTest</div><div class=\"c\">Second card</div><div class=\"c\">Third card</div></div>";
    gdoc.parse_css_and_html(ghtml, &[], &[], 480);
    let mut card_w = 0u16;
    let mut wrapped_lines = 0usize;
    for b in &gdoc.boxes[..gdoc.nboxes] {
        if b.style.border_w > 0 && b.w > 40 {
            if card_w == 0 {
                card_w = b.w;
            }
        }
        if b.text_len > 0 && b.text_len < 30 {
            wrapped_lines += 1;
        }
    }
    assert!(card_w > 0 && wrapped_lines >= 2, "expected multi-line wrap inside narrow grid card (card_w={card_w}, wrapped_lines={wrapped_lines})");

    // decode_svg_with_bg inherits caller bg while decode_svg preserves white.
    let icon = b"<svg width=\"24\" height=\"24\"><circle cx=\"12\" cy=\"12\" r=\"6\" fill=\"#F2C14E\"/></svg>";
    let dark = svg::decode_svg_with_bg(icon, 24, 24, 0x00_1D_17_14).unwrap();
    assert_eq!(dark.rgbx[0], 0x00_1D_17_14);
    let light = svg::decode_svg(icon, 24, 24).unwrap();
    assert_eq!(light.rgbx[0], 0x00_FF_FF_FF);

    // 14-bit SYS_CELL_SIZE / EV_RESIZE packing must round-trip cols/rows identically.
    for (cols, rows) in [(120usize, 38usize), (123, 41), (85, 30)] {
        let packed = (((cols as u64) & 0x3FFF) << 14) | ((rows as u64) & 0x3FFF);
        assert_eq!(((packed >> 14) & 0x3FFF) as usize, cols);
        assert_eq!((packed & 0x3FFF) as usize, rows);
    }
}
