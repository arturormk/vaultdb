//! Show how Snowball (frostem, also used by Tantivy) stems words in English and
//! Spanish. Usage: cargo run -p fts-lab --example stems -- word...
use frostem::{Algorithm, Stemmer};

fn main() {
    let en = Stemmer::new(Algorithm::English);
    let es = Stemmer::new(Algorithm::Spanish);
    println!("{:<16} {:<14} spanish", "word", "english");
    for w in std::env::args().skip(1) {
        let l = w.to_lowercase();
        println!("{w:<16} {:<14} {}", en.stem(&l), es.stem(&l));
    }
}
