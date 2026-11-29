//! The exact bytes Oracle signs for an envelope, for checking a model of the protocol against the code that runs.
//!
//! Reads one JSON envelope per line on stdin (the fields of [`oracle_proto::Envelope`]; `sig` may be `""`) and writes one
//! JSON line for each: `signing_bytes_hex` (what [`oracle_proto::Envelope::signing_bytes`] returns), `signing_bytes`
//! (the same as text), `valid` and, when it is not, `error` (what [`oracle_proto::Envelope::validate`] refuses).
//! A line that is not an envelope yields `{"parse_error": "..."}` and the run goes on.
//!
//! Built for the differential test of a seat's Lean model (10 Nov 2026):
//! `cargo run -q --release -p oracle-proto --example signing_bytes < envelopes.jsonl`.
use std::io::{self, BufRead, Write};

use oracle_proto::Envelope;

fn main() -> io::Result<()> {
    let stdin = io::stdin();
    let mut out = io::stdout().lock();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let answer = match serde_json::from_str::<Envelope>(&line) {
            Ok(envelope) => {
                let bytes = envelope.signing_bytes();
                let (valid, error) = match envelope.validate() {
                    Ok(()) => (true, None),
                    Err(e) => (false, Some(e.to_string())),
                };
                serde_json::json!({
                    "signing_bytes_hex": hex::encode(&bytes),
                    "signing_bytes": String::from_utf8_lossy(&bytes),
                    "valid": valid,
                    "error": error,
                })
            }
            Err(e) => serde_json::json!({ "parse_error": e.to_string() }),
        };
        writeln!(out, "{answer}")?;
    }
    Ok(())
}
