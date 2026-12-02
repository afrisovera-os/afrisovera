use dira_host::layout::{self, Document, HitTarget, CHROME_H, START_PAGE_HTML};
use dira_host::style::{self, Display, FlexDir, Sheet, Style};

#[test]
fn css_colors_and_rules() {
    assert_eq!(style::parse_color(b"#f0a"), Some(0xFF_FF_00_AA));
    assert_eq!(style::parse_color(b"#1a5fb4"), Some(0xFF_1A_5F_B4));
    assert_eq!(style::parse_color(b"rgb(10, 20, 30)"), Some(0xFF_0A_14_1E));
    assert_eq!(style::parse_color(b"rgba(10, 20, 30, 0.5)"), Some(0x7F_0A_14_1E));
    assert_eq!(style::parse_color(b"transparent"), Some(0));
    assert_eq!(style::parse_color(b"gold"), Some(0xFF_F2_C1_4E));
    assert_eq!(style::parse_color(b"#zzzzzz"), None);

    let mut sheet = Sheet::new();
    sheet.parse_css(b"/* comment */ @media screen { h1 { color: red; } } h1, .hero { color: #123456; padding: 8px 12px; display: flex; flex-direction: row; } #btn { background-color: gold; border: 2px solid navy; }");
    assert_eq!(sheet.nrules, 3);

    let mut st = Style::default_body();
    sheet.apply_matching(b"div", b"btn", b"hero primary", &mut st);
    assert_eq!(st.fg, 0xFF_12_34_56);
    assert_eq!(st.bg, 0xFF_F2_C1_4E);
    assert_eq!(st.border_col, 0xFF_14_2A_5C);
    assert_eq!(st.border_w, 2);
    assert_eq!(st.display, Display::Flex);
    assert_eq!(st.flex_dir, FlexDir::Row);
    assert_eq!((st.pad_top, st.pad_right), (8, 12));
}

#[test]
fn layout_and_display_list_valid_and_aligned() {
    let html = br#"
        <html><head><style>
            body { background: #ffffff; }
            .card { background-color: #f4f0e8; border: 1px solid #c8963a; padding: 6px; border-radius: 6px; }
            .row { display: flex; flex-direction: row; gap: 10px; }
        </style></head>
        <body>
            <h1>AfriSovera News</h1>
            <p>Welcome to <a href="https://example.org/story">Story One</a>.</p>
            <div class="row">
                <div class="card">Card A</div>
                <div class="card">Card B</div>
            </div>
            <table><tr><th>Col 1</th><th>Col 2</th></tr><tr><td>Val 1</td><td>Val 2</td></tr></table>
            <img src="/logo.png" alt="Logo" width="120" height="60">
            <script>alert('never shown')</script>
        </body></html>
    "#;
    let mut doc = Box::new(Document::new());
    doc.build_from_html(html, 640);
    assert_eq!(doc.bg_color, 0xFF_FF_FF_FF);
    assert!(doc.nboxes >= 5);
    assert_eq!(doc.nhits, 1);
    assert_eq!(doc.href_of(0), Some(b"https://example.org/story".as_slice()));
    assert_eq!(doc.nimages, 1);
    assert_eq!(doc.image_src(0), Some(b"/logo.png".as_slice()));

    let mut stream = vec![0u8; layout::MAX_STREAM_BYTES];
    let n = doc.encode_frame(b"https://example.org/", true, false, 640, 400, 0, &mut stream);
    assert!(n > 0 && n <= layout::MAX_STREAM_BYTES);
    assert_eq!(n & 3, 0);
    let cmds = layout::validate_stream(&stream[..n]).expect("encoded stream must pass section 7.10 validator");
    assert!(cmds >= 10);

    // Hit testing: Back, Forward, Reload, Home, URL bar, scrollbar, and link
    assert_eq!(doc.hit_test(18, 16, 640, 400, 0), HitTarget::BackBtn);
    assert_eq!(doc.hit_test(48, 16, 640, 400, 0), HitTarget::ForwardBtn);
    assert_eq!(doc.hit_test(78, 16, 640, 400, 0), HitTarget::ReloadBtn);
    assert_eq!(doc.hit_test(108, 16, 640, 400, 0), HitTarget::HomeBtn);
    assert_eq!(doc.hit_test(240, 16, 640, 400, 0), HitTarget::UrlBar);
    assert!(matches!(doc.hit_test(635, CHROME_H + 50, 640, 400, 0), HitTarget::ScrollTrack(_)));
    let h0 = doc.hits[0];
    let hit = doc.hit_test(h0.x + 2, CHROME_H + (h0.y as u16) + 2, 640, 400, 0);
    assert_eq!(hit, HitTarget::Link(0));
}

#[test]
fn start_page_speed_dials_and_external_css_cascade() {
    let mut doc = Box::new(Document::new());
    doc.parse_css_and_html(START_PAGE_HTML, &[b".hero { border: 2px solid #F2C14E; }"], &[(1, 24, 24)], 720);
    assert_eq!(doc.bg_color, 0xFF_12_0F_0D);
    assert_eq!(doc.nhits, 7);
    assert_eq!(doc.nimages, 1);
    assert!(doc.images[0].loaded);
    assert_eq!(doc.href_of(0), Some(b"https://lite.duckduckgo.com/lite/".as_slice()));
    assert_eq!(doc.href_of(6), Some(b"http://afrihost.local/".as_slice()));

    let mut stream = vec![0u8; layout::MAX_STREAM_BYTES];
    let n = doc.encode_frame(b"dira://start", false, false, 720, 460, 0, &mut stream);
    assert!(n > 0);
    layout::validate_stream(&stream[..n]).expect("start page stream must validate");

    let n2 = doc.encode_frame(b"dira://start", false, false, 720, 460, 20, &mut stream);
    assert!(n2 > 0);
    layout::validate_stream(&stream[..n2]).expect("scrolled start page stream must validate");

    let mut links = [&b""[..]; 4];
    let html_links = br#"<link rel="stylesheet" href="/app.css"><link href="theme.css" rel="stylesheet">"#;
    let cnt = Document::collect_stylesheets(html_links, &mut links);
    assert_eq!(cnt, 2);
    assert_eq!(links[0], b"/app.css");
    assert_eq!(links[1], b"theme.css");
}

#[test]
fn validator_rejects_malformed_streams() {
    assert!(layout::validate_stream(&[]).is_err());
    assert!(layout::validate_stream(&[99, 0, 8, 0, 0, 0, 0, 0]).is_err());
    assert!(layout::validate_stream(&[layout::OP_CLIP, 1, 12, 0, 0, 0, 0, 0, 10, 0, 10, 0]).is_err());
    let mut bad_txt = vec![0u8; 20];
    bad_txt[0] = layout::OP_TEXT;
    bad_txt[2] = 20;
    bad_txt[8] = 1;
    bad_txt[10] = 3;
    bad_txt[11] = 12;
    bad_txt[16] = b'A';
    assert!(layout::validate_stream(&bad_txt).is_err());
    bad_txt[10] = 0;
    bad_txt[17] = 1;
    assert!(layout::validate_stream(&bad_txt).is_err());
    bad_txt[17] = 0;
    assert_eq!(layout::validate_stream(&bad_txt), Ok(1));
}

#[test]
fn suite_index_page_renders_with_rawtext_script_and_start_fits_84x30() {
    let index_html = include_bytes!("../../scripts/lib/dira-pages/index.html");
    let mut doc = Box::new(Document::new());
    doc.build_from_html(index_html, 416);
    assert!(doc.nboxes >= 6, "expected heading/paragraphs/list boxes, got {}", doc.nboxes);
    assert_eq!(doc.nhits, 4, "expected 4 links on index.html");
    let mut has_heading = false;
    let mut has_hidden = false;
    for i in 0..doc.nboxes {
        let b = &doc.boxes[i];
        let txt = &doc.pool[b.text_off as usize..b.text_off as usize + b.text_len as usize];
        if txt.windows(11).any(|w| w == b"Karibu Dira") {
            has_heading = true;
        }
        if txt.windows(9).any(|w| w == b"must not " || w == b"not shown" || w == b"hidden dr") {
            has_hidden = true;
        }
    }
    assert!(has_heading, "Karibu Dira heading missing after <script> with a < b");
    assert!(!has_hidden, "script/comment/svg text leaked into graphical boxes");

    doc.build_from_html(START_PAGE_HTML, 416);
    println!("START_PAGE_HTML doc_h={} at vw=416", doc.doc_h);
    assert!(doc.doc_h <= 302, "Start Page height {} exceeds 84x30 viewport body (~302px)", doc.doc_h);
}
