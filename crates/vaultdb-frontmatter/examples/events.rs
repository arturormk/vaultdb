use saphyr_parser::Parser;
fn main() {
    let path = std::env::args().nth(1).unwrap();
    let src = std::fs::read_to_string(path).unwrap();
    let chars: Vec<char> = src.chars().collect();
    for ev in Parser::new_from_str(&src) {
        match ev {
            Ok((e, sp)) => {
                let s: String = chars[sp.start.index()..sp.end.index()].iter().collect();
                println!(
                    "{:>3}:{:<3}-{:>3}:{:<3} {:?}  «{}»",
                    sp.start.line(),
                    sp.start.col(),
                    sp.end.line(),
                    sp.end.col(),
                    e,
                    s.escape_debug()
                );
            }
            Err(e) => {
                println!("ERR {e:?}");
                break;
            }
        }
    }
}
