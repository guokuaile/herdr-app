//! A conservative, per-frame match for the local Codex single-line composer.
use super::{Rgb, Value, vt};
use std::ops::RangeInclusive;

pub(super) fn local_codex(address: &str, record: Option<&Value>) -> bool {
    let Some(record) = record else { return false };
    address.strip_prefix('t').is_some_and(|id| {
        !id.is_empty() && id.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    }) && record["state"] == "live"
        && record["machine"].is_null()
        && record.pointer("/foreground/argv/0").and_then(Value::as_str)
            .and_then(|path| std::path::Path::new(path).file_name()).is_some_and(|name| name == "codex")
        && record.pointer("/report/app").is_none_or(|app| app == "codex")
}

// Captured with the four Perch palettes. The terminal's own background
// participates in the match so a theme change invalidates old frames.
const PALETTES: [(Rgb, Rgb, Rgb); 4] = [
    (Rgb(66,70,86), Rgb(204,212,246), Rgb(88,92,106)),
    (Rgb(227,224,217), Rgb(51,51,49), Rgb(217,215,208)),
    (Rgb(36,40,59), Rgb(192,202,245), Rgb(62,65,82)),
    (Rgb(242,242,240), Rgb(51,51,49), Rgb(232,232,230)),
];

pub(super) fn draft_rows(frame: &vt::Frame, scrolled: bool) -> Option<RangeInclusive<usize>> {
    if scrolled || !frame.search_spans.is_empty() {
        return None;
    }
    let (x, y) = frame.cursor_cell?;
    let (x, y) = (usize::from(x), usize::from(y));
    let line = frame.rows.get(y)?;
    let blank = |cell: &vt::Cell| cell.text.is_empty() || cell.text == " ";
    let mark = line.iter().position(|c| !blank(c))?;
    if line[mark].text != "›" || !line.get(mark + 1).is_some_and(blank)
        || x < mark + 2 || x >= line.len() || super::bidi_row(line).is_some() {
        return None;
    }
    let &(_, fg, bg) = PALETTES.iter().find(|(base, _, _)| *base == frame.bg)?;
    // Codex paints a full-width blank strip above and below a single draft.
    // A wrapped draft, mixed highlighting or any decorated cell is ambiguous.
    let rows = y.checked_sub(1)?..=y + 1;
    for i in rows.clone() {
        let row = frame.rows.get(i)?;
        if row.len() != line.len() || row.iter().any(|c| {
            c.bg != Some(bg) || c.fg != fg || c.inverse || c.selection_bg.is_some() ||
            c.underline.is_some() || c.strike || c.italic || (i != y && !blank(c))
        }) {
            return None;
        }
    }
    Some(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn foreground_is_evidence_not_a_title_or_stale_report() {
        let mut record = json!({"foreground":{"argv":["/local/codex"]}, "state":"live", "report":{"app":"codex"}, "argv":["codex"]});
        assert!(local_codex("t13", Some(&record)));
        assert!(!local_codex("host:t13", Some(&record)));
        assert!(!local_codex("t13", None));
        record["report"]["app"] = json!("claude-code");
        assert!(!local_codex("t13", Some(&record)));
        record["report"]["app"] = json!("codex");
        for argv in [json!([]), json!(["zsh"]), json!(["ssh","codex"]), json!(["tmux"]), json!(["/usr/bin/python3","codex"])] {
            record["foreground"]["argv"] = argv;
            assert!(!local_codex("t13", Some(&record)));
        }
    }

    fn write_sample(term: &mut vt::Vt, (base, fg, bg): (Rgb, Rgb, Rgb)) {
        let mut theme = vt::theme();
        theme.bg = base;
        theme.fg = fg;
        theme.minimum_contrast = 1.0;
        term.set_theme(theme);
        let color = format!("\x1b[38;2;{};{};{};48;2;{};{};{}m", fg.0,fg.1,fg.2,bg.0,bg.1,bg.2);
        let pad = " ".repeat(28);
        term.write(format!("\x1b[2J\x1b[H{color}code{space:24}\x1b[2;1H{pad}\x1b[3;1H\x1b[1m›\x1b[22m draft{space:21}\x1b[4;1H{pad}\x1b[0m\x1b[3;8H\x1b[?25h",space="").as_bytes());
    }

    #[test]
    fn match_is_scoped_to_one_unambiguous_draft() {
        for colors in PALETTES {
            let mut term = vt::Vt::new(28, 6);
            write_sample(&mut term, colors);
            let mut frame = term.frame();
            assert_eq!(draft_rows(&frame, false), Some(1..=3));
            assert!(draft_rows(&frame, true).is_none());
            frame.cursor_cell = None;
            assert!(draft_rows(&frame, false).is_none());
            frame.cursor_cell = Some((7, 2));
            frame.bg = Rgb(0, 0, 0);
            assert!(draft_rows(&frame, false).is_none());
            frame.bg = colors.0;
            frame.search_spans.push(vt::SearchSpan {row:2, start:2, end:5, selected:true});
            assert!(draft_rows(&frame, false).is_none());
            frame.search_spans.clear();
            for edit in ["\x1b[2;1Hwrapped", "\x1b[3;1H$", "\x1b[3;3H\x1b[4m_", "\x1b[3;4H\x1b[7mX", "\x1b[3;4Hא"] {
                write_sample(&mut term, colors);
                term.write(format!("{edit}\x1b[3;8H").as_bytes());
                assert!(draft_rows(&term.frame(), false).is_none(), "{edit:?}");
            }
            write_sample(&mut term, colors);
            term.select_at(Some(vt::CellPosition {row:2, col:3}), None, "cell").unwrap();
            assert!(draft_rows(&term.frame(), false).is_none());
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn metal_readback_preserves_code_selection_and_preedit() {
        use super::super::{Grid, TerminalView, paint_grid};
        use gpui::{prelude::*, *};
        use std::{cell::RefCell, rc::Rc, sync::Arc};
        struct Sample(Rc<RefCell<Grid>>, bool);
        impl Render for Sample {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let grid = self.0.clone();
                let enabled = self.1;
                div().size_full().bg(rgb(0x5a384b)).child(canvas(|_,_,_| {}, move |bounds, _, window, cx| {
                    let frame = grid.borrow_mut().display_frame();
                    paint_grid(bounds, &grid, true, enabled, frame, window, cx);
                }).size_full())
            }
        }
        let mut cx = HeadlessAppContext::with_platform(Arc::new(gpui_apple::AppleTextSystem::new()), Arc::new(()), gpui_platform::current_headless_renderer);
        let mut settings = crate::settings::get().as_ref().clone();
        settings.terminal_padding = [0.,0.];
        settings.terminal_opacity = 0.8;
        crate::settings::set(settings);
        let handle = cx.open_window(size(px(280.),px(120.)), |window,cx| {
            let view = cx.new(|cx| TerminalView::attach(crate::hc::offline(), "t1".into(), (28,6), cx));
            let grid = view.read(cx).grid.clone();
            grid.borrow_mut().fit(28, 6, size(px(10.),px(20.)), window.scale_factor());
            cx.new(|_| Sample(grid, false))
        }).unwrap();
        for palette in PALETTES {
            let mut render = |enabled, reset, select| {
                handle.update(&mut cx, |sample,_,cx| {
                    sample.1 = enabled;
                    if reset {
                        let mut grid = sample.0.borrow_mut();
                        grid.vt.clear_selection();
                        write_sample(&mut grid.vt, palette);
                        grid.marked = Some("ni".into());
                    }
                    if select {
                        sample.0.borrow_mut().vt.select_at(Some(vt::CellPosition {row:2, col:3}),None,"cell").unwrap();
                    }
                    cx.notify();
                }).unwrap();
                cx.update_window(handle.into(), |_,window,cx| {
                    let _ = window.draw(cx);
                    window.render_to_image().unwrap()
                }).unwrap()
            };
            let off = render(false,true,false);
            let on = render(true,false,false);
            let restored = render(false,false,false);
            assert_eq!(off.as_raw(), restored.as_raw(), "switching to a shell must restore the cached row");
            let scale = on.width() / 280;
            let px_at = |img:&image::RgbaImage,x,y| img.get_pixel(x*scale,y*scale).0;
            let base = px_at(&off,205,110);
            assert_ne!(px_at(&off,205,50), base);
            for y in [30,50,70] {
                let pixel = px_at(&on,205,y);
                assert_eq!(pixel[3],base[3]);
                assert!((0..3).all(|i| pixel[i].abs_diff(base[i]) <= 1), "{palette:?} {pixel:?} {base:?}");
            }
            for y in 0..20*scale {
                for x in 0..on.width() {
                    assert_eq!(on.get_pixel(x,y),off.get_pixel(x,y), "same-color code row");
                }
            }
            for y in 40*scale..60*scale {
                for x in 70*scale..80*scale {
                    assert_eq!(on.get_pixel(x,y),off.get_pixel(x,y), "marked text and underline");
                }
            }
            let selected = render(true,false,true);
            let original = render(false,false,false);
            assert_eq!(selected.as_raw(), original.as_raw(), "selected draft must be untouched");
        }

        // The Codex background match must never force a bar over the user's choice.
        use crate::settings::CursorStyle;
        for (style, width, cols, rows) in [
            (CursorStyle::Program, 1, 10, 20),
            (CursorStyle::Bar, 1, 1, 20),
            (CursorStyle::Bar, 4, 4, 20),
            (CursorStyle::Underline, 3, 10, 3),
        ] {
            let mut prefs = crate::settings::get().as_ref().clone();
            prefs.cursor_shape = style;
            prefs.cursor_width = width;
            crate::settings::set(prefs);
            handle.update(&mut cx, |sample, _, cx| {
                sample.1 = true;
                let mut grid = sample.0.borrow_mut();
                grid.marked = None;
                grid.vt.clear_selection();
                write_sample(&mut grid.vt, PALETTES[0]);
                grid.vt.write(b"\x1b[2 q");
                cx.notify();
            }).unwrap();
            let image = cx.update_window(handle.into(), |_, window, cx| {
                let _ = window.draw(cx);
                window.render_to_image().unwrap()
            }).unwrap();
            let scale = image.width() / 280;
            let background = image.get_pixel(205 * scale, 50 * scale);
            for y in 0..20 * scale {
                for x in 0..10 * scale {
                    let pixel = image.get_pixel(70 * scale + x, 40 * scale + y);
                    assert_eq!(pixel != background, x < cols * scale && y >= (20 - rows) * scale,
                               "{style:?} {width}px at {x},{y}");
                }
            }
        }
    }
}
