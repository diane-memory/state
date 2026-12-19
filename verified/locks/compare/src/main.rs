//! Answers for State's comparison test: one line of two bits for each `a<TAB>b` line of input.

use std::io::{Read, Write};

fn main() {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input).unwrap();
    let mut output = String::with_capacity(input.len());
    for line in input.lines() {
        let (a, b) = line.split_once('\t').unwrap();
        output.push(if locks::claim_covers(a, b) { '1' } else { '0' });
        output.push(if locks::patterns_overlap(a, b) { '1' } else { '0' });
        output.push('\n');
    }
    std::io::stdout().write_all(output.as_bytes()).unwrap();
}
