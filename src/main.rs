//! tend: a read-only popup that shows what Cursor's agents have cost.

mod chats;
mod clock;
mod cursor;
mod flow;
mod git;
mod report;
mod status;
mod ui;
mod worker;

use std::io;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::DefaultTerminal;

use report::{Range, Report};
use ui::Tab;
use worker::Snapshot;

const FRAME: Duration = Duration::from_millis(1000 / 12);
/// The report is rebuilt this often even with no new data, as `now` moves.
const REBUILD: Duration = Duration::from_secs(5);

fn main() -> io::Result<()> {
    match std::env::args().nth(1) {
        None => {}
        Some(arg) if arg == "status" => {
            status::run();
            return Ok(());
        }
        Some(arg) => {
            eprintln!("usage: tend [status]\nunknown argument: {arg}");
            std::process::exit(1);
        }
    }

    let (tx, rx) = mpsc::channel();
    let (wake, woken) = mpsc::channel();
    worker::spawn(tx, woken);

    let mut terminal = ratatui::init();
    let result = run(&mut terminal, rx, wake);
    ratatui::restore();
    result
}

fn run(terminal: &mut DefaultTerminal, rx: mpsc::Receiver<Snapshot>, wake: mpsc::Sender<()>) -> io::Result<()> {
    let start = Instant::now();
    let utc_offset = clock::local_utc_offset();
    let mut field = flow::Field::default();
    let mut snap: Option<Snapshot> = None;
    let mut report: Option<Report> = None;
    let mut built = Instant::now();
    let mut tab = Tab::Overview;
    let mut range = Range::Week;
    let mut scroll = 0usize;

    loop {
        let mut stale = report.is_none() || built.elapsed() >= REBUILD;
        while let Ok(next) = rx.try_recv() {
            // Progress alone doesn't change the numbers.
            stale |= snap.as_ref().is_none_or(|s| !std::sync::Arc::ptr_eq(&s.events, &next.events) || s.limits != next.limits);
            snap = Some(next);
        }
        if stale && let Some(s) = &snap {
            report = Some(report::build(&s.events, &s.chats, s.limits.as_ref(), range, clock::now(), utc_offset));
            built = Instant::now();
        }

        let drawn = Instant::now();
        terminal.draw(|frame| {
            let view = ui::View {
                report: report.as_ref(),
                snap: snap.as_ref(),
                tab,
                range,
                scroll: &mut scroll,
                utc_offset,
                // the shader's clock, from where its still frame sits
                t: 12.0 + start.elapsed().as_secs_f32(),
            };
            ui::draw(frame, &mut field, view);
        })?;

        if !event::poll(FRAME.saturating_sub(drawn.elapsed()))? {
            continue;
        }
        let Event::Key(key) = event::read()? else { continue };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return Ok(()),
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => (tab, scroll) = (tab.next(), 0),
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => (tab, scroll) = (tab.prev(), 0),
            KeyCode::Char('1') => (tab, scroll) = (Tab::Overview, 0),
            KeyCode::Char('2') => (tab, scroll) = (Tab::Sessions, 0),
            KeyCode::Char('3') => (tab, scroll) = (Tab::Cache, 0),
            KeyCode::Char('r') => {
                (range, scroll) = (range.next(), 0);
                report = None;
            }
            KeyCode::Char('u') => {
                let _ = wake.send(());
            }
            KeyCode::Char('j') | KeyCode::Down => scroll += 1,
            KeyCode::Char('k') | KeyCode::Up => scroll = scroll.saturating_sub(1),
            _ => {}
        }
    }
}
