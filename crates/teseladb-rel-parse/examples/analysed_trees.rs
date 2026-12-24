//! The analysed trees of the statements of a file, to compare them with those of the reference: a line for each statement
//! with its place and its tree or its error, in hexadecimal.

#[path = "../tests/replay/mod.rs"]
mod replay;
#[path = "../tests/trees/mod.rs"]
mod trees;

fn hex(text: &str) -> String {
    text.bytes().map(|b| format!("{b:02x}")).collect()
}

fn main() -> Result<(), std::io::Error> {
    let mut replay = replay::Replay::new();
    for path in std::env::args().skip(1) {
        for line in std::fs::read_to_string(&path)?.lines() {
            match replay.follow(line) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => {
                    eprintln!("{}: {}", line.chars().take(60).collect::<String>(), e.message);
                    continue;
                }
            }
            let parts: Vec<&str> = line.split('\t').collect();
            let text = replay::text(parts[3]).unwrap_or_default();
            let (kind, result) = match replay.analyze(&text, parts[1] == "q") {
                Ok(query) => ("T", trees::text(&mut replay.kit.session, &query)),
                Err(e) => ("E", replay::error_text(e)),
            };
            println!("{} {kind} {}", parts[2], hex(&result));
        }
    }
    Ok(())
}
