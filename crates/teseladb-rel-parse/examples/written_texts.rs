//! The texts of the queries of a file, of the definitions of its objects and of its plans, to compare them with those of the
//! reference: a line for each one that is different, and how many are the same.

#[path = "../tests/explained/mod.rs"]
mod explained;
#[path = "../tests/replay/mod.rs"]
mod replay;
#[path = "../tests/written/mod.rs"]
mod written;

fn main() -> Result<(), std::io::Error> {
    let mut replay = replay::Replay::new();
    let (mut same, mut total) = (0, 0);
    let show = |text: &str| text.replace('\\', "\\\\").replace('\n', "\\n").replace('\t', "\\t");
    for path in std::env::args().skip(1) {
        for (number, line) in std::fs::read_to_string(&path)?.lines().enumerate() {
            match replay.follow(line) {
                Ok(true) => continue,
                Ok(false) => {}
                Err(e) => {
                    eprintln!("{}: {}", line.chars().take(60).collect::<String>(), e.message);
                    continue;
                }
            }
            let texts = if line.starts_with("?\tp\t") {
                vec![explained::plan(&mut replay, line)]
            } else {
                written::texts(&mut replay, line)
            };
            for (what, found, expected) in texts {
                total += 1;
                if found == expected {
                    same += 1;
                    println!("=\t{number}\t{what}");
                } else {
                    println!("#\t{number}\t{what}\t{}\t{}", show(&found), show(&expected));
                }
            }
        }
    }
    eprintln!("{same} of {total}");
    Ok(())
}
