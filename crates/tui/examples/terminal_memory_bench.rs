use std::hint::black_box;

fn main() {
    let parser_count = std::env::args()
        .nth(1)
        .and_then(|value| value.parse().ok())
        .unwrap_or(24);
    let mut input = Vec::new();
    for index in 0..20_000 {
        input.extend_from_slice(
            format!("\x1b[32mok\x1b[0m line {index}: colored build output with a few words\r\n")
                .as_bytes(),
        );
    }
    let mut parsers = Vec::new();
    for _ in 0..parser_count {
        let mut parser = vt100::Parser::new(24, 80, 2000);
        parser.process(&input);
        parsers.push(parser);
    }
    let checksum = parsers
        .iter()
        .map(|parser| parser.screen().scrollback_rows() + parser.screen().contents().len())
        .sum::<usize>();
    black_box(&parsers);
    println!("parsers={parser_count} checksum={checksum}");
}
