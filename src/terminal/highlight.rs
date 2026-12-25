//! Visual hints for plain output. Only the visible, changed logical line is
//! scanned. Never resolve paths, open links or change the terminal's cells.
use super::{Rgb, vt};
use crate::settings::{Settings, SmartHighlighting};
use regex::Regex;
use std::{net::{IpAddr, SocketAddr}, ops::Range, rc::Rc, sync::LazyLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind { Directory, File, Url, Address }

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Palette([Rgb; 4]);

impl Palette {
    pub(super) fn new(settings: &Settings, frame: &vt::Frame, agent: bool, theme: &vt::Theme) -> Option<Self> {
        if settings.smart_highlighting == SmartHighlighting::Off || (frame.alt_screen && !agent) || !frame.search_spans.is_empty() {
            return None;
        }
        // The wallpaper is composited behind this canvas. Reserve contrast
        // for the tint (up to 6.3:1 against the base) without reading GPU pixels.
        let minimum = theme.minimum_contrast.max(4.5 + 1.8 * (1.0 - settings.terminal_opacity));
        let ink = if vt::contrast(Rgb(0, 0, 0), frame.bg) > vt::contrast(Rgb(255, 255, 255), frame.bg) { 0 } else { 255 };
        let colors = [6, 2, 5, 3].map(|index| {
            let mut color = theme.palette16[index];
            // Keep the theme hue, adding ink only for low-contrast swatches.
            for _ in 0..16 {
                if vt::contrast(color, frame.bg) >= minimum { return color; }
                let mix = |v: u8| ((7 * u16::from(v) + ink) / 8) as u8;
                color = Rgb(mix(color.0), mix(color.1), mix(color.2));
            }
            Rgb(ink as u8, ink as u8, ink as u8)
        });
        Some(Self(colors))
    }
}

// The native click matcher also resolves files and joins words separated by
// spaces. Hints need a bounded, lexical pass instead, including bare filenames.
static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(
    r#"(?i:https?|ftp|ssh)://[^\s<>"'`，。；！？、（）【】「」《》]+|\[[0-9a-fA-F:.]+\](?::[0-9]+)?|["'](?:[.~]?[\\/]|[a-zA-Z]:[\\/])[^"'\r\n]+["']|[\w.~$@:/\\#%+-]+"#
).expect("terminal word pattern"));

fn file_name(name: &str) -> bool {
    if matches!(name, "Makefile" | "Dockerfile" | "Gemfile" | "Cargo.lock" | ".gitignore" | ".env" | ".zshrc" | ".bashrc") {
        return true;
    }
    let Some((base, ext)) = name.rsplit_once('.') else { return false };
    if base.is_empty() || ext.len() > 10 { return false; }
    matches!(ext.to_ascii_lowercase().as_str(),
        "md" | "mdx" | "txt" | "rst" | "pdf" | "docx" | "xlsx" | "csv" | "tsv" | "log" | "lock" |
        "js" | "cjs" | "mjs" | "jsx" | "ts" | "tsx" | "vue" | "html" | "css" | "scss" | "json" | "jsonl" |
        "xml" | "yaml" | "yml" | "toml" | "ini" | "conf" | "properties" | "gradle" | "sql" | "sh" | "bash" | "zsh" |
        "rs" | "go" | "py" | "rb" | "java" | "kt" | "swift" | "c" | "cpp" | "h" | "hpp" | "cs" | "m" | "mm" |
        "lua" | "dart" | "php" | "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "zip" | "gz" | "tar" | "wasm")
}

fn hints(text: &str, mut emit: impl FnMut(Range<usize>, Kind)) {
    if !text.contains(['.', '/', '\\', ':']) && !text.contains("Makefile") && !text.contains("Dockerfile") && !text.contains("Gemfile") {
        return;
    }
    for m in WORD.find_iter(text) {
        let token = m.as_str().trim_matches(['"', '\'']);
        let start = m.start() + (m.len() - token.len()) / 2;
        let token = token.trim_end_matches([',', '.', ';', ')', '!', '?']);
        let token = if token.ends_with("::") { token } else { token.trim_end_matches(':') };
        if token.is_empty() || token == "::" { continue; }
        let end = start + token.len();
        if let Some((_, host)) = token.split_once("://") {
            if host.starts_with(|c: char| c.is_alphanumeric() || c == '[') {
                emit(start..end, Kind::Url);
            }
            continue;
        }
        if token.contains(['.', ':']) && (token.parse::<IpAddr>().is_ok() || token.parse::<SocketAddr>().is_ok()) {
            emit(start..end, Kind::Address);
            continue;
        }
        let split = token.rfind(['/', '\\']).map_or(0, |i| i + 1);
        // A bare method call such as console.log(...) is not a filename.
        if split == 0 && text[end..].starts_with('(') { continue; }
        let leaf = &token[split..];
        let bare = leaf.split([':', '#']).next().unwrap_or_default();
        let rooted = token.starts_with('/') || token.starts_with("~/") || token.starts_with("./")
            || token.starts_with("../") || token.starts_with("$HOME/") || token.starts_with(".\\")
            || token.starts_with("..\\") || token.starts_with("\\\\")
            || (token.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
                && token.get(1..3).is_some_and(|s| matches!(s, ":\\" | ":/")));
        let file = file_name(bare) || (rooted && bare.rsplit_once('.').is_some_and(|(stem, ext)|
            !stem.is_empty() && (1..=10).contains(&ext.len()) && ext.starts_with(|c: char| c.is_ascii_alphabetic())));
        if file && !token.contains('@') {
            if split > 0 { emit(start..start+split, Kind::Directory); }
            emit(start+split..end, Kind::File);
        } else if token.len() > 1 && (rooted || (token.ends_with('/') && token.starts_with(char::is_alphabetic))) {
            emit(start..end, Kind::Directory);
        }
    }
}

/// Byte indices refer to whole graphemes, including their trailing wide cells.
/// Unstyled blanks still separate two words even after a cursor movement.
pub(super) fn colors(rows: &[Rc<Vec<vt::Cell>>], palette: Palette) -> Vec<Option<Rgb>> {
    let cells = rows.iter().map(|row| row.len()).sum();
    let mut text = String::with_capacity(cells);
    let mut bytes = Vec::with_capacity(cells);
    for row in rows {
        let mut tail = false;
        for c in row.iter() {
            if tail {
                bytes.push(bytes[bytes.len()-1]);
            } else {
                bytes.push(text.len());
                if !c.wrap_spacer {
                    text.push_str(if c.text.is_empty() { " " } else { &c.text });
                }
            }
            tail = c.wide;
        }
    }
    let mut colors = Vec::new();
    hints(&text, |range, kind| {
        if colors.is_empty() { colors.resize(bytes.len(), None); }
        let first = bytes.partition_point(|&i| i < range.start);
        let last = bytes.partition_point(|&i| i < range.end);
        colors[first..last].fill(Some(palette.0[kind as usize]));
    });
    for (color, c) in colors.iter_mut().zip(rows.iter().flat_map(|row| row.iter())) {
        if c.wrap_spacer || c.explicit_fg || c.painted_bg().is_some() || c.inverse || c.faint || c.strike || c.underline.is_some() {
            *color = None;
        }
    }
    colors
}

#[cfg(test)]
mod tests {
    use super::*;
    use Kind::*;

    fn matches(text: &str) -> Vec<(&str, Kind)> {
        let mut out = Vec::new();
        hints(text, |range, kind| out.push((&text[range], kind)));
        out
    }

    #[test]
    fn distinguishes_directory_leaf_url_and_address_in_command_output() {
        let line = "Bash(sed -n '3,8p' /tmp/demo/docs/开发规范.md | cut -c1-900)";
        assert_eq!(matches(line), [("/tmp/demo/docs/", Directory), ("开发规范.md", File)]);
        assert_eq!(matches("T=.worktrees/.scratch/group/data.tsv; cat '$HOME/file.md'"), [
            (".worktrees/.scratch/group/", Directory), ("data.tsv", File), ("$HOME/", Directory), ("file.md", File)
        ]);
        assert_eq!(matches("文件：`src/main.rs:12:8`、README.md。 cd ~/workspace"), [
            ("src/", Directory), ("main.rs:12:8", File), ("README.md", File), ("~/workspace", Directory)
        ]);
        assert_eq!(matches(r#"cat "/tmp/my notes/笔记.md" 'C:\My Work\entry.ts'"#), [
            ("/tmp/my notes/", Directory), ("笔记.md", File), ("C:\\My Work\\", Directory), ("entry.ts", File)
        ]);
        assert_eq!(matches("(https://example.org/a.rs?q=xx&b=x#h)，127.0.0.1:8080 [::1]:443 2001:db8::1 2001:db8::"), [
            ("https://example.org/a.rs?q=xx&b=x#h", Url), ("127.0.0.1:8080", Address), ("[::1]:443", Address), ("2001:db8::1", Address), ("2001:db8::", Address)
        ]);
    }

    #[test]
    fn avoids_false_positives_and_invalid_ports() {
        for text in ["v1.2.3 2.5 4/5 2026/12/24 12:11:58", "foo.bar() owner/repo a / b x.y.z",
            "user@host.md example.com console.log(x) HTTP/1.1", "0.0.0.256 999.1.1.1 127.0.0.1:65536", ".... :: :::", "https://"] {
            assert_eq!(matches(text), [], "{text}");
        }
        for port in [0, 1, 65534, 65535] {
            let ip = format!("192.0.2.1:{port}");
            assert_eq!(matches(&ip), [(ip.as_str(), Address)]);
        }
    }

    const TEST: Palette = Palette([Rgb(1,2,3), Rgb(2,3,4), Rgb(3,4,5), Rgb(4,5,6)]);

    #[test]
    fn maps_wide_and_combining_text_across_real_soft_wraps() {
        let mut term = vt::Vt::new(10, 5);
        term.write("看 /tmp/报告.md\r\n".as_bytes());
        let f = term.frame();
        assert_eq!(&f.wraps[..2], [true, false]);
        assert_eq!(term.frame().wraps, f.wraps);
        let ink = colors(&f.rows[..2], TEST);
        assert_eq!(&ink[..3], &[None;3]);
        assert_eq!(&ink[3..8], &[Some(TEST.0[0]);5]);
        assert_eq!(&ink[8..15], &[Some(TEST.0[1]);7]);
        let mut odd = vt::Vt::new(9, 4);
        odd.write("看 /tmp/报告.md\r\n".as_bytes());
        let frame = odd.frame();
        let split = colors(&frame.rows[..2], TEST);
        assert_eq!(split[9], Some(TEST.0[1]));
        let mut edge = vt::Vt::new(10, 4);
        edge.write("看 /tmp/a报告.md\r\n".as_bytes());
        let frame = edge.frame();
        let split = colors(&frame.rows[..2], TEST);
        assert_eq!(split[8], Some(TEST.0[1]), "the first letter of a wide wrap still belongs to the file");
        assert_eq!(split[9], None);
        assert_eq!(split[10], Some(TEST.0[1]));
        let mut term = vt::Vt::new(32, 2);
        term.write("e\u{301} /tmp/a.md\r\n".as_bytes());
        let f = term.frame();
        let ink = colors(&f.rows[..1], TEST);
        assert_eq!(ink[1], None);
        assert_eq!(ink[2], Some(TEST.0[0]));
        assert_eq!(ink[7], Some(TEST.0[1]));
    }

    #[test]
    fn leaves_ansi_even_if_equal_to_default_selection_and_styled_text_untouched() {
        let mut term = vt::Vt::new(40, 4);
        let Rgb(r,g,b) = term.colors().fg;
        for style in ["32", "48;5;24", "2", "4", "7", "9", &format!("38;2;{r};{g};{b}")] {
            term.write(format!("\x1b[H\x1b[{style}m/tmp/a.md\x1b[0m /tmp/b.md\r\n").as_bytes());
            let frame = term.frame();
            let ink = colors(&frame.rows[..1], TEST);
            assert_eq!(&ink[..9], &[None;9], "{style}");
            assert_eq!(ink[10], Some(TEST.0[0]));
        }
        term.select_at(Some(vt::CellPosition {row:0, col:11}), None, "cell").unwrap();
        let frame = term.frame();
        let before = term.selection_text().unwrap();
        let ink = colors(&frame.rows[..1], TEST);
        assert_eq!(ink[11], None);
        assert_eq!(ink[12], Some(TEST.0[0]));
        assert_eq!(term.selection_text().unwrap(), before);
        assert_eq!(frame.rows[0][12].fg, term.colors().fg);
    }

    #[test]
    fn keeps_light_theme_links_legible_over_tinted_wallpaper() {
        let mut term = vt::Vt::new(32, 3);
        let mut frame = term.frame();
        let mut theme = term.colors().clone();
        frame.bg = Rgb(242, 242, 240);
        theme.palette16[5] = Rgb(133, 96, 127);
        theme.palette16[3] = Rgb(152, 121, 33);
        let mut settings = Settings { smart_highlighting: SmartHighlighting::Essential, ..Default::default() };
        let solid = Palette::new(&settings, &frame, true, &theme).unwrap();
        assert_eq!(solid.0[Url as usize], theme.palette16[5]);
        settings.terminal_opacity = 0.0;
        let palette = Palette::new(&settings, &frame, true, &theme).unwrap();
        let wallpaper = Rgb(207, 209, 207);
        for kind in [Url, Address] {
            assert!(vt::contrast(wallpaper, palette.0[kind as usize]) >= 4.5, "{kind:?}");
        }
    }

    #[test]
    fn respects_search_alternate_programs_and_theme_contrast() {
        let mut term = vt::Vt::new(40, 4);
        term.write(b"\x1b[?1049h/tmp/a.md\r\n");
        let mut f = term.frame();
        assert!(f.alt_screen);
        let on = Settings { smart_highlighting: SmartHighlighting::Essential, ..Default::default() };
        assert!(Palette::new(&Settings::default(), &f, true, term.colors()).is_none());
        assert!(Palette::new(&on, &f, false, term.colors()).is_none());
        for bg in [Rgb(245,245,245), Rgb(31,34,46)] {
            f.bg = bg;
            let palette = Palette::new(&on, &f, true, term.colors()).unwrap();
            assert!(palette.0.iter().all(|&c| vt::contrast(bg, c) >= 4.5));
        }
        f.search_spans.push(vt::SearchSpan{row:0, start:0, end:5, selected:true});
        assert!(Palette::new(&on, &f, true, term.colors()).is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn metal_toggles_cached_output_without_touching_ansi_or_the_input_row() {
        use super::super::{Grid, TerminalView, paint_grid};
        use gpui::{prelude::*, *};
        use std::{cell::RefCell, sync::Arc};

        struct Preview(Rc<RefCell<Grid>>);
        impl Render for Preview {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let grid = self.0.clone();
                canvas(|_,_,_| {}, move |bounds, _, window, cx| {
                    let frame = grid.borrow_mut().display_frame();
                    paint_grid(bounds, &grid, true, false, frame, window, cx);
                }).size_full()
            }
        }
        let mut cx = HeadlessAppContext::with_platform(Arc::new(gpui_apple::AppleTextSystem::new()), Arc::new(()), gpui_platform::current_headless_renderer);
        let original = crate::settings::get();
        let mut prefs = (*original).clone();
        prefs.terminal_padding = [0., 0.];
        crate::settings::set(prefs.clone());
        let handle = cx.open_window(size(px(500.), px(100.)), |window,cx| {
            let view = cx.new(|cx| TerminalView::attach(crate::hc::offline(), "t1".into(), (50,5), cx));
            let grid = view.read(cx).grid.clone();
            grid.borrow_mut().fit(50,5,size(px(10.),px(20.)), window.scale_factor());
            grid.borrow_mut().vt.write(b"/tmp/notes.md https://example.org 192.0.2.1:443\r\n\x1b[32m/tmp/ansi.md\x1b[0m\r\n/tmp/input.md");
            cx.new(|_| Preview(grid))
        }).unwrap();
        let mut render = |mode, bytes: &[u8]| {
            prefs.smart_highlighting = mode;
            crate::settings::set(prefs.clone());
            handle.update(&mut cx, |view,_,cx| {
                if !bytes.is_empty() { view.0.borrow_mut().vt.write(bytes); }
                cx.notify();
            }).unwrap();
            cx.update_window(handle.into(), |_,window,cx| {
                let _ = window.draw(cx);
                window.render_to_image().unwrap()
            }).unwrap()
        };
        use SmartHighlighting::{Off, Essential};
        let before = render(Off, b"");
        let after = render(Essential, b"");
        let scale = before.width() / 500;
        let changed = |a:&image::RgbaImage,b:&image::RgbaImage,cols:Range<u32>,row:u32| {
            (row*20*scale..(row+1)*20*scale).any(|y|
                (cols.start*10*scale..cols.end*10*scale).any(|x| a.get_pixel(x,y) != b.get_pixel(x,y)))
        };
        for range in [0..5, 5..13, 14..33, 34..47] {
            assert!(changed(&before, &after, range, 0));
        }
        assert!(!changed(&before, &after, 0..50, 1));
        assert!(!changed(&before, &after, 0..50, 2));
        assert_eq!(before.as_raw(), render(Off, b"").as_raw());
        let moved = render(Essential, b"\r\n");
        assert!(changed(&after, &moved, 0..10, 2));
        crate::settings::set((*original).clone());
    }
}
