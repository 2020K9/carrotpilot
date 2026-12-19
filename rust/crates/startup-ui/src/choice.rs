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
const DETAIL_SIZE: f64 = 11.5;
const DETAIL_LINE: f64 = 14.0;
const MAX_DETAIL_LINES: usize = 4;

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
    pub title_size: f64,
    pub detail_lines: Vec<String>,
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
    let scale = (w / CANVAS.0).min(h / CANVAS.1);
    let x = (w - CANVAS.0 * scale) / 2.0;
    let y = (h - CANVAS.1 * scale) / 2.0;
    let mut detail_lines = wrap(&spec.detail, DETAIL_SIZE * scale, 504.0 * scale, measure)?;
    if detail_lines.len() > MAX_DETAIL_LINES {
        detail_lines.truncate(MAX_DETAIL_LINES);
        if let Some(last) = detail_lines.last_mut() {
            last.push('…');
        }
    }
    let count = spec.options.len();
    let single = count == 1;
    let columns = if single { 1 } else { 2 };
    let rows = count.div_ceil(columns);
    let gap = 8.0;
    let top_min = 32.0 + (detail_lines.len() as f64 + 1.0) * DETAIL_LINE;
    let bottom = 214.0;
    let available = (bottom - top_min).max(40.0);
    let height = ((available - gap * (rows as f64 - 1.0)) / rows as f64).clamp(24.0, 44.0);
    let total = rows as f64 * height + (rows as f64 - 1.0) * gap;
    let top = (bottom - total).max(top_min);
    let (left, width) = if single {
        (16.0 + (504.0 - 300.0) / 2.0, 300.0)
    } else {
        (16.0, 246.0)
    };
    let mut buttons = Vec::with_capacity(count);
    for index in 0..count {
        let row = index / columns;
        let column = index % columns;
        let bx = if single {
            left
        } else if column == 0 {
            16.0
        } else {
            274.0
        };
        let by = top + row as f64 * (height + gap);
        buttons.push([
            (x + bx * scale) as f32,
            (y + by * scale) as f32,
            (width * scale) as f32,
            (height * scale) as f32,
        ]);
    }
    Ok(Layout {
        scale,
        x,
        y,
        title_size: 20.0,
        detail_lines,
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
        // The detail wrap truncates with an ellipsis when it runs past MAX_DETAIL_LINES.
        chars.insert(0x2026);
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
            (28.0 * scale).round_ties_even() as i32,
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
                x: (x + 16.0 * scale) as f32,
                y: (y + 8.0 * scale) as f32,
            },
            (self.layout.title_size * scale) as f32,
            rgba(255, 255, 255, 255),
        )?;
        for (index, line) in self.layout.detail_lines.iter().enumerate() {
            draw(
                renderer,
                font,
                line,
                Point {
                    x: (x + 16.0 * scale) as f32,
                    y: (y + (32.0 + index as f64 * DETAIL_LINE) * scale) as f32,
                },
                (DETAIL_SIZE * scale) as f32,
                rgba(205, 212, 222, 255),
            )?;
        }
        let label_size = (15.0 * scale) as f32;
        let hint_size = (9.5 * scale) as f32;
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
            let show_hint = !option.hint.is_empty() && bh >= 36.0 * scale as f32;
            let label_width = renderer
                .raw_font_measure(font, &option.label, label_size, 0.0)?
                .x;
            let hint_height = if show_hint { hint_size + 2.0 } else { 0.0 };
            let total = label_size + hint_height;
            let mut top = by + ((bh - total) / 2.0).floor();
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
                top += label_size;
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
        let footer_size = (10.5 * scale) as f32;
        let footer_width = renderer
            .raw_font_measure(font, &footer, footer_size, 0.0)?
            .x;
        draw(
            renderer,
            font,
            &footer,
            Point {
                x: (x + (CANVAS.0 * scale - f64::from(footer_width)) / 2.0) as f32,
                y: (y + 222.0 * scale) as f32,
            },
            footer_size,
            rgba(150, 190, 235, 255),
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
            title: "업데이트 설치 방법".into(),
            detail: "새 버전을 받았습니다.\n설치 방법을 선택하세요.".into(),
            options: (0..options)
                .map(|index| OptionSpec {
                    key: format!("k{index}"),
                    label: format!("버튼 {index}"),
                    hint: "설명".into(),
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
    fn wraps_korean_detail_and_limits_lines() {
        let long = "가나다라마바사아자차카타파하 ".repeat(30);
        let lines = wrap(&long, 11.5, 100.0, &measure).unwrap();
        assert!(lines.len() > 4);
        let mut truncated = lines.clone();
        truncated.truncate(MAX_DETAIL_LINES);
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
        assert!(laid.detail_lines.last().unwrap().ends_with('…'));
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
        assert!((big.buttons[0][0] - 64.0).abs() < 0.01);
        assert!((big.buttons[1][0] - 1096.0).abs() < 0.01);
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
}
