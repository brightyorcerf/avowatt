//! Live pictures for the measuring commands, redrawn in place on stderr.
//!
//! On a terminal each command keeps one small picture up to date. In a log (not a terminal) it
//! prints a plain progress line every 10% instead. `NO_COLOR` turns colour off.

use std::io::{self, IsTerminal, Write};

use avowatt_core::stats::{self, Estimate};

type Rgb = (u8, u8, u8);
const RUNNING: Rgb = (251, 191, 36);
const PAUSED: Rgb = (94, 234, 212);
const INTERVAL: Rgb = (240, 240, 240);
const LEVELS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
/// Fewer resamples than the final result: the picture only needs to look right.
const PREVIEW_REPS: usize = 300;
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
            .clamp(40, 120)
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

fn left(seconds: u64) -> String {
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

/// `verify`: the latest pair as two bars, then every pair's saving and the 95% interval on a
/// number line that always includes zero, so you can see whether the interval clears it.
pub fn verify_frame(
    b: &Board,
    pairs: &[(f64, f64)],
    total: usize,
    block_s: u64,
    seed: u64,
) -> Vec<String> {
    let width = b.width();
    let done = pairs.len();
    let head = if done < total {
        format!("pair {} of {total}", done + 1)
    } else {
        format!("all {total} pairs measured")
    };
    let remaining = (total - done) as u64 * 2 * block_s;
    let mut lines = vec![spread(b, &head, &left(remaining), width)];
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

    let diffs: Vec<f64> = pairs.iter().map(|(off, on)| off - on).collect();
    let estimate = (diffs.len() >= 2)
        .then(|| stats::paired_estimate(&diffs, PREVIEW_REPS, seed))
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
    let axis = width - LABEL;
    let at = |w: f64| (((w - lo) / (hi - lo)) * (axis - 1) as f64).round() as usize;

    let mut dots = vec![' '; axis];
    for &d in &diffs {
        dots[at(d)] = '•';
    }
    let dots: String = dots.into_iter().collect();
    lines.push(format!("{}{}", label("each pair"), b.dim(&dots)));

    let mut line: Vec<char> = vec!['─'; axis];
    line[at(0.0)] = '┼';
    let mut summary = b.dim("the interval appears after two pairs");
    if let Some(e) = estimate {
        let (l, h, m) = (at(e.lo_w), at(e.hi_w), at(e.saving_w));
        for c in &mut line[l..=h] {
            *c = '━';
        }
        line[l] = '[';
        line[h] = ']';
        line[m] = '●';
        let verdict = if e.lo_w > 0.0 {
            "clears zero"
        } else if e.hi_w < 0.0 {
            "below zero"
        } else {
            "overlaps zero"
        };
        summary = format!(
            "saving {:.2} W ({:.2} to {:.2}), {}",
            e.saving_w,
            e.lo_w,
            e.hi_w,
            b.dim(verdict)
        );
    }
    let line: String = line.into_iter().collect();
    lines.push(format!("{}{}", label("95% CI"), b.paint(INTERVAL, &line)));
    // `+ 0.0` turns -0.0 into 0.0.
    let ends = format!("{:.1} W", (lo * 10.0).round() / 10.0 + 0.0);
    let end = format!("{hi:.1} W");
    lines.push(b.dim(&format!(
        "{}{ends}{}{end}",
        " ".repeat(LABEL),
        " ".repeat(axis.saturating_sub(ends.len() + end.len()))
    )));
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
    seed: u64,
) -> Vec<String> {
    let width = b.width();
    let window = width - LABEL;
    let done = powers.len();
    let skip = done.saturating_sub(window);
    let head = format!("{name}: slot {done} of {total}");
    let remaining = (total - done) as u64 * slot_ms / 1000;
    let mut lines = vec![spread(b, &head, &left(remaining), width)];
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
        .then(|| stats::lockin_estimate(codes, powers, PREVIEW_REPS, seed))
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
    let mut lines = vec![spread(b, &head, &left((total - watts.len()) as u64), width)];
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
        let start = verify_frame(&b, &[], 12, 60, 1);
        assert!(start[0].starts_with("pair 1 of 12") && start[0].ends_with("24 min left"));
        let pairs: Vec<(f64, f64)> = (0..6).map(|i| (20.0 + f64::from(i % 2), 8.0)).collect();
        let lines = verify_frame(&b, &pairs, 12, 60, 1);
        assert!(widest(&lines) <= b.width(), "{lines:#?}");
        assert!(
            lines
                .iter()
                .any(|l| l.contains('[') && l.contains(']') && l.contains('●'))
        );
        assert!(lines.iter().any(|l| l.contains("clears zero")));
    }

    #[test]
    fn lockin_picture_fits_and_follows_the_codes() {
        let b = plain();
        let codes = stats::prbs(240, 3);
        let powers: Vec<f64> = codes.iter().map(|&p| if p { 5.0 } else { 15.0 }).collect();
        let lines = lockin_frame(&b, "real", &codes, &powers, 240, 250, 1);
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
