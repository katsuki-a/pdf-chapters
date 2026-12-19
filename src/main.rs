//! Binary entry point for `pdf-splitter`.

#![forbid(unsafe_code)]

use std::io::{self, BufWriter};
use std::process;

use pdf_splitter::cli::run_cli;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let stdout = io::stdout();
    let stderr = io::stderr();
    let mut out_lock = BufWriter::new(stdout.lock());
    let mut err_lock = BufWriter::new(stderr.lock());

    let status = run_cli(args, &mut out_lock, &mut err_lock);
    let _ = io::Write::flush(&mut out_lock);
    let _ = io::Write::flush(&mut err_lock);
    process::exit(status.code());
}
