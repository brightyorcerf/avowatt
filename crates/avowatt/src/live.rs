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
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Sparkline, Table};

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
    history: VecDeque<u64>,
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
            self.history.push_back((w * 10.0) as u64);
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

pub fn run(sampler: Sampler, sort: Sort) -> io::Result<()> {
    let mut app = App::new(sort, sampler.energy_status());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || sample_forever(sampler, tx));

    let mut terminal = ratatui::try_init()?;
    let result = (|| -> io::Result<()> {
        let mut dirty = true;
        loop {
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
        Constraint::Length(4),
        Constraint::Min(4),
        Constraint::Length(3),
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

fn draw_head(f: &mut Frame, area: Rect, app: &App) {
    let [left, right] =
        Layout::horizontal([Constraint::Length(34), Constraint::Min(0)]).areas(area);
    let cpu: f64 = app.summary.rows.iter().map(|r| r.cpu_percent).sum();
    let headline = match app.watts {
        Some(w) => Line::from(vec![
            Span::styled(
                format!("{w:.1} W"),
                Style::new().fg(ENERGY).add_modifier(Modifier::BOLD),
            ),
            Span::raw(" CPU package power"),
        ]),
        None => Line::styled("no energy reading", Style::new().fg(DIM)),
    };
    let cpus = Line::from(vec![
        Span::styled(format!("{:.1}", cpu / 100.0), Style::new().fg(CPU)),
        Span::raw(" CPUs busy"),
    ]);
    f.render_widget(
        Paragraph::new(vec![headline, cpus]).block(panel("avowatt")),
        left,
    );

    let block = panel("power, last minutes");
    if app.history.is_empty() {
        let note = if app.status == EnergyStatus::Available {
            "measuring…"
        } else {
            energy_note(app.status)
        };
        f.render_widget(
            Paragraph::new(note)
                .style(Style::new().fg(DIM))
                .block(block),
            right,
        );
    } else {
        let width = right.width as usize;
        let skip = app.history.len().saturating_sub(width);
        let data: Vec<u64> = app.history.iter().skip(skip).copied().collect();
        f.render_widget(
            Sparkline::default()
                .data(&data)
                .style(Style::new().fg(ENERGY))
                .block(block),
            right,
        );
    }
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

fn draw_accounts(f: &mut Frame, area: Rect, app: &App) {
    let line = match &app.summary.energy {
        Some(e) => {
            let w = |j: f64| format!("{:.1} W", j / app.summary.seconds);
            format!(
                "total {} = baseline {} + processes {} + interrupts {} + unattributed {} + residual {}",
                w(e.measured_j),
                w(e.baseline_j),
                w(e.process_j.iter().sum()),
                w(e.irq_j),
                w(e.unattributed_j),
                w(e.residual_j)
            )
        }
        None => energy_note(app.status).to_string(),
    };
    let mut lines = vec![Line::raw(line)];
    if app.summary.energy.is_some() {
        lines.push(Line::raw(format!(
            "baseline: {}.  {}",
            crate::text::floor_label(&app.summary),
            crate::text::regime_line(&app.summary)
        )));
    }
    f.render_widget(
        Paragraph::new(lines)
            .style(Style::new().fg(DIM))
            .block(panel("where the energy went")),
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
        assert!(s.contains("8.0 W CPU package power") && s.contains("4.00 W"));
        assert!(s.contains("baseline 2.0 W"));
        assert!(s.contains("power limit (PL1) of 10.0 W"), "{s}");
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
