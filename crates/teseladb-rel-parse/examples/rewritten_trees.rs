//! The queries the rules make of the statements of a file, to compare them with those of the reference: a line for each
//! statement with its place and its trees or its error, in hexadecimal.

#[path = "../tests/replay/mod.rs"]
mod replay;
#[path = "../tests/trees/mod.rs"]
mod trees;
use teseladb_rel_parse::rewrite::rewrite;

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
            let made = replay.analyze(&text, parts[1] == "q");
            let made = made.and_then(|query| rewrite(&mut replay.kit.session, query));
            let (kind, result) = match made {
                Ok(queries) => {
                    let s = &mut replay.kit.session;
                    let trees = queries.iter().map(|q| hex(&trees::text(s, q)));
                    ("T", trees.collect::<Vec<_>>().join(","))
                }
                Err(e) => ("E", hex(&replay::error_text(e))),
            };
            println!("{} {kind} {result}", parts[2]);
        }
    }
    Ok(())
}
