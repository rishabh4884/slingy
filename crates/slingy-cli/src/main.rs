#![forbid(unsafe_code)]

use std::io::{self, Write};
use std::process::ExitCode;

fn main() -> ExitCode {
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    let mut stderr = io::stderr().lock();
    let result = slingy_cli::run(std::env::args_os().skip(1), &mut stdout, &mut stderr)
        .and_then(|code| stdout.flush().map(|()| code));
    match result {
        Ok(code) => ExitCode::from(code),
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(_) => {
            let _ = writeln!(stderr, "slingy could not write the result");
            ExitCode::FAILURE
        }
    }
}
