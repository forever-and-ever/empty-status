#![cfg(target_os = "linux")]
#![allow(
    unused_crate_dependencies,
    reason = "thin bin delegates to the shared empty_status library target"
)]

use anyhow::Result;

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    match (args.next(), args.next()) {
        (None, None) => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            // Stdin holds one blocking worker; leave three for probes and DNS.
            .max_blocking_threads(4)
            .build()?
            .block_on(empty_status::run_bar()),
        (Some(command), None) if command == "--help" || command == "-h" => {
            println!("Usage: empty-status\n\nRun the i3bar status line.");
            Ok(())
        }
        _ => anyhow::bail!("unknown arguments; use empty-status --help"),
    }
}
