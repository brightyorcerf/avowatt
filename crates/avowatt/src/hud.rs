//! The look shared by the live view and `verify`: package power as a glowing body.
//!
//! Every pause cuts a dark gap into it. In `verify` a ghost edge hangs across each gap where power
//! would have been without the pause. Its thickness is the 95% interval, on the same scale as the
//! power itself, so it starts as fog and sharpens into a line as pairs come in.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders};

pub type Rgb = (u8, u8, u8);

pub const NIGHT: Rgb = (9, 13, 9);
pub const TEXT: Rgb = (221, 229, 205);
pub const DIM: Rgb = (116, 131, 101);
pub const SKIN: Rgb = (52, 74, 38);
pub const LEAF: Rgb = (92, 136, 48);
pub const FLESH: Rgb = (174, 214, 82);
pub const BUTTER: Rgb = (238, 247, 186);
/// The colour of an avocado's pit. It means one thing everywhere: the job is paused.
pub const PIT: Rgb = (217, 157, 98);
/// Only for the power limit and power at it.
pub const LIMIT: Rgb = (255, 88, 72);
/// The fog of the 95% interval.
pub const FOG: Rgb = (205, 230, 110);
/// Power that is there whether or not anything runs.
pub const BASELINE: Rgb = (62, 88, 45);

pub const fn color(c: Rgb) -> Color {
    Color::Rgb(c.0, c.1, c.2)
}

pub fn fg(c: Rgb) -> Style {
    Style::new().fg(color(c))
}

pub fn mix(a: Rgb, b: Rgb, t: f64) -> Rgb {
    let t = t.clamp(0.0, 1.0);
    let m = |x: u8, y: u8| (f64::from(x) + (f64::from(y) - f64::from(x)) * t).round() as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

/// One second of package power.
#[derive(Debug, Clone, Copy)]
pub struct Sample {
    pub watts: f64,
    pub paused: bool,
    /// Shown, but not part of the measurement.
    pub settling: bool,
}

/// The top of every power scale: room above both the peak and the limit.
pub fn scale(samples: &[Sample], limit: Option<f64>) -> f64 {
    let peak = samples.iter().map(|s| s.watts).fold(0.0, f64::max);
    (peak * 1.1).max(limit.unwrap_or(0.0) * 1.12).max(1.0)
}

/// A quiet title over empty space: no boxes, no rules.
pub fn panel<'a>(title: &str, note: &str) -> Block<'a> {
    let block = Block::default()
        .borders(Borders::TOP)
        .border_set(ratatui::symbols::border::EMPTY)
        .title(Line::styled(title.to_string(), fg(DIM)));
    if note.is_empty() {
        block
    } else {
        block.title(Line::styled(note.to_string(), fg(DIM)).right_aligned())
    }
}

/// Three-row digits drawn with thin lines.
pub fn big_digits(text: &str) -> [String; 3] {
    let mut rows = [String::new(), String::new(), String::new()];
    for (i, c) in text.chars().enumerate() {
        let glyph: [&str; 3] = match c {
            '0' => ["┏━┓", "┃ ┃", "┗━┛"],
            '1' => ["╺┓ ", " ┃ ", "╺┻╸"],
            '2' => ["┏━┓", "┏━┛", "┗━╸"],
            '3' => ["┏━┓", " ━┫", "┗━┛"],
            '4' => ["╻ ╻", "┗━┫", "  ╹"],
            '5' => ["┏━╸", "┗━┓", "┗━┛"],
            '6' => ["┏━╸", "┣━┓", "┗━┛"],
            '7' => ["┏━┓", "  ┃", "  ╹"],
            '8' => ["┏━┓", "┣━┫", "┗━┛"],
            '9' => ["┏━┓", "┗━┫", "┗━┛"],
            '-' => ["  ", "╺╸", "  "],
            '.' => [" ", " ", "▪"],
            _ => ["   ", "   ", "   "],
        };
        for (row, part) in rows.iter_mut().zip(glyph) {
            if i > 0 {
                row.push(' ');
            }
            row.push_str(part);
        }
    }
    rows
}

/// Half-block pixels: two square ones per cell, each with its own colour.
pub struct Canvas {
    width: usize,
    height: usize,
    pixels: Vec<Rgb>,
}

impl Canvas {
    pub fn new(area: Rect) -> Canvas {
        let (width, height) = (usize::from(area.width), usize::from(area.height) * 2);
        Canvas {
            width,
            height,
            pixels: vec![NIGHT; width * height],
        }
    }

    /// Lights a pixel. Light only ever adds up: a dimmer colour never darkens a brighter one.
    pub fn light(&mut self, x: usize, y: usize, hue: Rgb, strength: f64) {
        if x >= self.width || y >= self.height || strength <= 0.0 {
            return;
        }
        // A limited set of shades keeps the output, and a recording of it, small.
        let c = mix(NIGHT, hue, (strength * 64.0).round() / 64.0);
        let p = &mut self.pixels[y * self.width + x];
        *p = (p.0.max(c.0), p.1.max(c.1), p.2.max(c.2));
    }

    /// Puts the lit cells on the buffer. Dark ones are left alone.
    pub fn render(&self, area: Rect, buf: &mut Buffer) {
        for row in 0..self.height / 2 {
            for col in 0..self.width {
                let upper = self.pixels[row * 2 * self.width + col];
                let lower = self.pixels[(row * 2 + 1) * self.width + col];
                let cell = &mut buf[(area.x + col as u16, area.y + row as u16)];
                // Different symbols, so the shape survives without colour.
                let symbol = match (upper == NIGHT, lower == NIGHT) {
                    (true, true) => continue,
                    (true, false) => "▄",
                    (false, _) if upper == lower => "█",
                    (false, _) => "▀",
                };
                let (ink, ground) = match symbol {
                    "▄" => (lower, upper),
                    _ => (upper, lower),
                };
                cell.set_symbol(symbol).set_fg(color(ink));
                cell.set_bg(color(ground));
            }
        }
    }
}

/// The body of power inside a canvas.
pub struct Field<'a> {
    /// Left, top, width and height in pixels.
    pub at: (usize, usize, usize, usize),
    /// One entry per column, `None` where there is no reading.
    pub columns: &'a [Option<Sample>],
    pub top: f64,
    /// Power that stays when the job is paused, or the idle floor.
    pub floor: Option<f64>,
    pub limit: Option<f64>,
}

impl Field<'_> {
    /// Pixels from the canvas top to `watts`.
    pub fn y(&self, watts: f64) -> f64 {
        let (_, top, _, height) = self.at;
        top as f64 + height as f64 * (1.0 - (watts / self.top).clamp(0.0, 1.0))
    }

    /// The glowing body, without its surface.
    fn body(&self, canvas: &mut Canvas) {
        let (left, first, width, height) = self.at;
        let bottom = first + height;
        let floor = self.floor.map(|f| self.y(f));
        for (i, column) in self.columns.iter().enumerate().take(width) {
            let Some(s) = column else { continue };
            let surface = self.surface(s.watts).0;
            let from = match floor {
                // The baseline stays whole even when a paused second dips below its mean.
                Some(f) if s.paused => (self.y(s.watts).ceil() as usize).min(f as usize),
                _ => surface,
            };
            for row in from..bottom {
                // The glow belongs to the height, not to the column, so noise doesn't stripe it.
                let up = (bottom - row) as f64 / height as f64;
                let (hue, strength) = match (floor, s.paused) {
                    (Some(f), _) if row as f64 + 1.0 >= f => (BASELINE, 0.80),
                    // Whatever else still draws power while something is paused.
                    (_, true) => (PIT, 0.22 * settling(s)),
                    _ => (FLESH, (0.12 + 0.80 * up.powf(1.5)) * settling(s)),
                };
                canvas.light(left + i, row, hue, strength);
            }
        }
    }

    /// The first pixel row wholly below the surface cell, and how many eighths of that cell the
    /// surface fills.
    fn surface(&self, watts: f64) -> (usize, usize) {
        let (_, first, _, height) = self.at;
        let bottom = first + height;
        let eighths = ((bottom as f64 - self.y(watts)) * 4.0).round() as usize;
        (bottom - eighths / 8 * 2, eighths % 8)
    }

    /// Draws the field on `buf`. `more` can light up more of the canvas first.
    pub fn draw(&self, area: Rect, buf: &mut Buffer, more: impl FnOnce(&mut Canvas)) {
        const STEPS: [&str; 8] = [" ", "▁", "▂", "▃", "▄", "▅", "▆", "▇"];
        let (left, first, width, height) = self.at;
        let mut canvas = Canvas::new(area);
        self.body(&mut canvas);
        more(&mut canvas);
        canvas.render(area, buf);
        // The surface, in eighths of a cell: smoother than pixels, and the brightest part.
        for (i, column) in self.columns.iter().enumerate().take(width) {
            let Some(s) = column else { continue };
            if s.paused {
                let c = mix(NIGHT, PIT, settling(s));
                self.line(area, buf, left + i, s.watts, c);
                continue;
            }
            let (below, eighths) = self.surface(s.watts);
            if eighths == 0 || below < first + 2 {
                continue;
            }
            let up = (first + height - below) as f64 / height as f64;
            let c = mix(NIGHT, FLESH, (0.20 + 0.80 * up.powf(1.5)) * settling(s));
            let at = (area.x + (left + i) as u16, area.y + (below / 2 - 1) as u16);
            buf[at].set_symbol(STEPS[eighths]).set_fg(color(c));
        }
        if let Some(l) = self.limit {
            let y = area.y + (self.y(l) / 2.0) as u16;
            for x in 0..width {
                let hidden = |s: &Sample| !s.paused && s.watts >= l;
                if self
                    .columns
                    .get(x)
                    .copied()
                    .flatten()
                    .is_some_and(|s| hidden(&s))
                {
                    continue;
                }
                let cell = &mut buf[(area.x + (left + x) as u16, y)];
                let ground = ground(cell, 0.5);
                cell.set_symbol("┈")
                    .set_fg(color(mix(NIGHT, LIMIT, 0.8)))
                    .set_bg(ground);
            }
        }
    }

    /// A thin horizontal line at `watts` over what is already there, to a third of a cell.
    pub fn line(&self, area: Rect, buf: &mut Buffer, x: usize, watts: f64, c: Rgb) {
        let y = self.y(watts) / 2.0;
        let at = (area.x + x as u16, area.y + y as u16);
        let Some(cell) = buf.cell_mut(at) else { return };
        // The line covers the edge of the cell it touches, so the other half shows behind it.
        let (symbol, lower) =
            [("▔", 1.0), ("━", 0.5), ("▁", 0.0)][((y.fract() * 3.0) as usize).min(2)];
        let ground = ground(cell, lower);
        cell.set_symbol(symbol).set_fg(color(c)).set_bg(ground);
    }
}

/// One colour for a cell that may hold two pixels, so a line can be drawn over it. `lower` is how
/// much the lower pixel counts.
pub fn ground(cell: &ratatui::buffer::Cell, lower: f64) -> Color {
    match (cell.symbol(), cell.fg, cell.bg) {
        ("▀", Color::Rgb(a, b, c), Color::Rgb(d, e, f)) => {
            color(mix((a, b, c), (d, e, f), lower))
        }
        ("▄", Color::Rgb(a, b, c), Color::Rgb(d, e, f)) => {
            color(mix((d, e, f), (a, b, c), lower))
        }
        ("█", ink, _) => ink,
        (_, _, bg) => bg,
    }
}

/// Seconds that don't count are fainter.
fn settling(s: &Sample) -> f64 {
    if s.settling { 0.55 } else { 1.0 }
}

/// A number five rows high in thin connected lines.
pub fn tall_digits(text: &str) -> [String; 5] {
    let mut rows: [String; 5] = Default::default();
    for (i, c) in text.chars().enumerate() {
        let glyph: [&str; 5] = match c {
            '0' => ["┏━━━┓", "┃   ┃", "┃   ┃", "┃   ┃", "┗━━━┛"],
            '1' => ["╺━┓  ", "  ┃  ", "  ┃  ", "  ┃  ", "╺━┻━╸"],
            '2' => ["┏━━━┓", "    ┃", "┏━━━┛", "┃    ", "┗━━━╸"],
            '3' => ["╺━━━┓", "    ┃", " ━━━┫", "    ┃", "╺━━━┛"],
            '4' => ["╻   ╻", "┃   ┃", "┗━━━┫", "    ┃", "    ╹"],
            '5' => ["┏━━━╸", "┃    ", "┗━━━┓", "    ┃", "╺━━━┛"],
            '6' => ["┏━━━╸", "┃    ", "┣━━━┓", "┃   ┃", "┗━━━┛"],
            '7' => ["╺━━━┓", "    ┃", "    ┃", "    ┃", "    ╹"],
            '8' => ["┏━━━┓", "┃   ┃", "┣━━━┫", "┃   ┃", "┗━━━┛"],
            '9' => ["┏━━━┓", "┃   ┃", "┗━━━┫", "    ┃", "╺━━━┛"],
            '-' => ["   ", "   ", "╺━╸", "   ", "   "],
            '.' => [" ", " ", " ", " ", "▪"],
            _ => ["     "; 5],
        };
        for (row, part) in rows.iter_mut().zip(glyph) {
            if i > 0 {
                row.push(' ');
            }
            row.push_str(part);
        }
    }
    rows
}

/// The last seconds of power, newest at the right, filling `area`.
pub fn recent(
    area: Rect,
    buf: &mut Buffer,
    samples: &[Sample],
    limit: Option<f64>,
    floor: Option<f64>,
) {
    let width = usize::from(area.width);
    let shown = &samples[samples.len().saturating_sub(width)..];
    let mut columns = vec![None; width - shown.len()];
    columns.extend(shown.iter().copied().map(Some));
    Field {
        at: (0, 0, width, usize::from(area.height) * 2),
        columns: &columns,
        top: scale(samples, limit),
        floor,
        limit,
    }
    .draw(area, buf, |_| {});
}

/// The buffer as terminal lines, for a picture that is redrawn in place.
pub fn to_ansi(buf: &Buffer, colored: bool) -> Vec<String> {
    let sgr = |c: Color, code: u8| match c {
        Color::Rgb(r, g, b) => format!("\x1b[{code};2;{r};{g};{b}m"),
        _ => format!("\x1b[{}m", code + 1),
    };
    let mut lines = Vec::new();
    for y in buf.area.top()..buf.area.bottom() {
        let (mut line, mut last) = (String::new(), None);
        for x in buf.area.left()..buf.area.right() {
            let cell = &buf[(x, y)];
            let style = (cell.fg, cell.bg, cell.modifier.contains(Modifier::BOLD));
            if colored && last != Some(style) {
                line.push_str("\x1b[0m");
                if style.2 {
                    line.push_str("\x1b[1m");
                }
                line.push_str(&sgr(style.0, 38));
                line.push_str(&sgr(style.1, 48));
                last = Some(style);
            }
            line.push_str(cell.symbol());
        }
        if colored {
            line.push_str("\x1b[0m");
        }
        lines.push(line);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn samples(n: usize) -> Vec<Sample> {
        (0..n)
            .map(|i| Sample {
                watts: if (i / 8) % 2 == 0 { 14.0 } else { 3.0 },
                paused: (i / 8) % 2 == 1,
                settling: false,
            })
            .collect()
    }

    fn text(buf: &Buffer) -> String {
        to_ansi(buf, false).join("\n")
    }

    #[test]
    fn a_pause_cuts_a_gap_into_the_body() {
        let s = samples(40);
        let area = Rect::new(0, 0, 40, 9);
        let mut buf = Buffer::empty(area);
        recent(area, &mut buf, &s, Some(15.0), Some(3.0));
        let lit = |x: u16| {
            (0..9)
                .filter(|&y| buf[(x, y)].symbol() == "█" || buf[(x, y)].symbol() == "▀")
                .count()
        };
        assert!(lit(4) >= 7, "running: {}", text(&buf));
        assert!(lit(12) <= 3, "paused: {}", text(&buf));
        for (w, h) in [(0, 0), (1, 1), (7, 2), (100, 3)] {
            let area = Rect::new(0, 0, w, h);
            recent(area, &mut Buffer::empty(area), &s, Some(15.0), None);
        }
    }

    #[test]
    fn tall_digits_line_up() {
        for text in ["10.2", "-3.9", "145", "--", "678"] {
            let widths = tall_digits(text).map(|r| r.chars().count());
            assert!(widths.iter().all(|w| *w == widths[0] && *w <= 19), "{text}");
        }
    }
}
