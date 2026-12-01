//! tend: a read-only popup that shows what Cursor's agents have cost.

mod chats;
mod clock;
mod cursor;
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

const POLL: Duration = Duration::from_millis(100);
const REDRAW: Duration = Duration::from_secs(1);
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
    let utc_offset = clock::local_utc_offset();
    let mut snap: Option<Snapshot> = None;
    let mut report: Option<Report> = None;
    let mut built = Instant::now();
    let mut tab = Tab::Overview;
    let mut range = Range::Today;
    let mut scroll = 0usize;
    let mut session_list = false;
    let mut redraw = true;
    let mut drawn = Instant::now();

    loop {
        let mut stale = report.is_none() || built.elapsed() >= REBUILD;
        while let Ok(next) = rx.try_recv() {
            // Progress alone doesn't change the numbers.
            stale |= snap.as_ref().is_none_or(|s| {
                !std::sync::Arc::ptr_eq(&s.events, &next.events)
                    || !std::sync::Arc::ptr_eq(&s.chats, &next.chats)
                    || s.limits != next.limits
            });
            snap = Some(next);
            redraw = true;
        }
        if stale && let Some(s) = &snap {
            report = Some(report::build(&s.events, &s.chats, s.limits.as_ref(), range, clock::now(), utc_offset));
            built = Instant::now();
            redraw = true;
        }

        if redraw || drawn.elapsed() >= REDRAW {
            terminal.draw(|frame| {
                ui::draw(frame, ui::View {
                    report: report.as_ref(),
                    snap: snap.as_ref(),
                    tab,
                    range,
                    scroll: &mut scroll,
                    utc_offset,
                    session_list,
                });
            })?;
            drawn = Instant::now();
            redraw = false;
        }

        if !event::poll(POLL)? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            redraw = true;
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        redraw = true;
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Ok(()),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return Ok(()),
            KeyCode::Tab | KeyCode::Right | KeyCode::Char('l') => (tab, scroll) = (tab.next(), 0),
            KeyCode::BackTab | KeyCode::Left | KeyCode::Char('h') => (tab, scroll) = (tab.prev(), 0),
            KeyCode::Char('1') => (tab, scroll) = (Tab::Overview, 0),
            KeyCode::Char('2') => (tab, scroll) = (Tab::Sessions, 0),
            KeyCode::Char('3') => (tab, scroll) = (Tab::Cache, 0),
            KeyCode::Char('v') if tab == Tab::Sessions => (session_list, scroll) = (!session_list, 0),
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
