//! Integrator-owned: do not edit. Reads one hex-encoded SQL string per line, prints its tokens.

use ferrosql_core::{tokenizer_core::tokenize, tokens::TokenizerConfig};
use std::{fmt::Write as _, io::BufRead};

fn hex(s: &str) -> String {
    s.bytes().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn unhex(s: &str) -> Option<String> {
    let bytes = (0..s.len() / 2)
        .map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).ok())
        .collect::<Option<Vec<u8>>>()?;
    String::from_utf8(bytes).ok()
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = TokenizerConfig::default();
    for line in std::io::stdin().lock().lines() {
        let sql = unhex(&line?).ok_or("bad hex")?;
        let dump = match tokenize(&sql, &config) {
            Ok(tokens) => tokens
                .iter()
                .map(|t| {
                    let comments: Vec<String> = t.comments.iter().map(|c| hex(c)).collect();
                    format!(
                        "{:?},{},{},{},{},{},{}",
                        t.token_type,
                        hex(&t.text),
                        t.line,
                        t.col,
                        t.start,
                        t.end,
                        comments.join(":")
                    )
                })
                .collect::<Vec<_>>()
                .join(" "),
            Err(_) => "ERROR".to_owned(),
        };
        println!("{dump}");
    }
    Ok(())
}
