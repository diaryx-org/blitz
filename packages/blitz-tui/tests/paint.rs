//! HTML pages, laid out by Blitz and painted into cells.

use blitz_dom::{Document, UserAgentStylesheet};
use blitz_html::HtmlDocument;
use blitz_tui::{FACE, Grid, LEADING, Metrics, PaintOptions, SIZE, cell_stylesheet};
use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};

fn options() -> PaintOptions {
    PaintOptions::new(Metrics::measure(FACE, SIZE, LEADING))
}

fn page(html: &str, opts: &PaintOptions, cols: u16, rows: u16) -> HtmlDocument {
    let mut doc = HtmlDocument::from_html(html, Default::default());
    doc.inner_mut()
        .add_user_agent_stylesheet(UserAgentStylesheet::parse(&cell_stylesheet(
            FACE, SIZE, LEADING,
        )));
    doc.inner_mut()
        .set_viewport(blitz_tui::viewport(opts.metrics, cols, rows, true));
    blitz_tui::settle(&mut doc, 0.0);
    doc
}

fn frame(html: &str, opts: &PaintOptions) -> Grid {
    let doc = page(html, opts, 40, 10);
    blitz_tui::paint(&doc.inner(), opts, 40, 10)
}

#[test]
fn a_heading_and_a_paragraph_read_as_their_text() {
    let g = frame(
        "<body style='margin:0'><h1 style='margin:0'>Title</h1><p style='margin:0'>Some body text.</p></body>",
        &options(),
    );
    let t = g.text();
    let lines: Vec<&str> = t.lines().collect();
    assert_eq!(lines[0], "Title", "{t}");
    assert_eq!(lines[1], "Some body text.", "{t}");
    assert!(g.get(0, 0).bold, "a heading is bold");
}

#[test]
fn a_positioned_box_inside_a_static_one_is_drawn_where_it_is_laid_out() {
    // The relative box is painted by an ancestor further up than its static
    // parent, and laid out relative to that parent, a line down.
    let g = frame(
        "<body style='margin:0'><p style='margin:0'>First</p><div><div style='position:relative'>Lifted</div></div></body>",
        &options(),
    );
    let t = g.text();
    let lines: Vec<&str> = t.lines().collect();
    assert_eq!(lines[0], "First", "{t}");
    assert_eq!(lines[1], "Lifted", "{t}");
}

#[test]
fn a_bordered_box_is_drawn_in_box_characters() {
    let g = frame(
        "<body style='margin:0'><div style='border:1px solid white; width:100px; height:72px'></div></body>",
        &options(),
    );
    let t = g.text();
    let first = t.lines().next().unwrap();
    assert!(first.starts_with('┌') && first.ends_with('┐'), "{t}");
    assert!(t.lines().any(|l| l.starts_with('└')), "{t}");
}

#[test]
fn a_named_caret_box_is_the_terminal_cursor() {
    let mut opts = options();
    opts.cursor_classes = vec!["caret".into()];
    let g = frame(
        "<body style='margin:0'><p style='margin:0'>ab<span class='caret' style='display:inline-block;width:2px;height:1em;background:red'></span>cd</p></body>",
        &opts,
    );
    assert_eq!(g.cursor, Some((2, 0)), "{}", g.text());
    assert_eq!(g.text().lines().next(), Some("ab▏cd"));
}

#[test]
fn the_wheel_scrolls_the_page_down() {
    let opts = options();
    let body: String = (0..60)
        .map(|i| format!("<p style='margin:0'>line {i}</p>"))
        .collect();
    let mut doc = page(
        &format!("<body style='margin:0'>{body}</body>"),
        &opts,
        40,
        10,
    );
    let m = opts.metrics;
    let at = |kind| MouseEvent {
        kind,
        column: 5,
        row: 5,
        modifiers: KeyModifiers::NONE,
    };
    for kind in [MouseEventKind::Moved, MouseEventKind::ScrollDown] {
        let ev = blitz_tui::input::mouse(&doc.inner(), &at(kind), m, 0.0).unwrap();
        doc.handle_ui_event(ev);
    }
    blitz_tui::settle(&mut doc, 0.0);
    let g = blitz_tui::paint(&doc.inner(), &opts, 40, 10);
    let first = g.text().lines().next().unwrap().to_string();
    assert_eq!(first, "line 3", "{}", g.text());
}

/// A table of cells, each drawing its right and bottom rule, the first row
/// its top and the first column its left: in whole cells, as a terminal
/// host lays one out.
fn ruled_table(m: Metrics) -> String {
    let (w, h) = (m.cw, m.ch);
    let cell = |text: &str, left: bool, top: bool, bottom: bool| {
        let width = if left { 6.0 } else { 5.0 } * w;
        let side = |on: bool, px: f32| if on { px } else { 0.0 };
        format!(
            "<div style='box-sizing:border-box; width:{width}px; border:0 solid white; \
             border-width:{}px {w}px {}px {}px'>{text}</div>",
            side(top, h),
            side(bottom, h),
            side(left, w),
        )
    };
    let row = |a: &str, b: &str, top: bool| {
        format!(
            "<div style='display:flex'>{}{}</div>",
            cell(a, true, top, true),
            cell(b, false, top, true)
        )
    };
    format!(
        "<body style='margin:0'>{}{}<p style='margin:0'>│ text ┼</p></body>",
        row("ab", "cd", true),
        row("ef", "gh", false)
    )
}

#[test]
fn borders_that_meet_are_joined_into_one_grid() {
    let opts = options();
    let g = frame(&ruled_table(opts.metrics), &opts);
    let t = g.text();
    let lines: Vec<&str> = t.lines().collect();
    assert_eq!(
        lines[..6],
        [
            "┌────┬────┐",
            "│ab  │cd  │",
            "├────┼────┤",
            "│ef  │gh  │",
            "└────┴────┘",
            // The page's own box characters are its text, not joined.
            "│ text ┼",
        ],
        "{t}"
    );
}

#[test]
fn a_box_over_the_page_keeps_its_own_corners() {
    let opts = options();
    let m = opts.metrics;
    let table = ruled_table(m);
    let over = format!(
        "<div style='position:absolute; z-index:1; left:0; top:0; box-sizing:border-box; \
         width:{}px; height:{}px; background:black; border:1px solid white'></div>",
        3.0 * m.cw,
        3.0 * m.ch
    );
    let g = frame(
        &table.replace(
            "<body style='margin:0'>",
            &format!("<body style='margin:0'>{over}"),
        ),
        &opts,
    );
    let t = g.text();
    let lines: Vec<&str> = t.lines().collect();
    // Its corners meet the table's rules beside them, and stay corners.
    assert!(lines[0].starts_with("┌─┐─"), "{t}");
    assert!(lines[2].starts_with("└─┘─"), "{t}");
}

/// A bar a row high over a scroller holding a filled box and a thin rule,
/// scrolled `top` pixels down.
fn scrolled(top: f64) -> Grid {
    let opts = options();
    let ch = opts.metrics.ch;
    let mut doc = page(
        &format!(
            "<body style='margin:0'><div style='height:{ch}px'>Bar</div>\
             <div id='s' style='height:{}px; overflow-y:auto'>\
             <div style='height:{}px; background:red'></div>\
             <div style='height:2px; margin:{}px 0; background:white'></div>\
             <div style='height:{}px'></div></div></body>",
            ch * 5.0,
            ch * 2.0,
            ch / 2.0 - 1.0,
            ch * 20.0,
        ),
        &opts,
        40,
        10,
    );
    {
        let mut inner = doc.inner_mut();
        let id = inner.query_selector("#s").unwrap().unwrap();
        inner.scroll_to(id, 0.0, top, blitz_dom::ScrollBehavior::Instant);
    }
    blitz_tui::settle(&mut doc, 0.0);
    blitz_tui::paint(&doc.inner(), &opts, 40, 10)
}

#[test]
fn a_box_scrolled_out_of_view_leaves_no_rule_at_the_edge() {
    let ch = f64::from(options().metrics.ch);
    // The box partly in view, a sliver of it, and none of it.
    for top in [ch, ch * 1.75, ch * 2.0, ch * 4.0] {
        let text = scrolled(top).text();
        assert_eq!(text.lines().next(), Some("Bar"), "at {top}:\n{text}");
    }
}

#[test]
fn a_thin_box_is_a_rule_while_its_middle_is_in_view() {
    let ch = f64::from(options().metrics.ch);
    let rules = |top| scrolled(top).text().matches('─').count();
    assert_eq!(rules(0.0), 40);
    assert_eq!(rules(ch * 2.0), 40);
    assert_eq!(rules(ch * 4.0), 0);
}
