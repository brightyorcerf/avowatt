use std::collections::VecDeque;
use std::io;
use std::sync::mpsc::{self, TryRecvError};
use std::thread;
use std::time::Duration;

use avowatt_core::sampler::{EnergyStatus, Recommendation, Sampler, Sort, Summary, Tick};
use ratatui::Frame;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::canvas::{Canvas, Line as CanvasLine, Points};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table};

use crate::text::energy_note;

const TABLE_TICKS: usize = 5;
const ADVICE_TICKS: usize = 30;
const ADVICE_EVERY: usize = 5;
const HISTORY: usize = 300;

const CPU: Color = Color::Rgb(96, 165, 250);
const IO: Color = Color::Rgb(74, 222, 128);
const ENERGY: Color = Color::Rgb(251, 191, 36);
const HOT: Color = Color::Rgb(248, 113, 113);
const DIM: Color = Color::DarkGray;
const BASELINE: Color = Color::Rgb(71, 85, 105);
const PROCESS_COLORS: [Color; 3] = [
    Color::Rgb(251, 191, 36),
    Color::Rgb(251, 146, 60),
    Color::Rgb(244, 114, 182),
];
const OTHERS: Color = Color::Rgb(168, 162, 158);
const IRQ: Color = Color::Rgb(167, 139, 250);
const UNATTRIBUTED: Color = Color::Rgb(100, 116, 139);

struct Update {
    summary: Summary,
    watts: Option<f64>,
    status: EnergyStatus,
    advice: Option<Vec<Recommendation>>,
}

struct App {
    summary: Summary,
    status: EnergyStatus,
    advice: Vec<Recommendation>,
    watts: Option<f64>,
    history: VecDeque<f64>,
    sort: Sort,
    offset: usize,
    ready: bool,
}

impl App {
    fn new(sort: Sort, status: EnergyStatus) -> Self {
        App {
            summary: Summary::default(),
            status,
            advice: Vec::new(),
            watts: None,
            history: VecDeque::new(),
            sort,
            offset: 0,
            ready: false,
        }
    }

    fn apply(&mut self, u: Update) {
        self.summary = u.summary;
        self.summary.sort(self.sort);
        self.status = u.status;
        self.watts = u.watts;
        if let Some(w) = u.watts {
            self.history.push_back(w);
            if self.history.len() > HISTORY {
                self.history.pop_front();
            }
        }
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
    for n in 1.. {
        thread::sleep(Duration::from_secs(1));
        let tick = sampler.tick();
        let watts = tick.joules.map(|j| j / tick.seconds);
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

fn panel(title: &str) -> Block<'_> {
    Block::default()
        .borders(Borders::TOP)
        .border_style(Style::new().fg(DIM))
        .title(Span::styled(
            format!(" {title} "),
            Style::new().add_modifier(Modifier::BOLD),
        ))
}

fn draw(f: &mut Frame, app: &App) {
    let tips = app.advice.len().clamp(1, 3) as u16;
    let [head, table, accounts, advice, keys] = Layout::vertical([
        Constraint::Length(8),
        Constraint::Min(4),
        Constraint::Length(4),
        Constraint::Length(tips + 1),
        Constraint::Length(1),
    ])
    .areas(f.area());
    draw_head(f, head, app);
    draw_table(f, table, app);
    draw_accounts(f, accounts, app);
    draw_advice(f, advice, app);
    f.render_widget(
        Paragraph::new(" q quit   sort: c cpu  m memory  i disk  e energy   ↑↓ scroll")
            .style(Style::new().fg(DIM)),
        keys,
    );
}

fn draw_table(f: &mut Frame, area: Rect, app: &App) {
    let title = |label: &'static str, key: Option<Sort>| {
        let style = Style::new().add_modifier(Modifier::BOLD);
        if key == Some(app.sort) {
            Cell::from(format!("{label} ▼")).style(style.add_modifier(Modifier::UNDERLINED))
        } else {
            Cell::from(label).style(style.fg(DIM))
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
        let dim = Style::new().fg(DIM);
        let cpu = match r.cpu_percent {
            p if p >= 80.0 => Style::new().fg(HOT),
            p if p >= 1.0 => Style::new().fg(CPU),
            _ => dim,
        };
        let io = match r.io_bytes_per_s {
            None => Cell::from("hidden").style(dim),
            Some(b) if b < 1.0 => Cell::from("0").style(dim),
            Some(b) => Cell::from(format!("{:.1} kB/s", b / 1e3)).style(Style::new().fg(IO)),
        };
        let energy = match r.energy_j {
            None => Cell::from("n/a").style(dim),
            Some(j) => Cell::from(format!("{:.2} W", j / seconds)).style(Style::new().fg(ENERGY)),
        };
        Row::new([
            Cell::from(r.pid.to_string()).style(dim),
            Cell::from(r.name.as_str()),
            Cell::from(format!("{:.1}", r.cpu_percent)).style(cpu),
            Cell::from(format!("{:.0} MB", r.rss_bytes as f64 / 1e6)),
            io,
            energy,
        ])
    });
    let widths = [
        Constraint::Length(8),
        Constraint::Min(16),
        Constraint::Length(9),
        Constraint::Length(10),
        Constraint::Length(13),
        Constraint::Length(14),
    ];
    let name = if app.ready {
        format!("{} processes", app.summary.rows.len())
    } else {
        "sampling…".into()
    };
    f.render_widget(
        Table::new(rows, widths).header(header).block(panel(&name)),
        area,
    );
}

/// Three-row digits drawn with half blocks, for the headline wattage.
fn big_digits(text: &str) -> [String; 3] {
    let mut rows = [String::new(), String::new(), String::new()];
    for c in text.chars() {
        let glyph: [&str; 3] = match c {
            '0' => ["█▀█", "█ █", "▀▀▀"],
            '1' => ["▀█ ", " █ ", "▀▀▀"],
            '2' => ["▀▀█", "█▀▀", "▀▀▀"],
            '3' => ["▀▀█", " ▀█", "▀▀▀"],
            '4' => ["█ █", "▀▀█", "  ▀"],
            '5' => ["█▀▀", "▀▀█", "▀▀▀"],
            '6' => ["█▀▀", "█▀█", "▀▀▀"],
            '7' => ["▀▀█", "  █", "  ▀"],
            '8' => ["█▀█", "█▀█", "▀▀▀"],
            '9' => ["█▀█", "▀▀█", "▀▀▀"],
            '.' => [" ", " ", "▀"],
            _ => ["   ", "   ", "   "],
        };
        for (row, part) in rows.iter_mut().zip(glyph) {
            row.push_str(part);
            row.push(' ');
        }
    }
    rows
}

/// Cool when there is headroom, amber halfway, red at the power limit.
fn heat(fraction: f64) -> Color {
    let stops = [
        (0.0, (94, 234, 212)),
        (0.6, (251, 191, 36)),
        (1.0, (248, 113, 113)),
    ];
    let f = fraction.clamp(0.0, 1.0);
    let i = if f <= stops[1].0 { 0 } else { 1 };
    let ((a, ca), (b, cb)) = (stops[i], stops[i + 1]);
    let t = (f - a) / (b - a);
    let mix = |x: u8, y: u8| (f64::from(x) + (f64::from(y) - f64::from(x)) * t).round() as u8;
    Color::Rgb(mix(ca.0, cb.0), mix(ca.1, cb.1), mix(ca.2, cb.2))
}

fn draw_head(f: &mut Frame, area: Rect, app: &App) {
    let [left, right] =
        Layout::horizontal([Constraint::Length(28), Constraint::Min(0)]).areas(area);
    // `+ 0.0`: an empty sum is -0.0, which would print as "-0.0".
    let cpu = app.summary.rows.iter().map(|r| r.cpu_percent).sum::<f64>() + 0.0;
    let mut lines: Vec<Line> = match app.watts {
        Some(w) => {
            let color = app.summary.pl1_w.map_or(ENERGY, |pl1| heat(w / pl1));
            let [a, b, c] = big_digits(&format!("{w:.1}"));
            vec![
                Line::styled(a, Style::new().fg(color)),
                Line::styled(b, Style::new().fg(color)),
                Line::from(vec![
                    Span::styled(c, Style::new().fg(color)),
                    Span::styled("W", Style::new().fg(color).add_modifier(Modifier::BOLD)),
                ]),
                Line::styled("CPU package power", Style::new().fg(DIM)),
            ]
        }
        None => vec![
            Line::raw(""),
            Line::styled("no energy reading", Style::new().fg(DIM)),
            Line::raw(""),
            Line::raw(""),
        ],
    };
    lines.push(Line::from(vec![
        Span::styled(format!("{:.1}", cpu / 100.0), Style::new().fg(CPU)),
        Span::raw(" CPUs busy"),
    ]));
    if let Some(pl1) = app.summary.pl1_w {
        lines.push(Line::from(vec![
            Span::styled(format!("{pl1:.0} W"), Style::new().fg(HOT)),
            Span::styled(" power limit (PL1)", Style::new().fg(DIM)),
        ]));
    }
    f.render_widget(Paragraph::new(lines).block(panel("avowatt")), left);

    if app.history.is_empty() {
        let note = if app.status == EnergyStatus::Available {
            "measuring…"
        } else {
            energy_note(app.status)
        };
        f.render_widget(
            Paragraph::new(note)
                .style(Style::new().fg(DIM))
                .block(panel("package power")),
            right,
        );
        return;
    }
    let n = app.history.len().min(usize::from(right.width) * 2).max(2);
    let data: Vec<f64> = app
        .history
        .iter()
        .skip(app.history.len().saturating_sub(n))
        .copied()
        .collect();
    let last_x = (data.len() - 1).max(1) as f64;
    let peak = data.iter().copied().fold(0.0, f64::max);
    let pl1 = app.summary.pl1_w;
    let top = (peak * 1.15).max(pl1.map_or(0.0, |p| p * 1.12)).max(1.0);
    let floor = app.summary.floor;
    let title = format!("package power, last {} s", data.len());
    let canvas = Canvas::default()
        .block(panel(&title))
        .marker(Marker::Braille)
        .x_bounds([0.0, last_x])
        .y_bounds([0.0, top])
        .paint(move |ctx| {
            // The area under the trace, faint.
            for (i, &w) in data.iter().enumerate() {
                ctx.draw(&CanvasLine::new(
                    i as f64,
                    0.0,
                    i as f64,
                    w,
                    Color::Rgb(36, 48, 58),
                ));
            }
            ctx.layer();
            if let Some(p) = pl1 {
                let mut x = 0.0;
                while x < last_x {
                    ctx.draw(&CanvasLine::new(x, p, (x + 2.0).min(last_x), p, HOT));
                    x += 5.0;
                }
            }
            if let Some(fl) = floor {
                let dots: Vec<(f64, f64)> = (0..data.len())
                    .step_by(3)
                    .map(|i| (i as f64, fl.watts))
                    .collect();
                ctx.draw(&Points {
                    coords: &dots,
                    color: DIM,
                });
            }
            ctx.layer();
            for (i, pair) in data.windows(2).enumerate() {
                let hot = pair[0].max(pair[1]) / pl1.unwrap_or(top);
                ctx.draw(&CanvasLine::new(
                    i as f64,
                    pair[0],
                    i as f64 + 1.0,
                    pair[1],
                    heat(hot),
                ));
            }
            ctx.layer();
            if let Some(p) = pl1 {
                ctx.print(
                    0.0,
                    p + top * 0.06,
                    Span::styled(format!("PL1 {p:.0} W, the ceiling"), Style::new().fg(HOT)),
                );
            }
            if let Some(fl) = floor {
                let what = if fl.calibrated {
                    "idle floor"
                } else {
                    "lowest seen"
                };
                // Below its line, so it never lands on the ceiling's label; above it only when
                // there is no room below.
                let y = if fl.watts > top * 0.15 {
                    fl.watts - top * 0.08
                } else {
                    fl.watts + top * 0.06
                };
                ctx.print(
                    0.0,
                    y,
                    Span::styled(format!("{what} {:.1} W", fl.watts), Style::new().fg(DIM)),
                );
            }
        });
    f.render_widget(canvas, right);
}

/// Measured energy split into named parts, in watts, largest processes first.
fn energy_parts(s: &Summary) -> Vec<(String, f64, Color)> {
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
    let block = panel("where the energy went");
    let Some(e) = &app.summary.energy else {
        f.render_widget(
            Paragraph::new(energy_note(app.status))
                .style(Style::new().fg(DIM))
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
        .map(|((_, _, color), &w)| Span::styled("▆".repeat(w), Style::new().fg(*color)))
        .collect();
    let secs = app.summary.seconds.max(1e-9);
    let mut legend = vec![Span::styled(
        format!("{:.1} W total   ", e.measured_j / secs),
        Style::new().add_modifier(Modifier::BOLD),
    )];
    for (name, w, color) in &parts {
        legend.push(Span::styled("■ ", Style::new().fg(*color)));
        legend.push(Span::raw(format!("{name} {w:.1} W   ")));
    }
    let residual = e.residual_j / secs;
    if residual.abs() >= 0.05 {
        legend.push(Span::styled(
            format!("residual {residual:+.1} W"),
            Style::new().fg(DIM),
        ));
    }
    let note = Line::styled(
        format!(
            "baseline: {}.  {}",
            crate::text::floor_label(&app.summary),
            crate::text::regime_line(&app.summary)
        ),
        Style::new().fg(DIM),
    );
    f.render_widget(
        Paragraph::new(vec![Line::from(bar), Line::from(legend), note]).block(block),
        area,
    );
}

fn draw_advice(f: &mut Frame, area: Rect, app: &App) {
    let lines: Vec<Line> = if app.advice.is_empty() {
        vec![Line::styled(
            "nothing to recommend yet",
            Style::new().fg(DIM),
        )]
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
    f.render_widget(Paragraph::new(lines).block(panel("recommendations")), area);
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
        });
        let s = screen(&a, 120, 24);
        assert!(s.contains("CPU package power") && s.contains("4.00 W"));
        assert!(
            s.contains("█▀█") && s.contains("PL1 10 W, the ceiling"),
            "{s}"
        );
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
            });
        }
        let s = screen(&a, 100, 24);
        assert!(s.contains("package power, last 144 s"), "{s}");
        assert!(
            s.contains("idle floor 3.0 W") && s.contains("PL1 19 W"),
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
