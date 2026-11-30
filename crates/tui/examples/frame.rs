use hyperlattice::testing::{booted, press, render, type_text};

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
    print!("{}", render(&state));
}
