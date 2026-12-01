use hyperlattice::app::view;
use hyperlattice::testing::{booted, press, type_text};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};

fn hex(color: Color, fallback: &str) -> String {
    match color {
        Color::Rgb(r, g, b) => format!("#{r:02x}{g:02x}{b:02x}"),
        _ => fallback.into(),
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let mut size = || args.next().and_then(|arg| arg.parse().ok());
    let (width, height) = (size().unwrap_or(100), size().unwrap_or(30));
    let mut state = booted(width, height);
    for step in args {
        match step.strip_prefix("text:") {
            Some(text) => type_text(&mut state, text),
            None => press(&mut state, &step),
        };
    }
    let mut terminal = Terminal::new(TestBackend::new(width, height)).unwrap();
    terminal.draw(|frame| view(&state, frame)).unwrap();
    let buffer = terminal.backend().buffer();
    let mut html = String::from(
        "<html><body style=\"margin:0;background:#000\"><pre style=\"margin:0;font:15px/19px Consolas,monospace\">",
    );
    for y in 0..height {
        for x in 0..width {
            let cell = &buffer[(x, y)];
            let mut style = format!(
                "display:inline-block;width:1ch;height:19px;color:{};background:{}",
                hex(cell.fg, "#ccc"),
                hex(cell.bg, "#000")
            );
            if cell.modifier.contains(Modifier::BOLD) {
                style.push_str(";font-weight:bold");
            }
            if cell.modifier.contains(Modifier::UNDERLINED) {
                style.push_str(";text-decoration:underline");
            }
            let symbol = match cell.symbol() {
                "<" => "&lt;",
                ">" => "&gt;",
                "&" => "&amp;",
                "" => continue,
                other => other,
            };
            html.push_str(&format!("<span style=\"{style}\">{symbol}</span>"));
        }
        html.push('\n');
    }
    html.push_str("</pre></body></html>");
    print!("{html}");
}
