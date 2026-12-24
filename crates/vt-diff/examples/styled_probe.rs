//! Prints both engines' VT dump of the bytes given as the first argument (`\e` is ESC).
#[cfg(feature = "reference")]
fn main() {
    use vt_diff::{Oracle, ReferenceTerminal, RustTerminal};
    let arg = std::env::args().nth(1).unwrap_or_default();
    let bytes = arg.replace("\\e", "\x1b").replace("\\n", "\r\n");
    let (mut reference, mut rust) = (ReferenceTerminal::new(20, 5), RustTerminal::new(20, 5));
    reference.feed(bytes.as_bytes());
    rust.feed(bytes.as_bytes());
    println!("ref  {:?}", reference.styled_text());
    println!("rust {:?}", rust.styled_text());
}

#[cfg(not(feature = "reference"))]
fn main() {
    eprintln!("run with --features reference");
}
