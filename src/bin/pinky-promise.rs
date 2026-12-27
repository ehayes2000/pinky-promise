//! The same program as `pinky`, under a name that is safe in CI. GNU coreutils
//! ships an unrelated `pinky` that exits 0 whatever it is asked to check.

fn main() -> std::process::ExitCode {
    pinky_promise::main()
}
