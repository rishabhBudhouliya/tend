//! tend: a read-only tmux popup that shows what every pane is doing.

mod flow;
mod git;
mod procs;
mod prompts;
mod spend;
mod tmux;
mod ui;
mod watch;

use std::io;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use ratatui::DefaultTerminal;
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};

use watch::Snapshot;

const FRAME: Duration = Duration::from_millis(1000 / 12);

fn main() -> io::Result<()> {
    let (tx, rx) = mpsc::channel();
    watch::spawn(tx);

    let mut terminal = ratatui::init();
    let result = run(&mut terminal, rx);
    ratatui::restore();

    if let Some((session, id)) = result? {
        tmux::jump(&session, &id);
    }
    Ok(())
}

/// Returns the pane to jump to, if Enter was pressed.
fn run(terminal: &mut DefaultTerminal, rx: Receiver<Snapshot>) -> io::Result<Option<(String, String)>> {
    let start = Instant::now();
    let mut field = flow::Field::default();
    let mut snap: Option<Snapshot> = None;
    let mut selected = 0usize;
    // Selection follows the pane, not the position, as rows re-sort.
    let mut selected_id: Option<String> = None;
    let mut spend_mode = false;

    loop {
        while let Ok(next) = rx.try_recv() {
            if let Some(id) = &selected_id {
                selected = next.rows.iter().position(|r| &r.id == id).unwrap_or(selected);
            }
            selected = selected.min(next.rows.len().saturating_sub(1));
            selected_id = next.rows.get(selected).map(|r| r.id.clone());
            snap = Some(next);
        }

        let drawn = Instant::now();
        terminal.draw(|frame| {
            let view = ui::View {
                rows: snap.as_ref().map(|s| s.rows.as_slice()).unwrap_or(&[]),
                selected,
                windows: snap.as_ref().map_or(0, |s| s.windows),
                loading: snap.is_none(),
                error: snap.as_ref().and_then(|s| s.error.as_deref()),
                spend_mode,
                spend: snap.as_ref().map(|s| &s.spend),
                // the shader's clock, from where its still frame sits
                t: 12.0 + start.elapsed().as_secs_f32(),
            };
            ui::draw(frame, &mut field, &view);
        })?;

        if !event::poll(FRAME.saturating_sub(drawn.elapsed()))? {
            continue;
        }
        let Event::Key(key) = event::read()? else { continue };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        let rows = snap.as_ref().map(|s| s.rows.as_slice()).unwrap_or(&[]);
        match key.code {
            KeyCode::Char('q') | KeyCode::Esc => return Ok(None),
            KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => return Ok(None),
            KeyCode::Char('s') => spend_mode = !spend_mode,
            // The spend view has no selection.
            _ if spend_mode => {}
            KeyCode::Char('j') | KeyCode::Down => selected = (selected + 1).min(rows.len().saturating_sub(1)),
            KeyCode::Char('k') | KeyCode::Up => selected = selected.saturating_sub(1),
            KeyCode::Enter => {
                if let Some(row) = rows.get(selected) {
                    return Ok(Some((row.session.clone(), row.id.clone())));
                }
            }
            _ => {}
        }
        selected_id = rows.get(selected).map(|r| r.id.clone());
    }
}
