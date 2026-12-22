//! Live pictures for the measuring commands, redrawn in place on stderr.
//!
//! On a terminal each command keeps one small picture up to date. In a log (not a terminal) it
//! prints a plain progress line every 10% instead. `NO_COLOR` turns colour off.

use std::io::{self, IsTerminal, Write};

use avowatt_core::stats::{self, Estimate};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;

use crate::hud::{self, BUTTER, DIM, FLESH, Field, LIMIT, Rgb, SKIN, Sample, TEXT, color, fg};

const RUNNING: Rgb = hud::FLESH;
const PAUSED: Rgb = hud::PIT;
const INTERVAL: Rgb = BUTTER;
const LEVELS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
/// Fewer resamples than the final result: the picture only needs to look right.
const LABEL: usize = 10;

pub struct Board {
    live: bool,
    color: bool,
    drawn: usize,
}

impl Board {
    pub fn new() -> Board {
        let live = io::stderr().is_terminal();
        Board {
            live,
            color: live && std::env::var_os("NO_COLOR").is_none(),
            drawn: 0,
        }
    }

    pub fn live(&self) -> bool {
        self.live
    }

    fn width(&self) -> usize {
        ratatui::crossterm::terminal::size()
            .map_or(80, |(w, _)| usize::from(w))
            .clamp(40, 140)
            - 1
    }

    /// Replaces the previous picture with `lines`. Each line must fit the terminal width.
    pub fn draw(&mut self, lines: &[String]) {
        let mut out = String::new();
        if self.drawn > 0 {
            out.push_str(&format!("\x1b[{}F", self.drawn));
        }
        for line in lines {
            out.push_str("\x1b[2K");
            out.push_str(line);
            out.push('\n');
        }
        for _ in lines.len()..self.drawn {
            out.push_str("\x1b[2K\n");
        }
        self.drawn = self.drawn.max(lines.len());
        let mut err = io::stderr().lock();
        let _ = err.write_all(out.as_bytes());
        let _ = err.flush();
    }

    fn paint(&self, rgb: Rgb, s: &str) -> String {
        if self.color {
            format!("\x1b[38;2;{};{};{}m{s}\x1b[0m", rgb.0, rgb.1, rgb.2)
        } else {
            s.to_string()
        }
    }

    fn dim(&self, s: &str) -> String {
        if self.color {
            format!("\x1b[2m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
}

/// The plain fallback: one line every 10%.
pub fn log(label: &str, done: usize, total: usize) {
    if done > 0 && (done == total || done * 10 / total != (done - 1) * 10 / total) {
        eprintln!("{label}: {done}/{total}");
    }
}

fn label(s: &str) -> String {
    format!("{s:<LABEL$}")
}

fn left_text(seconds: u64) -> String {
    match seconds {
        0 => String::new(),
        s if s < 90 => format!("{s} s left"),
        s => format!("{} min left", s.div_ceil(60)),
    }
}

/// `text` on the left and a dim `right` flush with the right edge. Both are plain text.
fn spread(b: &Board, text: &str, right: &str, width: usize) -> String {
    let gap = width
        .saturating_sub(text.chars().count() + right.chars().count())
        .max(1);
    format!("{text}{}{}", " ".repeat(gap), b.dim(right))
}

fn bar(b: &Board, value: f64, scale: f64, width: usize, rgb: Rgb) -> String {
    let filled = ((value / scale).clamp(0.0, 1.0) * width as f64).round() as usize;
    format!(
        "{}{}",
        b.paint(rgb, &"█".repeat(filled)),
        b.dim(&"─".repeat(width - filled))
    )
}

/// One column per sample, height scaled between the window's lowest and highest value.
fn levels(values: &[f64]) -> Vec<char> {
    let lo = values.iter().copied().fold(f64::INFINITY, f64::min);
    let hi = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    values
        .iter()
        .map(|v| {
            let t = if hi > lo { (v - lo) / (hi - lo) } else { 0.5 };
            LEVELS[(t * 7.0).round() as usize]
        })
        .collect()
}

/// Every pair's saving and the 95% interval on one number line that always includes zero.
struct Axis {
    dots: String,
    line: String,
    lo: String,
    hi: String,
    estimate: Option<Estimate>,
}

fn axis(pairs: &[(f64, f64)], width: usize) -> Axis {
    let diffs: Vec<f64> = pairs.iter().map(|(off, on)| off - on).collect();
    let estimate = (diffs.len() >= 2)
        .then(|| stats::paired_estimate(&diffs))
        .flatten();
    let (mut lo, mut hi) = (0.0_f64, 0.5_f64);
    for &d in &diffs {
        lo = lo.min(d);
        hi = hi.max(d);
    }
    if let Some(e) = estimate {
        lo = lo.min(e.lo_w);
        hi = hi.max(e.hi_w);
    }
    let pad = (hi - lo) * 0.08;
    let (lo, hi) = (lo - pad, hi + pad);
    let at = |w: f64| (((w - lo) / (hi - lo)) * (width - 1) as f64).round() as usize;

    let mut dots = vec![' '; width];
    for &d in &diffs {
        dots[at(d)] = '•';
    }
    let mut line: Vec<char> = vec!['─'; width];
    line[at(0.0)] = '┼';
    if let Some(e) = estimate {
        let (l, h, m) = (at(e.lo_w), at(e.hi_w), at(e.saving_w));
        for c in &mut line[l..=h] {
            *c = '━';
        }
        line[l] = '[';
        line[h] = ']';
        line[m] = '●';
    }
    Axis {
        dots: dots.into_iter().collect(),
        line: line.into_iter().collect(),
        // `+ 0.0` turns -0.0 into 0.0.
        lo: format!("{:.1} W", (lo * 10.0).round() / 10.0 + 0.0),
        hi: format!("{hi:.1} W"),
        estimate,
    }
}

fn verdict(e: &Estimate) -> &'static str {
    if e.lo_w > 0.0 {
        "clears zero"
    } else if e.hi_w < 0.0 {
        "below zero"
    } else {
        "overlaps zero"
    }
}

/// Everything `verify` knows while it runs.
#[derive(Default)]
pub struct Run {
    pub pairs: Vec<(f64, f64)>,
    pub total: usize,
    pub block_s: u64,
    pub samples: Vec<Sample>,
    pub limit: Option<f64>,
    /// Whether the target was paused in each block so far, the current one last.
    pub blocks: Vec<bool>,
    /// The target's name, safe to print.
    pub name: String,
    /// What is done to it: "paused" or "limited".
    pub verb: &'static str,
}

/// Lines printed above and below the picture.
const AROUND: u16 = 10;
const HUD_WIDTH: usize = 100;

/// `verify` on a large terminal: the whole experiment as one body of power with a gap for every
/// paused block, and the interval hanging in the gaps. `None` when it doesn't fit or colour is off.
pub fn verify_hud(b: &Board, run: &Run) -> Option<Vec<String>> {
    let width = b.width();
    let rows = ratatui::crossterm::terminal::size().map_or(24, |(_, h)| h);
    if !b.color || width < HUD_WIDTH || rows < 26 + AROUND {
        return None;
    }
    let height = (rows - AROUND).min(30);
    let buf = verify_picture(run, width as u16, height);
    Some(hud::to_ansi(&buf, b.color))
}

/// One entry per column of the field, spread over the whole experiment. A column that covers
/// several seconds shows their mean, but never mixes running and paused seconds.
fn columns(run: &Run, width: usize) -> Vec<Option<Sample>> {
    let seconds = run.total * 2 * run.block_s as usize;
    (0..width)
        .map(|c| {
            let from = c * seconds / width;
            let to = ((c + 1) * seconds / width).max(from + 1);
            let part = run.samples.get(from..to.min(run.samples.len()))?;
            let last = *part.last()?;
            let same: Vec<f64> = part
                .iter()
                .filter(|s| s.paused == last.paused)
                .map(|s| s.watts)
                .collect();
            Some(Sample {
                watts: same.iter().sum::<f64>() / same.len() as f64,
                ..last
            })
        })
        .collect()
}

fn verify_picture(run: &Run, width: u16, height: u16) -> Buffer {
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    buf.set_style(area, Style::new().fg(color(TEXT)).bg(color(hud::NIGHT)));
    // The field, the interval next to it, then the number.
    const LEFT: u16 = 4;
    const FIRST: u16 = 5;
    let field = usize::from(width - LEFT - 31);
    let (end, rows) = (LEFT + field as u16, height - 10);
    let side = end + 12;

    let done = run.pairs.len();
    let finished = done >= run.total;
    let mean = |f: fn(&(f64, f64)) -> f64| {
        (done > 0).then(|| run.pairs.iter().map(f).sum::<f64>() / done as f64)
    };
    let (running, paused) = (mean(|p| p.0), mean(|p| p.1));
    let estimate = axis(&run.pairs, 40).estimate;

    let columns = columns(run, field);
    let body = Field {
        at: (
            LEFT.into(),
            usize::from(FIRST) * 2,
            field,
            usize::from(rows) * 2,
        ),
        columns: &columns,
        top: hud::scale(&run.samples, run.limit),
        floor: paused,
        limit: run.limit,
    };
    let now = columns.iter().take_while(|c| c.is_some()).count();
    // Mean paused power plus the saving is mean running power, so the interval belongs on the same
    // scale: this is where power would have been without the pause.
    let ghost = estimate.zip(paused);
    let strength = |x: usize| match columns.get(x) {
        Some(Some(s)) if !s.paused => 0.0,
        // Nothing is claimed about seconds that haven't happened.
        Some(None) => 0.0,
        _ => 1.0,
    };
    body.draw(area, &mut buf, |canvas| {
        let Some((e, p)) = ghost else { return };
        let (high, low) = (body.y(p + e.hi_w), body.y(p + e.lo_w));
        let half = ((low - high) / 2.0).max(0.5);
        let fog = (0.9 / half).clamp(0.22, 0.6);
        for x in 0..field + 9 {
            for y in high as usize..=low as usize {
                let cover = (low.min(y as f64 + 1.0) - high.max(y as f64)).clamp(0.0, 1.0);
                let off = ((y as f64 + 0.5 - (high + low) / 2.0) / half)
                    .abs()
                    .min(1.0);
                let a = fog * cover * (1.0 - 0.55 * off) * strength(x);
                canvas.light(usize::from(LEFT) + x, y, hud::FOG, a);
            }
        }
    });
    if let Some((e, p)) = ghost {
        for x in (0..field + 9).filter(|&x| strength(x) > 0.0) {
            body.line(
                area,
                &mut buf,
                usize::from(LEFT) + x,
                p + e.saving_w,
                BUTTER,
            );
        }
        // The saving as a height, from the paused level up to the estimate.
        let row = |w: f64| (body.y(w) / 2.0) as u16;
        let (from, to) = (row(p + e.saving_w), row(p));
        for y in from.min(to) + 1..from.max(to) {
            let cell = &mut buf[(end + 6, y)];
            let ground = hud::ground(cell, 0.5);
            cell.set_symbol("│").set_fg(color(BUTTER)).set_bg(ground);
        }
        for x in 4..9 {
            body.line(area, &mut buf, usize::from(end) + x, p, BUTTER);
        }
    }
    if !finished && now < field {
        for y in FIRST..FIRST + rows {
            let cell = &mut buf[(LEFT + now as u16, y)];
            cell.set_symbol("│").set_fg(color(DIM));
        }
    }
    let number = match estimate {
        Some(e) if e.saving_w.abs() >= 99.95 => format!("{:.0}", e.saving_w),
        Some(e) => format!("{:.1}", e.saving_w),
        None => "--".into(),
    };
    let hue = if estimate.is_some() { BUTTER } else { SKIN };
    for (y, row) in (9..).zip(hud::tall_digits(&number)) {
        buf.set_string(side, y, row, fg(hue));
    }

    let mut put = |x: u16, y: u16, text: &str, style: Style| {
        if x < width && y < height {
            buf.set_stringn(x, y, text, usize::from(width - x), style);
        }
    };
    let right = |edge: u16, text: &str| edge.saturating_sub(text.chars().count() as u16);
    let title = format!("what disappears when {} is {}?", run.name, run.verb);
    put(LEFT, 1, &title, fg(TEXT));
    let elapsed = run.samples.len() as u64;
    let left = if finished {
        format!("all {} pairs measured", run.total)
    } else {
        left_text((run.total as u64 * 2 * run.block_s).saturating_sub(elapsed))
    };
    put(right(width - 2, &left), 1, &left, fg(DIM));
    if let Some(l) = run.limit {
        let label = format!("power limit {l:.0} W");
        let y = (body.y(l) / 2.0) as u16;
        put(right(end, &label), y.saturating_sub(1), &label, fg(LIMIT));
    }
    // Name one running and one paused block, inside their first appearance.
    let block = field as f64 / (run.total * 2) as f64;
    let named = |what: bool| run.blocks.iter().position(|&b| b == what);
    let bottom = FIRST + rows;
    for (what, label, style) in [(false, "running", fg(BUTTER)), (true, run.verb, fg(PAUSED))] {
        let Some(i) = named(what) else { continue };
        let room = block as usize;
        // Only once the block is drawn, and only if the word fits in it.
        if room > label.len() && now as f64 >= (i + 1) as f64 * block {
            let x = LEFT + (i as f64 * block + (block - label.len() as f64) / 2.0).round() as u16;
            let level = if what { paused } else { None };
            let y = level.map_or(bottom - rows / 2, |p| (body.y(p) / 2.0) as u16 - 3);
            put(x, y, label, style);
        }
    }
    // Leave out numbers that would run into each other.
    let every = (4.0 / (block * 2.0)).ceil().max(1.0) as usize;
    for i in (0..run.total).step_by(every) {
        let x = LEFT + ((i as f64 + 0.5) * block * 2.0) as u16;
        let c = if i < done { TEXT } else { SKIN };
        if i == 0 {
            put(x.saturating_sub(5).max(LEFT), bottom + 1, "pair 1", fg(c));
        } else {
            put(x, bottom + 1, &format!("{}", i + 1), fg(c));
        }
    }
    let note = if estimate.is_some() {
        "pale band: mean power if never paused, as thick as the 95% interval of the saving"
    } else {
        "the pale band and the saving appear after two pairs of blocks"
    };
    let note = note.replace("paused", run.verb);
    put(LEFT, bottom + 3, &note, fg(TEXT));
    let mut x = LEFT;
    for (colour, meaning, c) in [
        ("green", "running", FLESH),
        ("brown", run.verb, PAUSED),
        ("faint", "settling, not counted", DIM),
    ] {
        let key = format!("{colour}: {meaning}");
        put(x, bottom + 4, &key, fg(c));
        x += key.len() as u16 + 3;
    }

    put(side, 7, "watts saved", fg(DIM));
    match (estimate, paused, running) {
        (Some(e), Some(p), Some(r)) => {
            put(end + 2, (body.y(p) / 2.0) as u16, "0", fg(DIM));
            put(side, 15, "95% interval", fg(DIM));
            put(
                side,
                16,
                &format!("{:.2} to {:.2} W", e.lo_w, e.hi_w),
                fg(TEXT),
            );
            let style = fg(if e.lo_w > 0.0 { FLESH } else { PAUSED });
            put(side, 18, verdict(&e), style);
            if !finished {
                let so_far = format!("so far ({done} of {})", run.total);
                put(side, 19, &so_far, fg(DIM));
            }
            put(side, bottom + 1, &format!("{r:.2} − {p:.2} W"), fg(DIM));
        }
        _ => put(side, 15, "needs two pairs", fg(DIM)),
    }
    buf
}

/// `verify` on a small terminal: the latest pair as two bars, then every pair's saving and the 95% interval on a
/// number line that always includes zero, so you can see whether the interval clears it.
pub fn verify_frame(b: &Board, pairs: &[(f64, f64)], total: usize, block_s: u64) -> Vec<String> {
    let width = b.width();
    let done = pairs.len();
    let head = if done < total {
        format!("pair {} of {total}", done + 1)
    } else {
        format!("all {total} pairs measured")
    };
    let remaining = (total - done) as u64 * 2 * block_s;
    let mut lines = vec![spread(b, &head, &left_text(remaining), width)];
    let span = width - LABEL - 9;
    match pairs.last() {
        None => {
            lines.push(b.dim("running   measuring the first block…"));
            lines.push(String::new());
        }
        Some(&(off, on)) => {
            let scale = pairs.iter().map(|p| p.0.max(p.1)).fold(1.0, f64::max) * 1.1;
            lines.push(format!(
                "{}{} {off:>6.1} W",
                label("running"),
                bar(b, off, scale, span, RUNNING)
            ));
            lines.push(format!(
                "{}{} {on:>6.1} W",
                label("paused"),
                bar(b, on, scale, span, PAUSED)
            ));
        }
    }
    lines.push(String::new());

    let width = width - LABEL;
    let a = axis(pairs, width);
    lines.push(format!("{}{}", label("each pair"), b.dim(&a.dots)));
    lines.push(format!("{}{}", label("95% CI"), b.paint(INTERVAL, &a.line)));
    let gap = width.saturating_sub(a.lo.len() + a.hi.len());
    lines.push(b.dim(&format!(
        "{}{}{}{}",
        " ".repeat(LABEL),
        a.lo,
        " ".repeat(gap),
        a.hi
    )));
    let summary = a.estimate.map_or_else(
        || b.dim("the interval appears after two pairs"),
        |e| {
            format!(
                "saving {:.2} W ({:.2} to {:.2}), {}",
                e.saving_w,
                e.lo_w,
                e.hi_w,
                b.dim(verdict(&e))
            )
        },
    );
    lines.push(format!("{}{summary}", " ".repeat(LABEL)));
    lines
}

/// `lockin`: the on/off pattern and the measured power, side by side. When the action works,
/// the power row echoes the pattern row: the colours line up with the heights.
pub fn lockin_frame(
    b: &Board,
    name: &str,
    codes: &[bool],
    powers: &[f64],
    total: usize,
    slot_ms: u64,
) -> Vec<String> {
    let width = b.width();
    let window = width - LABEL;
    let done = powers.len();
    let skip = done.saturating_sub(window);
    let head = format!("{name}: slot {done} of {total}");
    let remaining = (total - done) as u64 * slot_ms / 1000;
    let mut lines = vec![spread(b, &head, &left_text(remaining), width)];
    let color = |paused: bool| if paused { PAUSED } else { RUNNING };
    let pattern: String = codes[skip..done]
        .iter()
        .map(|&p| b.paint(color(p), if p { "▁" } else { "▇" }))
        .collect();
    let echo: String = levels(&powers[skip..])
        .into_iter()
        .zip(&codes[skip..done])
        .map(|(c, &p)| b.paint(color(p), &c.to_string()))
        .collect();
    lines.push(format!("{}{pattern}", label("pattern")));
    lines.push(format!("{}{echo}", label("power")));
    lines.push(format!(
        "{}{} running  {} paused   {}",
        " ".repeat(LABEL),
        b.paint(RUNNING, "▇"),
        b.paint(PAUSED, "▁"),
        b.dim("power follows pattern = real saving")
    ));
    let estimate = (done >= 16)
        .then(|| stats::lockin_estimate(codes, powers))
        .flatten();
    lines.push(match estimate {
        Some(e) => format!("{}{}", label("estimate"), describe(&e)),
        None => format!("{}{}", label("estimate"), b.dim("collecting slots…")),
    });
    lines
}

fn describe(e: &Estimate) -> String {
    format!(
        "saving {:.2} W, 95% interval {:.2} to {:.2} W",
        e.saving_w, e.lo_w, e.hi_w
    )
}

/// `calibrate`: one column per second. A flat line is what a good idle floor looks like.
pub fn calibrate_frame(b: &Board, watts: &[f64], total: usize) -> Vec<String> {
    let width = b.width();
    let skip = watts.len().saturating_sub(width - LABEL);
    let head = format!("second {} of {total}", watts.len());
    let mut lines = vec![spread(
        b,
        &head,
        &left_text((total - watts.len()) as u64),
        width,
    )];
    let trace: String = levels(&watts[skip..]).into_iter().collect();
    lines.push(format!("{}{}", label("power"), b.paint(PAUSED, &trace)));
    let c = avowatt_core::experiment::calibration_from(watts.to_vec());
    lines.push(format!(
        "{}{:.2} W, varying by {:.1}%",
        label("idle"),
        c.mean_w,
        c.cv * 100.0
    ));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plain() -> Board {
        Board {
            live: true,
            color: false,
            drawn: 0,
        }
    }

    fn widest(lines: &[String]) -> usize {
        lines.iter().map(|l| l.chars().count()).max().unwrap()
    }

    #[test]
    fn verify_picture_fits_and_shows_the_interval() {
        let b = plain();
        let start = verify_frame(&b, &[], 12, 60);
        assert!(start[0].starts_with("pair 1 of 12") && start[0].ends_with("24 min left"));
        let pairs: Vec<(f64, f64)> = (0..6).map(|i| (20.0 + f64::from(i % 2), 8.0)).collect();
        let lines = verify_frame(&b, &pairs, 12, 60);
        assert!(widest(&lines) <= b.width(), "{lines:#?}");
        assert!(
            lines
                .iter()
                .any(|l| l.contains('[') && l.contains(']') && l.contains('●'))
        );
        assert!(lines.iter().any(|l| l.contains("clears zero")));
    }

    #[test]
    fn verify_hud_shows_blocks_trace_and_verdict() {
        let mut run = Run {
            total: 3,
            block_s: 8,
            limit: Some(20.0),
            name: "job".into(),
            verb: "paused",
            ..Default::default()
        };
        let text = |run: &Run| hud::to_ansi(&verify_picture(run, 109, 26), false).join("\n");
        assert!(text(&run).contains("needs two pairs"));
        for i in 0..48 {
            let paused = (i / 8) % 2 == 1;
            run.samples.push(Sample {
                watts: if paused { 4.0 } else { 15.0 },
                paused,
                settling: i % 8 < 2,
            });
        }
        run.blocks = vec![false, true, false, true, false, true];
        run.pairs = vec![(15.0, 4.0), (15.2, 4.1), (14.9, 4.0)];
        let t = text(&run);
        assert!(
            t.contains("when job is paused?") && t.contains("clears zero"),
            "{t}"
        );
        assert!(t.contains("all 3 pairs measured") && t.contains("paused"));
        assert!(t.lines().all(|l| l.chars().count() == 109));
    }

    #[test]
    fn lockin_picture_fits_and_follows_the_codes() {
        let b = plain();
        let codes = stats::prbs(240, 3);
        let powers: Vec<f64> = codes.iter().map(|&p| if p { 5.0 } else { 15.0 }).collect();
        let lines = lockin_frame(&b, "real", &codes, &powers, 240, 250);
        assert!(widest(&lines) <= b.width(), "{lines:#?}");
        let pattern: Vec<char> = lines[1].chars().skip(LABEL).collect();
        let power: Vec<char> = lines[2].chars().skip(LABEL).collect();
        for (p, w) in pattern.iter().zip(&power) {
            assert_eq!(*p == '▁', *w == '▁', "the power row echoes the pattern");
        }
        assert!(lines[4].contains("saving 10.00 W"));
    }

    #[test]
    fn calibrate_picture_fits() {
        let b = plain();
        let lines = calibrate_frame(&b, &[3.0, 3.1, 2.9], 60);
        assert!(widest(&lines) <= b.width());
        assert!(lines[2].contains("3.00 W"));
    }

    #[test]
    fn log_prints_every_tenth() {
        // Smoke test: never divides by zero or panics at the ends.
        for d in 0..=37 {
            log("x", d, 37);
        }
    }
}
