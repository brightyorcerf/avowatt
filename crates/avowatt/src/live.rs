use std::collections::{HashSet, VecDeque};
use std::io;
use std::sync::mpsc::{self, TryRecvError};
use std::thread;
use std::time::Duration;

use avowatt_core::advice::{MEASURED, Rule};
use avowatt_core::limits::Regime;
use avowatt_core::sampler::{EnergyStatus, Recommendation, Sampler, Sort, Summary, Tick};
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, Paragraph, Row, Table};

use crate::hud::{
    self, BUTTER, DIM, FLESH, LEAF, LIMIT, NIGHT, PIT, Rgb, Sample, TEXT, color, fg, mix, panel,
};
use crate::text::energy_note;

const TABLE_TICKS: usize = 5;
const ADVICE_TICKS: usize = 30;
const ADVICE_EVERY: usize = 5;
const HISTORY: usize = 300;

/// The large layout needs this much room.
const LARGE_MIN: (u16, u16) = (124, 34);
/// A process that used this share of a CPU and is then stopped counts as paused. Others, like an
/// editor someone suspended yesterday, don't matter to the power trace.
const ACTIVE_CPUS: f64 = 0.05;

const BASELINE: Rgb = (70, 88, 58);
const PROCESS_COLORS: [Rgb; 3] = [FLESH, (126, 172, 62), LEAF];
const OTHERS: Rgb = (168, 176, 140);
const IRQ: Rgb = (120, 128, 100);
const UNATTRIBUTED: Rgb = (90, 98, 80);

struct Update {
    summary: Summary,
    watts: Option<f64>,
    status: EnergyStatus,
    advice: Option<Vec<Recommendation>>,
    paused: Vec<u32>,
}

struct App {
    summary: Summary,
    status: EnergyStatus,
    advice: Vec<Recommendation>,
    watts: Option<f64>,
    history: Vec<Sample>,
    paused: Vec<u32>,
    sort: Sort,
    offset: usize,
    ready: bool,
    /// Off with `NO_COLOR`: without colour the large layout is unreadable.
    large: bool,
}

impl App {
    fn new(sort: Sort, status: EnergyStatus) -> Self {
        App {
            summary: Summary::default(),
            status,
            advice: Vec::new(),
            watts: None,
            history: Vec::new(),
            paused: Vec::new(),
            sort,
            offset: 0,
            ready: false,
            large: true,
        }
    }

    fn apply(&mut self, u: Update) {
        self.summary = u.summary;
        self.summary.sort(self.sort);
        self.status = u.status;
        self.watts = u.watts;
        if let Some(w) = u.watts {
            self.history.push(Sample {
                watts: w,
                paused: !u.paused.is_empty(),
                settling: false,
            });
            if self.history.len() > HISTORY {
                self.history.remove(0);
            }
        }
        self.paused = u.paused;
        if let Some(a) = u.advice {
            self.advice = a;
        }
        self.offset = self.offset.min(self.summary.rows.len().saturating_sub(1));
        self.ready = true;
    }

    /// Returns false when the user wants to quit.
    fn key(&mut self, code: KeyCode, ctrl: bool) -> bool {
        let last = self.summary.rows.len().saturating_sub(1);
        match code {
            KeyCode::Char('c') if ctrl => return false,
            KeyCode::Char('q') | KeyCode::Esc => return false,
            KeyCode::Char('c') => self.set_sort(Sort::Cpu),
            KeyCode::Char('m') => self.set_sort(Sort::Memory),
            KeyCode::Char('i') => self.set_sort(Sort::Io),
            KeyCode::Char('e') => self.set_sort(Sort::Energy),
            KeyCode::Down => self.offset = (self.offset + 1).min(last),
            KeyCode::Up => self.offset = self.offset.saturating_sub(1),
            KeyCode::PageDown => self.offset = (self.offset + 10).min(last),
            KeyCode::PageUp => self.offset = self.offset.saturating_sub(10),
            KeyCode::Home => self.offset = 0,
            _ => {}
        }
        true
    }

    fn set_sort(&mut self, sort: Sort) {
        self.sort = sort;
        self.offset = 0;
        self.summary.sort(sort);
    }
}

fn sample_forever(mut sampler: Sampler, tx: mpsc::Sender<Update>) {
    let mut ticks: VecDeque<Tick> = VecDeque::new();
    let mut active = HashSet::new();
    for n in 1.. {
        thread::sleep(Duration::from_secs(1));
        let tick = sampler.tick();
        let watts = tick.joules.map(|j| j / tick.seconds);
        let busy = ACTIVE_CPUS * tick.seconds * sampler.hz();
        let mut paused = Vec::new();
        for p in &tick.processes {
            if !p.stopped && p.ticks as f64 >= busy {
                active.insert(p.id);
            } else if p.stopped && active.contains(&p.id) {
                paused.push(p.id.0);
            }
        }
        ticks.push_back(tick);
        if ticks.len() > ADVICE_TICKS {
            ticks.pop_front();
        }
        let mut summary = sampler.summarize(ticks.iter().rev().take(TABLE_TICKS).rev());
        summary.collapse_kernel_threads();
        let advice = (n % ADVICE_EVERY == 0).then(|| {
            let mut long = sampler.summarize(&ticks);
            long.sort(Sort::Cpu);
            sampler.advice(&long)
        });
        let update = Update {
            summary,
            watts,
            status: sampler.energy_status(),
            advice,
            paused,
        };
        if tx.send(update).is_err() {
            return;
        }
    }
}

/// Runs until the user quits, or for `limit` if given.
pub fn run(sampler: Sampler, sort: Sort, limit: Option<Duration>) -> io::Result<()> {
    let deadline = limit.map(|l| std::time::Instant::now() + l);
    let mut app = App::new(sort, sampler.energy_status());
    app.large = std::env::var_os("NO_COLOR").is_none();
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || sample_forever(sampler, tx));

    let mut terminal = ratatui::try_init()?;
    let result = (|| -> io::Result<()> {
        let mut dirty = true;
        loop {
            if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
                return Ok(());
            }
            if dirty {
                terminal.draw(|f| draw(f, &app))?;
                dirty = false;
            }
            if event::poll(Duration::from_millis(100))? {
                match event::read()? {
                    Event::Key(k) if k.kind != KeyEventKind::Release => {
                        if !app.key(k.code, k.modifiers.contains(KeyModifiers::CONTROL)) {
                            return Ok(());
                        }
                        dirty = true;
                    }
                    Event::Resize(..) => dirty = true,
                    _ => {}
                }
            }
            match rx.try_recv() {
                Ok(u) => {
                    app.apply(u);
                    dirty = true;
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => {
                    return Err(io::Error::other("sampling stopped unexpectedly"));
                }
            }
        }
    })();
    ratatui::restore();
    result
}

fn draw(f: &mut Frame, app: &App) {
    let area = f.area();
    f.render_widget(
        Block::new().style(Style::new().fg(color(TEXT)).bg(color(NIGHT))),
        area,
    );
    let [body, keys] = Layout::vertical([Constraint::Min(0), Constraint::Length(1)]).areas(area);
    let wide = app.large
        && area.width >= LARGE_MIN.0
        && area.height >= LARGE_MIN.1
        && app.status == EnergyStatus::Available;
    if wide {
        draw_large(f, body, app);
    } else {
        let tips = app.advice.len().clamp(1, 3) as u16;
        let [head, table, accounts, advice] = Layout::vertical([
            Constraint::Length(8),
            Constraint::Min(4),
            Constraint::Length(4),
            Constraint::Length(tips + 1),
        ])
        .areas(body);
        draw_head(f, head, app);
        draw_table(f, table, app);
        draw_accounts(f, accounts, app);
        draw_advice(f, advice, app);
    }
    let key = |k: &'static str, what: &'static str| {
        [Span::styled(k, fg(FLESH)), Span::styled(what, fg(DIM))]
    };
    let help: Vec<Span> = [
        key(" q", " quit    sort by "),
        key("c", " cpu  "),
        key("m", " memory  "),
        key("i", " disk  "),
        key("e", " energy   "),
        key("↑↓", " scroll"),
    ]
    .into_iter()
    .flatten()
    .collect();
    f.render_widget(Paragraph::new(Line::from(help)), keys);
}

/// Power on top as one wide field, the split of it below, one recommendation at the bottom.
fn draw_large(f: &mut Frame, area: Rect, app: &App) {
    const LEFT: u16 = 4;
    let field_rows = (area.height - 21).min(16);
    let field = Rect::new(LEFT, 3, area.width - LEFT - 32, field_rows);
    let side = field.right() + 12;
    let limit = app.summary.pl1_w;
    let floor = app.summary.floor;
    let buf = f.buffer_mut();
    // Two columns per second: a pause of a few seconds is wide enough to see.
    let wide: Vec<Sample> = app.history.iter().flat_map(|s| [*s, *s]).collect();
    hud::recent(field, buf, &wide, limit, floor.map(|x| x.watts));
    let number = app.watts.map_or("--".into(), |w| {
        if w >= 99.95 {
            format!("{w:.0}")
        } else {
            format!("{w:.1}")
        }
    });
    for (y, row) in (6..).zip(hud::tall_digits(&number)) {
        buf.set_string(side, y, row, fg(BUTTER));
    }

    let edge = area.width - LEFT;
    let mut put = |x: u16, y: u16, text: &str, style: Style| {
        if x < edge && y < area.height {
            buf.set_stringn(x, y, text, usize::from(edge - x), style);
        }
    };
    let right = |x: u16, text: &str| x.saturating_sub(text.chars().count() as u16);
    put(
        LEFT,
        1,
        &format!("package power, last {} s", field.width / 2),
        fg(TEXT),
    );
    if let Some(l) = limit {
        // Near the limit other programs take up the power a pause frees, so say so.
        let label = if app.summary.regime == Regime::Binding {
            format!("at the power limit ({l:.0} W): pausing may save less")
        } else {
            format!("power limit {l:.0} W")
        };
        put(right(field.right(), &label), 1, &label, fg(LIMIT));
    } else if app.ready {
        // Silence would look like there is no limit.
        let label = "power limit unreadable";
        put(right(field.right(), label), 1, label, fg(DIM));
    }
    let interrupted = app.watts.is_none() && !app.history.is_empty();
    let what = if interrupted {
        "no reading now"
    } else {
        "watts, measured"
    };
    put(side, 4, what, fg(DIM));
    if let Some(fl) = floor {
        let what = if fl.calibrated {
            "idle floor"
        } else {
            "lowest"
        };
        put(side, 13, &format!("{what} {:.1} W", fl.watts), fg(DIM));
    }
    let paused: Vec<&str> = app
        .summary
        .rows
        .iter()
        .filter(|r| app.paused.contains(&r.pid))
        .map(|r| r.name.as_str())
        .collect();
    put(side, 14, &format!("{:.1} CPUs busy", cpus(app)), fg(DIM));
    if !paused.is_empty() {
        put(side, 15, &format!("‖ {}", paused.join(", ")), fg(PIT));
    }

    // The table: who is estimated to use that power. Thin bars, because these are estimates.
    let y = field.bottom() + 2;
    let bar_at = LEFT + 22;
    let end = edge;
    let (pid, disk, memory, cpu, watts) = (end, end - 9, end - 22, end - 34, end - 44);
    let bar_width = watts.saturating_sub(bar_at + 9);
    let secs = app.summary.seconds.max(1e-9);
    let marked = |label: &str, key: Option<Sort>| {
        if key == Some(app.sort) {
            (format!("▾ {label}"), fg(TEXT))
        } else {
            (label.to_string(), fg(DIM))
        }
    };
    let calibrated = floor.is_none_or(|f| f.calibrated);
    let heading = if calibrated {
        "where it goes, 5 s average"
    } else {
        "where it goes, 5 s average; uncalibrated, so jobs may read low"
    };
    put(LEFT, y, heading, fg(DIM));
    for (x, label, key) in [
        (watts, "est. W", Some(Sort::Energy)),
        (cpu, "CPU %", Some(Sort::Cpu)),
        (memory, "memory", Some(Sort::Memory)),
        (disk, "disk", Some(Sort::Io)),
        (pid, "pid", None),
    ] {
        let (label, style) = marked(label, key);
        put(right(x, &label), y, &label, style);
    }
    let split = app.summary.energy.as_ref();
    let total = split.map_or(1.0, |e| e.measured_j / secs).max(0.1);
    let mut line = |y: u16, name: &str, w: Option<f64>, hue: Rgb, style: Style| {
        put(LEFT, y, &name.chars().take(20).collect::<String>(), style);
        let Some(w) = w else { return };
        let halves = (w / total * f64::from(bar_width) * 2.0).round().max(0.0) as usize;
        let halves = halves.min(usize::from(bar_width) * 2);
        let bar = "━".repeat(halves / 2) + if halves % 2 == 1 { "╸" } else { "" };
        put(bar_at, y, &bar, fg(hue));
        let w = format!("{w:.2}");
        put(right(watts, &w), y, &w, fg(TEXT));
    };
    let advice_at = area.height - 5;
    let rows_from = y + 2;
    let rows = usize::from(advice_at.saturating_sub(rows_from + 3));
    let shown: Vec<_> = app
        .summary
        .rows
        .iter()
        .skip(app.offset)
        .take(rows)
        .collect();
    let baseline = split.map(|e| e.baseline_j / secs);
    line(y + 1, "baseline", baseline, hud::BASELINE, fg(DIM));
    let estimate_hue = mix(LEAF, FLESH, 0.35);
    for (y, r) in (rows_from..).zip(&shown) {
        let stopped = app.paused.contains(&r.pid);
        let (hue, style) = if stopped {
            (PIT, fg(PIT))
        } else {
            (estimate_hue, fg(TEXT))
        };
        line(y, &r.name, r.energy_j.map(|j| j / secs), hue, style);
    }
    let rest = split.map(|e| {
        let named: f64 = shown.iter().filter_map(|r| r.energy_j).sum();
        let processes: f64 = e.process_j.iter().sum();
        (processes - named + e.irq_j + e.unattributed_j).max(0.0) / secs
    });
    let after = rows_from + shown.len() as u16;
    line(after, "everything else", rest, OTHERS, fg(DIM));
    if let Some(e) = split {
        let mut notes = Vec::new();
        let hidden = e.unattributed_j / secs;
        if hidden >= 0.5 && hidden >= total * 0.1 {
            notes.push(format!("unattributed (short-lived or hidden) {hidden:.2}"));
        }
        if (e.residual_j / secs).abs() >= 0.05 {
            notes.push(format!("residual {:+.2}", e.residual_j / secs));
        }
        let text = notes.join("   ");
        put(right(watts, &text), after + 1, &text, fg(DIM));
    }
    for (y, r) in (rows_from..).zip(&shown) {
        let io = match r.io_bytes_per_s {
            None => "hidden".into(),
            Some(b) if b < 1.0 => "0".into(),
            Some(b) => format!("{:.0} kB/s", b / 1e3),
        };
        for (x, text, style) in [
            (cpu, format!("{:.1}", r.cpu_percent), fg(TEXT)),
            (
                memory,
                format!("{:.0} MB", r.rss_bytes as f64 / 1e6),
                fg(DIM),
            ),
            (disk, io, fg(DIM)),
            (pid, r.pid.to_string(), fg(DIM)),
        ] {
            put(right(x, &text), y, &text, style);
        }
    }

    // One recommendation. "Don't bother, it's at the power limit" beats everything, then a
    // measured saving, then the usual order.
    let measured = |r: &&Recommendation| r.advice.rank.0 == MEASURED;
    let limited = |r: &&Recommendation| r.advice.rule == Rule::PowerLimitedJob;
    let tips = &app.advice;
    let best = tips.iter().find(limited);
    let Some(r) = best.or(tips.iter().find(measured)).or(tips.first()) else {
        put(LEFT, advice_at + 1, "nothing to recommend yet", fg(DIM));
        return;
    };
    let claim = format!("{} {}", crate::text::who(r), r.advice.text);
    let room = usize::from(edge - LEFT);
    let mut y = advice_at + 1;
    for line in wrap(&claim, room, 2) {
        put(LEFT, y, &line, fg(BUTTER).add_modifier(Modifier::BOLD));
        y += 1;
    }
    let style = fg(if measured(&r) { FLESH } else { DIM });
    for line in wrap(&r.advice.evidence, room, 1) {
        put(LEFT, y, &line, style);
    }
    if tips.len() > 1 {
        let text = format!("+{} more: avowatt advise", tips.len() - 1);
        put(right(edge, &text), y + 1, &text, fg(DIM));
    }
}

/// Breaks `text` between words into at most `lines` lines. A cut is always marked with "…".
fn wrap(text: &str, width: usize, lines: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    for word in text.split_whitespace() {
        let line = out.last_mut().expect("never empty");
        let len = line.chars().count();
        if len > 0 && len + 1 + word.chars().count() > width {
            if out.len() == lines {
                let line = out.last_mut().expect("never empty");
                *line = line.chars().take(width.saturating_sub(1)).collect();
                line.push('…');
                return out;
            }
            out.push(word.to_string());
        } else {
            if len > 0 {
                line.push(' ');
            }
            line.push_str(word);
        }
    }
    out
}

fn cpus(app: &App) -> f64 {
    // `+ 0.0`: an empty sum is -0.0, which would print as "-0.0".
    app.summary.rows.iter().map(|r| r.cpu_percent).sum::<f64>() / 100.0 + 0.0
}

fn draw_table(f: &mut Frame, area: Rect, app: &App) {
    let title = |label: &'static str, key: Option<Sort>| {
        let style = Style::new().add_modifier(Modifier::BOLD);
        if key == Some(app.sort) {
            Cell::from(format!("{label} ▼")).style(style.add_modifier(Modifier::UNDERLINED))
        } else {
            Cell::from(label).style(style.fg(color(DIM)))
        }
    };
    let header = Row::new([
        title("PID", None),
        title("NAME", None),
        title("CPU %", Some(Sort::Cpu)),
        title("MEMORY", Some(Sort::Memory)),
        title("DISK", Some(Sort::Io)),
        title("ENERGY est.", Some(Sort::Energy)),
    ]);
    let seconds = app.summary.seconds.max(1e-9);
    let rows = app.summary.rows.iter().skip(app.offset).map(|r| {
        let dim = fg(DIM);
        let cpu = match r.cpu_percent {
            p if p >= 1.0 => fg(mix(LEAF, BUTTER, (p / 100.0).sqrt())),
            _ => dim,
        };
        let io = match r.io_bytes_per_s {
            None => Cell::from("hidden").style(dim),
            Some(b) if b < 1.0 => Cell::from("0").style(dim),
            Some(b) => Cell::from(format!("{:.1} kB/s", b / 1e3)).style(fg(TEXT)),
        };
        let energy = match r.energy_j {
            None => Cell::from("n/a").style(dim),
            Some(j) => Cell::from(format!("{:.2} W", j / seconds)).style(fg(FLESH)),
        };
        Row::new([
            Cell::from(r.pid.to_string()).style(dim),
            if app.paused.contains(&r.pid) {
                Cell::from(format!("‖ {}", r.name)).style(fg(PIT))
            } else {
                Cell::from(r.name.as_str())
            },
            Cell::from(format!("{:.1}", r.cpu_percent)).style(cpu),
            Cell::from(format!("{:.0} MB", r.rss_bytes as f64 / 1e6)),
            io,
            energy,
        ])
    });
    let widths = [
        Constraint::Length(7),
        Constraint::Min(15),
        Constraint::Length(8),
        Constraint::Length(8),
        Constraint::Length(11),
        Constraint::Length(11),
    ];
    let name = if app.ready {
        format!("{} processes", app.summary.rows.len())
    } else {
        "sampling…".into()
    };
    f.render_widget(
        Table::new(rows, widths)
            .header(header)
            .block(panel(&name, "")),
        area,
    );
}

fn draw_head(f: &mut Frame, area: Rect, app: &App) {
    let [left, _, right] = Layout::horizontal([
        Constraint::Length(26),
        Constraint::Length(2),
        Constraint::Min(0),
    ])
    .areas(area);
    let mut lines: Vec<Line> = match app.watts {
        Some(w) => {
            let hot = app.summary.pl1_w.is_some_and(|l| w >= l * 0.95);
            let style = fg(if hot { LIMIT } else { FLESH });
            let [a, b, c] = hud::big_digits(&format!("{w:.1}"));
            vec![
                Line::styled(a, style),
                Line::styled(b, style),
                Line::styled(format!("{c} W"), style),
                Line::styled("CPU package power", fg(DIM)),
            ]
        }
        None => vec![
            Line::raw(""),
            Line::styled("no energy reading", fg(DIM)),
            Line::raw(""),
            Line::raw(""),
        ],
    };
    lines.push(Line::from(vec![
        Span::styled(format!("{:.1}", cpus(app)), fg(FLESH)),
        Span::raw(" CPUs busy"),
    ]));
    if let Some(pl1) = app.summary.pl1_w {
        lines.push(Line::from(vec![
            Span::styled(format!("{pl1:.0} W"), fg(LIMIT)),
            Span::styled(" power limit (PL1)", fg(DIM)),
        ]));
    }
    f.render_widget(Paragraph::new(lines).block(panel("avowatt", "")), left);
    draw_trace(f, right, app);
}

fn draw_trace(f: &mut Frame, area: Rect, app: &App) {
    if app.history.is_empty() {
        let note = if app.status == EnergyStatus::Available {
            "measuring…"
        } else {
            energy_note(app.status)
        };
        f.render_widget(
            Paragraph::new(note)
                .style(fg(DIM))
                .block(panel("package power", "")),
            area,
        );
        return;
    }
    let shown = app.history.len().min(usize::from(area.width));
    let floor = app.summary.floor.map_or(String::new(), |fl| {
        let what = if fl.calibrated {
            "idle floor"
        } else {
            "lowest seen"
        };
        format!("{what} {:.1} W", fl.watts)
    });
    let limit = app.summary.pl1_w;
    let block = panel(&format!("package power, last {shown} s"), &floor);
    let inner = block.inner(area);
    f.render_widget(block, area);
    let floor = app.summary.floor.map(|fl| fl.watts);
    hud::recent(inner, f.buffer_mut(), &app.history, limit, floor);
}

/// Measured energy split into named parts, in watts, largest processes first.
fn energy_parts(s: &Summary) -> Vec<(String, f64, Rgb)> {
    let Some(e) = &s.energy else {
        return Vec::new();
    };
    let secs = s.seconds.max(1e-9);
    let mut rows: Vec<_> = s
        .rows
        .iter()
        .filter_map(|r| Some((r.name.as_str(), r.energy_j?)))
        .collect();
    rows.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut parts = vec![("baseline".to_string(), e.baseline_j / secs, BASELINE)];
    let mut shown = 0.0;
    for ((name, j), color) in rows.iter().take(PROCESS_COLORS.len()).zip(PROCESS_COLORS) {
        parts.push(((*name).to_string(), j / secs, color));
        shown += j;
    }
    let others = e.process_j.iter().sum::<f64>() - shown;
    parts.push(("other processes".into(), others / secs, OTHERS));
    parts.push(("interrupts".into(), e.irq_j / secs, IRQ));
    parts.push(("unattributed".into(), e.unattributed_j / secs, UNATTRIBUTED));
    parts.retain(|p| p.1 >= 0.005);
    parts
}

/// Splits `width` cells among `values` in proportion, by largest remainder.
fn cells(values: &[f64], width: usize) -> Vec<usize> {
    let total: f64 = values.iter().sum();
    if total <= 0.0 {
        return vec![0; values.len()];
    }
    let exact: Vec<f64> = values.iter().map(|v| v / total * width as f64).collect();
    let mut out: Vec<usize> = exact.iter().map(|x| x.floor() as usize).collect();
    let mut order: Vec<usize> = (0..values.len()).collect();
    order.sort_by(|&a, &b| (exact[b] - exact[b].floor()).total_cmp(&(exact[a] - exact[a].floor())));
    for &i in order.iter().take(width - out.iter().sum::<usize>()) {
        out[i] += 1;
    }
    out
}

fn draw_accounts(f: &mut Frame, area: Rect, app: &App) {
    let block = panel("where the energy went", "");
    let Some(e) = &app.summary.energy else {
        f.render_widget(
            Paragraph::new(energy_note(app.status))
                .style(fg(DIM))
                .block(block),
            area,
        );
        return;
    };
    let parts = energy_parts(&app.summary);
    let widths = cells(
        &parts.iter().map(|p| p.1).collect::<Vec<_>>(),
        usize::from(area.width),
    );
    let bar: Vec<Span> = parts
        .iter()
        .zip(&widths)
        .map(|((_, _, c), &w)| Span::styled("▆".repeat(w), fg(*c)))
        .collect();
    let secs = app.summary.seconds.max(1e-9);
    let mut legend = vec![Span::styled(
        format!("{:.1} W total   ", e.measured_j / secs),
        Style::new().add_modifier(Modifier::BOLD),
    )];
    for (name, w, c) in &parts {
        legend.push(Span::styled("■ ", fg(*c)));
        legend.push(Span::raw(format!("{name} {w:.1} W   ")));
    }
    let residual = e.residual_j / secs;
    if residual.abs() >= 0.05 {
        legend.push(Span::styled(format!("residual {residual:+.1} W"), fg(DIM)));
    }
    let regime = crate::text::regime_line(&app.summary);
    let note = Line::styled(
        format!(
            "baseline: {}.  {regime}",
            crate::text::floor_label(&app.summary)
        ),
        fg(DIM),
    );
    f.render_widget(
        Paragraph::new(vec![Line::from(bar), Line::from(legend), note]).block(block),
        area,
    );
}

fn draw_advice(f: &mut Frame, area: Rect, app: &App) {
    let lines: Vec<Line> = if app.advice.is_empty() {
        vec![Line::styled("nothing to recommend yet", fg(DIM))]
    } else {
        app.advice
            .iter()
            .take(3)
            .map(|r| {
                Line::from(vec![
                    Span::styled(
                        format!("{} ", crate::text::who(r)),
                        Style::new().add_modifier(Modifier::BOLD),
                    ),
                    Span::raw(r.advice.text.as_str()),
                ])
            })
            .collect()
    };
    f.render_widget(
        Paragraph::new(lines).block(panel("recommendations", "")),
        area,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use avowatt_core::accounting;
    use avowatt_core::sampler::Row as ProcRow;
    use ratatui::{Terminal, backend::TestBackend};

    fn row(pid: u32, cpu: f64, mem: u64, io: Option<f64>) -> ProcRow {
        ProcRow {
            pid,
            start_time: 1,
            name: format!("proc{pid}"),
            raw_name: format!("proc{pid}"),
            kernel_thread: false,
            cpu_percent: cpu,
            rss_bytes: mem,
            io_bytes_per_s: io,
            energy_j: None,
        }
    }

    fn screen(app: &App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| draw(f, app)).unwrap();
        t.backend().to_string()
    }

    fn app() -> App {
        let mut a = App::new(Sort::Cpu, EnergyStatus::NoPermission);
        a.apply(Update {
            summary: Summary {
                seconds: 5.0,
                rows: vec![
                    row(1, 2.0, 900_000_000, None),
                    row(2, 95.0, 5_000_000, Some(4e3)),
                ],
                energy: None,
                ..Default::default()
            },
            watts: None,
            status: EnergyStatus::NoPermission,
            advice: None,
            paused: Vec::new(),
        });
        a
    }

    #[test]
    fn shows_processes_and_says_why_energy_is_missing() {
        let s = screen(&app(), 110, 24);
        assert!(s.contains("proc2") && s.contains("4.0 kB/s") && s.contains("hidden"));
        assert!(s.contains("root-only"));
        assert!(s.find("proc2").unwrap() < s.find("proc1").unwrap());
    }

    #[test]
    fn shows_watts_when_energy_is_available() {
        let mut a = app();
        let mut r = row(3, 50.0, 1, Some(0.0));
        r.energy_j = Some(20.0);
        a.apply(Update {
            summary: Summary {
                seconds: 5.0,
                rows: vec![r],
                energy: Some(accounting::split(40.0, 2.0, 5.0, 100, 0, &[100])),
                pl1_w: Some(10.0),
                ..Default::default()
            },
            watts: Some(8.0),
            status: EnergyStatus::Available,
            advice: None,
            paused: Vec::new(),
        });
        let s = screen(&a, 120, 24);
        assert!(s.contains("CPU package power") && s.contains("4.00 W"));
        assert!(s.contains("┏━┓") && s.contains("10 W power limit"), "{s}");
        assert!(
            s.contains("8.0 W total") && s.contains("■ proc3 4.0 W"),
            "{s}"
        );
        assert!(s.contains("baseline 2.0 W"));
        assert!(s.contains("power limit (PL1) of 10.0 W"), "{s}");
    }

    #[test]
    fn trace_shows_history_against_the_ceiling_and_floor() {
        let mut a = app();
        for i in 0..150 {
            let watts = if (i / 20) % 2 == 0 { 17.0 } else { 4.0 } + f64::from(i % 3) * 0.3;
            a.apply(Update {
                summary: Summary {
                    seconds: 5.0,
                    rows: vec![row(3, 50.0, 1, Some(0.0))],
                    energy: Some(accounting::split(watts * 5.0, 3.0, 5.0, 100, 0, &[100])),
                    pl1_w: Some(19.0),
                    floor: Some(avowatt_core::sampler::Floor {
                        watts: 3.0,
                        calibrated: true,
                    }),
                    ..Default::default()
                },
                watts: Some(watts),
                status: EnergyStatus::Available,
                advice: None,
                paused: Vec::new(),
            });
        }
        let s = screen(&a, 100, 24);
        assert!(s.contains("package power, last 72 s"), "{s}");
        assert!(
            s.contains("idle floor 3.0 W") && s.contains("19 W power limit"),
            "{s}"
        );
    }

    #[test]
    fn a_large_terminal_shows_the_split_and_names_paused_processes() {
        let mut a = app();
        a.apply(Update {
            summary: Summary {
                seconds: 5.0,
                rows: vec![row(3, 50.0, 1, Some(0.0))],
                energy: Some(accounting::split(40.0, 2.0, 5.0, 100, 0, &[100])),
                pl1_w: Some(10.0),
                ..Default::default()
            },
            watts: Some(8.0),
            status: EnergyStatus::Available,
            advice: None,
            paused: vec![3],
        });
        assert!(!screen(&a, 124, 34).contains("at the power limit"));
        a.summary.regime = Regime::Binding;
        let tip = |evidence: &str| Recommendation {
            pid: Some(3),
            name: "proc3".into(),
            advice: avowatt_core::advice::Advice {
                rule: avowatt_core::advice::Rule::Busy,
                text: "tip".into(),
                evidence: evidence.into(),
                rank: (
                    if evidence.starts_with("measured") {
                        MEASURED
                    } else {
                        0
                    },
                    1.0,
                ),
            },
        };
        a.advice = vec![tip("a guess"), tip("measured saving 4 W")];
        let s = screen(&a, 124, 34);
        assert!(
            s.contains("at the power limit") && s.contains("+1 more: avowatt advise"),
            "{s}"
        );
        assert!(
            s.contains("measured saving 4 W") && !s.contains("a guess"),
            "{s}"
        );
        assert!(
            s.contains("watts, measured") && s.contains("‖ proc3"),
            "{s}"
        );
        assert!(
            s.contains("baseline") && s.contains("everything else"),
            "{s}"
        );
    }

    #[test]
    fn long_advice_keeps_its_end_or_says_it_was_cut() {
        let text = "one two three four five six";
        assert_eq!(wrap(text, 14, 2), ["one two three", "four five six"]);
        assert_eq!(wrap(text, 14, 1), ["one two three…"]);
        assert_eq!(wrap("", 14, 1), [""]);
    }

    #[test]
    fn the_large_layout_admits_what_it_does_not_know() {
        let mut a = app();
        let summary = |calibrated| Summary {
            seconds: 5.0,
            rows: vec![row(3, 50.0, 1, Some(0.0))],
            energy: Some(accounting::split(40.0, 2.0, 5.0, 100, 0, &[100])),
            floor: Some(avowatt_core::sampler::Floor {
                watts: 2.0,
                calibrated,
            }),
            ..Default::default()
        };
        let update = |calibrated, watts, paused| Update {
            summary: summary(calibrated),
            watts,
            status: EnergyStatus::Available,
            advice: None,
            paused,
        };
        a.apply(update(false, Some(8.0), vec![3]));
        let s = screen(&a, 124, 34);
        assert!(s.contains("power limit unreadable"), "{s}");
        assert!(s.contains("uncalibrated"), "{s}");
        assert!(s.contains("CPUs busy") && s.contains("‖ proc3"), "{s}");
        a.apply(update(true, None, vec![]));
        let s = screen(&a, 124, 34);
        assert!(
            s.contains("no reading now") && !s.contains("uncalibrated"),
            "{s}"
        );
    }

    #[test]
    fn keys_sort_scroll_and_quit() {
        let mut a = app();
        assert!(a.key(KeyCode::Char('m'), false));
        assert_eq!(a.summary.rows[0].pid, 1);
        for _ in 0..5 {
            a.key(KeyCode::Down, false);
        }
        assert_eq!(a.offset, 1);
        assert!(!a.key(KeyCode::Char('q'), false));
        assert!(!a.key(KeyCode::Char('c'), true));
    }

    #[test]
    fn survives_tiny_terminals() {
        for (w, h) in [(1, 1), (20, 5), (40, 12)] {
            screen(&app(), w, h);
        }
    }
}
