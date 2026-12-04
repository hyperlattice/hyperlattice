use hyperlattice::output::BatchBackend;
use ratatui::backend::{Backend, CrosstermBackend};
use ratatui::buffer::Cell;
use ratatui::style::{Color, Modifier, Style};
use std::hint::black_box;
use std::time::Instant;

fn main() {
    let width: u16 = std::env::args()
        .nth(1)
        .and_then(|v| v.parse().ok())
        .unwrap_or(120);
    let height: u16 = std::env::args()
        .nth(2)
        .and_then(|v| v.parse().ok())
        .unwrap_or(40);
    let frames: usize = std::env::args()
        .nth(3)
        .and_then(|v| v.parse().ok())
        .unwrap_or(1000);
    let styles = [
        Style::default(),
        Style::default().fg(Color::Red),
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    ];
    let mut rows = Vec::new();
    for y in 0..height {
        let mut row = Vec::new();
        for x in 0..width {
            let mut cell = Cell::default();
            cell.set_symbol(if (x + y) % 7 == 0 { "" } else { "x" });
            cell.set_style(styles[((x / 9 + y / 3) % 3) as usize]);
            row.push((x, y, cell));
        }
        rows.push(row);
    }

    let mut crossterm = CrosstermBackend::new(Vec::new());
    let started = Instant::now();
    for _ in 0..frames {
        crossterm
            .draw(rows.iter().flatten().map(|(x, y, cell)| (*x, *y, cell)))
            .unwrap();
    }
    let crossterm_elapsed = started.elapsed();

    let mut batch = BatchBackend::new(Vec::new());
    let started = Instant::now();
    for _ in 0..frames {
        batch
            .draw(rows.iter().flatten().map(|(x, y, cell)| (*x, *y, cell)))
            .unwrap();
    }
    let batch_elapsed = started.elapsed();

    black_box(&mut crossterm);
    black_box(&mut batch);
    println!(
        "size={width}x{height} frames={frames} crossterm_ms={:.3} batch_ms={:.3} speedup={:.2}x",
        crossterm_elapsed.as_secs_f64() * 1000.0,
        batch_elapsed.as_secs_f64() * 1000.0,
        crossterm_elapsed.as_secs_f64() / batch_elapsed.as_secs_f64(),
    );
}
