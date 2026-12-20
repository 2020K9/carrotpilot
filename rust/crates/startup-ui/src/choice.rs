//! Build-method choice window shown by `rust/tools/device_build.sh` before an
//! update is built: prebuilt runtime or local compile, and the retry / previous
//! prebuild choices after a prebuild cannot be used.
//!
//! It is a mode of `openpilot-text-window` (already one of the 88 runtime
//! binaries) so a prebuilt set never has to know a new binary name:
//!
//!   openpilot-text-window --source-root ROOT --choice SPEC.json --answer OUT.json
//!   openpilot-text-window --source-root ROOT --choice SPEC.json --choice-preview shot.png
//!
//! A touch inside an option writes `{"key": ..., "timeout": false}` to OUT.json
//! and exits 0. After `timeout_sec` without a touch the default key is written
//! instead (`"timeout": true`), so an unattended comma never waits on a screen.
use crate::{
    draw::Draw,
    geometry::{Point, Rect},
    recovery::{app::wake_display, touch::Touch},
    renderer::{RawTextDraw, Renderer},
    Error,
};
use std::{
    collections::BTreeSet,
    fs,
    path::Path,
    time::{Duration, Instant},
};

pub const CANVAS: (f64, f64) = (536.0, 240.0);
pub const MAX_OPTIONS: usize = 6;
const MARGIN: f64 = 12.0;
const GAP: f64 = 8.0;
const TITLE_Y: f64 = 4.0;
const TITLE_SIZE: f64 = 22.0;
const DETAIL_Y: f64 = 28.0;
const DETAIL_SIZE: f64 = 12.5;
const DETAIL_LINE: f64 = 14.5;
const MAX_DETAIL_LINES: usize = 4;
const FOOTER_SIZE: f64 = 13.0;
const LABEL_MAX: f64 = 30.0;
const LABEL_MIN: f64 = 12.0;
const HINT_MAX: f64 = 15.0;
const HINT_MIN: f64 = 8.0;
const BUTTON_PAD: f64 = 12.0;

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OptionSpec {
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub hint: String,
}

#[derive(Clone, Debug, PartialEq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Spec {
    pub title: String,
    #[serde(default)]
    pub detail: String,
    pub options: Vec<OptionSpec>,
    #[serde(default)]
    pub timeout_sec: u64,
    #[serde(default)]
    pub default: String,
}

impl Spec {
    pub fn parse(bytes: &[u8]) -> Result<Self, Error> {
        let spec: Self =
            serde_json::from_slice(bytes).map_err(|_| Error::Contract("invalid choice spec"))?;
        if spec.options.is_empty() || spec.options.len() > MAX_OPTIONS {
            return Err(Error::Contract("invalid choice option count"));
        }
        let mut keys = BTreeSet::new();
        for option in &spec.options {
            if option.key.is_empty() || option.label.is_empty() || !keys.insert(option.key.as_str())
            {
                return Err(Error::Contract("invalid choice option"));
            }
        }
        if spec.timeout_sec > 0 && spec.default.is_empty() {
            return Err(Error::Contract("choice timeout has no default"));
        }
        Ok(spec)
    }
    fn default_label(&self) -> Option<&str> {
        self.options
            .iter()
            .find(|option| option.key == self.default)
            .map(|option| option.label.as_str())
    }
}

pub struct Layout {
    pub scale: f64,
    pub x: f64,
    pub y: f64,
    pub logical_h: f64,
    pub title_size: f64,
    pub detail_size: f64,
    pub detail_line: f64,
    pub detail_lines: Vec<String>,
    pub label_size: f64,
    pub hint_size: f64,
    pub footer_size: f64,
    pub footer_y: f64,
    pub buttons: Vec<[f32; 4]>,
    pub single: bool,
}

/// Greedy character wrap at the measured width. A break after a space is
/// preferred when the line had to be cut mid-word.
pub fn wrap(
    text: &str,
    size: f64,
    width: f64,
    measure: &impl Fn(&str, f64) -> Result<f64, Error>,
) -> Result<Vec<String>, Error> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let mut rest: Vec<char> = paragraph.chars().collect();
        if rest.is_empty() {
            lines.push(String::new());
            continue;
        }
        while !rest.is_empty() {
            let (mut low, mut high, mut best) = (1usize, rest.len(), 0usize);
            while low <= high {
                let mid = (low + high) / 2;
                let candidate: String = rest[..mid].iter().collect();
                if measure(&candidate, size)? <= width {
                    best = mid;
                    low = mid + 1;
                } else {
                    high = mid - 1;
                }
            }
            if best == 0 {
                best = 1;
            }
            let mut take = best;
            if best < rest.len() {
                if let Some(cut) = rest[..best].iter().rposition(|c| *c == ' ') {
                    if cut >= best / 2 {
                        take = cut + 1;
                    }
                }
            }
            let line: String = rest.drain(..take).collect();
            lines.push(line.trim_end().to_string());
        }
    }
    Ok(lines)
}

pub fn layout(
    spec: &Spec,
    dimensions: (i32, i32),
    measure: &impl Fn(&str, f64) -> Result<f64, Error>,
) -> Result<Layout, Error> {
    let (w, h) = (f64::from(dimensions.0), f64::from(dimensions.1));
    // Fill the whole display: the 536-wide canvas scales to the screen width and
    // its height follows the display aspect (268 logical on a 2160x1080 comma),
    // so there is no vertical letterbox margin around the buttons.
    let scale = (w / CANVAS.0).min(h / CANVAS.1);
    let logical_w = w / scale;
    let logical_h = h / scale;
    let x = ((logical_w - CANVAS.0) / 2.0).max(0.0) * scale;
    let y = 0.0;
    let text_width = CANVAS.0 - 2.0 * MARGIN;

    // The title is kept on one line by shrinking it, never by truncating it.
    let mut title_size = TITLE_SIZE;
    let title_width = measure(&spec.title, title_size * scale)?;
    if title_width > text_width * scale {
        title_size *= text_width * scale / title_width;
    }
    let mut detail_lines = if spec.detail.is_empty() {
        Vec::new()
    } else {
        wrap(
            &spec.detail,
            DETAIL_SIZE * scale,
            text_width * scale,
            measure,
        )?
    };
    if detail_lines.len() > MAX_DETAIL_LINES {
        detail_lines.truncate(MAX_DETAIL_LINES);
        if let Some(last) = detail_lines.last_mut() {
            last.push_str("...");
        }
    }
    let header_bottom = if detail_lines.is_empty() {
        TITLE_Y + title_size + 5.0
    } else {
        DETAIL_Y + detail_lines.len() as f64 * DETAIL_LINE + 5.0
    };
    let footer_y = logical_h - FOOTER_SIZE - 4.0;
    let buttons_bottom = footer_y - 5.0;
    let available = (buttons_bottom - header_bottom).max(40.0);

    let count = spec.options.len();
    let single = count == 1;
    let columns = if single { 1 } else { 2 };
    let rows = count.div_ceil(columns);
    let row_count = rows as f64;
    let height = ((available - GAP * (row_count - 1.0)) / row_count).max(24.0);
    let width = if single {
        text_width
    } else {
        (text_width - GAP) / 2.0
    };
    let mut buttons = Vec::with_capacity(count);
    for index in 0..count {
        let row = index / columns;
        let column = index % columns;
        let bx = MARGIN + column as f64 * (width + GAP);
        let by = header_bottom + row as f64 * (height + GAP);
        buttons.push([
            (x + bx * scale) as f32,
            (y + by * scale) as f32,
            (width * scale) as f32,
            (height * scale) as f32,
        ]);
    }

    // Button text is as large as the button height allows, then shrunk just
    // enough that the widest label or hint fits on one line inside the button.
    let text_pad = width - 2.0 * BUTTON_PAD;
    let mut label_size = (height * 0.34).clamp(LABEL_MIN, LABEL_MAX);
    for option in &spec.options {
        let measured = measure(&option.label, label_size * scale)? / scale;
        if measured > text_pad && measured > 0.0 {
            label_size = label_size.min(label_size * text_pad / measured);
        }
    }
    let mut hint_size = (label_size * 0.5).clamp(HINT_MIN, HINT_MAX);
    for option in &spec.options {
        if option.hint.is_empty() {
            continue;
        }
        let measured = measure(&option.hint, hint_size * scale)? / scale;
        if measured > text_pad && measured > 0.0 {
            hint_size = hint_size.min(hint_size * text_pad / measured);
        }
    }
    Ok(Layout {
        scale,
        x,
        y,
        logical_h,
        title_size,
        detail_size: DETAIL_SIZE,
        detail_line: DETAIL_LINE,
        detail_lines,
        label_size,
        hint_size,
        footer_size: FOOTER_SIZE,
        footer_y,
        buttons,
        single,
    })
}

pub fn hit(buttons: &[[f32; 4]], point: Point) -> Option<usize> {
    buttons.iter().position(|[x, y, width, height]| {
        Rect {
            x: *x,
            y: *y,
            width: *width,
            height: *height,
        }
        .contains(point)
    })
}

fn write_answer(path: &Path, key: &str, timeout: bool) -> Result<(), Error> {
    let payload = serde_json::json!({ "key": key, "timeout": timeout });
    let bytes =
        serde_json::to_vec(&payload).map_err(|_| Error::Contract("could not encode choice"))?;
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, bytes)?;
    fs::rename(&temporary, path)?;
    Ok(())
}

fn rgba(r: u8, g: u8, b: u8, a: u8) -> u32 {
    u32::from_le_bytes([r, g, b, a])
}

fn draw(
    renderer: &mut Renderer,
    font: u32,
    text: &str,
    position: Point,
    size: f32,
    color: u32,
) -> Result<(), Error> {
    renderer.raw_text(RawTextDraw {
        font,
        text,
        position,
        size,
        spacing: 0.0,
        color,
    })
}

struct Window {
    renderer: Renderer,
    spec: Spec,
    font: u32,
    layout: Layout,
}

impl Window {
    fn new(root: &Path, spec: Spec, dimensions: (i32, i32), preview: bool) -> Result<Self, Error> {
        let mut renderer = if preview {
            Renderer::raw_window(dimensions, "Build choice", 128, 20)?
        } else {
            Renderer::raw_window_inheriting_flags(dimensions, "Build choice", 20)?
        };
        renderer.set_exit_key(0);
        let scale = (f64::from(dimensions.0) / CANVAS.0).min(f64::from(dimensions.1) / CANVAS.1);
        let mut chars = BTreeSet::from_iter(32..127);
        let texts = std::iter::once(spec.title.as_str())
            .chain(std::iter::once(spec.detail.as_str()))
            .chain(["s left, auto select. Tap a choice on screen"].into_iter())
            .chain(
                spec.options
                    .iter()
                    .flat_map(|option| [option.label.as_str(), option.hint.as_str()]),
            );
        for text in texts {
            chars.extend(
                text.chars()
                    .filter(|c| u32::from(*c) >= 32)
                    .map(|c| u32::from(c) as i32),
            );
        }
        let points = chars.into_iter().collect::<Vec<_>>();
        let font = renderer.raw_font(
            &root.join("openpilot/selfdrive/assets/fonts/Pretendard-Medium.ttf"),
            // Rasterize above the largest drawn label so big button text stays sharp.
            (32.0 * scale).round_ties_even() as i32,
            &points,
        )?;
        let layout = {
            let measure = |text: &str, size: f64| -> Result<f64, Error> {
                Ok(f64::from(
                    renderer.raw_font_measure(font, text, size as f32, 0.0)?.x,
                ))
            };
            layout(&spec, dimensions, &measure)?
        };
        Ok(Self {
            renderer,
            spec,
            font,
            layout,
        })
    }
    fn paint(&mut self, remaining: Option<u64>) -> Result<(), Error> {
        let scale = self.layout.scale;
        let x = self.layout.x;
        let y = self.layout.y;
        let font = self.font;
        let renderer = &mut self.renderer;
        renderer.clear(rgba(17, 22, 29, 255))?;
        draw(
            renderer,
            font,
            &self.spec.title,
            Point {
                x: (x + MARGIN * scale) as f32,
                y: (y + TITLE_Y * scale) as f32,
            },
            (self.layout.title_size * scale) as f32,
            rgba(255, 255, 255, 255),
        )?;
        let detail_size = (self.layout.detail_size * scale) as f32;
        for (index, line) in self.layout.detail_lines.iter().enumerate() {
            draw(
                renderer,
                font,
                line,
                Point {
                    x: (x + MARGIN * scale) as f32,
                    y: (y + (DETAIL_Y + index as f64 * self.layout.detail_line) * scale) as f32,
                },
                detail_size,
                rgba(205, 212, 222, 255),
            )?;
        }
        let label_size = (self.layout.label_size * scale) as f32;
        let hint_size = (self.layout.hint_size * scale) as f32;
        let hint_gap = (4.0 * scale) as f32;
        for (index, option) in self.spec.options.iter().enumerate() {
            let [bx, by, bw, bh] = self.layout.buttons[index];
            renderer.rounded_segments(
                Rect {
                    x: bx,
                    y: by,
                    width: bw,
                    height: bh,
                },
                0.15,
                8,
                rgba(33, 104, 200, 255),
                false,
            );
            let show_hint = !option.hint.is_empty();
            let total = label_size + if show_hint { hint_gap + hint_size } else { 0.0 };
            let mut top = by + ((bh - total) / 2.0).floor();
            let label_width = renderer
                .raw_font_measure(font, &option.label, label_size, 0.0)?
                .x;
            draw(
                renderer,
                font,
                &option.label,
                Point {
                    x: bx + ((bw - label_width) / 2.0).floor(),
                    y: top,
                },
                label_size,
                rgba(255, 255, 255, 255),
            )?;
            if show_hint {
                top += label_size + hint_gap;
                let hint_width = renderer
                    .raw_font_measure(font, &option.hint, hint_size, 0.0)?
                    .x;
                draw(
                    renderer,
                    font,
                    &option.hint,
                    Point {
                        x: bx + ((bw - hint_width) / 2.0).floor(),
                        y: top,
                    },
                    hint_size,
                    rgba(220, 232, 248, 255),
                )?;
            }
        }
        let footer = match remaining {
            Some(seconds) => match self.spec.default_label() {
                Some(label) => format!("{seconds}s left, auto select: {label}"),
                None => format!("{seconds}s left, auto continue"),
            },
            None => "Tap a choice on screen".to_string(),
        };
        let mut footer_size = (self.layout.footer_size * scale) as f32;
        let mut footer_width = renderer
            .raw_font_measure(font, &footer, footer_size, 0.0)?
            .x;
        let max_footer = ((CANVAS.0 - 2.0 * MARGIN) * scale) as f32;
        if footer_width > max_footer && footer_width > 0.0 {
            footer_size *= max_footer / footer_width;
            footer_width = renderer
                .raw_font_measure(font, &footer, footer_size, 0.0)?
                .x;
        }
        draw(
            renderer,
            font,
            &footer,
            Point {
                x: (x + (CANVAS.0 * scale - f64::from(footer_width)) / 2.0) as f32,
                y: (y + self.layout.footer_y * scale) as f32,
            },
            footer_size,
            rgba(170, 205, 245, 255),
        )?;
        Ok(())
    }
    fn render(&mut self, remaining: Option<u64>) -> Result<(), Error> {
        self.renderer.raw_begin()?;
        let painted = self.paint(remaining);
        self.renderer.raw_end();
        painted
    }
}

pub fn run(root: &Path, spec_path: &Path, answer: &Path) -> Result<(), Error> {
    let spec = Spec::parse(&fs::read(spec_path)?)?;
    let system = Path::new("/");
    let dimensions = crate::recovery::app::device_size(system);
    wake_display(system);
    let mut window = Window::new(root, spec, dimensions, false)?;
    let comma = system.join("AGNOS").exists() || system.join("TICI").exists();
    let mut touch = Touch::open(&system.join("dev/input/by-path/platform-894000.i2c-event"));
    let deadline = if window.spec.timeout_sec > 0 {
        Some(Instant::now() + Duration::from_secs(window.spec.timeout_sec))
    } else {
        None
    };
    let mut chosen: Option<String> = None;
    let mut timed_out = false;
    while !window.renderer.should_close() {
        let remaining = deadline.map(|end| {
            let left = end.saturating_duration_since(Instant::now());
            let remaining_seconds = left.as_secs() + if left.subsec_millis() > 0 { 1 } else { 0 };
            remaining_seconds
        });
        window.render(remaining)?;
        if comma {
            window.renderer.poll_input();
        }
        let mouse = !touch.raw() && window.renderer.mouse_button_pressed(0);
        if touch.pressed(mouse) {
            let point = if touch.raw() {
                window.renderer.sample(0).0
            } else {
                window.renderer.mouse_position()
            };
            if let Some(index) = hit(&window.layout.buttons, point) {
                chosen = Some(window.spec.options[index].key.clone());
                break;
            }
        }
        if deadline.is_some_and(|end| Instant::now() >= end) {
            timed_out = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let key = chosen.unwrap_or_else(|| {
        if window.spec.default.is_empty() {
            window.spec.options[0].key.clone()
        } else {
            window.spec.default.clone()
        }
    });
    write_answer(answer, &key, timed_out)
}

pub fn preview(root: &Path, spec_path: &Path, output: &Path) -> Result<(), Error> {
    let spec = Spec::parse(&fs::read(spec_path)?)?;
    let dimensions = crate::recovery::app::device_size(Path::new("/"));
    let mut window = Window::new(root, spec, dimensions, true)?;
    window.renderer.ensure_render_target(dimensions)?;
    window.renderer.begin_capture()?;
    let painted = window.paint(Some(30));
    window.renderer.end_capture();
    painted?;
    window.renderer.screenshot(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measure(text: &str, size: f64) -> Result<f64, Error> {
        Ok(text.chars().count() as f64 * size * 0.6)
    }

    fn spec(options: usize) -> Spec {
        Spec {
            title: "Update install method".into(),
            detail: "A new version is available.\nChoose how to install it.".into(),
            options: (0..options)
                .map(|index| OptionSpec {
                    key: format!("k{index}"),
                    label: format!("Button {index}"),
                    hint: "Details".into(),
                })
                .collect(),
            timeout_sec: 30,
            default: "k0".into(),
        }
    }

    #[test]
    fn parses_and_rejects_bad_specs() {
        let json = br#"{"title":"t","detail":"d","options":[{"key":"a","label":"A"},{"key":"b","label":"B"}],"timeout_sec":10,"default":"a"}"#;
        let parsed = Spec::parse(json).unwrap();
        assert_eq!(parsed.options.len(), 2);
        assert!(Spec::parse(br#"{"title":"t","options":[]}"#).is_err());
        assert!(Spec::parse(
            br#"{"title":"t","options":[{"key":"a","label":"A"},{"key":"a","label":"B"}]}"#
        )
        .is_err());
        assert!(Spec::parse(
            br#"{"title":"t","options":[{"key":"a","label":"A"}],"timeout_sec":5}"#
        )
        .is_err());
        let too_many = format!(
            r#"{{"title":"t","options":[{}]}}"#,
            (0..7)
                .map(|i| format!(r#"{{"key":"k{i}","label":"L"}}"#))
                .collect::<Vec<_>>()
                .join(",")
        );
        assert!(Spec::parse(too_many.as_bytes()).is_err());
    }

    #[test]
    fn wraps_long_detail_and_limits_lines() {
        let long = "abcdefghijklmnopqrstuvwxyz ".repeat(30);
        let lines = wrap(&long, 12.5, 100.0, &measure).unwrap();
        assert!(lines.len() > 4);
        let laid = layout(
            &Spec {
                detail: long,
                ..spec(2)
            },
            (536, 240),
            &measure,
        )
        .unwrap();
        assert_eq!(laid.detail_lines.len(), MAX_DETAIL_LINES);
        assert!(laid.detail_lines.last().unwrap().ends_with("..."));
    }

    #[test]
    fn lays_out_up_to_six_buttons_inside_the_canvas() {
        for count in 1..=MAX_OPTIONS {
            let laid = layout(&spec(count), (536, 240), &measure).unwrap();
            assert_eq!(laid.buttons.len(), count);
            for [x, y, w, h] in &laid.buttons {
                assert!(*x >= 0.0 && *y >= 0.0);
                assert!(*x + *w <= 536.0 && *y + *h <= 240.0);
                assert!(*h >= 24.0);
            }
        }
        // 2x2 at 4x scale keeps the logical positions of the small canvas.
        let big = layout(&spec(4), (2144, 960), &measure).unwrap();
        assert!((big.scale - 4.0).abs() < 1e-9);
        assert!((big.buttons[0][0] - 48.0).abs() < 0.01);
        assert!((big.buttons[1][0] - 1088.0).abs() < 0.01);
        let [x, y, w, h] = big.buttons[0];
        let center = Point {
            x: x + w / 2.0,
            y: y + h / 2.0,
        };
        assert_eq!(hit(&big.buttons, center), Some(0));
        let [x, y, w, h] = big.buttons[1];
        let center = Point {
            x: x + w / 2.0,
            y: y + h / 2.0,
        };
        assert_eq!(hit(&big.buttons, center), Some(1));
        assert_eq!(hit(&big.buttons, Point { x: 5.0, y: 5.0 }), None);
    }

    #[test]
    fn fills_comma_screen_with_large_buttons_and_accurate_hits() {
        let laid = layout(&spec(4), (2160, 1080), &measure).unwrap();
        let scale = laid.scale;
        assert!((scale - 2160.0 / CANVAS.0).abs() < 1e-9);
        assert!((laid.logical_h - 268.0).abs() < 1e-6);
        let [x0, y0, w0, h0] = laid.buttons[0];
        let [x1, _, w1, _] = laid.buttons[1];
        assert!((f64::from(x0) - MARGIN * scale).abs() < 0.01);
        assert!((f64::from(x1 + w1) - (2160.0 - MARGIN * scale)).abs() < 0.01);
        assert!(f64::from(w0) >= 252.0 * scale - 0.01);
        // 2x2 rows fill most of the screen and each button is at least twice
        // the old 44-logical-unit height cap.
        assert!(f64::from(h0) >= 2.0 * 44.0 * scale - 0.05);
        let top = f64::from(y0);
        let bottom = f64::from(laid.buttons[2][1] + laid.buttons[2][3]);
        assert!((bottom - top) / 1080.0 >= 0.65);
        // Labels and hints are far larger than the old 15 and 9.5 sizes.
        assert!(laid.label_size > 20.0);
        assert!(laid.hint_size > 11.0);
        // Touch hit boxes match the drawn pixel rectangles: centres, inside
        // corners, gaps, and the header area.
        for (index, button) in laid.buttons.iter().enumerate() {
            let [x, y, w, h] = *button;
            for point in [
                Point {
                    x: x + w / 2.0,
                    y: y + h / 2.0,
                },
                Point {
                    x: x + 1.0,
                    y: y + 1.0,
                },
                Point {
                    x: x + w - 1.0,
                    y: y + h - 1.0,
                },
            ] {
                assert_eq!(hit(&laid.buttons, point), Some(index));
            }
        }
        let gap_x = (laid.buttons[0][0] + laid.buttons[0][2] + laid.buttons[1][0]) / 2.0;
        let gap_y = (laid.buttons[0][1] + laid.buttons[0][3] + laid.buttons[2][1]) / 2.0;
        assert_eq!(hit(&laid.buttons, Point { x: gap_x, y: gap_y }), None);
        assert_eq!(hit(&laid.buttons, Point { x: 100.0, y: 20.0 }), None);
    }

    #[test]
    fn two_options_wrap_most_of_the_screen_height() {
        let mut main = spec(2);
        main.detail = "New version 70311e7bb is available.\nChoose how to install it.\n(No touch: try prebuild only)".into();
        let laid = layout(&main, (2160, 1080), &measure).unwrap();
        assert_eq!(laid.detail_lines.len(), 3);
        let [_, y0, _, h0] = laid.buttons[0];
        let [_, y1, _, h1] = laid.buttons[1];
        assert!((y0 - y1).abs() < 0.01);
        assert!((h0 - h1).abs() < 0.01);
        assert!(f64::from(h0) / 1080.0 > 0.6);
    }

    #[test]
    fn long_title_shrinks_to_fit_without_truncation() {
        let mut wide = spec(2);
        wide.title = "Prebuild install failed on this device".repeat(3);
        let laid = layout(&wide, (2160, 1080), &measure).unwrap();
        assert!(laid.title_size < TITLE_SIZE);
        let width = measure(&wide.title, laid.title_size * laid.scale).unwrap();
        assert!(width <= (CANVAS.0 - 2.0 * MARGIN) * laid.scale + 0.01);
    }

    #[test]
    fn all_builtin_caption_text_is_ascii() {
        // The window loads Pretendard only; non-ASCII built-in text rendered as ???? before.
        let footer = format!("{}s left, auto select: {}", 30, "Local build");
        assert!(footer.is_ascii());
        assert!("Tap a choice on screen".is_ascii());
    }
}
