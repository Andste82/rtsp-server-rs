#!/bin/sh
# Prints the program size of the example and the share added on top of an empty
# Rust program, as a Markdown table.
set -eu
cd "$(dirname "$0")/.."
cargo build --quiet --release --examples

bytes() { size "target/release/examples/$1" | awk 'NR == 2 { print $1 + $2 }'; }
empty=$(bytes baseline)
tone=$(bytes tone)

echo "| Program | Code and data |"
echo "| --- | --- |"
echo "| Empty Rust program | $empty bytes |"
echo "| Example \`tone\` | $tone bytes |"
echo "| Difference | $((tone - empty)) bytes |"
